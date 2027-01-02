//! Notifications over a store, a vault and an engine without nodes, fed alerts by hand on a
//! manual clock, delivering to a webhook on loopback: an alert already firing at the start is
//! not repeated, a failed delivery is tried again, alerts that arrive together go as a digest,
//! reminders follow the clock, a disabled notifier hears nothing, and a test goes out at once.

use std::{collections::VecDeque, net::SocketAddr, sync::Arc, time::Duration};

use serde_json::Value;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpListener,
    sync::{Mutex, mpsc},
};
use uniwrt_core::{
    AlertId, Clock as _, EventId, ManualClock, NodeId, NotifierId, RuleId, Timestamp,
};
use uniwrt_model::{
    alerts::{AlertCause, AlertRecord, AlertResolution, AlertState, AlertWrite},
    events::EventLevel,
    notify::{NotifierConfig, NotifierFilter, NotifierSpec, WebhookFormat, WebhookSpec},
};
use uniwrt_notify::{Item, Kind, Names, Secrets, Sender};
use uniwrt_store::{
    AlertRepo as _, MasterKey, NotifierRepo as _, SettingsRepo as _, Store, Vault, VaultRepo as _,
};

use super::{Notifications, NotifyConfig, PENDING_KEY, encode_pending};
use crate::{Engine, EngineConfig, Event};

const START: Timestamp = Timestamp::from_unix_secs(1_800_000_000);

/// A webhook on loopback: each request's JSON body, answered with the next of `statuses`
/// (then 204).
async fn webhook(statuses: &[&'static str]) -> (SocketAddr, mpsc::UnboundedReceiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let statuses = Arc::new(Mutex::new(
        statuses.iter().copied().collect::<VecDeque<_>>(),
    ));
    let (seen, bodies) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let statuses = Arc::clone(&statuses);
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut data = Vec::new();
                let mut chunk = [0; 8192];
                let (end, length) = loop {
                    let n = tcp.read(&mut chunk).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    data.extend_from_slice(&chunk[..n]);
                    if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&data[..end]).to_lowercase();
                        let length = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: ")?.trim().parse().ok())
                            .unwrap_or(0);
                        break (end, length);
                    }
                };
                while data.len() < end + 4 + length {
                    let n = tcp.read(&mut chunk).await.unwrap();
                    data.extend_from_slice(&chunk[..n]);
                }
                let status = statuses
                    .lock()
                    .await
                    .pop_front()
                    .unwrap_or("204 No Content");
                let body = serde_json::from_slice(&data[end + 4..]).unwrap();
                let response =
                    format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                tcp.write_all(response.as_bytes()).await.unwrap();
                let _ = seen.send(body);
            });
        }
    });
    (addr, bodies)
}

fn alert(id: i64, level: EventLevel) -> AlertRecord {
    AlertRecord {
        id: AlertId::new(id),
        rule: RuleId::new(1),
        state: AlertState {
            name: "Device offline".to_owned(),
            level,
            subject: format!("node:{id}/offline"),
            node: Some(NodeId::new(id)),
            client: None,
            started_at: START,
            last_at: START,
            resolved_at: None,
            resolution: None,
            count: 1,
            silenced: false,
            cause: AlertCause::Event {
                event: EventId::new(1),
                kind: "node_offline".to_owned(),
                matches: 1,
                condition: None,
            },
        },
        acknowledged: None,
    }
}

fn config(format: WebhookFormat) -> NotifierConfig {
    NotifierConfig {
        name: "Hook".to_owned(),
        enabled: true,
        spec: NotifierSpec::Webhook(WebhookSpec {
            format,
            template: None,
        }),
        filter: NotifierFilter {
            remind_s: Some(900),
            ..NotifierFilter::default()
        },
    }
}

async fn next(bodies: &mut mpsc::UnboundedReceiver<Value>) -> Value {
    tokio::time::timeout(Duration::from_secs(10), bodies.recv())
        .await
        .expect("no request came")
        .unwrap()
}

async fn ids_until(bodies: &mut mpsc::UnboundedReceiver<Value>, expected: usize) -> Vec<i64> {
    let mut ids = Vec::new();
    while ids.len() < expected {
        let body = next(bodies).await;
        for alert in body["alerts"].as_array().unwrap() {
            ids.push(alert["id"].as_i64().unwrap());
        }
    }
    ids
}

fn pending(id: NotifierId, count: i64) -> Vec<(NotifierId, Item)> {
    (1..=count)
        .map(|n| {
            (
                id,
                Item::new(
                    Kind::Opened,
                    alert(n, EventLevel::Warning),
                    &Names::default(),
                    None,
                ),
            )
        })
        .collect()
}

