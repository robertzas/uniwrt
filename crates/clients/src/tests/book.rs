//! The book over builds: clients appearing, roaming, leaving and coming back; nodes going
//! quiet; a restart; aliases and groups; samples and retries; forgetting; Wi-Fi capabilities.

use std::time::Duration;

use uniwrt_core::{MacAddr, NodeId, Timestamp};
use uniwrt_model::{
    client::{ClientMedium, ClientRecord, ClientSession, ClientWifi, SessionEnd},
    facts::StationCapability,
    status::NodeState,
    wifi::{Band, WifiStandard},
};

use super::{AP, World, phone, private, secs};
use crate::{Book, BookConfig, Changes, ClientKind, Factor};

fn session(node: i64, start: Timestamp, end: Option<(Timestamp, SessionEnd)>) -> ClientSession {
    ClientSession {
        mac: phone(),
        node: Some(NodeId::new(node)),
        port: Some(AP.to_owned()),
        medium: ClientMedium::Wifi,
        band: Some(Band::G5),
        ssid: Some("home".to_owned()),
        start,
        end: end.map(|(at, _)| at),
        ended_by: end.map(|(_, by)| by),
    }
}

#[test]
fn a_client_joins_roams_leaves_and_comes_back() {
    let mut world = World::new();
    world.lease(phone(), "Annas-iPhone", None);
    world.associate(1, phone(), secs(-30));
    let changes = world.build(secs(10));
    assert_eq!(changes.sessions, [session(1, secs(-30), None)]);
    assert_eq!(changes.records.len(), 2, "first seen, then named");
    assert_eq!(changes.records[1].hostname.as_deref(), Some("Annas-iPhone"));
    let client = &changes.clients[0];
    assert!(client.online);
    assert_eq!(client.vendor.as_deref(), Some("Apple"));
    assert_eq!(client.kind, ClientKind::Phone);
    assert_eq!(
        client.ips,
        ["192.168.1.1".parse::<std::net::IpAddr>().unwrap()]
    );
    let connection = client.connection.as_ref().unwrap();
    assert_eq!(
        (
            connection.node,
            connection.port.as_deref(),
            connection.since
        ),
        (Some(NodeId::new(1)), Some(AP), secs(-30))
    );
    assert_eq!(
        (connection.channel, connection.noise_dbm),
        (Some(36), Some(-95))
    );
    assert_eq!(connection.upstream_name.as_deref(), Some("node1"));
    assert_eq!(client.experience.as_ref().unwrap().score, 100);

    // It roams to node 2.
    world.associate(2, phone(), secs(15));
    let changes = world.build(secs(20));
    assert_eq!(
        changes.sessions,
        [
            session(1, secs(-30), Some((secs(15), SessionEnd::Roamed))),
            session(2, secs(15), None)
        ]
    );
    let roaming = changes.clients[0].experience.as_ref().unwrap();
    let part = roaming
        .parts
        .iter()
        .find(|part| part.factor == Factor::Roaming);
    assert!((part.unwrap().value - 1.0).abs() < f32::EPSILON);

    // It leaves: the session ends when it was last seen.
    world.leave(phone());
    let changes = world.build(secs(30));
    assert_eq!(
        changes.sessions,
        [session(2, secs(15), Some((secs(20), SessionEnd::Left)))]
    );
    let client = &changes.clients[0];
    assert!(!client.online);
    assert_eq!(client.experience, None);
    assert_eq!(client.last_seen, secs(20));
    assert_eq!(
        client.connection.as_ref().unwrap().node,
        Some(NodeId::new(2))
    );
    assert_eq!(changes.records[0].last_seen, secs(20));

    // Back at node 2 with a new association, much later: a new session.
    world.associate(2, phone(), secs(100));
    let changes = world.build(secs(110));
    assert_eq!(changes.sessions, [session(2, secs(100), None)]);
}

