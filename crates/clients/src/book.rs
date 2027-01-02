//! [`Book`]: every client the controller knows, online or not: updated from each topology
//! build, restored from the store at start, renamed by users, and pruned once long gone. Each
//! call returns its [`Changes`]: the views that changed, and the records, sessions and samples
//! to keep.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use uniwrt_core::{MacAddr, Timestamp};
use uniwrt_model::{
    client::{ClientRecord, ClientSession, ClientWifi},
    facts::StationCapability,
};
use uniwrt_topo::{Member, Topology};

use crate::{Client, ClientSample, entry::Entry, view::observe};

#[derive(Debug, Clone, Copy)]
pub struct BookConfig {
    /// The least time between two samples of a client.
    pub sample_every: Duration,
    /// How far back the samples go.
    pub samples_kept: Duration,
    /// The most samples kept per client; older ones are thinned as the history grows.
    pub max_samples: usize,
    /// How long after leaving one place a client showing up at another has roamed.
    pub roam_window: Duration,
    /// How often an online client's `last_seen` is saved.
    pub save_every: Duration,
    /// How long a wired client may go unseen and keep its session.
    pub wired_gap: Duration,
    /// How long a client without an alias is kept after it was last seen.
    pub forget_after: Duration,
}

impl Default for BookConfig {
    fn default() -> Self {
        Self {
            sample_every: Duration::from_secs(5),
            samples_kept: Duration::from_hours(1),
            max_samples: 240,
            roam_window: Duration::from_secs(15),
            save_every: Duration::from_mins(5),
            wired_gap: Duration::from_mins(5),
            forget_after: Duration::from_hours(30 * 24),
        }
    }
}

/// What a call changed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Changes {
    /// The book's monotonic generation for this change set, starting at 1; 0 for changes not
    /// produced by a [`Book`]. A newer generation always supersedes older ones, even for the
    /// same client, including removals and re-adds.
    pub seq: u64,
    /// Views that changed, as they are now.
    pub clients: Vec<Arc<Client>>,
    /// Clients forgotten.
    pub removed: Vec<MacAddr>,
    /// Sessions opened, ended or changed: to save (by MAC and start).
    pub sessions: Vec<ClientSession>,
    /// Records to save (their alias aside, which only [`Book::rename`] changes).
    pub records: Vec<ClientRecord>,
    pub samples: Vec<(MacAddr, ClientSample)>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.clients.is_empty()
            && self.removed.is_empty()
            && self.sessions.is_empty()
            && self.records.is_empty()
            && self.samples.is_empty()
    }
}

/// One client now, for its page: its view, recent samples (oldest first) and open session.
#[derive(Debug, Clone, PartialEq)]
pub struct Detail {
    pub client: Arc<Client>,
    pub samples: Vec<ClientSample>,
    pub session: Option<ClientSession>,
}

#[derive(Debug, Default)]
pub struct Book {
    config: BookConfig,
    entries: BTreeMap<MacAddr, Entry>,
    /// Each group's alias, as the views were last made with.
    aliases: BTreeMap<String, String>,
    /// When the record whose alias won each group was last seen.
    alias_seen: BTreeMap<String, Timestamp>,
    /// Clients online or with an open session: the ones a build must look for when absent.
    active: BTreeSet<MacAddr>,
    /// A group or alias changed since the aliases were computed.
    aliases_dirty: bool,
    /// Records produced by changes not yet acknowledged as saved, kept so a failed store write
    /// can be retried without losing them; with the change sequence that produced each.
    pending_records: BTreeMap<MacAddr, (u64, ClientRecord)>,
    /// Sessions produced by changes not yet acknowledged as saved, by MAC and start, with the
    /// change sequence that produced each.
    pending_sessions: BTreeMap<(MacAddr, Timestamp), (u64, ClientSession)>,
    /// Incremented for each non-empty change set returned by the book.
    generation: u64,
}

impl Book {
    pub fn new(config: BookConfig) -> Self {
        Self {
            config,
            entries: BTreeMap::new(),
            aliases: BTreeMap::new(),
            alias_seen: BTreeMap::new(),
            active: BTreeSet::new(),
            aliases_dirty: false,
            pending_records: BTreeMap::new(),
            pending_sessions: BTreeMap::new(),
            generation: 0,
        }
    }

    /// The newest change generation; every announced change carries the generation it got.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Stamps a non-empty change set with the next generation.
    fn stamp(&mut self, mut changes: Changes) -> Changes {
        if !changes.is_empty() {
            self.generation = self.generation.wrapping_add(1).max(1);
            changes.seq = self.generation;
        }
        changes
    }