async fn delivered(store: &Store, id: NotifierId) {
    for _ in 0..500 {
        let status = store.notifier(id).await.unwrap().unwrap().status;
        if status.last_ok_at.is_some() {
            assert_eq!(status.last_error, None);
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the delivery was not recorded");
}

#[tokio::test(flavor = "multi_thread")]
async fn notifies_through_a_webhook() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(START));
    let store = Store::open(dir.path().join("test.db"), clock.clone())
        .await
        .unwrap();
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    let (addr, mut bodies) = webhook(&["503 Service Unavailable"]).await;
    let notifier = store
        .create_notifier(config(WebhookFormat::Generic))
        .await
        .unwrap();
    let mut secrets = Secrets::default();
    secrets.url = Some(format!("http://{addr}/hook"));
    vault
        .put_secret(&Secrets::vault_name(notifier.id), secrets.to_json())
        .await
        .unwrap();
    // Already firing (and so already notified) before the start.
    let before = alert(1, EventLevel::Critical);
    store
        .record_alerts(vec![AlertWrite::Open {
            rule: before.rule,
            state: before.state.clone(),
        }])
        .await
        .unwrap();

    let engine = Engine::<crate::testing::SharedLink>::new(EngineConfig::default(), clock.clone());
    let settings = NotifyConfig {
        tick_every: Duration::from_millis(5),
        gather: Duration::from_millis(50),
        retries: vec![Duration::from_millis(10)],
        queue: 16,
    };
    let sender = Sender::new("uniwrt/test").unwrap();
    let notifications =
        Notifications::start(&engine, store.clone(), vault.clone(), sender, settings).await;
    let publish = |alerts: Vec<AlertRecord>| {
        engine.context().publish(Event::Alerts {
            alerts: alerts.into(),
        });
    };

    publish(vec![before.clone(), alert(2, EventLevel::Critical)]);
    // The first try fails with 503; the second goes through.
    let first = next(&mut bodies).await;
    let second = next(&mut bodies).await;
    assert_eq!(first, second);
    assert_eq!(second["event"], "opened");
    assert_eq!(second["title"], "Device offline · Node 2");
    assert_eq!(second["alerts"][0]["id"], 2);
    delivered(&store, notifier.id).await;

    // Together: a digest.
    let mut gone = alert(2, EventLevel::Critical);
    gone.state.resolved_at = Some(START);
    gone.state.resolution = Some(AlertResolution::Cleared);
    publish(vec![alert(3, EventLevel::Warning), gone]);
    let digest = next(&mut bodies).await;
    assert_eq!(digest["event"], "digest");
    assert_eq!(digest["title"], "2 alerts: 1 firing, 1 resolved");

    // Reminders of what still fires: alert 1 (heard of before the start) and alert 3.
    clock.advance(Duration::from_mins(15));
    let reminder = next(&mut bodies).await;
    assert_eq!(reminder["event"], "digest", "{reminder}");
    let ids: Vec<_> = reminder["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["id"].as_i64().unwrap(),
                a["event"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        ids,
        [(1, "reminder".to_owned()), (3, "reminder".to_owned())]
    );

    // Disabled: nothing more.
    let handle = notifications.handle();
    let disabled = NotifierConfig {
        enabled: false,
        ..config(WebhookFormat::Generic)
    };
    store.update_notifier(notifier.id, disabled).await.unwrap();
    handle.reload().await.unwrap();
    publish(vec![alert(4, EventLevel::Critical)]);
    let quiet = tokio::time::timeout(Duration::from_millis(300), bodies.recv()).await;
    assert!(quiet.is_err(), "a disabled notifier was sent {quiet:?}");

    let spec = config(WebhookFormat::Generic).spec;
    handle
        .test(&spec, &secrets, Some("https://uniwrt.example"))
        .await
        .unwrap();
    let test = next(&mut bodies).await;
    assert_eq!(test["event"], "test");
    assert_eq!(test["url"], "https://uniwrt.example/insights/alerts");
    assert!(clock.now() > START);
    notifications.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pending_retry_keeps_later_alerts_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(START));
    let store = Store::open(dir.path().join("test.db"), clock.clone())
        .await
        .unwrap();
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    let (addr, mut bodies) = webhook(&["503 Service Unavailable"]).await;
    let notifier = store
        .create_notifier(config(WebhookFormat::Generic))
        .await
        .unwrap();
    let mut secrets = Secrets::default();
    secrets.url = Some(format!("http://{addr}/hook"));
    vault
        .put_secret(&Secrets::vault_name(notifier.id), secrets.to_json())
        .await
        .unwrap();
    let engine = Engine::<crate::testing::SharedLink>::new(EngineConfig::default(), clock.clone());
    let settings = NotifyConfig {
        tick_every: Duration::from_secs(60),
        gather: Duration::from_millis(20),
        retries: vec![Duration::from_millis(150)],
        queue: 8,
    };
    let sender = Sender::new("uniwrt/test").unwrap();
    let notifications =
        Notifications::start(&engine, store.clone(), vault.clone(), sender, settings).await;
    let publish = |alerts: Vec<AlertRecord>| {
        engine.context().publish(Event::Alerts {
            alerts: alerts.into(),
        });
    };
    // The warning's first try fails and waits for its retry.
    publish(vec![alert(1, EventLevel::Warning)]);
    assert_eq!(next(&mut bodies).await["alerts"][0]["id"], 1);
    // A critical alert must not overtake that pending retry: it waits its turn.
    publish(vec![alert(2, EventLevel::Critical)]);
    let retried = next(&mut bodies).await;
    assert_eq!(retried["event"], "opened");
    assert_eq!(retried["alerts"][0]["id"], 1);
    let later = next(&mut bodies).await;
    assert_eq!(later["alerts"][0]["id"], 2);
    notifications.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reloading_a_changed_notifier_migrates_pending_deliveries() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(START));
    let store = Store::open(dir.path().join("test.db"), clock.clone())
        .await
        .unwrap();
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    let (addr, mut bodies) = webhook(&["503 Service Unavailable"]).await;
    let notifier = store
        .create_notifier(config(WebhookFormat::Generic))
        .await
        .unwrap();
    let mut secrets = Secrets::default();
    secrets.url = Some(format!("http://{addr}/hook"));
    vault
        .put_secret(&Secrets::vault_name(notifier.id), secrets.to_json())
        .await
        .unwrap();
    let engine = Engine::<crate::testing::SharedLink>::new(EngineConfig::default(), clock);
    let notifications = Notifications::start(
        &engine,
        store.clone(),
        vault.clone(),
        Sender::new("uniwrt/test").unwrap(),
        NotifyConfig {
            tick_every: Duration::from_secs(60),
            gather: Duration::from_millis(20),
            // Long enough that only migrating the pending retry can deliver it in this test.
            retries: vec![Duration::from_mins(10)],
            queue: 8,
        },
    )
    .await;
    let publish = |alerts: Vec<AlertRecord>| {
        engine.context().publish(Event::Alerts {
            alerts: alerts.into(),
        });
    };
    publish(vec![alert(1, EventLevel::Warning)]);
    assert_eq!(next(&mut bodies).await["alerts"][0]["id"], 1);
    let changed = NotifierConfig {
        name: "Renamed hook".to_owned(),
        ..config(WebhookFormat::Generic)
    };
    store.update_notifier(notifier.id, changed).await.unwrap();
    notifications.handle().reload().await.unwrap();
    let delivered_again = next(&mut bodies).await;
    assert_eq!(delivered_again["alerts"][0]["id"], 1);
    delivered(&store, notifier.id).await;
    notifications.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_persists_pending_deliveries_and_the_next_start_restores_them() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(START));
    let store = Store::open(dir.path().join("test.db"), clock.clone())
        .await
        .unwrap();
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    let (addr, mut bodies) = webhook(&["503 Service Unavailable", "503 Service Unavailable"]).await;
    let notifier = store
        .create_notifier(config(WebhookFormat::Generic))
        .await
        .unwrap();
    let mut secrets = Secrets::default();
    secrets.url = Some(format!("http://{addr}/hook"));
    vault
        .put_secret(&Secrets::vault_name(notifier.id), secrets.to_json())
        .await
        .unwrap();
    let engine = Engine::<crate::testing::SharedLink>::new(EngineConfig::default(), clock);
    let settings = NotifyConfig {
        tick_every: Duration::from_secs(60),
        gather: Duration::from_millis(20),
        retries: vec![Duration::from_mins(10)],
        queue: 8,
    };
    let notifications = Notifications::start(
        &engine,
        store.clone(),
        vault.clone(),
        Sender::new("uniwrt/test").unwrap(),
        settings.clone(),
    )
    .await;
    engine.context().publish(Event::Alerts {
        alerts: vec![alert(1, EventLevel::Warning)].into(),
    });
    assert_eq!(next(&mut bodies).await["alerts"][0]["id"], 1);
    // The stop's immediate retry also fails (the second 503), so it must be saved.
    notifications.stop().await;
    let pending = store.setting(PENDING_KEY).await.unwrap().unwrap();
    assert_eq!(pending.as_array().map(Vec::len), Some(1), "{pending}");

    let notifications = Notifications::start(
        &engine,
        store.clone(),
        vault,
        Sender::new("uniwrt/test").unwrap(),
        settings,
    )
    .await;
    let restored = next(&mut bodies).await;
    assert_eq!(restored["alerts"][0]["id"], 1);
    delivered(&store, notifier.id).await;
    notifications.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_more_than_the_queue_capacity_survives_a_stop_and_start() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(START));
    let store = Store::open(dir.path().join("test.db"), clock.clone())
        .await
        .unwrap();
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    let (addr, mut bodies) = webhook(&["503 Service Unavailable", "503 Service Unavailable"]).await;
    let notifier = store
        .create_notifier(config(WebhookFormat::Generic))
        .await
        .unwrap();
    let mut secrets = Secrets::default();
    secrets.url = Some(format!("http://{addr}/hook"));
    vault
        .put_secret(&Secrets::vault_name(notifier.id), secrets.to_json())
        .await
        .unwrap();
    let engine = Engine::<crate::testing::SharedLink>::new(EngineConfig::default(), clock);
    let settings = NotifyConfig {
        tick_every: Duration::from_secs(60),
        gather: Duration::from_millis(20),
        retries: vec![Duration::from_mins(10)],
        queue: 2,
    };
    // Five pending deliveries, more than the queue capacity of two.
    let saved = encode_pending(&pending(notifier.id, 5));
    store.put_setting(PENDING_KEY, saved).await.unwrap();

    let notifications = Notifications::start(
        &engine,
        store.clone(),
        vault.clone(),
        Sender::new("uniwrt/test").unwrap(),
        settings.clone(),
    )
    .await;
    assert_eq!(
        next(&mut bodies).await["alerts"].as_array().unwrap().len(),
        5
    );
    // The failed try leaves the persisted list in place until delivery succeeds.
    let kept = store.setting(PENDING_KEY).await.unwrap().unwrap();
    assert_eq!(kept.as_array().map(Vec::len), Some(5), "{kept}");
    // The stop's immediate retry also fails with 503, so all five are persisted.
    notifications.stop().await;
    let saved = store.setting(PENDING_KEY).await.unwrap().unwrap();
    assert_eq!(saved.as_array().map(Vec::len), Some(5), "{saved}");

    let notifications = Notifications::start(
        &engine,
        store.clone(),
        vault,
        Sender::new("uniwrt/test").unwrap(),
        settings,
    )
    .await;
    let mut ids = ids_until(&mut bodies, 5).await;
    ids.sort_unstable();
    assert_eq!(ids, [1, 2, 3, 4, 5]);
    let mut cleared = false;
    for _ in 0..500 {
        if store
            .setting(PENDING_KEY)
            .await
            .unwrap()
            .is_none_or(|value| value.is_null())
        {
            cleared = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        cleared,
        "the restored pending list is cleared after delivery"
    );
    notifications.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reloading_migrates_more_pending_than_the_queue_capacity() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(START));
    let store = Store::open(dir.path().join("test.db"), clock.clone())
        .await
        .unwrap();
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    let (addr, mut bodies) = webhook(&["503 Service Unavailable"]).await;
    let notifier = store
        .create_notifier(config(WebhookFormat::Generic))
        .await
        .unwrap();
    let mut secrets = Secrets::default();
    secrets.url = Some(format!("http://{addr}/hook"));
    vault
        .put_secret(&Secrets::vault_name(notifier.id), secrets.to_json())
        .await
        .unwrap();
    let engine = Engine::<crate::testing::SharedLink>::new(EngineConfig::default(), clock);
    store
        .put_setting(PENDING_KEY, encode_pending(&pending(notifier.id, 5)))
        .await
        .unwrap();
    let notifications = Notifications::start(
        &engine,
        store.clone(),
        vault,
        Sender::new("uniwrt/test").unwrap(),
        NotifyConfig {
            tick_every: Duration::from_secs(60),
            gather: Duration::from_millis(20),
            retries: vec![Duration::from_mins(10)],
            queue: 2,
        },
    )
    .await;
    assert_eq!(
        next(&mut bodies).await["alerts"].as_array().unwrap().len(),
        5
    );
    // Changing the notifier migrates all five pending deliveries, beyond the queue capacity.
    let changed = NotifierConfig {
        name: "Renamed hook".to_owned(),
        ..config(WebhookFormat::Generic)
    };
    store.update_notifier(notifier.id, changed).await.unwrap();
    notifications.handle().reload().await.unwrap();
    let mut ids = ids_until(&mut bodies, 5).await;
    ids.sort_unstable();
    assert_eq!(ids, [1, 2, 3, 4, 5]);
    delivered(&store, notifier.id).await;
    notifications.stop().await;
}

