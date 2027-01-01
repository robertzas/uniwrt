//! The sets `radios` (netifd's wireless status, nl80211 interfaces and surveys), `stations`
//! (nl80211 station dumps and hostapd's clients) and `phys` (a two-band MT7986, from the hwsim
//! capture's wiphys).

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

use serde_json::{Map, Value, json};

use crate::world::{
    Assoc, Client, World,
    catalog::Standard,
    radio::{Band, Rate},
};

use super::config::AccessPoints;

/// The SSID every access point broadcasts.
pub const SSID: &str = "uniwrt-demo";
/// The 802.11s mesh the nodes join on 5 GHz.
pub const MESH_ID: &str = "uniwrt-demo-mesh";
/// The SoC's Wi-Fi device; its second phy is `+1`.
pub(super) const WIFI_PATH: &str = "platform/soc/18000000.wifi";

static PHYS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../data/phys.json")).unwrap_or(Value::Null)
});

pub(super) fn phys() -> Value {
    PHYS.clone()
}

/// The access points of radio `index` as `(section, ifname, ssid)`: those `aps` (the node's
/// `wireless`) puts on it, or the demo's one while `wireless` has no `wifi-iface` section at
/// all. The first is `phy<index>-ap0`, where the clients are.
pub(crate) fn ap_ifaces(
    aps: &AccessPoints,
    index: usize,
    band: Band,
) -> Vec<(String, String, String)> {
    if !aps.any_iface {
        return vec![(
            format!("default_radio{index}"),
            band.ap_iface().to_owned(),
            SSID.to_owned(),
        )];
    }
    let device = format!("radio{index}");
    aps.list
        .iter()
        .filter(|(_, on, _)| *on == device)
        .enumerate()
        .map(|(k, (section, _, ssid))| (section.clone(), band.ap_iface_at(k), ssid.clone()))
        .collect()
}

/// The BSSID of a radio's `k`th access point: further BSSes take locally administered
/// addresses after the first's.
pub(crate) fn bss_mac(node: &crate::world::Node, band: Band, k: usize) -> uniwrt_core::MacAddr {
    let mut mac = node.bssid(band).octets();
    if k > 0 {
        mac[0] |= 0x02;
        mac[5] = mac[5].wrapping_add(k as u8);
    }
    uniwrt_core::MacAddr::new(mac)
}

/// The access points up on node `n`, as `(ifname, ssid, bssid, band, channel)`.
pub(crate) fn bsses(
    world: &World,
    n: usize,
    aps: &AccessPoints,
    off: &BTreeSet<String>,
) -> Vec<(String, String, uniwrt_core::MacAddr, Band, u8)> {
    let node = &world.nodes[n];
    let mut out = Vec::new();
    for radio in &node.radios {
        if radio.disabled {
            continue;
        }
        let mine = ap_ifaces(aps, radio.band.index(), radio.band);
        for (k, (_, ifname, ssid)) in mine.into_iter().enumerate() {
            if !off.contains(&ifname) {
                let mac = bss_mac(node, radio.band, k);
                out.push((ifname, ssid, mac, radio.band, radio.channel));
            }
        }
    }
    out
}

