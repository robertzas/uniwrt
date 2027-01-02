//! The `dashboard` topic over a real book: a server-computed summary, then only what changed.

use std::sync::Arc;

use serde_json::Value;
use uniwrt_clients::Changes;
use uniwrt_core::Timestamp;
use uniwrt_engine::Event;
use uniwrt_model::{facts::NodeFacts, node::NodeRole, status::NodeState};
use uniwrt_topo::Member;

use super::{FakeFleet, harness};

/// The gateway's facts collected at `secs`, built and taken into the fleet's book.
fn collect(fleet: &FakeFleet, secs: i64) -> Changes {
    let mut facts: NodeFacts =
        serde_json::from_str(include_str!("../../../model/fixtures/facts/gateway.json")).unwrap();
    facts.collected_at = Timestamp::from_unix_secs(secs);
    let members = [Member {
        id: uniwrt_core::NodeId::new(1),
        role: NodeRole::Gateway,
        mac: "02:00:00:00:00:01".parse().unwrap(),
        state: NodeState::Online,
        facts: Some(&facts),
    }];
    let topology = uniwrt_topo::build(&members, None);
    fleet.book().update(&topology, &members)
}

#[tokio::test]
async fn the_dashboard_topic_sends_a_summary_and_only_changes() {
    let mut h = harness().await;
    let first = collect(&h.fleet, 1_000);
    let snapshot = h.set(&["dashboard"]).await;
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot[0]["type"], "dashboard_snapshot");
    assert_eq!(snapshot[0]["topic"], "dashboard");
    assert!(snapshot[0]["summary"]["clients"]["online"].is_number());
    assert!(snapshot[0]["summary"]["clients"]["wifi"].is_number());
    assert!(snapshot[0]["summary"]["top_clients"].is_array());
    assert!(snapshot[0]["summary"]["experience"]["spread"].is_object());
    assert!(snapshot[0]["names"].is_array());
    assert_eq!(h.flush(), Vec::<Value>::new());

    // Another build changes only the timestamp and views' last_seen: nothing to send.
    let second = collect(&h.fleet, 1_010);
    assert!(!second.clients.is_empty(), "the views changed");
    h.apply(Event::Clients {
        changes: Arc::new(second),
    })
    .await;
    assert_eq!(h.flush(), Vec::<Value>::new());

    // Renaming a client changes the names, not the summary (it is not one of the top clients).
    let mac = first.clients[0].mac;
    let changes = h
        .fleet
        .book()
        .rename(mac, Some("Phone".into()))
        .expect("a known client")
        .1;
    h.apply(Event::Clients {
        changes: Arc::new(changes),
    })
    .await;
    let delta = h.flush();
    assert_eq!(delta.len(), 1);
    assert_eq!(delta[0]["type"], "dashboard_delta");
    assert!(delta[0].get("summary").is_none());
    let names = delta[0]["names"].as_array().unwrap();
    assert!(
        names
            .iter()
            .any(|entry| entry["mac"] == mac.to_string() && entry["name"] == "Phone")
    );
    assert_eq!(h.flush(), Vec::<Value>::new());
}