/// A webhook that accepts connections and never answers, so a delivery stays in flight.
async fn hanging_webhook() -> (SocketAddr, mpsc::UnboundedReceiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (seen, accepted) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let _ = seen.send(());
            tokio::spawn(async move {
                let _tcp = tcp;
                std::future::pending::<()>().await;
            });
        }
    });
    (addr, accepted)
}

#[tokio::test(flavor = "multi_thread")]
async fn several_hanging_notifiers_stop_bounded_and_persist_while_draining() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(START));
    let store = Store::open(dir.path().join("test.db"), clock.clone())
        .await
        .unwrap();
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    let mut accepted = Vec::new();
    let mut ids = Vec::new();
    for index in 0..3 {
        let (addr, seen) = hanging_webhook().await;
        let mut config = config(WebhookFormat::Generic);
        config.name = format!("Hanging {index}");
        let notifier = store.create_notifier(config).await.unwrap();
        ids.push(notifier.id);
        let mut secrets = Secrets::default();
        secrets.url = Some(format!("http://{addr}/hook"));
        vault
            .put_secret(&Secrets::vault_name(notifier.id), secrets.to_json())
            .await
            .unwrap();
        accepted.push(seen);
    }
    let engine = Engine::<crate::testing::SharedLink>::new(EngineConfig::default(), clock);
    let notifications = Notifications::start(
        &engine,
        store.clone(),
        vault,
        Sender::new("uniwrt/test").unwrap(),
        NotifyConfig {
            tick_every: Duration::from_secs(60),
            gather: Duration::from_millis(20),
            retries: vec![Duration::from_mins(10)],
            queue: 8,
        },
    )
    .await;
    engine.context().publish(Event::Alerts {
        alerts: (1..=3)
            .map(|id| alert(id, EventLevel::Warning))
            .collect::<Vec<_>>()
            .into(),
    });
    // Wait until every notifier's first delivery is in flight.
    for seen in &mut accepted {
        tokio::time::timeout(Duration::from_secs(5), seen.recv())
            .await
            .expect("the first delivery reached its webhook")
            .unwrap();
    }
    let started = std::time::Instant::now();
    let stop = tokio::spawn(async move {
        notifications.stop().await;
    });
    // The pending deliveries are persisted before the shared drain deadline expires.
    let saved_ids = |value: &Value| -> Vec<i64> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item["notifier"].as_i64())
            .collect()
    };
    let mut saved = false;
    for _ in 0..200 {
        if let Some(value) = store.setting(PENDING_KEY).await.unwrap()
            && ids.iter().all(|id| saved_ids(&value).contains(&id.get()))
        {
            saved = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(saved, "pending deliveries were persisted while draining");
    assert!(
        !stop.is_finished(),
        "persistence happened before the drains ended"
    );
    tokio::time::timeout(Duration::from_secs(5), stop)
        .await
        .expect("stopping several hanging notifiers is bounded")
        .unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(4), "stop took {elapsed:?}");
    let saved = store.setting(PENDING_KEY).await.unwrap().unwrap();
    for id in ids {
        assert!(
            saved_ids(&saved).contains(&id.get()),
            "{id} missing from {saved}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn shutdown_sends_large_pending_backlogs_in_bounded_digests() {
    use std::sync::Mutex as StdMutex;

    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(START));
    let store = Store::open(dir.path().join("test.db"), clock.clone())
        .await
        .unwrap();
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    // A slow webhook: each request waits briefly so the worker's first delivery is still in
    // flight when stop begins, exercising the shutdown drain of a backlog above MAX_DIGEST.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (bodies_tx, mut bodies) = mpsc::unbounded_channel::<Value>();
    let sizes = Arc::new(StdMutex::new(Vec::<usize>::new()));
    let sizes_webhook = Arc::clone(&sizes);
    tokio::spawn(async move {
        loop {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let seen = bodies_tx.clone();
            let sizes = Arc::clone(&sizes_webhook);
            tokio::spawn(async move {
                let mut data = Vec::new();
                let mut chunk = [0; 8192];
                let (end, length) = loop {
                    let n = tcp.read(&mut chunk).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    data.extend_from_slice(&chunk[..n]);
                    if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&data[..end]).to_lowercase();
                        let length = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: ")?.trim().parse().ok())
                            .unwrap_or(0);
                        break (end, length);
                    }
                };
                while data.len() < end + 4 + length {
                    let n = tcp.read(&mut chunk).await.unwrap();
                    data.extend_from_slice(&chunk[..n]);
                }
                let body: Value = serde_json::from_slice(&data[end + 4..]).unwrap();
                let count = body["alerts"].as_array().map_or(0, Vec::len);
                sizes.lock().unwrap().push(count);
                let _ = seen.send(body);
                tokio::time::sleep(Duration::from_millis(150)).await;
                let _ = tcp
                    .write_all(
                        b"HTTP/1.1 204 No Content\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    )
                    .await;
            });
        }
    });
    let notifier = store
        .create_notifier(config(WebhookFormat::Generic))
        .await
        .unwrap();
    let mut secrets = Secrets::default();
    secrets.url = Some(format!("http://{addr}/hook"));
    vault
        .put_secret(&Secrets::vault_name(notifier.id), secrets.to_json())
        .await
        .unwrap();
    let engine = Engine::<crate::testing::SharedLink>::new(EngineConfig::default(), clock);
    store
        .put_setting(PENDING_KEY, encode_pending(&pending(notifier.id, 60)))
        .await
        .unwrap();
    let notifications = Notifications::start(
        &engine,
        store.clone(),
        vault,
        Sender::new("uniwrt/test").unwrap(),
        NotifyConfig {
            tick_every: Duration::from_secs(60),
            gather: Duration::from_millis(20),
            retries: vec![Duration::from_mins(10)],
            queue: 8,
        },
    )
    .await;
    // Wait for the worker's first request, then stop while it is still sleeping on the reply.
    let _ = next(&mut bodies).await;
    notifications.stop().await;
    // Every request body, including the shutdown drain's chunks of the 60 pending items, has at
    // most MAX_DIGEST alerts; the 60-item backlog is sent as several bounded messages.
    let mut received = Vec::new();
    while let Ok(body) = bodies.try_recv() {
        received.push(body);
    }
    let mut all_sizes = sizes.lock().unwrap().clone();
    assert!(
        all_sizes.iter().all(|&n| n <= super::worker::MAX_DIGEST),
        "oversized digest: {all_sizes:?}"
    );
    assert_eq!(
        all_sizes.iter().copied().max(),
        Some(super::worker::MAX_DIGEST),
        "expected chunks of at most MAX_DIGEST: {all_sizes:?}"
    );
    assert!(all_sizes.iter().sum::<usize>() >= 60, "{all_sizes:?}");
    let _ = received;
    assert!(
        store
            .setting(PENDING_KEY)
            .await
            .unwrap()
            .is_none_or(|value| value.is_null()),
        "the drained pending list is cleared"
    );
    all_sizes.clear();
}