/// The radios and their interfaces: `aps` are the access points the node's `wireless` sets up
/// ([`ap_ifaces`]); those in `off` are down (netifd lists them, nl80211 doesn't).
#[expect(
    clippy::too_many_lines,
    reason = "one radios answer building every radio, interface and survey"
)]
pub(super) fn radios(
    world: &World,
    n: usize,
    aps: &AccessPoints,
    off: &BTreeSet<String>,
    netifd: &BTreeMap<usize, u8>,
) -> Value {
    let node = &world.nodes[n];
    let mut wireless = Map::new();
    let mut nl = Vec::new();
    let mut surveys = Map::new();
    for radio in &node.radios {
        let band = radio.band;
        let index = band.index();
        let freq = band.freq(radio.channel);
        let htmode = format!("HE{}", radio.width_mhz);
        let path = if index == 0 {
            WIFI_PATH.to_owned()
        } else {
            format!("{WIFI_PATH}+{index}")
        };
        let mine = ap_ifaces(aps, index, band);
        let mut ifaces: Vec<Value> = mine
            .iter()
            .map(|(section, ifname, ssid)| {
                json!({
                    "section": section,
                    "ifname": ifname,
                    "config": {"mode": "ap", "ssid": ssid, "encryption": "sae-mixed", "network": ["lan"], "ieee80211r": true},
                })
            })
            .collect();
        let width = match radio.width_mhz {
            40 => 2,
            80 => 3,
            160 => 4,
            320 => 13,
            _ => 1,
        };
        let center_freq = band.center_freq_for(radio.channel, radio.width_mhz);
        let nl_iface = |ifname: &str, iftype: u32, mac: String, ssid: Option<&str>| {
            let mut iface = json!({
                "ifname": ifname,
                "wiphy": index,
                "iftype": iftype,
                "mac": mac,
                "wiphy_freq": freq,
                "channel_width": width,
                "center_freq1": center_freq,
                "wiphy_tx_power_level": u32::from(radio.txpower) * 100,
            });
            if let Some(ssid) = ssid {
                iface["ssid"] = json!(ssid);
            }
            iface
        };
        if !radio.disabled {
            for (k, (_, ifname, ssid)) in mine.iter().enumerate() {
                if off.contains(ifname) {
                    continue;
                }
                let mac = bss_mac(node, band, k).to_string();
                nl.push(nl_iface(ifname, 3, mac, Some(ssid)));
            }
            if node.mesh_radio == Some(index) {
                let ifname = format!("phy{index}-mesh0");
                let section = node
                    .mesh_section
                    .clone()
                    .unwrap_or_else(|| format!("mesh_radio{index}"));
                let mesh_id = node.mesh_id.clone().unwrap_or_else(|| MESH_ID.to_owned());
                let network = node
                    .mesh_network
                    .clone()
                    .unwrap_or_else(|| "batmesh".to_owned());
                ifaces.push(json!({
                    "section": section,
                    "ifname": ifname,
                    "config": {"mode": "mesh", "mesh_id": mesh_id, "encryption": "sae", "network": [network]},
                }));
                nl.push(nl_iface(&ifname, 7, node.mesh_mac().to_string(), None));
            }
            // The survey's counters run since the radio came up; only the ratio matters.
            let time = ((world.now_ms() - node.booted_ms) / 1000).max(1) as u64 * 1000;
            let busy = (time as f64 * radio.busy / 100.0) as u64;
            surveys.insert(
                format!("phy{index}"),
                json!({
                    "frequency": freq,
                    "noise": radio.noise.round() as i64,
                    "time": time,
                    "busy": busy,
                    "busy_percent": (radio.busy * 10.0).round() / 10.0,
                }),
            );
        }
        wireless.insert(
            format!("radio{index}"),
            json!({
                "up": !radio.disabled,
                "pending": false,
                "disabled": radio.disabled,
                "config": {"band": band.uci(), "channel": netifd.get(&index).unwrap_or(&radio.channel).to_string(), "htmode": htmode, "country": "US", "path": path},
                "saved": {"channel": radio.channel.to_string(), "htmode": htmode},
                "interfaces": ifaces,
            }),
        );
    }
    json!({
        "wireless": wireless,
        "phys": [
            {"name": "phy0", "index": 0, "device": format!("/sys/devices/{WIFI_PATH}")},
            {"name": "phy1", "index": 1, "device": format!("/sys/devices/{WIFI_PATH}")},
        ],
        "interfaces": nl,
        "surveys": surveys,
    })
}

/// The stations of node `n`'s interfaces; a disabled radio, a radio without an access point or
/// a BSS in `off` has none. `aps` are the access points the node's `wireless` sets up.
pub(super) fn stations(
    world: &World,
    n: usize,
    aps: &AccessPoints,
    off: &BTreeSet<String>,
) -> Value {
    let now_ms = world.now_ms();
    let node = &world.nodes[n];
    let mesh_ifname = node.mesh_ifname();
    let mut stations: Map<String, Value> = Map::new();
    let mut clients: Map<String, Value> = Map::new();
    for radio in node.radios.iter().filter(|radio| !radio.disabled) {
        for (_, ifname, _) in ap_ifaces(aps, radio.band.index(), radio.band) {
            if off.contains(&ifname) {
                continue;
            }
            stations.insert(ifname.clone(), json!([]));
            clients.insert(ifname, json!({}));
        }
    }
    if let Some(ifname) = &mesh_ifname {
        stations.insert(ifname.clone(), json!([]));
    }
    for (client, assoc) in world.stations(n) {
        let iface = assoc.band.ap_iface();
        if off.contains(iface) {
            continue;
        }
        if let Some(Value::Array(list)) = stations.get_mut(iface) {
            list.push(station(client, assoc, now_ms));
        }
        if let Some(Value::Object(map)) = clients.get_mut(iface) {
            map.insert(client.mac.to_string(), hostapd_client(client));
        }
    }
    if let Some(ifname) = mesh_ifname
        && let Some(Value::Array(list)) = stations.get_mut(&ifname)
    {
        list.extend(mesh_peers(world, n));
    }
    json!({"stations": stations, "clients": clients})
}

