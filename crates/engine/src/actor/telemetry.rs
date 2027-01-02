//! What an actor does with telemetry: collected sets become the node's facts, pushed events are
//! stamped and announced (and refresh the sets they touch), log batches are announced without
//! the entries a restarted follow repeats. usteer's signal kicks name no client: the
//! disconnect from the same access point that follows (usteer kicks right after notifying)
//! names it.

use std::{sync::Arc, time::Duration};

use tokio::{sync::broadcast::error::RecvError, time::Instant};
use tracing::{debug, warn};
use uniwrt_core::Timestamp;
use uniwrt_model::{
    event::{NodeEvent, StationChange, SteerEvent},
    facts::{NodeFacts, StationCapability},
    log::LogEntry,
};
use uniwrt_node::{
    AgentEvent, NodeLink,
    events::{self, Push},
    facts::{FactsError, SetFacts},
    proto::ops::{Collected, Set},
};

use super::{LOG_RESTART, NodeActor};
use crate::bus::Event;

/// The sets that pushed events keep fresh, collected again when pushes were missed.
const EVENT_SETS: [Set; 4] = [Set::Devices, Set::Interfaces, Set::Leases, Set::Stations];

/// How soon after a kick without a client the disconnect that names it comes.
const KICK_CLAIM: Duration = Duration::from_secs(2);

/// A kick waiting for its client.
pub(super) struct Kick {
    at: Timestamp,
    reported_at: Option<Timestamp>,
    steer: SteerEvent,
}

impl<L: NodeLink> NodeActor<L> {
    pub(super) fn on_push(&mut self, push: Result<AgentEvent, RecvError>) {
        // The link's state may have moved on while this push was queued: handle that first, so
        // a push from a session that ended (or was replaced) is dropped.
        let state_changed = self.states.has_changed().unwrap_or(false);
        if state_changed {
            self.on_link_state();
        }
        match push {
            Ok(event) => {
                if state_changed || self.session.is_none() {
                    debug!("dropping a push from a closed or replaced agent session");
                    return;
                }
                self.on_agent_event(&event);
            }
            Err(RecvError::Lagged(skipped)) => {
                if state_changed || self.session.is_none() {
                    return;
                }
                warn!(skipped, "missed pushes of the agent; collecting again");
                for set in EVENT_SETS {
                    self.mark_dirty(set);
                }
            }
            Err(RecvError::Closed) => self.pushes = None,
        }
    }

    fn on_agent_event(&mut self, event: &AgentEvent) {
        let reported_at = match event {
            AgentEvent::Event { ts, .. } => *ts,
            AgentEvent::Tick(_) => None,
        };
        match events::parse(event) {
            Ok(Some(Push::Tick(collected))) => self.apply(&collected),
            Ok(Some(Push::Event(event))) => self.on_node_event(reported_at, event),
            Ok(Some(Push::Log { entries, dropped })) => self.on_log(entries, dropped),
            Ok(Some(Push::LogEnded { reason })) => {
                warn!(%reason, "the node stopped following its log");
                self.logs.following = false;
                self.logs.retry_at = Some(Instant::now() + LOG_RESTART);
            }
            Ok(None) => {}
            Err(err) => warn!(%err, "a push of the wrong shape"),
        }
    }

