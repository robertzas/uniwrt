//! One client in the [`Book`](crate::Book): its record, where it is (its open session and the
//! one before), its counters, recent samples and roams, and the view made of them.

use std::{
    collections::{BTreeMap, VecDeque},
    fmt::Write as _,
    net::IpAddr,
    sync::Arc,
    time::Duration,
};

use uniwrt_core::{MacAddr, Timestamp};
use uniwrt_model::{
    client::{ClientRecord, ClientSession, ClientWifi, SessionEnd},
    facts::{RadioFacts, StationFacts},
    wifi::{Band, ChannelWidth},
};

use crate::{
    BookConfig, Changes, Client, ClientKind, ClientSample, Connection, Experience, classify, oui,
    score::{Inputs, experience, max_rate_kbps},
    view::Seen,
};

/// How long roams count toward flapping.
const ROAMS_KEPT: Duration = Duration::from_hours(1);
/// Frames sent between two collects that make a retry rate worth computing.
const MIN_FRAMES: u64 = 20;
/// Traffic (both ways) above which a client is moving data and its rates mean something.
const ACTIVE_BPS: u64 = 8_000;
/// Hostnames too common to tie randomized addresses together.
const GENERIC: &[&str] = &[
    "iphone",
    "ipad",
    "android",
    "localhost",
    "unknown",
    "macbook",
    "macbook-pro",
    "macbook-air",
    "imac",
    "galaxy",
    "pixel",
    "phone",
    "laptop",
    "desktop",
    "watch",
    "espressif",
];

#[derive(Debug)]
pub(crate) struct Entry {
    pub(crate) record: ClientRecord,
    vendor: Option<&'static str>,
    kind: ClientKind,
    client_id: Option<String>,
    ips: Vec<IpAddr>,
    pub(crate) online: bool,
    connection: Option<Connection>,
    experience: Option<Experience>,
    pub(crate) session: Option<ClientSession>,
    /// The session before, which may go on (the same association, seen again) or turn out a
    /// roam (the client shows up elsewhere soon after).
    pub(crate) last: Option<ClientSession>,
    pub(crate) samples: VecDeque<ClientSample>,
    counters: Option<Counters>,
    /// Retries and failures per frame sent, in percent, over the last collects that sent
    /// enough.
    retries: Option<(f32, f32)>,
    roams: VecDeque<Timestamp>,
    /// The `last_seen` saved last.
    pub(crate) saved: Timestamp,
    pub(crate) view: Arc<Client>,
}

#[derive(Debug, Clone, Copy)]
struct Counters {
    at: Timestamp,
    packets: u64,
    retries: Option<u64>,
    failed: Option<u64>,
}

impl Entry {
    pub(crate) fn new(record: ClientRecord) -> Self {
        let vendor = oui::vendor(record.mac);
        let kind = classify(record.hostname.as_deref(), vendor);
        let saved = record.last_seen;
        let mut entry = Self {
            record,
            vendor,
            kind,
            client_id: None,
            ips: Vec::new(),
            online: false,
            connection: None,
            experience: None,
            session: None,
            last: None,
            samples: VecDeque::new(),
            counters: None,
            retries: None,
            roams: VecDeque::new(),
            saved,
            view: Arc::new(placeholder()),
        };
        entry.view = Arc::new(entry.view(None));
        entry
    }

    pub(crate) fn mac(&self) -> MacAddr {
        self.record.mac
    }

    /// Notes who the client says it is: its hostname, addresses and DHCP client ID; true when
    /// the hostname changed (to save), and whether anything the view shows changed.
    fn identify(&mut self, seen: &Seen<'_>) -> (bool, bool) {
        let mut renamed = false;
        let mut changed = false;
        if let Some(hostname) = seen.vertex.name.as_deref()
            && seen.vertex.name.as_deref() != self.record.hostname.as_deref()
        {
            self.record.hostname = Some(hostname.to_owned());
            self.kind = classify(self.record.hostname.as_deref(), self.vendor);
            renamed = true;
            changed = true;
        }
        if !seen.vertex.ips.is_empty() && self.ips != seen.vertex.ips {
            self.ips.clone_from(&seen.vertex.ips);
            changed = true;
        }
        if let Some(id) = seen.client_id
            && self.client_id.as_deref() != Some(id)
        {
            self.client_id = Some(id.to_owned());
            changed = true;
        }
        (renamed, changed)
    }