#[test]
fn a_node_that_goes_quiet_ends_its_sessions_until_the_association_shows_again() {
    let mut world = World::new();
    world.associate(2, phone(), secs(100));
    world.build(secs(110));
    world.states[1] = NodeState::Offline;
    let changes = world.build(secs(120));
    assert_eq!(
        changes.sessions,
        [session(2, secs(100), Some((secs(110), SessionEnd::Left)))]
    );
    assert!(!changes.clients[0].online);
    // The same association, still on: the session goes on.
    world.states[1] = NodeState::Online;
    let changes = world.build(secs(200));
    assert_eq!(changes.sessions, [session(2, secs(100), None)]);
    assert!(changes.clients[0].online);
}

#[test]
fn showing_up_elsewhere_soon_after_leaving_is_a_roam() {
    let mut world = World::new();
    world.associate(1, phone(), secs(0));
    world.build(secs(10));
    world.leave(phone());
    world.build(secs(20));
    world.associate(2, phone(), secs(22));
    let changes = world.build(secs(25));
    assert_eq!(
        changes.sessions,
        [
            session(1, secs(0), Some((secs(10), SessionEnd::Roamed))),
            session(2, secs(22), None)
        ]
    );
    // Too late to be a roam.
    world.leave(phone());
    world.build(secs(30));
    world.associate(1, phone(), secs(60));
    let changes = world.build(secs(61));
    assert_eq!(changes.sessions, [session(1, secs(60), None)]);
}

#[test]
fn a_restored_session_goes_on_or_ends_when_the_client_was_last_seen() {
    let record = ClientRecord {
        mac: phone(),
        alias: Some("Anna's phone".to_owned()),
        hostname: Some("Annas-iPhone".to_owned()),
        first_seen: secs(-1000),
        last_seen: secs(50),
        blocked: Some(secs(-500)),
        wifi: ClientWifi::default(),
    };
    let mut book = Book::new(BookConfig::default());
    let changes = book.restore(vec![record.clone()], vec![session(1, secs(-30), None)]);
    let client = &changes.clients[0];
    assert!(!client.online);
    assert_eq!(client.alias.as_deref(), Some("Anna's phone"));
    assert_eq!(client.blocked, Some(secs(-500)));
    assert_eq!(book.blocked(), [phone()]);
    assert_eq!(client.kind, ClientKind::Phone);
    assert_eq!(client.connection.as_ref().unwrap().since, secs(-30));

    let mut world = World::new();
    world.book = book;
    world.associate(1, phone(), secs(-30));
    let changes = world.build(secs(100));
    assert!(changes.sessions.is_empty(), "{:?}", changes.sessions);
    let detail = world.book.detail(phone()).unwrap();
    assert_eq!(detail.session, Some(session(1, secs(-30), None)));
    assert_eq!(detail.client.first_seen, secs(-1000));

    let mut world = World::new();
    world
        .book
        .restore(vec![record], vec![session(1, secs(-30), None)]);
    let changes = world.build(secs(100));
    assert_eq!(
        changes.sessions,
        [session(1, secs(-30), Some((secs(50), SessionEnd::Left)))]
    );
}

#[test]
fn randomized_addresses_of_one_device_share_its_alias() {
    let mut world = World::new();
    let (old, new) = (private(1), private(2));
    world.lease(old, "Annas-Pixel", Some("015a0000000001"));
    world.associate(1, old, secs(0));
    world.build(secs(10));
    let (record, changes) = world
        .book
        .rename(old, Some("Anna's Pixel".to_owned()))
        .unwrap();
    assert_eq!(record.alias.as_deref(), Some("Anna's Pixel"));
    assert_eq!(
        changes.clients[0].group.as_deref(),
        Some("name:annas-pixel")
    );
    assert!(changes.clients[0].randomized);
    assert_eq!(changes.clients[0].vendor, None);

    world.lease(new, "Annas-Pixel", None);
    world.associate(1, new, secs(20));
    let changes = world.build(secs(30));
    let view = changes
        .clients
        .iter()
        .find(|client| client.mac == new)
        .unwrap();
    assert_eq!(view.alias.as_deref(), Some("Anna's Pixel"));
    assert_eq!(world.book.rename(MacAddr::BROADCAST, None), None);

    // A generic hostname and a client ID that is just the address tie nothing.
    let mut world = World::new();
    world.lease(private(3), "iPhone", Some("015a0000000003"));
    world.associate(1, private(3), secs(0));
    let changes = world.build(secs(10));
    assert_eq!(changes.clients[0].group, None);
}