    /// Applies collected sets to the node's facts, and announces them if they changed.
    pub(super) fn apply(&mut self, collected: &Collected) {
        let now = self.ctx.clock.now();
        let before = self.facts.clone();
        // Parse once: comparing the parsed sets with the old facts lets an unchanged collect
        // skip cloning the (large) facts, and only the sets that arrived are diffed.
        let mut errors: Vec<FactsError> = collected
            .errors
            .iter()
            .map(|(&set, err)| FactsError {
                set,
                reason: format!("failed on the node: {}: {}", err.code, err.msg),
            })
            .collect();
        let mut parsed = Vec::with_capacity(collected.sets.len());
        let mut batman = false;
        // Which parsed sets already equal the facts, bit by bit: unchanged sets neither clone
        // into the new facts nor get compared again.
        let mut same = 0u32;
        for (&set, raw) in &collected.sets {
            match SetFacts::parse(set, raw) {
                Ok(mut parsed_set) => {
                    if let SetFacts::System(system) = &mut parsed_set {
                        system.collected_at = Some(now);
                    }
                    batman |= matches!(parsed_set, SetFacts::Batman(_));
                    if before
                        .as_deref()
                        .is_some_and(|facts| same_as(&parsed_set, facts))
                    {
                        same |= set_bit(set);
                    }
                    parsed.push((set, parsed_set));
                }
                Err(err) => errors.push(err),
            }
        }
        for set in collected.sets.keys() {
            self.health.sets.remove(set);
        }
        for error in errors {
            self.health.sets.insert(error.set, error.reason);
        }
        self.health.stale = false;
        self.health.last_update = Some(now);
        self.stale_from = Instant::now();
        // A system collect refreshes the system set's own timestamp even when its values did
        // not change, so a partial collect of another set cannot make stale uptime look fresh.
        let system_collected = parsed.iter().any(|(set, _)| *set == Set::System);
        let (next, changed) = if let Some(before) = &before {
            if !system_collected && parsed.iter().all(|(set, _)| same & set_bit(*set) != 0) {
                (None, Vec::new())
            } else {
                let mut next = (**before).clone();
                for (set, parsed_set) in parsed {
                    if same & set_bit(set) == 0 || set == Set::System {
                        parsed_set.apply(&mut next);
                    }
                }
                next.collected_at = now;
                let mut changed = Vec::new();
                for set in Set::ALL {
                    let candidate = (collected.sets.contains_key(&set) && same & set_bit(set) == 0)
                        || (set == Set::Devices && batman);
                    if candidate && differs(set, before, &next) {
                        changed.push(set);
                    }
                }
                (Some(next), changed)
            }
        } else {
            let mut next = NodeFacts::default();
            for (_, parsed_set) in parsed {
                parsed_set.apply(&mut next);
            }
            next.collected_at = now;
            let changed = collected
                .sets
                .keys()
                .copied()
                .filter(|set| !self.health.sets.contains_key(set))
                .collect();
            (Some(next), changed)
        };
        // Seed roam detection on every successful Stations collection, not only when the
        // station list changed: restored facts may compare equal while the tracker is still
        // empty, and seeded clients must be known before their roam events arrive.
        let stations_collected = collected.sets.contains_key(&Set::Stations)
            && !self.health.sets.contains_key(&Set::Stations);
        if stations_collected && let Some(facts) = next.as_ref().or(before.as_deref()) {
            self.ctx.roams().seed(self.node, now, &facts.stations);
        }
        let Some(next) = next else {
            return;
        };
        let facts = Arc::new(next);
        self.facts = Some(Arc::clone(&facts));
        self.ctx
            .live
            .update(self.node, |view| view.facts = Some(Arc::clone(&facts)));
        if before.is_some() && changed.is_empty() {
            // Only a set's freshness metadata moved (for example a system collect with the same
            // values); the live facts are updated silently.
            return;
        }
        self.ctx.publish(Event::Facts {
            node: self.node,
            facts,
            changed,
        });
    }

    fn on_node_event(&mut self, reported_at: Option<Timestamp>, event: NodeEvent) {
        let at = self.ctx.clock.now();
        if let NodeEvent::Steer(steer) = &event
            && steer.mac.is_none()
        {
            self.unclaimed_kick(at, true);
            self.kick = Some(Kick {
                at,
                reported_at,
                steer: steer.clone(),
            });
            return;
        }
        if let NodeEvent::Station(station) = &event
            && station.change == StationChange::Disassociated
            && let Some(kick) = self
                .kick
                .take_if(|kick| kick.steer.iface == station.iface && !stale(kick, at))
        {
            let mut steer = kick.steer;
            steer.mac = Some(station.mac);
            self.ctx.publish(Event::Node {
                node: self.node,
                at: kick.at,
                reported_at: kick.reported_at,
                event: NodeEvent::Steer(steer),
            });
        }
        self.unclaimed_kick(at, false);
        let roam = match &event {
            NodeEvent::Station(station) => self.ctx.roams().observe(self.node, at, station),
            _ => None,
        };
        // Only an authorization says a client fast-roamed (802.11r): the facts never do.
        if let NodeEvent::Station(station) = &event
            && station.change == StationChange::Authorized
            && station.auth_alg.as_deref() == Some("ft")
        {
            let learned = self
                .ctx
                .clients()
                .learn(station.mac, StationCapability::FastTransition);
            if let Some(changes) = learned {
                self.ctx.publish_clients(changes);
            }
        }
        let touched = match &event {
            NodeEvent::Station(_) => Some(Set::Stations),
            NodeEvent::Device(_) => Some(Set::Devices),
            NodeEvent::Interface(_) => Some(Set::Interfaces),
            NodeEvent::Lease(_) => Some(Set::Leases),
            // The disconnect a kick brings touches the stations.
            NodeEvent::Steer(_) => None,
        };
        if let Some(set) = touched {
            self.mark_dirty(set);
        }
        self.ctx.publish(Event::Node {
            node: self.node,
            at,
            reported_at,
            event,
        });
        if let Some(roam) = roam {
            self.ctx.publish(Event::Roam { at, roam });
        }
    }

