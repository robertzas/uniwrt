//! Lines at access points, from the gateway and their APs (features/wan.md, Lines at access
//! points; D-169): each `wanl<id>` on `br-lan.<vid>` that mwan3 tracks, whose gateway is an
//! AP's `uw_tr` on that VLAN, with the AP's `uw_up` (a port, a USB tether, or its Wi-Fi client
//! `uw_up`) as the uplink. The lines go in the order of their mwan3 members' metrics. The
//! transit is the one their addresses fit: `base`'s, else the smallest block from /24 up that
//! starts where the first line's /30 says. A static uplink's DNS servers aren't written on the
//! AP, so they stay as `base` had them. A line whose AP isn't imported stays as `base` had it
//! on that VLAN; any other `wanl<id>` stays raw.

use std::net::Ipv4Addr;

use uniwrt_core::Ipv4Net;
use uniwrt_model::{
    node::NodeRole,
    site::{
        SecretRef, SiteConfig,
        gateway::{BackupLink, BackupProto},
        lines::{ApLine, MAX_LINE_ID, Uplink, UplinkSecurity},
    },
};
use uniwrt_uci::Section;

use crate::{Source, read, uplink, wireless::serde_band};

/// The bridge render puts the transit's VLAN on.
const BRIDGE: &str = "br-lan";
/// The AP's interfaces on the transit and the uplink, and its Wi-Fi client's section.
const TRANSIT: &str = "uw_tr";
const UPLINK: &str = "uw_up";

/// A `wanl<id>` the gateway holds.
struct Found {
    id: u8,
    vlan: u16,
    /// The gateway's address on the transit, and the AP's (its gateway).
    gateway: Ipv4Addr,
    ap: Ipv4Addr,
    /// Its mwan3 member's metric: the failover order.
    metric: u32,
}