#[test]
fn failed_changes_stay_queued_until_acknowledged() {
    let mut world = World::new();
    world.lease(phone(), "Annas-iPhone", None);
    world.associate(1, phone(), secs(-30));
    let changes = world.build(secs(10));
    assert_ne!(changes.records.len(), 0);
    assert!(!world.book.has_pending());
    // A failed write requeues the record; unsaved includes it until acknowledged.
    world.book.requeue_records(&changes.records);
    assert!(world.book.has_pending());
    let unsaved = world.book.unsaved();
    assert!(unsaved.records.iter().any(|record| record.mac == phone()));
    world.book.acknowledge_records(&changes.records);
    assert!(!world.book.has_pending());
    let after = world.book.unsaved();
    assert!(
        !after.records.iter().any(|record| record.mac == phone()),
        "{:?}",
        after.records
    );
}

#[test]
fn an_older_requeue_does_not_replace_a_newer_pending_change() {
    let mut world = World::new();
    world.lease(phone(), "Annas-iPhone", None);
    world.associate(1, phone(), secs(-30));
    let mut built = world.build(secs(10));
    let record = built.records.remove(0);
    let mut newer = record.clone();
    newer.hostname = Some("newer".to_owned());
    let mut older = record;
    older.hostname = Some("older".to_owned());
    world.book.requeue(&Changes {
        seq: 2,
        records: vec![newer.clone()],
        ..Changes::default()
    });
    world.book.requeue(&Changes {
        seq: 1,
        records: vec![older],
        ..Changes::default()
    });
    let pending = world.book.unsaved();
    let kept = pending
        .records
        .iter()
        .find(|record| record.mac == phone())
        .unwrap();
    assert_eq!(kept, &newer);
}

#[test]
fn requeued_sessions_are_retried_and_acknowledged() {
    let mut world = World::new();
    world.associate(1, phone(), secs(0));
    let _ = world.build(secs(10));
    let old = session(1, secs(-100), Some((secs(-60), SessionEnd::Left)));
    let failed = Changes {
        sessions: vec![old.clone()],
        ..Changes::default()
    };
    world.book.requeue(&failed);
    assert!(world.book.has_pending());
    let pending = world.book.unsaved();
    assert!(
        pending
            .sessions
            .iter()
            .any(|session| session.mac == old.mac && session.start == old.start),
        "{:?}",
        pending.sessions
    );
    world.book.acknowledge_sessions(&failed.sessions);
    assert!(!world.book.has_pending());
    let after = world.book.unsaved();
    assert!(
        !after
            .sessions
            .iter()
            .any(|session| session.mac == old.mac && session.start == old.start),
        "{:?}",
        after.sessions
    );
}

#[test]
fn samples_come_every_few_seconds_with_the_retry_rate_in_the_score() {
    let mut world = World::new();
    world.associate(1, phone(), secs(0));
    world.retries(phone(), 100, 0);
    assert_eq!(world.build(secs(10)).samples.len(), 1);
    assert_eq!(world.build(secs(12)).samples, []);
    world.retries(phone(), 200, 30);
    let changes = world.build(secs(15));
    assert_eq!(changes.samples.len(), 1);
    let (mac, sample) = changes.samples[0];
    assert_eq!(
        (mac, sample.at, sample.signal_dbm, sample.snr_db),
        (phone(), secs(15), Some(-55), Some(40))
    );
    let experience = changes.clients[0].experience.as_ref().unwrap();
    let retries = experience
        .parts
        .iter()
        .find(|part| part.factor == Factor::Retries)
        .unwrap();
    assert!((retries.value - 30.0).abs() < 0.01);
    assert_eq!(retries.score, 29);
    assert_eq!(world.book.detail(phone()).unwrap().samples.len(), 2);
}