/// A store wrapper that can fail reading notifiers or clearing the persisted pending key.
#[derive(Clone)]
struct FaultyStore {
    store: Store,
    fail_notifiers: Arc<std::sync::atomic::AtomicBool>,
    fail_clears: Arc<std::sync::atomic::AtomicUsize>,
}

impl uniwrt_store::NotifierRepo for FaultyStore {
    async fn notifiers(&self) -> uniwrt_store::Result<Vec<uniwrt_model::notify::Notifier>> {
        if self
            .fail_notifiers
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(uniwrt_store::Error::VaultLocked);
        }
        self.store.notifiers().await
    }

    async fn notifier(
        &self,
        id: NotifierId,
    ) -> uniwrt_store::Result<Option<uniwrt_model::notify::Notifier>> {
        self.store.notifier(id).await
    }

    async fn create_notifier(
        &self,
        config: NotifierConfig,
    ) -> uniwrt_store::Result<uniwrt_model::notify::Notifier> {
        self.store.create_notifier(config).await
    }

    async fn update_notifier(
        &self,
        id: NotifierId,
        config: NotifierConfig,
    ) -> uniwrt_store::Result<Option<uniwrt_model::notify::Notifier>> {
        self.store.update_notifier(id, config).await
    }

    async fn delete_notifier(&self, id: NotifierId) -> uniwrt_store::Result<bool> {
        self.store.delete_notifier(id).await
    }

    async fn record_delivery(
        &self,
        id: NotifierId,
        at: Timestamp,
        error: Option<String>,
    ) -> uniwrt_store::Result<()> {
        self.store.record_delivery(id, at, error).await
    }
}