    /// The client is connected where `seen` says; true when anything its view shows changed.
    pub(crate) fn online(
        &mut self,
        seen: &Seen<'_>,
        config: &BookConfig,
        changes: &mut Changes,
    ) -> bool {
        let (renamed, mut view_changed) = self.identify(seen);
        if seen.at > self.record.last_seen {
            self.record.last_seen = seen.at;
            view_changed = true;
        }
        let start = seen.station.map_or(seen.at, |station| {
            seen.at
                .saturating_sub(Duration::from_secs(station.connected_s))
        });
        view_changed |= self.place(seen, start, config, changes);
        if !self.online {
            self.online = true;
            view_changed = true;
        }
        let learned = seen.station.is_some_and(|station| {
            self.wifi_would_learn(station, seen.edge.band)
                && self.record.wifi.learn(station, seen.edge.band)
        });
        if learned {
            view_changed = true;
        }
        if renamed
            || learned
            || self.record.last_seen.saturating_duration_since(self.saved) >= config.save_every
        {
            self.save(changes);
        }
        view_changed |= self.measure(seen, config, changes);
        view_changed
    }

    /// Whether an association shows anything the stored Wi-Fi capabilities don't know yet.
    /// Checking this first avoids cloning the sets in [`ClientWifi::learn`] on every build.
    fn wifi_would_learn(&self, station: &StationFacts, band: Option<Band>) -> bool {
        let wifi = &self.record.wifi;
        station
            .standard
            .is_some_and(|standard| wifi.standard.is_none_or(|current| standard > current))
            || band.is_some_and(|band| !wifi.bands.contains(&band))
            || station
                .capabilities
                .iter()
                .any(|capability| !wifi.capabilities.contains(capability))
    }

    /// Whether `session` was connected where `seen` is, without allocating.
    fn same_place_as(session: &ClientSession, seen: &Seen<'_>) -> bool {
        session.node == seen.node
            && session.port.as_deref() == seen.port
            && session.medium == seen.medium
    }

    /// Starts, continues or moves the client's session to `seen`'s place; true when its
    /// session changed.
    fn place(
        &mut self,
        seen: &Seen<'_>,
        start: Timestamp,
        config: &BookConfig,
        changes: &mut Changes,
    ) -> bool {
        if let Some(open) = &self.session {
            if Self::same_place_as(open, seen) {
                return false;
            }
            // It moved while connected: it roamed.
            let end = start.max(open.start);
            self.close(end, SessionEnd::Roamed, changes);
            self.roams.push_back(end);
        } else if let Some(last) = &mut self.last
            && let Some(end) = last.end
        {
            // An association that began before the session ended is the same one: the node
            // stopped reporting for a while, or the controller restarted.
            let continued = if seen.station.is_some() {
                start <= end
            } else {
                seen.at.saturating_duration_since(end) <= config.wired_gap
            };
            let same_place = Self::same_place_as(last, seen);
            if continued && same_place {
                last.end = None;
                last.ended_by = None;
                changes.sessions.push(last.clone());
                self.session = self.last.take();
                return true;
            }
            if !same_place
                && last.ended_by == Some(SessionEnd::Left)
                && start.saturating_duration_since(end) <= config.roam_window
            {
                last.ended_by = Some(SessionEnd::Roamed);
                changes.sessions.push(last.clone());
                self.roams.push_back(end);
            }
        }
        let mut here = ClientSession {
            mac: self.mac(),
            node: seen.node,
            port: seen.port.map(str::to_owned),
            medium: seen.medium,
            band: seen.edge.band,
            ssid: seen.edge.ssid.clone(),
            start,
            end: None,
            ended_by: None,
        };
        if let Some(end) = self.last.as_ref().and_then(|last| last.end) {
            here.start = here.start.max(end);
        }
        changes.sessions.push(here.clone());
        self.session = Some(here);
        true
    }

    /// The client is gone, or its node stopped reporting: its session ends when it was last
    /// seen. Its samples and roams stay while it is away and expire after the sample window in
    /// [`Entry::expire`]. True when anything its view shows changed.
    pub(crate) fn offline(&mut self, changes: &mut Changes) -> bool {
        if !self.online && self.session.is_none() {
            return false;
        }
        let view_changed = self.online || self.experience.is_some();
        self.online = false;
        self.experience = None;
        self.counters = None;
        let end = self.record.last_seen;
        if self.session.is_some() {
            self.close(end, SessionEnd::Left, changes);
        }
        if self.record.last_seen > self.saved {
            self.save(changes);
        }
        view_changed
    }