#[test]
fn clients_long_gone_are_forgotten_unless_named_or_blocked() {
    let mut world = World::new();
    world.associate(1, phone(), secs(0));
    world.associate(1, private(9), secs(0));
    world.associate(1, private(8), secs(0));
    world.build(secs(10));
    world.book.rename(private(9), Some("Kept".to_owned()));
    let (record, changes) = world.book.block(private(8), Some(secs(15))).unwrap();
    assert_eq!(record.blocked, Some(secs(15)));
    assert_eq!(changes.clients[0].blocked, Some(secs(15)));
    assert_eq!(world.book.block(MacAddr::BROADCAST, None), None);
    world.leave(phone());
    world.leave(private(9));
    world.leave(private(8));
    world.build(secs(20));
    let month = 30 * 24 * 3600;
    assert_eq!(world.book.prune(secs(month)).removed, []);
    assert_eq!(world.book.prune(secs(month + 11)).removed, [phone()]);
    assert_eq!(world.book.clients().len(), 2);
    assert_eq!(world.book.blocked(), [private(8)]);
    let (record, _) = world.book.block(private(8), None).unwrap();
    assert_eq!(record.blocked, None);
    assert_eq!(world.book.blocked(), []);
    world.book.rename(private(8), Some("Kept too".to_owned()));
    let unsaved = world.book.unsaved();
    assert!(unsaved.records.is_empty(), "saved as they went offline");
    assert_eq!(
        unsaved.sessions.len(),
        2,
        "the last sessions of the ones kept"
    );
}

#[test]
fn wifi_capabilities_are_learned_over_associations_and_kept() {
    let mut world = World::new();
    world.associate(1, phone(), secs(-30));
    let station = &mut world.nodes[0].stations[0];
    station.standard = Some(WifiStandard::Vht);
    station.capabilities = [StationCapability::RadioMeasurement].into();
    let changes = world.build(secs(10));
    let learned = ClientWifi {
        standard: Some(WifiStandard::Vht),
        bands: [Band::G5].into(),
        capabilities: [StationCapability::RadioMeasurement].into(),
    };
    assert_eq!(changes.records.last().unwrap().wifi, learned);
    assert_eq!(changes.clients[0].wifi, learned);

    // A newer standard and another feature are saved at once; nothing new isn't.
    let station = &mut world.nodes[0].stations[0];
    station.standard = Some(WifiStandard::He);
    station.capabilities = [StationCapability::BssTransition].into();
    let changes = world.build(secs(20));
    let learned = ClientWifi {
        standard: Some(WifiStandard::He),
        capabilities: [
            StationCapability::RadioMeasurement,
            StationCapability::BssTransition,
        ]
        .into(),
        ..learned
    };
    assert_eq!(changes.records[0].wifi, learned);
    assert_eq!(world.build(secs(25)).records, []);

    // 802.11r comes from a fast roam's authorization, once.
    let changes = world
        .book
        .learn(phone(), StationCapability::FastTransition)
        .unwrap();
    assert!(
        changes.records[0]
            .wifi
            .capabilities
            .contains(&StationCapability::FastTransition)
    );
    assert_eq!(changes.clients[0].wifi, changes.records[0].wifi);
    assert!(
        world
            .book
            .learn(phone(), StationCapability::FastTransition)
            .is_none()
    );
    assert!(
        world
            .book
            .learn(private(9), StationCapability::FastTransition)
            .is_none()
    );

    // Gone, it keeps them; a restored record adds what it knew.
    world.leave(phone());
    world.build(secs(30));
    let stored = ClientRecord {
        mac: phone(),
        alias: None,
        hostname: None,
        first_seen: secs(-30),
        last_seen: secs(25),
        blocked: None,
        wifi: ClientWifi {
            standard: Some(WifiStandard::Ht),
            bands: [Band::G2].into(),
            capabilities: [StationCapability::Wmm].into(),
        },
    };
    let changes = world.book.restore(vec![stored], Vec::new());
    let wifi = &changes.clients[0].wifi;
    assert!(!changes.clients[0].online);
    assert_eq!(wifi.standard, Some(WifiStandard::He));
    assert_eq!(wifi.bands, [Band::G2, Band::G5].into());
    assert_eq!(wifi.capabilities.len(), 4);
}

#[test]
fn extreme_signal_and_noise_saturate_the_snr_sample() {
    let mut world = World::new();
    world.associate(1, phone(), secs(0));
    let station = &mut world.nodes[0].stations[0];
    station.signal_dbm = Some(i16::MIN);
    world.nodes[0].radios[0].noise_dbm = Some(i16::MAX);
    let changes = world.build(secs(10));
    let (_, sample) = changes.samples[0];
    assert_eq!(sample.snr_db, Some(i16::MIN));
}