impl uniwrt_store::NodeRepo for FaultyStore {
    async fn create_node(
        &self,
        node: uniwrt_model::node::NewNode,
    ) -> uniwrt_store::Result<uniwrt_model::node::Node> {
        self.store.create_node(node).await
    }

    async fn adopt_node(
        &self,
        adoption: uniwrt_store::Adoption,
    ) -> uniwrt_store::Result<uniwrt_model::node::Node> {
        self.store.adopt_node(adoption).await
    }

    async fn replace_node(
        &self,
        id: NodeId,
        adoption: uniwrt_store::Adoption,
    ) -> uniwrt_store::Result<Option<uniwrt_model::node::Node>> {
        self.store.replace_node(id, adoption).await
    }

    async fn node(&self, id: NodeId) -> uniwrt_store::Result<Option<uniwrt_model::node::Node>> {
        self.store.node(id).await
    }

    async fn nodes(&self) -> uniwrt_store::Result<Vec<uniwrt_model::node::Node>> {
        self.store.nodes().await
    }

    async fn delete_node(&self, id: NodeId) -> uniwrt_store::Result<bool> {
        self.store.delete_node(id).await
    }

    async fn set_node_mode(
        &self,
        id: NodeId,
        mode: uniwrt_model::node::NodeMode,
    ) -> uniwrt_store::Result<Option<uniwrt_model::node::Node>> {
        self.store.set_node_mode(id, mode).await
    }