    /// Announces the waiting kick without a client once no disconnect claimed it in time, or
    /// at once (`now`), as another kick comes.
    fn unclaimed_kick(&mut self, at: Timestamp, now: bool) {
        if let Some(kick) = self.kick.take_if(|kick| now || stale(kick, at)) {
            self.ctx.publish(Event::Node {
                node: self.node,
                at: kick.at,
                reported_at: kick.reported_at,
                event: NodeEvent::Steer(kick.steer),
            });
        }
    }

    /// Collects `set` again shortly, with whatever else events touch meanwhile.
    fn mark_dirty(&mut self, set: Set) {
        if !self
            .session
            .as_ref()
            .is_some_and(|session| session.caps.has_set(set))
        {
            return;
        }
        self.refresh.insert(set);
        let now = Instant::now();
        let mut due = now + self.ctx.config.refresh_delay;
        if let Some(last) = self.last_refresh {
            due = due.max(last + self.ctx.config.refresh_min_interval);
        }
        self.refresh_at = Some(match self.refresh_at {
            Some(at) => at.min(due),
            None => due,
        });
    }

    fn on_log(&mut self, mut entries: Vec<LogEntry>, dropped: u64) {
        if let Some(last) = self.logs.resume.take()
            && let Some(repeated) = entries.iter().rposition(|entry| *entry == last)
        {
            entries.drain(..=repeated);
        }
        if let Some(last) = entries.last() {
            self.logs.last = Some(last.clone());
        }
        if entries.is_empty() && dropped == 0 {
            return;
        }
        self.ctx.publish(Event::Log {
            node: self.node,
            entries: entries.into(),
            dropped,
        });
    }
}

/// The bit of `set` in the mask of sets already equal to the facts.
const fn set_bit(set: Set) -> u32 {
    let index = match set {
        Set::Batman => 0,
        Set::Board => 1,
        Set::Capabilities => 2,
        Set::Config => 3,
        Set::Devices => 4,
        Set::Interfaces => 5,
        Set::Leases => 6,
        Set::Neighbors => 7,
        Set::Phys => 8,
        Set::Radios => 9,
        Set::Services => 10,
        Set::Stations => 11,
        Set::System => 12,
    };
    1 << index
}

/// The parsed set leaves `facts` as it is.
fn same_as(set: &SetFacts, facts: &NodeFacts) -> bool {
    match set {
        SetFacts::Batman(meshes) => facts.batman == *meshes,
        SetFacts::Board(board) => facts.board == **board,
        SetFacts::Capabilities(capabilities) => facts.capabilities == *capabilities,
        SetFacts::Config(config) => facts.config == *config,
        SetFacts::Devices(devices) => facts.devices == *devices,
        SetFacts::Interfaces(interfaces) => facts.interfaces == *interfaces,
        SetFacts::Leases { leases, mappings } => {
            facts.leases == *leases && facts.port_mappings == *mappings
        }
        SetFacts::Neighbors { neighbors, fdb } => {
            facts.neighbors == *neighbors && facts.fdb == *fdb
        }
        SetFacts::Phys(phys) => facts.phys == *phys,
        SetFacts::Radios(radios) => facts.radios == *radios,
        SetFacts::Services(services) => facts.services == *services,
        SetFacts::Stations(stations) => facts.stations == *stations,
        SetFacts::System(system) => facts.system == *system,
    }
}

/// The part of the facts that `set` covers differs.
fn differs(set: Set, a: &NodeFacts, b: &NodeFacts) -> bool {
    match set {
        Set::Batman => a.batman != b.batman,
        Set::Board => a.board != b.board,
        Set::Capabilities => a.capabilities != b.capabilities,
        Set::Config => a.config != b.config,
        Set::Devices => a.devices != b.devices,
        Set::Interfaces => a.interfaces != b.interfaces,
        Set::Leases => a.leases != b.leases || a.port_mappings != b.port_mappings,
        Set::Neighbors => a.neighbors != b.neighbors || a.fdb != b.fdb,
        Set::Phys => a.phys != b.phys,
        Set::Radios => a.radios != b.radios,
        Set::Services => a.services != b.services,
        Set::Stations => a.stations != b.stations,
        Set::System => a.system != b.system,
    }
}

fn stale(kick: &Kick, at: Timestamp) -> bool {
    at.saturating_duration_since(kick.at) > KICK_CLAIM
}