#[test]
fn samples_are_coarsened_under_a_cap_and_retained_until_the_window_passes() {
    let mut world = World::new();
    world.book = Book::new(BookConfig {
        sample_every: Duration::from_secs(1),
        max_samples: 8,
        ..BookConfig::default()
    });
    world.associate(1, phone(), secs(0));
    for at in 1..=40 {
        world.build(secs(at));
    }
    let detail = world.book.detail(phone()).unwrap();
    assert!(
        detail.samples.len() <= 8,
        "{} samples",
        detail.samples.len()
    );
    assert!(detail.samples.len() >= 5);
    assert_eq!(detail.samples.last().unwrap().at, secs(40));
    assert!(
        detail
            .samples
            .windows(2)
            .all(|pair| pair[0].at < pair[1].at)
    );
    // The most recent half stayed at the full sampling rate.
    assert!(detail.samples.iter().any(|sample| sample.at == secs(38)));
    let kept = detail.samples;
    world.leave(phone());
    let changes = world.build(secs(41));
    assert!(changes.clients.iter().all(|client| !client.online));
    // A transient offline build keeps the history.
    assert_eq!(world.book.detail(phone()).unwrap().samples, kept);
    world.build(secs(80));
    assert_eq!(world.book.detail(phone()).unwrap().samples, kept);
    // Past the sample window it is dropped.
    world.build(secs(80 + 3_601));
    assert_eq!(world.book.detail(phone()).unwrap().samples, []);
}

#[test]
fn a_missed_build_keeps_history_until_the_client_returns() {
    let mut world = World::new();
    world.associate(1, phone(), secs(0));
    world.build(secs(5));
    world.build(secs(10));
    let before = world.book.detail(phone()).unwrap().samples.clone();
    assert!(before.len() >= 2);
    // One build misses the client (a topology gap); the next one shows it again.
    world.leave(phone());
    world.build(secs(15));
    assert_eq!(world.book.detail(phone()).unwrap().samples, before);
    world.associate(1, phone(), secs(10));
    let changes = world.build(secs(20));
    assert!(changes.clients[0].online);
    let detail = world.book.detail(phone()).unwrap();
    assert_eq!(&detail.samples[..before.len()], before.as_slice());
}

#[test]
fn an_ap_reboot_keeps_samples_and_roams_until_a_long_offline_expires_them() {
    let mut world = World::new();
    world.associate(1, phone(), secs(0));
    world.build(secs(5));
    world.build(secs(10));
    world.associate(2, phone(), secs(12));
    world.build(secs(15));
    let before = world.book.detail(phone()).unwrap().samples.clone();
    assert!(before.len() >= 2);
    // The AP reboots: its link is offline for one build, then the association goes on.
    world.states[1] = NodeState::Offline;
    world.build(secs(20));
    assert!(!world.book.detail(phone()).unwrap().client.online);
    assert_eq!(world.book.detail(phone()).unwrap().samples, before);
    world.states[1] = NodeState::Online;
    let changes = world.build(secs(25));
    assert!(changes.clients[0].online);
    assert_eq!(
        &world.book.detail(phone()).unwrap().samples[..before.len()],
        before.as_slice()
    );
    let roaming = |changes: &crate::Changes| {
        changes.clients[0]
            .experience
            .as_ref()
            .unwrap()
            .parts
            .iter()
            .find(|part| part.factor == Factor::Roaming)
            .unwrap()
            .value
    };
    assert!(
        (roaming(&changes) - 1.0).abs() < f32::EPSILON,
        "the roam survived"
    );
    // A long offline period past the sample window expires history and roams.
    world.states[1] = NodeState::Offline;
    world.build(secs(30));
    world.build(secs(30 + 3_601));
    assert_eq!(world.book.detail(phone()).unwrap().samples, []);
    world.states[1] = NodeState::Online;
    let changes = world.build(secs(30 + 3_602));
    assert!(roaming(&changes).abs() < f32::EPSILON, "old roams expired");
}