    async fn set_node_role(
        &self,
        id: NodeId,
        role: uniwrt_model::node::NodeRole,
    ) -> uniwrt_store::Result<Option<uniwrt_model::node::Node>> {
        self.store.set_node_role(id, role).await
    }
}

impl uniwrt_store::SettingsRepo for FaultyStore {
    async fn setting(&self, key: &'static str) -> uniwrt_store::Result<Option<Value>> {
        self.store.setting(key).await
    }

    async fn put_setting(&self, key: &'static str, value: Value) -> uniwrt_store::Result<()> {
        if value.is_null()
            && self
                .fail_clears
                .try_update(
                    std::sync::atomic::Ordering::SeqCst,
                    std::sync::atomic::Ordering::SeqCst,
                    |left| left.checked_sub(1),
                )
                .is_ok()
        {
            return Err(uniwrt_store::Error::VaultLocked);
        }
        self.store.put_setting(key, value).await
    }
}

impl uniwrt_store::AlertRepo for FaultyStore {
    async fn alert_rules(&self) -> uniwrt_store::Result<Vec<uniwrt_model::alerts::AlertRule>> {
        self.store.alert_rules().await
    }

    async fn alert_rule(
        &self,
        id: RuleId,
    ) -> uniwrt_store::Result<Option<uniwrt_model::alerts::AlertRule>> {
        self.store.alert_rule(id).await
    }

