//! Building the world from a [`SimConfig`]: the gateway and the access points at their places,
//! then the clients dealt from the deck, settled where they would be after a while.

use std::{
    collections::BTreeMap,
    net::{Ipv4Addr, Ipv6Addr},
};

use uniwrt_core::MacAddr;

use super::{
    Client, Counters, Logd, Node, Radio, World,
    cables::{Cable, Wiring},
    catalog::{
        AP_CABLE, AP_MODEL, DECK, GATEWAY_BACKHAUL_PORT, GATEWAY_MODEL, KINDS, KindSpec, NODE_OUI,
        NODE_PLACES, RELEASES, SPOTS, kind_spec,
    },
    radio::Band,
};
use crate::{SimConfig, rng::Rng};

const DAY_MS: f64 = 86_400_000.0;

pub(super) fn build(config: &SimConfig, epoch_ms: i64) -> World {
    let mut rng = Rng::new(config.seed);
    let base = 100.max(config.access_points + 2);
    let wide = base + config.clients > 254;
    let mut nodes: Vec<_> = (0..=config.access_points)
        .map(|index| node(&mut rng, index, config, epoch_ms, wide))
        .collect();
    let cables: Vec<_> = (config.access_points >= 2)
        .then_some(Cable { ends: AP_CABLE })
        .into_iter()
        .collect();
    let mut dealt = [0_usize; KINDS.len()];
    let mut clients = Vec::with_capacity(config.clients);
    for index in 0..config.clients {
        let spec = kind_spec(DECK[index % DECK.len()]);
        let kind = KINDS
            .iter()
            .position(|other| other.kind == spec.kind)
            .unwrap_or(0);
        let nth = dealt[kind];
        dealt[kind] += 1;
        let ip = lan_ip(base + index, wide, config.factory);
        clients.push(client(&mut rng, &nodes, &cables, spec, nth, ip, epoch_ms));
    }
    let bench = config.bench.then(|| {
        let node = nodes.len();
        nodes.push(bench(config, node, epoch_ms, wide));
        for client in &mut clients {
            client.fading.push([0.0; 2]);
        }
        super::Bench {
            node,
            lent: None,
            dhcp: false,
            leased: false,
        }
    });
    let reboot_mean = config.reboot_every.map(|every| every.as_secs_f64());
    let next_reboot = reboot_mean.map_or(u64::MAX, |mean| {
        super::WARMUP_S + 120 + rng.exp(mean) as u64
    });
    let mut world = World {
        rng,
        epoch_ms,
        now_s: 0,
        nodes,
        cables,
        clients,
        wide,
        reboot_mean,
        next_reboot,
        pending: Vec::new(),
        bench,
        queries: super::queries::Queries::new(config.seed),
    };
    world.settle();
    world
}

/// A factory-default OpenWrt's LAN address.
pub(crate) const FACTORY_LAN: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 1);

/// The bench device ([`super::bench`]), node `index`: a factory-default access point on the
/// bench beside the gateway, drawn from a generator of its own, plugged in once the world runs.
fn bench(config: &SimConfig, index: usize, epoch_ms: i64, wide: bool) -> Node {
    let mut rng = Rng::new(config.seed ^ 0x0062_656e_6368);
    let mut node = node(&mut rng, index, config, epoch_ms, wide);
    "OpenWrt".clone_into(&mut node.name);
    node.release = &RELEASES[0];
    node.ip = FACTORY_LAN;
    node.pos = (NODE_PLACES[0].1.0 + 0.5, NODE_PLACES[0].1.1 + 0.5);
    node.wired = false;
    node.bench = true;
    node.down_until = Some(super::WARMUP_S + super::bench::PLUG_S);
    node
}

/// A host of the LAN: 10.0.0.0/24 while the fleet fits, else 10.0.0.0/16, the subnets of the
/// site's defaults, which leave 192.168.1.0/24 to factory-default devices and the adoption
/// port (D-108). A factory-default gateway's LAN is OpenWrt's own, 192.168.1.0/24.
pub(crate) fn lan_ip(host: usize, wide: bool, factory: bool) -> Ipv4Addr {
    let (a, b) = if factory { (192, 168) } else { (10, 0) };
    if wide {
        Ipv4Addr::new(a, b, (host / 256) as u8, (host % 256) as u8)
    } else {
        Ipv4Addr::new(a, b, u8::from(factory), host as u8)
    }
}