    /// Drops samples and roams that fell out of their retention windows at `now`.
    pub(crate) fn expire(&mut self, now: Timestamp, config: &BookConfig) {
        while self
            .samples
            .front()
            .is_some_and(|sample| now.saturating_duration_since(sample.at) > config.samples_kept)
        {
            self.samples.pop_front();
        }
        while self
            .roams
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) > ROAMS_KEPT)
        {
            self.roams.pop_front();
        }
    }

    fn close(&mut self, end: Timestamp, by: SessionEnd, changes: &mut Changes) {
        if let Some(mut session) = self.session.take() {
            session.end = Some(end.max(session.start));
            session.ended_by = Some(by);
            changes.sessions.push(session.clone());
            self.last = Some(session);
        }
    }

    pub(crate) fn save(&mut self, changes: &mut Changes) {
        self.saved = self.record.last_seen;
        changes.records.push(self.record.clone());
    }

    /// The connection as `seen` shows it, updated in place; true when anything changed.
    fn update_connection(
        &mut self,
        seen: &Seen<'_>,
        station: Option<&StationFacts>,
        radio: Option<&RadioFacts>,
    ) -> bool {
        let traffic = seen.edge.traffic;
        let since = self
            .session
            .as_ref()
            .map_or(seen.at, |session| session.start);
        let signal_dbm = station
            .and_then(|station| station.signal_dbm)
            .or(seen.edge.signal_dbm);
        let noise_dbm = radio.and_then(|radio| radio.noise_dbm);
        let rx_rate = station.and_then(|station| station.rx_rate);
        let tx_rate = station.and_then(|station| station.tx_rate);
        let standard = station.and_then(|station| station.standard);
        let channel = radio.and_then(|radio| radio.channel);
        let capacity_mbps = seen.edge.capacity_mbps;
        let Some(connection) = &mut self.connection else {
            self.connection = Some(Connection {
                node: seen.node,
                upstream: seen.upstream.to_owned(),
                upstream_name: seen.upstream_name.map(str::to_owned),
                port: seen.port.map(str::to_owned),
                medium: seen.medium,
                since,
                band: seen.edge.band,
                ssid: seen.edge.ssid.as_deref().map(str::to_owned),
                channel,
                signal_dbm,
                noise_dbm,
                rx_rate,
                tx_rate,
                standard,
                capabilities: station.map_or_else(Vec::new, |station| {
                    station.capabilities.iter().copied().collect()
                }),
                capacity_mbps,
                traffic,
            });
            return true;
        };
        let mut modified = false;
        modified |= replace(&mut connection.node, seen.node);
        modified |= assign_str(&mut connection.upstream, seen.upstream);
        modified |= assign_opt_str(&mut connection.upstream_name, seen.upstream_name);
        modified |= assign_opt_str(&mut connection.port, seen.port);
        modified |= replace(&mut connection.medium, seen.medium);
        modified |= replace(&mut connection.since, since);
        modified |= replace(&mut connection.band, seen.edge.band);
        modified |= assign_opt_str(&mut connection.ssid, seen.edge.ssid.as_deref());
        modified |= replace(&mut connection.channel, channel);
        modified |= replace(&mut connection.signal_dbm, signal_dbm);
        modified |= replace(&mut connection.noise_dbm, noise_dbm);
        modified |= replace(&mut connection.rx_rate, rx_rate);
        modified |= replace(&mut connection.tx_rate, tx_rate);
        modified |= replace(&mut connection.standard, standard);
        let capabilities_match = match station {
            Some(station) => {
                connection.capabilities.len() == station.capabilities.len()
                    && connection
                        .capabilities
                        .iter()
                        .copied()
                        .eq(station.capabilities.iter().copied())
            }
            None => connection.capabilities.is_empty(),
        };
        if !capabilities_match {
            connection.capabilities.clear();
            if let Some(station) = station {
                connection
                    .capabilities
                    .extend(station.capabilities.iter().copied());
            }
            modified = true;
        }
        modified |= replace(&mut connection.capacity_mbps, capacity_mbps);
        modified |= replace(&mut connection.traffic, traffic);
        modified
    }

    /// The connection as `seen` shows it (updated in place), the score and a sample when one is
    /// due; true when the connection or score changed.
    fn measure(&mut self, seen: &Seen<'_>, config: &BookConfig, changes: &mut Changes) -> bool {
        let (station, radio) = (seen.station, seen.radio);
        let traffic = seen.edge.traffic;
        let mut view_changed = self.update_connection(seen, station, radio);
        let Some(station) = station else {
            if self.experience.take().is_some() {
                view_changed = true;
            }
            return view_changed;
        };
        self.count(seen.at, station);
        while self
            .roams
            .front()
            .is_some_and(|at| seen.at.saturating_duration_since(*at) > ROAMS_KEPT)
        {
            self.roams.pop_front();
        }
        let rates = [station.tx_rate, station.rx_rate];
        let best = rates.iter().flatten().max_by_key(|rate| rate.kbps);
        let standard = match (station.standard, radio.and_then(|radio| radio.standard)) {
            (Some(client), Some(radio)) => Some(client.min(radio)),
            (client, radio) => client.or(radio).or(best.map(|rate| rate.standard)),
        };
        let width = radio
            .and_then(|radio| radio.width)
            .or(best.and_then(|rate| rate.width))
            .unwrap_or(ChannelWidth::Mhz20);
        let streams = rates.iter().flatten().filter_map(|rate| rate.nss).max();
        let moved = traffic
            .and_then(|traffic| Some(u128::from(traffic.down_bps?) + u128::from(traffic.up_bps?)))
            .unwrap_or(0);
        let inputs = Inputs {
            signal_dbm: station.signal_dbm,
            noise_dbm: radio.and_then(|radio| radio.noise_dbm),
            rate_kbps: best.map(|rate| rate.kbps),
            capability_kbps: standard
                .map(|standard| max_rate_kbps(standard, width, streams.unwrap_or(1))),
            active: moved >= u128::from(ACTIVE_BPS),
            retry_percent: self.retries.map(|(retries, _)| retries),
            failed_percent: self.retries.map(|(_, failed)| failed),
            busy_percent: radio.and_then(|radio| radio.channel_busy_percent),
            roams_last_hour: u32::try_from(self.roams.len()).ok(),
        };
        let experience = experience(&inputs);
        if self.experience != experience {
            self.experience = experience;
            view_changed = true;
        }
        let due = self
            .samples
            .back()
            .is_none_or(|last| seen.at.saturating_duration_since(last.at) >= config.sample_every);
        if due && self.samples.back().is_none_or(|last| seen.at > last.at) {
            let sample = ClientSample {
                at: seen.at,
                signal_dbm: station.signal_dbm,
                snr_db: station
                    .signal_dbm
                    .zip(inputs.noise_dbm)
                    .map(|(signal, noise)| signal.saturating_sub(noise)),
                tx_kbps: station.tx_rate.map(|rate| rate.kbps),
                rx_kbps: station.rx_rate.map(|rate| rate.kbps),
                down_bps: traffic.and_then(|traffic| traffic.down_bps),
                up_bps: traffic.and_then(|traffic| traffic.up_bps),
                score: self.experience.as_ref().map(|experience| experience.score),
            };
            self.samples.push_back(sample);
            while self.samples.front().is_some_and(|first| {
                seen.at.saturating_duration_since(first.at) > config.samples_kept
            }) {
                self.samples.pop_front();
            }
            self.coarsen_samples(config.max_samples);
            changes.samples.push((self.mac(), sample));
        }
        view_changed
    }

    /// Keeps at most `max` samples: when the history grows past it, older samples are thinned
    /// (every other one) while the most recent half stays at the full sampling rate.
    fn coarsen_samples(&mut self, max: usize) {
        let max = max.max(2);
        if self.samples.len() <= max {
            return;
        }
        let recent = max / 2;
        let cut = self.samples.len().saturating_sub(recent);
        let mut index = 0;
        self.samples.retain(|_| {
            let keep = index >= cut || index % 2 == 0;
            index += 1;
            keep
        });
        while self.samples.len() > max {
            self.samples.pop_front();
        }
    }

    /// The retry and failure rates since the previous collect, from the station's counters.
    fn count(&mut self, at: Timestamp, station: &uniwrt_model::facts::StationFacts) {
        let now = Counters {
            at,
            packets: station.tx_packets,
            retries: station.tx_retries,
            failed: station.tx_failed,
        };
        let Some(before) = self.counters else {
            self.counters = Some(now);
            return;
        };
        if at <= before.at {
            return;
        }
        if now.packets < before.packets {
            // The counters started over: a new association.
            self.retries = None;
            self.counters = Some(now);
            return;
        }
        let sent = now.packets - before.packets;
        if sent < MIN_FRAMES {
            return;
        }
        #[expect(clippy::cast_precision_loss)]
        let percent = |now: Option<u64>, before: Option<u64>| {
            now.zip(before)
                .map(|(now, before)| now.saturating_sub(before) as f32 / sent as f32 * 100.0)
        };
        if let Some(retries) = percent(now.retries, before.retries) {
            let failed = percent(now.failed, before.failed).unwrap_or(0.0);
            self.retries = Some((retries, failed));
        }
        self.counters = Some(now);
    }

    /// What ties a randomized address to the device's others: a hostname that is not generic,
    /// else a DHCP client ID that is not just the address.
    pub(crate) fn group(&self) -> Option<String> {
        let mac = self.mac();
        if !mac.is_locally_administered() {
            return None;
        }
        if let Some(hostname) = &self.record.hostname {
            let name = hostname.to_ascii_lowercase();
            if name.len() >= 3 && !GENERIC.contains(&name.as_str()) {
                return Some(format!("name:{name}"));
            }
        }
        let id = self.client_id.as_deref()?.to_ascii_lowercase();
        let hex = mac.octets().iter().fold(String::new(), |mut hex, octet| {
            let _ = write!(hex, "{octet:02x}");
            hex
        });
        (!id.is_empty() && !id.ends_with(&hex)).then(|| format!("id:{id}"))
    }

    /// The view; `aliases` names each group's alias.
    pub(crate) fn view(&self, aliases: Option<&BTreeMap<String, String>>) -> Client {
        let group = self.group();
        let alias = self
            .record
            .alias
            .clone()
            .or_else(|| aliases?.get(group.as_ref()?).cloned());
        Client {
            mac: self.mac(),
            alias,
            hostname: self.record.hostname.clone(),
            vendor: self.vendor.map(str::to_owned),
            kind: self.kind,
            randomized: self.mac().is_locally_administered(),
            group,
            ips: self.ips.clone(),
            online: self.online,
            connection: self.connection.clone(),
            first_seen: self.record.first_seen,
            last_seen: self.record.last_seen,
            blocked: self.record.blocked,
            experience: self.experience.clone(),
            wifi: self.record.wifi.clone(),
        }
    }

    /// Where it was last, from a stored session, until it is seen again.
    pub(crate) fn restore_place(&mut self, session: &ClientSession) {
        if self.connection.is_some() {
            return;
        }
        self.connection = Some(Connection {
            node: session.node,
            upstream: session
                .node
                .map_or_else(String::new, |node| format!("node:{node}")),
            upstream_name: None,
            port: session.port.clone(),
            medium: session.medium,
            since: session.start,
            band: session.band,
            ssid: session.ssid.clone(),
            channel: None,
            signal_dbm: None,
            noise_dbm: None,
            rx_rate: None,
            tx_rate: None,
            standard: None,
            capabilities: Vec::new(),
            capacity_mbps: None,
            traffic: None,
        });
    }
}

fn replace<T: PartialEq + Copy>(slot: &mut T, value: T) -> bool {
    if *slot == value {
        false
    } else {
        *slot = value;
        true
    }
}

fn assign_str(slot: &mut String, value: &str) -> bool {
    if slot == value {
        return false;
    }
    slot.clear();
    slot.push_str(value);
    true
}

fn assign_opt_str(slot: &mut Option<String>, value: Option<&str>) -> bool {
    if slot.as_deref() == value {
        return false;
    }
    match value {
        Some(value) => match slot {
            Some(slot) => {
                slot.clear();
                slot.push_str(value);
            }
            None => *slot = Some(value.to_owned()),
        },
        None => *slot = None,
    }
    true
}

fn placeholder() -> Client {
    Client {
        mac: MacAddr::BROADCAST,
        alias: None,
        hostname: None,
        vendor: None,
        kind: ClientKind::Unknown,
        randomized: false,
        group: None,
        ips: Vec::new(),
        online: false,
        connection: None,
        first_seen: Timestamp::UNIX_EPOCH,
        last_seen: Timestamp::UNIX_EPOCH,
        blocked: None,
        experience: None,
        wifi: ClientWifi::default(),
    }
}