    async fn seed_alert_rules(
        &self,
        presets: Vec<(String, uniwrt_model::alerts::RuleSpec)>,
    ) -> uniwrt_store::Result<usize> {
        self.store.seed_alert_rules(presets).await
    }

    async fn create_alert_rule(
        &self,
        spec: uniwrt_model::alerts::RuleSpec,
    ) -> uniwrt_store::Result<uniwrt_model::alerts::AlertRule> {
        self.store.create_alert_rule(spec).await
    }

    async fn update_alert_rule(
        &self,
        id: RuleId,
        spec: uniwrt_model::alerts::RuleSpec,
    ) -> uniwrt_store::Result<Option<uniwrt_model::alerts::AlertRule>> {
        self.store.update_alert_rule(id, spec).await
    }

    async fn delete_alert_rule(&self, id: RuleId) -> uniwrt_store::Result<bool> {
        self.store.delete_alert_rule(id).await
    }

    async fn record_alerts(
        &self,
        writes: Vec<AlertWrite>,
    ) -> uniwrt_store::Result<Vec<AlertRecord>> {
        self.store.record_alerts(writes).await
    }

    async fn alerts(
        &self,
        filter: uniwrt_model::alerts::AlertFilter,
        before: Option<(Timestamp, AlertId)>,
        limit: usize,
    ) -> uniwrt_store::Result<Vec<AlertRecord>> {
        self.store.alerts(filter, before, limit).await
    }

    async fn alert(&self, id: AlertId) -> uniwrt_store::Result<Option<AlertRecord>> {
        self.store.alert(id).await
    }

    async fn alerts_to_resume(&self, since: Timestamp) -> uniwrt_store::Result<Vec<AlertRecord>> {
        self.store.alerts_to_resume(since).await
    }

    async fn acknowledge_alert(
        &self,
        id: AlertId,
        ack: uniwrt_model::alerts::Acknowledgement,
    ) -> uniwrt_store::Result<Option<AlertRecord>> {
        self.store.acknowledge_alert(id, ack).await
    }

    async fn prune_alerts(&self, before: Timestamp) -> uniwrt_store::Result<usize> {
        self.store.prune_alerts(before).await
    }