pub(crate) fn import(
    site: &mut SiteConfig,
    base: &SiteConfig,
    gateway: &Source<'_>,
    sources: &[Source<'_>],
    seal: &mut dyn FnMut(&str) -> SecretRef,
) {
    let Some(network) = gateway.packages.get("network") else {
        return;
    };
    let mut found: Vec<Found> = network
        .sections_of("interface")
        .filter_map(|s| interface(s, gateway))
        .collect();
    found.sort_by_key(|f| (f.metric, f.id));
    let Some(transit) = found
        .first()
        .and_then(|first| transit(base.wan.transit, first))
    else {
        site.wan.lines = Vec::new();
        return;
    };
    let mut lines = Vec::new();
    for f in &found {
        if !fits(f, transit) {
            continue;
        }
        let at_ap = sources
            .iter()
            .filter(|s| s.role == NodeRole::Ap)
            .find_map(|ap| Some((ap.node, at_ap(ap, f, seal)?)));
        let line = match at_ap {
            Some((node, (uplink, mut proto))) => {
                // A static uplink's DNS servers aren't the AP's (it resolves through the
                // gateway), so they aren't on the node: they stay as `base` had them.
                if let BackupProto::Static { dns, .. } = &mut proto {
                    *dns = base
                        .wan
                        .lines
                        .iter()
                        .find(|l| l.id == f.id && l.node == node)
                        .and_then(|l| match &l.proto {
                            BackupProto::Static { dns, .. } => Some(dns.clone()),
                            BackupProto::Dhcp => None,
                        })
                        .unwrap_or_default();
                }
                ApLine {
                    id: f.id,
                    node,
                    vlan: f.vlan,
                    uplink,
                    proto,
                }
            }
            // The AP wasn't imported: the line stays as `base` had it.
            None => match base.wan.lines.iter().find(|l| {
                l.id == f.id && l.vlan == f.vlan && !sources.iter().any(|s| s.node == l.node)
            }) {
                Some(kept) => kept.clone(),
                None => continue,
            },
        };
        if !lines.iter().any(|l: &ApLine| l.node == line.node) {
            lines.push(line);
        }
    }
    if !lines.is_empty() {
        site.wan.transit = transit;
    }
    site.wan.lines = lines;
}

/// Whether `section` is a line's `wanl<id>`, which isn't a network.
pub(crate) fn is_line(section: &Section, gateway: &Source<'_>) -> bool {
    section.kind == "interface" && interface(section, gateway).is_some()
}

/// A `wanl<id>` as render writes it: static on `br-lan.<vid>`, a /30 with the AP as its
/// gateway, and tracked by mwan3.
fn interface(section: &Section, gateway: &Source<'_>) -> Option<Found> {
    let id: u8 = section
        .name
        .as_deref()?
        .strip_prefix("wanl")?
        .parse()
        .ok()?;
    if !(1..=MAX_LINE_ID).contains(&id) || section.option("proto") != Some("static") {
        return None;
    }
    let vlan = vid(section)?;
    let address = read::ipv4(section).filter(|a| a.prefix_len() == 30)?;
    let ap: Ipv4Addr = section.option("gateway")?.parse().ok()?;
    let name = section.name.as_deref()?;
    let tracked = read::sections(gateway.packages, "mwan3", "interface")
        .any(|s| s.name.as_deref() == Some(name) && s.option("enabled") != Some("0"));
    let metric = read::sections(gateway.packages, "mwan3", "member")
        .find(|m| m.option("interface") == Some(name))
        .and_then(|m| m.option("metric")?.parse().ok());
    Some(Found {
        id,
        vlan,
        gateway: address.addr(),
        ap,
        metric: metric.filter(|_| tracked)?,
    })
}

/// The VLAN of an interface on `br-lan.<vid>`.
fn vid(section: &Section) -> Option<u16> {
    section
        .option("device")?
        .strip_prefix(BRIDGE)?
        .strip_prefix('.')?
        .parse()
        .ok()
}

/// The transit the line's addresses fit: `base` if they fit it, else the smallest aligned
/// block from /24 up that starts 4·id+1 below the gateway's address.
fn transit(base: Ipv4Net, found: &Found) -> Option<Ipv4Net> {
    if fits(found, base) {
        return Some(base);
    }
    let start = u32::from(found.gateway).checked_sub(4 * u32::from(found.id) + 1)?;
    (24..=30)
        .filter_map(|len| Ipv4Net::new(Ipv4Addr::from(start), len).ok())
        .find(|net| u32::from(net.network()) == start && fits(found, *net))
}

/// Whether the line's addresses are those its id gives in `transit`.
fn fits(found: &Found, transit: Ipv4Net) -> bool {
    let probe = ApLine {
        id: found.id,
        node: uniwrt_core::NodeId::new(0),
        vlan: found.vlan,
        uplink: Uplink::Usb {
            device: String::new(),
        },
        proto: BackupProto::Dhcp,
    };
    probe.addresses(transit) == Some((found.gateway, found.ap))
}

/// The AP's side of the line, if `ap` carries it: its `uw_tr` on the line's VLAN with the
/// line's address, and its uplink.
fn at_ap(
    ap: &Source<'_>,
    found: &Found,
    seal: &mut dyn FnMut(&str) -> SecretRef,
) -> Option<(Uplink, BackupProto)> {
    let network = ap.packages.get("network")?;
    let transit = network.section(TRANSIT).filter(|s| s.kind == "interface")?;
    let address = read::ipv4(transit)?;
    if vid(transit)? != found.vlan || address.addr() != found.ap {
        return None;
    }
    let up = network.section(UPLINK).filter(|s| s.kind == "interface")?;
    let proto = uplink::proto(up)?;
    let uplink = match up.option("device") {
        Some(device) => match uplink::link(network, device)? {
            BackupLink::Port { port, vlan } => Uplink::Port { port, vlan },
            BackupLink::Usb { device } => Uplink::Usb { device },
        },
        None => wifi(ap, seal)?,
    };
    Some((uplink, proto))
}

/// The AP's Wi-Fi client on `uw_up`.
fn wifi(ap: &Source<'_>, seal: &mut dyn FnMut(&str) -> SecretRef) -> Option<Uplink> {
    let client = read::sections(ap.packages, "wireless", "wifi-iface")
        .find(|s| s.option("mode") == Some("sta") && read::items(s, "network").contains(&UPLINK))?;
    let radio = client.option("device")?;
    let band = ap
        .facts
        .radios
        .iter()
        .find(|r| r.name == radio)
        .map(|r| r.band)
        .or_else(|| {
            let device = read::sections(ap.packages, "wireless", "wifi-device")
                .find(|d| d.name.as_deref() == Some(radio))?;
            serde_band(device.option("band")?)
        })?;
    let security = match client.option("encryption").unwrap_or("none") {
        "none" => UplinkSecurity::Open,
        "sae-mixed" => UplinkSecurity::Wpa2Wpa3,
        "sae" => UplinkSecurity::Wpa3,
        e if e.starts_with("psk2") => UplinkSecurity::Wpa2,
        _ => return None,
    };
    let passphrase = if security.needs_passphrase() {
        Some(seal(client.option("key")?))
    } else {
        None
    };
    Some(Uplink::Wifi {
        band,
        ssid: client.option("ssid")?.to_owned(),
        bssid: match client.option("bssid") {
            Some(bssid) => Some(bssid.parse().ok()?),
            None => None,
        },
        security,
        passphrase,
    })
}