fn node(rng: &mut Rng, index: usize, config: &SimConfig, epoch_ms: i64, wide: bool) -> Node {
    let gateway = index == 0;
    let (name, pos) = NODE_PLACES.get(index).map_or_else(
        || {
            let extra = index - NODE_PLACES.len();
            (
                format!("ap-{index}"),
                (
                    6.0 + 9.0 * (extra % 3) as f64,
                    24.0 + 9.0 * (extra / 3) as f64,
                ),
            )
        },
        |(name, pos)| ((*name).to_owned(), *pos),
    );
    let model = if gateway { &GATEWAY_MODEL } else { &AP_MODEL };
    // The last access point still runs the older release, as in a fleet mid-upgrade.
    let release = &RELEASES[usize::from(index > 0 && index == config.access_points)];
    let mac = MacAddr::new([
        NODE_OUI[0],
        NODE_OUI[1],
        NODE_OUI[2],
        (index >> 8) as u8,
        index as u8,
        0x10,
    ]);
    let uptime_days = if gateway {
        rng.range(12.0, 40.0)
    } else {
        rng.range(1.0, 20.0)
    };
    let booted_ms = epoch_ms - (uptime_days * DAY_MS) as i64;
    let uptime_s = uptime_days * 86_400.0;
    let mut ports = BTreeMap::new();
    for port in model.lan_ports {
        ports.insert((*port).to_owned(), Counters::default());
    }
    ports.insert(model.wan_port.to_owned(), Counters::default());
    if gateway {
        ports.insert(GATEWAY_BACKHAUL_PORT.to_owned(), Counters::default());
        // What the uplink carried before the simulation started: about 3 Mbit/s down.
        let mut wan = Counters::default();
        wan.add(
            (uptime_s * rng.range(300e3, 450e3)) as u64,
            (uptime_s * rng.range(30e3, 60e3)) as u64,
        );
        ports.insert(model.wan_port.to_owned(), wan);
    }
    let radio = |band: Band, channel: u8, txpower: u8, noise: f64| Radio {
        band,
        channel,
        width_mhz: band.width_mhz(),
        htmode: format!("HE{}", band.width_mhz()),
        disabled: false,
        aps: vec![crate::render::wifi::SSID.to_owned()],
        txpower,
        noise,
        busy: 5.0,
        ap: Counters::default(),
        mesh: Counters::default(),
    };
    Node {
        name: if gateway && config.factory {
            "OpenWrt".to_owned()
        } else {
            name
        },
        gateway,
        model,
        release,
        mac,
        ip: lan_ip(1 + index, wide, config.factory),
        pos,
        wired: index <= 1 && config.access_points > 0,
        radios: [
            radio(Band::G2, [1, 6, 11][index % 3], 20, -90.0),
            radio(Band::G5, 36, 23, -95.0),
        ],
        booted_ms,
        leds_off_boot: None,
        tailscale: crate::render::tailscale::Daemon::default(),
        down_until: None,
        lease_ms: epoch_ms - rng.range(0.0, DAY_MS / 4.0) as i64,
        load: if gateway { 0.25 } else { 0.1 },
        cpu: if gateway { 6.0 } else { 3.0 },
        memory_used: if gateway { 0.24 } else { 0.36 },
        temp: if gateway { 54.0 } else { 47.0 },
        ports,
        logd: Logd::starting_at(500 + rng.below(4000)),
        banned: BTreeMap::new(),
        steers: false,
        wiring: Wiring::default(),
        mesh_radio: Some(1),
        mesh_section: Some("mesh_radio1".to_owned()),
        mesh_id: Some(crate::render::wifi::MESH_ID.to_owned()),
        mesh_network: Some("batmesh".to_owned()),
        routing_algo: "BATMAN_IV".to_owned(),
        gw_mode: if gateway { "server" } else { "client" }.to_owned(),
        bat0: true,
        bench: false,
    }
}

fn client(
    rng: &mut Rng,
    nodes: &[Node],
    cables: &[Cable],
    spec: &'static KindSpec,
    nth: usize,
    ip: Ipv4Addr,
    epoch_ms: i64,
) -> Client {
    let mut octets = [0; 6];
    match spec.oui {
        Some(oui) => octets[..3].copy_from_slice(&oui),
        // Randomized: locally administered, unicast.
        None => octets[..3].copy_from_slice(&[(rng.byte() | 0x02) & 0xfe, rng.byte(), rng.byte()]),
    }
    for octet in &mut octets[3..] {
        *octet = rng.byte();
    }
    let hostname = match spec.hostnames {
        [] => None,
        names => Some(names.get(nth).map_or_else(
            || format!("{}-{}", names[nth % names.len()], nth / names.len() + 1),
            |name| (*name).to_owned(),
        )),
    };
    let spot = SPOTS[spec.spots[nth % spec.spots.len()]];
    let pos = (spot.0 + rng.range(-1.5, 1.5), spot.1 + rng.range(-1.5, 1.5));
    // On the nearest node with a LAN port free of cables.
    let port = spec.wired.then(|| {
        let free = |n: usize| -> Vec<&'static str> {
            let on_cable = |port: &str| cables.iter().any(|c| c.ends.contains(&(n, port)));
            let ports = nodes[n].model.lan_ports.iter().copied();
            ports.filter(|port| !on_cable(port)).collect()
        };
        let mut near: Vec<usize> = (0..nodes.len()).collect();
        near.sort_by(|&a, &b| {
            super::distance(nodes[a].pos, pos).total_cmp(&super::distance(nodes[b].pos, pos))
        });
        near.into_iter()
            .find_map(|n| {
                let ports = free(n);
                (!ports.is_empty()).then(|| (n, ports[nth % ports.len()]))
            })
            .unwrap_or((0, nodes[0].model.lan_ports[0]))
    });
    let [_, _, high, low] = ip.octets();
    Client {
        mac: MacAddr::new(octets),
        hostname,
        spec,
        ip,
        ip6: spec.ipv6.then(|| {
            Ipv6Addr::new(
                0x2001,
                0xdb8,
                0x4a,
                0x100,
                0,
                0,
                0,
                u16::from_be_bytes([high, low]),
            )
        }),
        pos,
        target: None,
        next_move: spec.moves.map_or(u64::MAX, |mean| rng.exp(mean) as u64),
        away_until: None,
        next_leave: if spec.leaves {
            rng.exp(5_400.0) as u64
        } else {
            u64::MAX
        },
        fading: nodes
            .iter()
            .map(|_| [rng.normal() * 2.0, rng.normal() * 2.0])
            .collect(),
        assoc: None,
        port,
        lease_ms: epoch_ms - rng.range(0.0, DAY_MS / 4.0) as i64,
        busy: false,
        hold_until: 0,
        steer: None,
        farewell: None,
    }
}
