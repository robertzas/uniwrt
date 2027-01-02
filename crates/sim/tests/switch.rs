//! The simulated agent's channel switch (D-113): hostapd's `switch_chan` over the `ubus` op
//! moves the access point's radio, which the `radios` set then reports, with its restart
//! pending (netifd holds the old channel) until `wifi reload` restarts it.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use serde_json::{Value, json};
use uniwrt_core::SystemClock;
use uniwrt_model::{
    facts::{NodeFacts, RadioFacts},
    wifi::Band,
};
use uniwrt_node::{
    ExecRequest, NodeLink as _,
    proto::ops::{Collect, Set, Ubus},
    txn::{self, Footprint, TxnId},
};
use uniwrt_sim::{SimConfig, SimFleet, SimLink};

const WAIT: Duration = Duration::from_secs(5);

async fn radio(link: &SimLink, band: Band) -> RadioFacts {
    let sets = Collect {
        sets: vec![Set::Radios],
    };
    let collected = link.request(&sets, WAIT).await.unwrap();
    let mut facts = NodeFacts::default();
    uniwrt_node::facts::apply(&collected, &mut facts);
    facts.radios.into_iter().find(|r| r.band == band).unwrap()
}

async fn saved_channel(link: &SimLink, name: &str) -> String {
    let sets = Collect {
        sets: vec![Set::Radios],
    };
    let collected = link.request(&sets, WAIT).await.unwrap();
    let raw: Value = serde_json::from_str(collected.sets[&Set::Radios].get()).unwrap();
    raw["wireless"][name]["saved"]["channel"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn apply(link: &SimLink, id: &str, files: &[(&str, &str)]) {
    let _ = link.exec(Footprint::get().install().request).await.unwrap();
    let id = TxnId::new(id).unwrap();
    let stage = txn::stage(&id, []).unwrap();
    link.exec(stage.request).await.unwrap();
    for (package, text) in files {
        let put = txn::put(&id, package, (*text).to_owned()).unwrap();
        link.exec(put.request).await.unwrap();
    }
    link.exec(txn::check(&id).request).await.unwrap();
    link.exec(txn::apply(&id, Duration::from_secs(120)).request)
        .await
        .unwrap();
    link.exec(txn::confirm(&id).request).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_switch_moves_the_radio() {
    let fleet = SimFleet::spawn(&SimConfig::default(), &SystemClock);
    let ap = fleet.link(1).unwrap();
    let mut call = Ubus::new("hostapd.phy0-ap0", "switch_chan");
    let Value::Object(data) = json!({"freq": 2462, "bandwidth": 20}) else {
        unreachable!()
    };
    call.data = data;
    assert!(!radio(&ap, Band::G2).await.restart_pending);
    ap.request(&call, WAIT).await.unwrap();
    let moved = radio(&ap, Band::G2).await;
    assert_eq!((moved.channel, moved.frequency_mhz), (Some(11), Some(2462)));
    assert!(moved.restart_pending, "netifd holds the old channel");
    assert!(!radio(&ap, Band::G5).await.restart_pending);

    ap.exec(ExecRequest::new(["wifi", "reload"])).await.unwrap();
    let restarted = radio(&ap, Band::G2).await;
    assert_eq!(restarted.channel, Some(11));
    assert!(!restarted.restart_pending);

    call.path = "hostapd.phy7-ap0".to_owned();
    assert!(ap.request(&call, WAIT).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_switch_is_refused_without_an_enabled_access_point() {
    let fleet = SimFleet::spawn(&SimConfig::default(), &SystemClock);
    let ap = fleet.link(1).unwrap();
    let wireless = "
config wifi-device 'radio0'
	option type 'mac80211'
	option path 'platform/soc/18000000.wifi'
	option band '2g'
	option channel '11'
	option htmode 'HT40'
config wifi-device 'radio1'
	option type 'mac80211'
	option path 'platform/soc/18000000.wifi+1'
	option band '5g'
	option channel '36'
	option htmode 'HE80'
	option disabled '1'
config wifi-iface 'home_2g'
	option device 'radio0'
	option network 'lan'
	option mode 'ap'
	option ssid 'uniwrt-demo'
config wifi-iface 'mesh'
	option device 'radio1'
	option network 'batmesh'
	option mode 'mesh'
	option mesh_id 'uniwrt-demo-mesh'
";
    apply(&ap, "disable-radio1", &[("wireless", wireless)]).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let mut call = Ubus::new("hostapd.phy1-ap0", "switch_chan");
    let Value::Object(data) = json!({"freq": 5745, "bandwidth": 20}) else {
        unreachable!()
    };
    call.data = data;
    assert!(ap.request(&call, WAIT).await.is_err());
    assert_eq!(saved_channel(&ap, "radio1").await, "36");

    // An enabled radio with only a mesh interface has no hostapd AP to switch either.
    let mesh_only = wireless.replace(
        "option channel '36'\n\toption htmode 'HE80'\n\toption disabled '1'",
        "option channel '36'\n\toption htmode 'HE80'",
    );
    apply(&ap, "mesh-only-radio1", &[("wireless", &mesh_only)]).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let five = radio(&ap, Band::G5).await;
    assert!(!five.disabled && five.up);
    assert!(ap.request(&call, WAIT).await.is_err());
    assert_eq!(radio(&ap, Band::G5).await.channel, Some(36));
    assert_eq!(saved_channel(&ap, "radio1").await, "36");
}