    async fn maintenance_windows(
        &self,
        after: Timestamp,
    ) -> uniwrt_store::Result<Vec<uniwrt_model::alerts::MaintenanceWindow>> {
        self.store.maintenance_windows(after).await
    }

    async fn create_maintenance_window(
        &self,
        window: uniwrt_model::alerts::NewWindow,
        created_by: Option<uniwrt_core::UserId>,
    ) -> uniwrt_store::Result<uniwrt_model::alerts::MaintenanceWindow> {
        self.store
            .create_maintenance_window(window, created_by)
            .await
    }

    async fn delete_maintenance_window(
        &self,
        id: uniwrt_core::WindowId,
    ) -> uniwrt_store::Result<bool> {
        self.store.delete_maintenance_window(id).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_startup_reload_keeps_persisted_pending_notifications() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(START));
    let store = Store::open(dir.path().join("test.db"), clock.clone())
        .await
        .unwrap();
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    let (addr, mut bodies) = webhook(&[]).await;
    let notifier = store
        .create_notifier(config(WebhookFormat::Generic))
        .await
        .unwrap();
    let mut secrets = Secrets::default();
    secrets.url = Some(format!("http://{addr}/hook"));
    vault
        .put_secret(&Secrets::vault_name(notifier.id), secrets.to_json())
        .await
        .unwrap();
    store
        .put_setting(PENDING_KEY, encode_pending(&pending(notifier.id, 2)))
        .await
        .unwrap();
    let fail_notifiers = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let repo = FaultyStore {
        store: store.clone(),
        fail_notifiers: Arc::clone(&fail_notifiers),
        fail_clears: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    };
    let engine = Engine::<crate::testing::SharedLink>::new(EngineConfig::default(), clock);
    let notifications = Notifications::start(
        &engine,
        repo,
        vault,
        Sender::new("uniwrt/test").unwrap(),
        NotifyConfig {
            tick_every: Duration::from_secs(60),
            gather: Duration::from_millis(20),
            retries: vec![Duration::from_mins(10)],
            queue: 8,
        },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let kept = store.setting(PENDING_KEY).await.unwrap().unwrap();
    assert_eq!(kept.as_array().map(Vec::len), Some(2), "{kept}");
    // Once the notifiers can be read again, a reload picks the pending list up.
    fail_notifiers.store(false, std::sync::atomic::Ordering::SeqCst);
    notifications.handle().reload().await.unwrap();
    let sent = next(&mut bodies).await;
    assert_eq!(sent["alerts"].as_array().unwrap().len(), 2);
    delivered(&store, notifier.id).await;
    let mut cleared = false;
    for _ in 0..500 {
        if store
            .setting(PENDING_KEY)
            .await
            .unwrap()
            .is_none_or(|value| value.is_null())
        {
            cleared = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(cleared, "the restored pending list is cleared");
    notifications.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_pending_key_clear_is_retried() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(START));
    let store = Store::open(dir.path().join("test.db"), clock.clone())
        .await
        .unwrap();
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    let (addr, mut bodies) = webhook(&[]).await;
    let notifier = store
        .create_notifier(config(WebhookFormat::Generic))
        .await
        .unwrap();
    let mut secrets = Secrets::default();
    secrets.url = Some(format!("http://{addr}/hook"));
    vault
        .put_secret(&Secrets::vault_name(notifier.id), secrets.to_json())
        .await
        .unwrap();
    store
        .put_setting(PENDING_KEY, encode_pending(&pending(notifier.id, 1)))
        .await
        .unwrap();
    let fail_clears = Arc::new(std::sync::atomic::AtomicUsize::new(1));
    let repo = FaultyStore {
        store: store.clone(),
        fail_notifiers: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fail_clears: Arc::clone(&fail_clears),
    };
    let engine = Engine::<crate::testing::SharedLink>::new(EngineConfig::default(), clock);
    let notifications = Notifications::start(
        &engine,
        repo,
        vault,
        Sender::new("uniwrt/test").unwrap(),
        NotifyConfig {
            tick_every: Duration::from_secs(60),
            gather: Duration::from_millis(20),
            retries: vec![Duration::from_mins(10)],
            queue: 8,
        },
    )
    .await;
    let sent = next(&mut bodies).await;
    assert_eq!(sent["alerts"][0]["id"], 1);
    let mut cleared = false;
    for _ in 0..500 {
        if store
            .setting(PENDING_KEY)
            .await
            .unwrap()
            .is_none_or(|value| value.is_null())
        {
            cleared = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(cleared, "the failed clear was retried until it succeeded");
    assert_eq!(fail_clears.load(std::sync::atomic::Ordering::SeqCst), 0);
    notifications.stop().await;
}