    /// Keeps the records and sessions of a change set whose store write failed, for the next
    /// [`Book::unsaved`] retry; a newer change for the same client or session is never replaced
    /// by an older one, even when their timestamps match.
    pub fn requeue(&mut self, changes: &Changes) {
        self.requeue_part(changes.seq, &changes.records, &changes.sessions);
    }

    pub fn requeue_part(&mut self, seq: u64, records: &[ClientRecord], sessions: &[ClientSession]) {
        for record in records {
            let replace = self
                .pending_records
                .get(&record.mac)
                .is_none_or(|(pending_seq, _)| *pending_seq <= seq);
            if replace {
                self.pending_records
                    .insert(record.mac, (seq, record.clone()));
            }
        }
        for session in sessions {
            let key = (session.mac, session.start);
            let replace = self
                .pending_sessions
                .get(&key)
                .is_none_or(|(pending_seq, _)| *pending_seq <= seq);
            if replace {
                self.pending_sessions.insert(key, (seq, session.clone()));
            }
        }
    }

    pub fn requeue_records(&mut self, records: &[ClientRecord]) {
        self.requeue_part(0, records, &[]);
    }

    pub fn requeue_sessions(&mut self, sessions: &[ClientSession]) {
        self.requeue_part(0, &[], sessions);
    }

    /// Drops the pending records and sessions of `changes` the store accepted; newer changes
    /// for the same client or session stay pending.
    pub fn acknowledge(&mut self, changes: &Changes) {
        self.acknowledge_records(&changes.records);
        self.acknowledge_sessions(&changes.sessions);
    }

    pub fn acknowledge_records(&mut self, records: &[ClientRecord]) {
        for record in records {
            if self
                .pending_records
                .get(&record.mac)
                .is_some_and(|(_, pending)| pending == record)
            {
                self.pending_records.remove(&record.mac);
            }
        }
    }

    pub fn acknowledge_sessions(&mut self, sessions: &[ClientSession]) {
        for session in sessions {
            if self
                .pending_sessions
                .get(&(session.mac, session.start))
                .is_some_and(|(_, pending)| pending == session)
            {
                self.pending_sessions.remove(&(session.mac, session.start));
            }
        }
    }

    /// Takes in what the controller stored: the records and each client's latest session. A
    /// session still open is closed when the client is not seen at the next build, or goes on
    /// if it is still associated.
    pub fn restore(&mut self, records: Vec<ClientRecord>, sessions: Vec<ClientSession>) -> Changes {
        let mut touched = BTreeSet::new();
        for record in records {
            touched.insert(record.mac);
            match self.entries.get_mut(&record.mac) {
                Some(entry) => {
                    entry.record.alias = record.alias;
                    entry.record.blocked = record.blocked;
                    entry.record.first_seen = entry.record.first_seen.min(record.first_seen);
                    let ClientWifi {
                        standard,
                        bands,
                        capabilities,
                    } = record.wifi;
                    let wifi = &mut entry.record.wifi;
                    wifi.standard = wifi.standard.max(standard);
                    wifi.bands.extend(bands);
                    wifi.capabilities.extend(capabilities);
                }
                None => {
                    self.entries.insert(record.mac, Entry::new(record));
                }
            }
        }
        for session in sessions {
            let Some(entry) = self.entries.get_mut(&session.mac) else {
                continue;
            };
            entry.restore_place(&session);
            if session.end.is_none() {
                if entry.session.is_none() && !entry.online {
                    entry.session = Some(session);
                }
            } else if entry.last.is_none() && entry.session.is_none() {
                entry.last = Some(session);
            }
        }
        for entry in self.entries.values() {
            if entry.online || entry.session.is_some() {
                self.active.insert(entry.mac());
            }
        }
        self.aliases_dirty = true;
        let mut changes = Changes::default();
        self.refresh(&touched, &mut changes);
        self.stamp(changes)
    }

