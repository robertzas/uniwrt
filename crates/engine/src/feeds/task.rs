//! The mirror's task: the plan made from the store, the feeds read from nodes that have none
//! kept, and when to sync.

mod inputs;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tracing::{info, warn};
use uniwrt_core::{NodeId, Timestamp};
use uniwrt_feeds::{Mirror, Plan};
use uniwrt_model::{
    facts::NodeFacts,
    feeds::MirrorSettings,
    inventory::{Inventory, NodeFeed},
    status::NodeState,
};
use uniwrt_node::{ExecRequest, NodeLink, pkg, proto::ops::Set};
use uniwrt_store::{FactsRepo, InventoryRepo, SettingsRepo};

use super::{
    FeedMirrorConfig, FeedMirrorError,
    next::{self, Lookups, NextSource},
};
use crate::{Engine, Event};

/// How long a non-forced reload may reuse the cached inventories and stored facts; ticks read
/// them again every time, so a store change without an engine event is still noticed.
const STORE_RELOAD_EVERY: Duration = Duration::from_mins(5);

fn relevant(event: &Event) -> bool {
    match event {
        Event::Facts { changed, .. } => {
            changed.is_empty()
                || changed.contains(&Set::Board)
                || changed.contains(&Set::Capabilities)
        }
        Event::Removed { .. } => true,
        _ => false,
    }
}

pub(super) enum Command {
    Refresh {
        reply: oneshot::Sender<Result<(), FeedMirrorError>>,
    },
    Reload {
        reply: oneshot::Sender<()>,
    },
}

enum Done {
    /// A sync ended; `ok` when nothing in it failed.
    Synced { ok: bool },
    /// A node's feeds were read (`None`: the read failed).
    Read {
        node: NodeId,
        feeds: Option<Vec<NodeFeed>>,
    },
    /// A node's upgrades on offer were looked up, while it ran `version`.
    Next {
        node: NodeId,
        version: String,
        answer: Result<Vec<uniwrt_model::feeds::NextRelease>, String>,
    },
}

pub(super) struct Task<L, R> {
    engine: Engine<L>,
    nodes_changed: watch::Receiver<u64>,
    repo: R,
    mirror: Mirror,
    config: FeedMirrorConfig,
    settings: watch::Sender<MirrorSettings>,
    /// `None` until the settings were read.
    read_settings: Option<MirrorSettings>,
    /// `None` until the inventories and facts were read.
    plan: Option<Plan>,
    /// The plan of the last sync started.
    synced: Option<Plan>,
    syncing: bool,
    /// When a refresh last started.
    refreshed: Option<Timestamp>,
    /// When the last sync that failed in part ended; `None` after one that didn't.
    failed: Option<Timestamp>,
    /// A refresh was asked for.
    asked: bool,
    /// When each node's feeds were last read.
    reads: BTreeMap<NodeId, Timestamp>,
    /// The feeds read from watched nodes that have no inventory stored.
    unstored: BTreeMap<NodeId, Vec<NodeFeed>>,
    reading: BTreeSet<NodeId>,
    /// The releases each node is offered.
    lookups: Lookups,
    /// The inventories last read from the store, by node.
    inventories: Option<Vec<(NodeId, Arc<Inventory>)>>,
    /// Stored facts of the nodes the engine isn't watching, by node.
    stored_facts: BTreeMap<NodeId, Option<Arc<NodeFacts>>>,
    /// When the inventories and stored facts were last read.
    store_read_at: Option<Timestamp>,
    /// An event asked for a fresh plan.
    reload_now: bool,
    done: (mpsc::Sender<Done>, mpsc::Receiver<Done>),
}