fn station(client: &Client, assoc: &Assoc, now_ms: i64) -> Value {
    let signal = assoc.signal.round() as i64;
    let c = assoc.counters;
    json!({
        "mac": client.mac.to_string(),
        "info": {
            "inactive_time": assoc.inactive_ms,
            "connected_time": ((now_ms - assoc.since_ms) / 1000).max(0),
            "signal": signal,
            "signal_avg": signal + 1,
            "rx_bitrate": bitrate(assoc.rx_rate),
            "tx_bitrate": bitrate(assoc.tx_rate),
            "rx_bytes": c.rx_bytes & 0xffff_ffff,
            "tx_bytes": c.tx_bytes & 0xffff_ffff,
            "rx_bytes64": c.rx_bytes,
            "tx_bytes64": c.tx_bytes,
            "rx_packets": c.rx_packets,
            "tx_packets": c.tx_packets,
            "tx_retries": assoc.retries,
            "tx_failed": assoc.failed,
            "expected_throughput": assoc.tx_rate.expected_kbps(),
            "sta_flags": [254, 190],
            "rx_duration": c.rx_bytes / 40,
            "tx_duration": c.tx_bytes / 40,
        },
    })
}

fn bitrate(rate: Rate) -> Value {
    let mut value =
        json!({"bitrate": rate.bitrate.min(u32::from(u16::MAX)), "bitrate32": rate.bitrate});
    match rate.standard {
        Standard::He => {
            value["he_mcs"] = json!(rate.mcs);
            value["he_nss"] = json!(rate.streams);
            value["he_gi"] = json!(0);
        }
        Standard::Vht => {
            value["vht_mcs"] = json!(rate.mcs);
            value["vht_nss"] = json!(rate.streams);
        }
        Standard::Ht => value["mcs"] = json!(rate.mcs + 8 * (rate.streams - 1)),
    }
    match rate.width_mhz {
        320 => value["width_320"] = json!(true),
        160 => value["width_160"] = json!(true),
        80 => value["width_80"] = json!(true),
        40 => value["width_40"] = json!(true),
        _ => {}
    }
    value
}

fn hostapd_client(client: &Client) -> Value {
    let spec = client.spec;
    json!({
        "authorized": true,
        "wmm": true,
        "ht": true,
        "vht": spec.standard != Standard::Ht && spec.five_ghz,
        "he": spec.standard == Standard::He,
        "mfp": spec.sae,
        // Beacon reports (11k) and BSS transition (11v) come with the phones and laptops.
        "rrm": if spec.ft || spec.sae { json!([115, 0, 0, 0, 0]) } else { json!([0, 0, 0, 0, 0]) },
        "extended_capabilities": if spec.sae { json!([4, 0, 8, 2, 1, 64, 0, 64]) } else { json!([4, 0, 0, 0]) },
    })
}

/// The 802.11s peers the mesh interface has a link with.
fn mesh_peers(world: &World, n: usize) -> Vec<Value> {
    let node = &world.nodes[n];
    let Some(radio_index) = node.mesh_radio else {
        return Vec::new();
    };
    let radio = &node.radios[radio_index];
    if !node.on_air() || radio.disabled {
        return Vec::new();
    }
    let channel = radio.channel;
    let width = radio.width_mhz;
    let mesh_id = node.mesh_id.as_deref();
    let uptime_s = (world.now_ms() - node.booted_ms) / 1000;
    (0..world.nodes.len())
        .filter(|&peer| {
            let other = &world.nodes[peer];
            peer != n
                && mesh_id.is_some()
                && other.mesh_id.as_deref() == mesh_id
                && other.on_air()
                && other.mesh_radio == Some(radio_index)
                && !other.radios[radio_index].disabled
                && other.radios[radio_index].channel == channel
                && other.radios[radio_index].width_mhz == width
        })
        .filter_map(|peer| {
            let signal = world.mesh_signal(n, peer);
            if signal < -88.0 {
                return None;
            }
            let noise = radio.noise;
            let rate = Rate::for_snr(signal - noise, Standard::He, 2, width);
            let peer_up_s = (world.now_ms() - world.nodes[peer].booted_ms) / 1000;
            let mesh = radio.mesh;
            let share = world.nodes.len().max(2) as u64 - 1;
            Some(json!({
                "mac": world.nodes[peer].mesh_mac().to_string(),
                "info": {
                    "inactive_time": 10 + (world.now_s % 90),
                    "connected_time": uptime_s.min(peer_up_s).max(0),
                    "signal": signal.round() as i64,
                    "signal_avg": signal.round() as i64,
                    "rx_bitrate": bitrate(rate),
                    "tx_bitrate": bitrate(rate),
                    "rx_bytes64": mesh.rx_bytes / share,
                    "tx_bytes64": mesh.tx_bytes / share,
                    "rx_packets": mesh.rx_packets / share,
                    "tx_packets": mesh.tx_packets / share,
                    "tx_retries": mesh.tx_packets / share / 40,
                    "tx_failed": 0,
                    "expected_throughput": rate.expected_kbps(),
                    "sta_flags": [254, 186],
                    "plink_state": 4,
                },
            }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitrate_reports_every_width() {
        for (width, flag) in [
            (40, "width_40"),
            (80, "width_80"),
            (160, "width_160"),
            (320, "width_320"),
        ] {
            let value = bitrate(Rate::for_snr(50.0, Standard::He, 2, width));
            assert_eq!(value[flag], json!(true), "{width}: {value}");
        }
    }
}
