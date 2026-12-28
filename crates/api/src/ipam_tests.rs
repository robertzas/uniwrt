//! The address plan's suggestions against a new site: the default LAN 10.0.0.0/24 in the
//! space 10.0.0.0/16.

use axum::http::{Method, StatusCode};
use serde_json::Value;
use uniwrt_core::NodeId;
use uniwrt_model::site::{
    gateway::BackupProto,
    lines::{ApLine, Uplink},
    revision::{NewRevision, RevisionKind},
};
use uniwrt_store::RevisionRepo as _;

use crate::testing::{Demo, json, request};

async fn get(demo: &Demo, uri: &str) -> (StatusCode, Value) {
    let res = demo
        .send(request(Method::GET, uri, None, Some(&demo.cookie)))
        .await;
    let status = res.status();
    (status, json(res).await)
}

#[tokio::test]
async fn a_new_network_gets_the_slash_24_of_its_vlan() {
    let demo = Demo::start().await;
    let (status, network) = get(&demo, "/v1/ipam/network?purpose=iot").await;
    assert_eq!(status, StatusCode::OK, "{network}");
    assert_eq!(network["id"], "iot");
    assert_eq!(network["vlan"], 30);
    assert_eq!(network["ipv4"]["address"], "10.0.30.1/24");
    assert_eq!(network["ipv4"]["dhcp"]["start"], "10.0.30.100");
    let (_, guest) = get(&demo, "/v1/ipam/network?purpose=guest&vlan=77").await;
    assert_eq!(guest["ipv4"]["address"], "10.0.77.1/24");
    assert_eq!(guest["isolation"], true);
    for (uri, status) in [
        ("/v1/ipam/network?purpose=default", StatusCode::BAD_REQUEST),
        (
            "/v1/ipam/network?purpose=iot&vlan=0",
            StatusCode::BAD_REQUEST,
        ),
        ("/v1/ipam/network?purpose=lab", StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(get(&demo, uri).await.0, status, "{uri}");
    }
}

#[tokio::test]
async fn fix_ip_keeps_the_current_address() {
    let demo = Demo::start().await;
    let (status, found) = get(&demo, "/v1/ipam/reservation?ip=10.0.0.150").await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found["network"], "lan");
    assert_eq!(found["ip"], "10.0.0.150");
    assert_eq!(found["existing"], false);
    // The gateway's own address can't be reserved: the first of .32–.99 instead.
    let (_, found) = get(
        &demo,
        "/v1/ipam/reservation?ip=10.0.0.1&mac=02:00:00:00:00:99",
    )
    .await;
    assert_eq!(found["ip"], "10.0.0.32");
    let (status, _) = get(&demo, "/v1/ipam/reservation?ip=172.16.0.5").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn explicit_vlans_used_by_the_wan_backhaul_or_a_line_are_refused() {
    let demo = Demo::start().await;
    let head = demo.store.head_revision().await.unwrap().unwrap();
    let mut config = head.config;
    config.wan.vlan = Some(30);
    config.mesh.wired_vlan = 77;
    config.wan.lines = vec![ApLine {
        id: 1,
        node: NodeId::new(1),
        vlan: 88,
        uplink: Uplink::Usb {
            device: "usb0".to_owned(),
        },
        proto: BackupProto::Dhcp,
    }];
    let revision = NewRevision {
        base: Some(head.meta.id),
        kind: RevisionKind::Edit,
        restored_from: None,
        author_id: None,
        author: None,
        message: "WAN, lines and backhaul".to_owned(),
        config,
    };
    demo.store
        .commit_revision(revision, Vec::new())
        .await
        .unwrap();
    for vlan in [30, 77, 88] {
        let (status, body) = get(
            &demo,
            &format!("/v1/ipam/network?purpose=guest&vlan={vlan}"),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
    }
    // The usual IoT VLAN 30 is the WAN's now: the suggestion takes the next free one.
    let (status, iot) = get(&demo, "/v1/ipam/network?purpose=iot").await;
    assert_eq!(status, StatusCode::OK, "{iot}");
    assert_eq!(iot["vlan"], 31);
    assert_eq!(iot["ipv4"]["address"], "10.0.31.1/24");
}