    /// Takes in a topology build and the members it was built from.
    pub fn update(&mut self, topology: &Topology, members: &[Member<'_>]) -> Changes {
        let seen = observe(topology, members);
        let mut changes = Changes::default();
        let mut touched = BTreeSet::new();
        for (mac, seen) in &seen {
            let (entry, is_new) = match self.entries.entry(*mac) {
                std::collections::btree_map::Entry::Occupied(entry) => (entry.into_mut(), false),
                std::collections::btree_map::Entry::Vacant(slot) => {
                    let record = ClientRecord {
                        mac: *mac,
                        alias: None,
                        hostname: None,
                        first_seen: seen.at,
                        last_seen: seen.at,
                        blocked: None,
                        wifi: ClientWifi::default(),
                    };
                    changes.records.push(record.clone());
                    (slot.insert(Entry::new(record)), true)
                }
            };
            let old_last_seen = entry.record.last_seen;
            let view_changed = if seen.online {
                let mutated = entry.online(seen, &self.config, &mut changes);
                self.active.insert(*mac);
                mutated
            } else {
                let mutated = entry.offline(&mut changes);
                if !entry.online && entry.session.is_none() {
                    self.active.remove(mac);
                }
                mutated
            };
            if view_changed || is_new {
                touched.insert(*mac);
            }
            let group = entry.group();
            if entry.view.group.as_deref() != group.as_deref() {
                self.aliases_dirty = true;
            } else if let (Some(group), Some(alias)) = (&group, &entry.record.alias)
                && entry.record.last_seen != old_last_seen
                && self.aliases.get(group) != Some(alias)
                && self
                    .alias_seen
                    .get(group)
                    .is_none_or(|&seen| entry.record.last_seen > seen)
            {
                // An aliased randomized member's newer sighting can become its group's name.
                self.aliases_dirty = true;
            }
        }
        let absent: Vec<MacAddr> = self
            .active
            .iter()
            .filter(|mac| !seen.contains_key(mac))
            .copied()
            .collect();
        for mac in absent {
            if let Some(entry) = self.entries.get_mut(&mac) {
                if entry.offline(&mut changes) {
                    touched.insert(mac);
                }
                if !entry.online && entry.session.is_none() {
                    self.active.remove(&mac);
                }
            } else {
                self.active.remove(&mac);
            }
        }
        // Offline clients keep their recent samples and roams until their windows pass.
        for entry in self.entries.values_mut() {
            entry.expire(topology.at, &self.config);
        }
        self.refresh(&touched, &mut changes);
        self.stamp(changes)
    }

    /// Gives a client an alias, or takes it away (`None`); `None` for an unknown client. The
    /// changes carry the views of its group, which may share the alias.
    pub fn rename(
        &mut self,
        mac: MacAddr,
        alias: Option<String>,
    ) -> Option<(ClientRecord, Changes)> {
        let entry = self.entries.get_mut(&mac)?;
        entry.record.alias = alias;
        let record = entry.record.clone();
        self.aliases_dirty = true;
        let mut changes = Changes::default();
        self.refresh(&BTreeSet::from([mac]), &mut changes);
        let changes = self.stamp(changes);
        Some((record, changes))
    }

    /// The alias on the client's own record, without one inherited from its randomized group;
    /// `None` for an unknown client.
    pub fn explicit_alias(&self, mac: MacAddr) -> Option<Option<String>> {
        self.entries
            .get(&mac)
            .map(|entry| entry.record.alias.clone())
    }

    /// Changes the explicit alias only while it is still `expected` (a compare-and-swap), so a
    /// rollback cannot overwrite a newer rename; `None` for an unknown client or one whose
    /// alias changed meanwhile.
    pub fn restore_alias(
        &mut self,
        mac: MacAddr,
        expected: Option<&str>,
        alias: Option<String>,
    ) -> Option<(ClientRecord, Changes)> {
        let entry = self.entries.get_mut(&mac)?;
        if entry.record.alias.as_deref() != expected {
            return None;
        }
        entry.record.alias = alias;
        let record = entry.record.clone();
        self.aliases_dirty = true;
        let mut changes = Changes::default();
        self.refresh(&BTreeSet::from([mac]), &mut changes);
        let changes = self.stamp(changes);
        Some((record, changes))
    }

    /// Blocks a client from `at`, or unblocks it (`None`); `None` for an unknown client. A
    /// block is the address's alone: a randomized address's group doesn't share it.
    pub fn block(
        &mut self,
        mac: MacAddr,
        at: Option<Timestamp>,
    ) -> Option<(ClientRecord, Changes)> {
        let entry = self.entries.get_mut(&mac)?;
        entry.record.blocked = at;
        let record = entry.record.clone();
        let mut changes = Changes::default();
        self.refresh(&BTreeSet::from([mac]), &mut changes);
        let changes = self.stamp(changes);
        Some((record, changes))
    }

    /// Notes a capability a client showed outside the stations' facts, such as 802.11r when it
    /// fast-roamed; `None` when the client is unknown or the capability known already.
    pub fn learn(&mut self, mac: MacAddr, capability: StationCapability) -> Option<Changes> {
        let entry = self.entries.get_mut(&mac)?;
        if !entry.record.wifi.add(capability) {
            return None;
        }
        let mut changes = Changes::default();
        entry.save(&mut changes);
        self.refresh(&BTreeSet::from([mac]), &mut changes);
        Some(self.stamp(changes))
    }

    /// The blocked clients' addresses.
    pub fn blocked(&self) -> Vec<MacAddr> {
        self.entries
            .iter()
            .filter(|(_, entry)| entry.record.blocked.is_some())
            .map(|(mac, _)| *mac)
            .collect()
    }

    /// Forgets the clients neither named nor blocked last seen before `now` less
    /// [`BookConfig::forget_after`].
    pub fn prune(&mut self, now: Timestamp) -> Changes {
        let before = now.saturating_sub(self.config.forget_after);
        let mut changes = Changes::default();
        for entry in self.entries.values_mut() {
            entry.expire(now, &self.config);
        }
        self.entries.retain(|mac, entry| {
            let keep = entry.online
                || entry.session.is_some()
                || entry.record.alias.is_some()
                || entry.record.blocked.is_some()
                || entry.record.last_seen >= before;
            if !keep {
                changes.removed.push(*mac);
                self.active.remove(mac);
            }
            keep
        });
        self.stamp(changes)
    }

    /// Whether any record or session whose store write failed is still waiting for retry.
    pub fn has_pending(&self) -> bool {
        !self.pending_records.is_empty() || !self.pending_sessions.is_empty()
    }

    /// The records whose `last_seen` was not saved yet, the records and sessions a failed write
    /// requeued, and the open sessions: what to write before stopping, after missing changes,
    /// or when retrying a failed store write.
    pub fn unsaved(&mut self) -> Changes {
        let mut changes = Changes::default();
        for entry in self.entries.values_mut() {
            if entry.record.last_seen > entry.saved {
                entry.save(&mut changes);
            }
        }
        let mut records = self.pending_records.clone();
        let mut sessions = self.pending_sessions.clone();
        let seq = self.generation;
        for record in changes.records {
            records.insert(record.mac, (seq, record));
        }
        for session in changes.sessions {
            sessions.insert((session.mac, session.start), (seq, session));
        }
        for entry in self.entries.values() {
            for session in entry.session.iter().chain(entry.last.iter()) {
                sessions.insert((session.mac, session.start), (seq, session.clone()));
            }
        }
        Changes {
            seq,
            records: records.into_values().map(|(_, record)| record).collect(),
            sessions: sessions.into_values().map(|(_, session)| session).collect(),
            ..Changes::default()
        }
    }

    /// Every client, by MAC address.
    pub fn clients(&self) -> Vec<Arc<Client>> {
        self.entries
            .values()
            .map(|entry| Arc::clone(&entry.view))
            .collect()
    }

    pub fn detail(&self, mac: MacAddr) -> Option<Detail> {
        let entry = self.entries.get(&mac)?;
        Some(Detail {
            client: Arc::clone(&entry.view),
            samples: entry.samples.iter().copied().collect(),
            session: entry.session.clone(),
        })
    }

    /// Makes the views of the `touched` clients again, and those of every client of a group
    /// whose alias changed; the ones that differ go into `changes`.
    fn refresh(&mut self, touched: &BTreeSet<MacAddr>, changes: &mut Changes) {
        let regroup = if self.aliases_dirty {
            let mut best: BTreeMap<String, (Timestamp, String)> = BTreeMap::new();
            for entry in self.entries.values() {
                if let Some(alias) = &entry.record.alias
                    && let Some(group) = entry.group()
                    && best
                        .get(&group)
                        .is_none_or(|(seen, _)| entry.record.last_seen > *seen)
                {
                    best.insert(group, (entry.record.last_seen, alias.clone()));
                }
            }
            let mut aliases = BTreeMap::new();
            let mut alias_seen = BTreeMap::new();
            for (group, (seen, alias)) in best {
                aliases.insert(group.clone(), alias);
                alias_seen.insert(group, seen);
            }
            let regroup = aliases != self.aliases;
            self.aliases = aliases;
            self.alias_seen = alias_seen;
            self.aliases_dirty = false;
            regroup
        } else {
            false
        };
        if regroup {
            for (mac, entry) in &mut self.entries {
                if touched.contains(mac) || entry.view.group.is_some() {
                    rebuild_view(entry, &self.aliases, changes);
                }
            }
        } else {
            for mac in touched {
                if let Some(entry) = self.entries.get_mut(mac) {
                    rebuild_view(entry, &self.aliases, changes);
                }
            }
        }
    }
}

fn rebuild_view(entry: &mut Entry, aliases: &BTreeMap<String, String>, changes: &mut Changes) {
    let view = entry.view(Some(aliases));
    if *entry.view != view {
        entry.view = Arc::new(view);
        changes.clients.push(Arc::clone(&entry.view));
    }
}