impl<L, R> Task<L, R>
where
    L: NodeLink,
    R: InventoryRepo + FactsRepo + SettingsRepo + 'static,
{
    pub(super) fn new(
        engine: Engine<L>,
        repo: R,
        mirror: Mirror,
        config: FeedMirrorConfig,
        settings: watch::Sender<MirrorSettings>,
    ) -> Self {
        let nodes_changed = engine.watch_nodes();
        Self {
            engine,
            nodes_changed,
            repo,
            mirror,
            config,
            settings,
            read_settings: None,
            plan: None,
            synced: None,
            syncing: false,
            refreshed: None,
            failed: None,
            asked: false,
            reads: BTreeMap::new(),
            unstored: BTreeMap::new(),
            reading: BTreeSet::new(),
            lookups: Lookups::default(),
            inventories: None,
            stored_facts: BTreeMap::new(),
            store_read_at: None,
            reload_now: false,
            done: mpsc::channel(8),
        }
    }

    pub(super) async fn run(
        mut self,
        mut commands: mpsc::Receiver<Command>,
        mut stopped: oneshot::Receiver<()>,
    ) {
        let mut events = self.engine.subscribe();
        let mut nodes_changed = self.nodes_changed.clone();
        let mut tick = tokio::time::interval(self.config.tick_every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                _ = &mut stopped => {
                    if let Err(err) = self.mirror.flush_state().await {
                        warn!(%err, "cannot flush the feed mirror's state while stopping");
                    }
                    break;
                }
                Some(command) = commands.recv() => match command {
                    Command::Refresh { reply } => {
                        self.reload(true).await;
                        let on = self.read_settings.is_some_and(|s| s.enabled);
                        self.asked |= on;
                        self.step();
                        let _ = reply.send(if on { Ok(()) } else { Err(FeedMirrorError::Off) });
                    }
                    Command::Reload { reply } => {
                        self.reload(true).await;
                        self.step();
                        let _ = reply.send(());
                    }
                },
                Some(done) = self.done.1.recv() => self.on_done(done).await,
                _ = tick.tick() => {
                    // Re-read the store each tick: a node adopted or an inventory written
                    // outside the engine (a package read, diag) must be planned promptly.
                    self.reload(true).await;
                },
                changed = nodes_changed.changed() => {
                    if changed.is_ok() {
                        self.reload_now = true;
                    }
                }
                changed = events.recv() => match changed {
                    Ok(event) => {
                        if self.event_needs_reload(&event) {
                            self.reload_now = true;
                        }
                        loop {
                            match events.try_recv() {
                                Ok(event) => {
                                    if self.event_needs_reload(&event) {
                                        self.reload_now = true;
                                    }
                                }
                                Err(broadcast::error::TryRecvError::Lagged(_)) => {
                                    self.reload_now = true;
                                    break;
                                }
                                Err(
                                    broadcast::error::TryRecvError::Empty
                                    | broadcast::error::TryRecvError::Closed,
                                ) => break,
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => self.reload_now = true,
                    Err(broadcast::error::RecvError::Closed) => {}
                },
            }
            if self.reload_now {
                self.reload(true).await;
            }
            self.step();
        }
    }

    /// Whether an event calls for a fresh plan. A facts change for a node not in the cached
    /// inventories counts too, even when only its System facts changed (a newly adopted node's
    /// first collect often differs only there), so its feeds are planned promptly.
    fn event_needs_reload(&self, event: &Event) -> bool {
        if relevant(event) {
            return true;
        }
        let Event::Facts { node, .. } = event else {
            return false;
        };
        let known = self
            .inventories
            .as_ref()
            .is_some_and(|inventories| inventories.iter().any(|(id, _)| id == node))
            || self.unstored.contains_key(node);
        !known
    }

    /// Looks up the upgrades on offer of the nodes due; whether every node has been looked up
    /// for the release it runs (always, without a source).
    fn look_up_next(&mut self, nodes: &[(NodeId, Arc<NodeFacts>, Arc<Inventory>)]) -> bool {
        let Some(source) = self.config.next.clone() else {
            return true;
        };
        let now = self.engine.context().clock.now();
        self.lookups
            .retain(|node| nodes.iter().any(|(known, ..)| *known == node));
        for (node, facts, inventory) in nodes {
            let Some(version) = next::running(facts) else {
                continue;
            };
            if self
                .lookups
                .due(*node, version, now, self.config.next_every)
            {
                self.lookups.start(*node, version.to_owned(), now);
                let (source, done) = (source.clone(), self.done.0.clone());
                let (node, facts, inventory) = (*node, facts.clone(), Arc::clone(inventory));
                let timeout = self.config.next_timeout;
                tokio::spawn(async move {
                    let NextSource(source) = source;
                    let looked = source.next(node, &facts, &inventory);
                    let answer = tokio::time::timeout(timeout, looked)
                        .await
                        .unwrap_or_else(|_| Err("the lookup timed out".to_owned()));
                    let version = facts.board.release.version.clone();
                    let _ = done
                        .send(Done::Next {
                            node,
                            version,
                            answer,
                        })
                        .await;
                });
            }
        }
        nodes.iter().all(|(node, facts, _)| {
            next::running(facts).is_none_or(|version| self.lookups.settled(*node, version))
        })
    }

    /// Reads `node`'s feeds over its link, unless it is offline, being read, or was read lately.
    fn read_feeds(&mut self, node: NodeId, facts: &NodeFacts) {
        let now = self.engine.context().clock.now();
        let Some(manager) = facts.capabilities.package_manager else {
            return;
        };
        let lately = self
            .reads
            .get(&node)
            .is_some_and(|at| now.saturating_duration_since(*at) < self.config.read_every);
        let online = self
            .engine
            .node(node)
            .is_some_and(|view| view.status.state != NodeState::Offline);
        if lately || !online || self.reading.contains(&node) {
            return;
        }
        let Some(link) = self.engine.link(node) else {
            return;
        };
        self.reads.insert(node, now);
        self.reading.insert(node);
        let (done, timeout) = (self.done.0.clone(), self.config.timeout);
        tokio::spawn(async move {
            let request = ExecRequest::new(pkg::feeds::command(manager));
            let read = tokio::time::timeout(timeout, link.exec(request)).await;
            let feeds = match read {
                Ok(Ok(output)) if output.status.success() => Some(pkg::feeds::parse(
                    manager,
                    &String::from_utf8_lossy(&output.stdout),
                )),
                _ => None,
            };
            let _ = done.send(Done::Read { node, feeds }).await;
        });
    }

    /// Starts the sync that is due, if any.
    fn step(&mut self) {
        let (Some(settings), Some(plan)) = (self.read_settings, self.plan.as_ref()) else {
            return;
        };
        if !settings.enabled || self.syncing {
            return;
        }
        let now = self.engine.context().clock.now();
        let since = |at: Timestamp| now.saturating_duration_since(at);
        let refresh = self.asked
            || self
                .refreshed
                .is_none_or(|at| since(at) >= self.config.refresh_every)
            || self
                .failed
                .is_some_and(|at| since(at) >= self.config.retry_after);
        if !refresh && self.synced.as_ref() == Some(plan) {
            return;
        }
        let plan = plan.clone();
        self.syncing = true;
        self.synced = Some(plan.clone());
        if refresh {
            self.asked = false;
            self.refreshed = Some(now);
        }
        let (mirror, done) = (self.mirror.clone(), self.done.0.clone());
        tokio::spawn(async move {
            let ok = match mirror.sync(plan, refresh).await {
                Ok(()) => match mirror.status().sync_error {
                    Some(err) => {
                        warn!(%err, "feed mirror: the sync failed in part");
                        false
                    }
                    None => true,
                },
                Err(err) => {
                    warn!(%err, "feed mirror: cannot sync");
                    false
                }
            };
            let _ = done.send(Done::Synced { ok }).await;
        });
    }

    async fn on_done(&mut self, done: Done) {
        let now = self.engine.context().clock.now();
        match done {
            Done::Synced { ok } => {
                self.syncing = false;
                self.failed = (!ok).then_some(now);
            }
            Done::Next {
                node,
                version,
                answer,
            } => {
                self.lookups.finish(node, version, answer);
                if self.lookups.idle() {
                    self.reload(false).await;
                }
            }
            Done::Read { node, feeds } => {
                self.reading.remove(&node);
                let Some(feeds) = feeds.filter(|feeds| !feeds.is_empty()) else {
                    return;
                };
                // Kept on the inventory as it is now: a job may have read it again since.
                match self.repo.inventory(node).await {
                    Ok(Some(mut inventory)) if inventory.feeds.is_empty() => {
                        inventory.feeds = feeds;
                        match self.repo.set_inventory(node, inventory).await {
                            Ok(()) => {
                                info!(%node, "feed mirror: the node's feeds are read");
                                self.reload(true).await;
                            }
                            Err(err) => warn!(%err, %node, "feed mirror: cannot keep the feeds"),
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        self.unstored.insert(node, feeds);
                        self.reload(true).await;
                    }
                    Err(err) => warn!(%err, %node, "feed mirror: cannot read the inventory"),
                }
            }
        }
    }
}
