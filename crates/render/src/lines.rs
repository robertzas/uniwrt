//! Backup lines at access points (features/wan.md, Lines at access points; D-169). Every node
//! carries each line's VLAN as it carries a tagged network's (on `bat0` and the trunks). The
//! gateway puts `wanl<id>` on it, which mwan3 tracks after `wanb` ([`failover`](crate::failover)).
//! The line's AP puts `uw_tr` on it and the uplink on `uw_up` (a port, a USB tether, or a
//! Wi-Fi client of the radio of its band), whose routes go to table [`UPLINK_TABLE`]: what
//! arrives over the transit is routed by that table, which ends in an `unreachable` default so
//! that a line that is down never sends it back to the gateway. The AP's own traffic stays on its
//! management network. Its firewall turns on to NAT the line and keep the upstream's private
//! ranges out of reach ([`zones`]).

use std::net::Ipv4Addr;

use uniwrt_core::NodeId;
use uniwrt_model::{
    facts::{NodeFacts, RadioFacts, WifiFeature},
    node::NodeRole,
    site::{
        SiteConfig,
        gateway::BackupProto,
        lines::{ApLine, UPLINK_TABLE, Uplink, UplinkSecurity},
        node::{ManagedPackage, NodeConfig},
    },
};
use uniwrt_uci::Section;

use crate::{
    Issue, Requirement,
    ext::SectionExt,
    failover,
    plan::{BRIDGE, Mesh, Plan},
};

/// The AP's interface on the transit.
pub const TRANSIT: &str = "uw_tr";
/// The AP's interface on the uplink, and its Wi-Fi client's section.
pub(crate) const UPLINK: &str = "uw_up";
/// The ranges the site never reaches over a line: private, shared (CGNAT) and link-local.
const PRIVATE: [&str; 5] = [
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "100.64.0.0/10",
    "169.254.0.0/16",
];

/// The AP's line, worked out once.
pub(crate) struct Line<'a> {
    pub spec: &'a ApLine,
    /// The AP's address on the transit.
    pub ap: Ipv4Addr,
    /// The uplink's device; none for Wi-Fi, which `wireless` attaches.
    pub device: Option<String>,
    /// An 802.1Q device to declare: its parent port and VLAN.
    pub vlan_device: Option<(String, u16)>,
    /// The Wi-Fi client's radio.
    pub radio: Option<&'a RadioFacts>,
}

/// The port `node`'s line takes out of its bridge, if it has one.
pub(crate) fn port(site: &SiteConfig, node: NodeId) -> Option<&str> {
    site.wan
        .lines
        .iter()
        .find(|line| line.node == node)
        .and_then(|line| match &line.uplink {
            Uplink::Port { port, .. } => Some(port.as_str()),
            _ => None,
        })
}

/// The lines the gateway's mwan3 tracks; none on another node.
pub(crate) fn of_gateway(site: &SiteConfig, role: NodeRole) -> Vec<&ApLine> {
    if role == NodeRole::Gateway {
        site.wan.lines.iter().collect()
    } else {
        Vec::new()
    }
}

/// The VLANs of every line, which every node carries.
pub(crate) fn vids(site: &SiteConfig) -> Vec<u16> {
    site.wan.lines.iter().map(|line| line.vlan).collect()
}

/// The line `config`'s node carries, checked against its role, its packages and its facts;
/// `mesh` is its part in the mesh, whose radio the line can't take.
pub(crate) fn plan<'a>(
    site: &'a SiteConfig,
    config: &NodeConfig,
    role: NodeRole,
    facts: &'a NodeFacts,
    mesh: Option<&Mesh<'_>>,
    errors: &mut Vec<Issue>,
) -> Option<Line<'a>> {
    let mesh = mesh.map(|m| m.radio.name.as_str());
    let line = site
        .wan
        .lines
        .iter()
        .find(|line| line.node == config.node)?;
    let at = format!("wan/lines/{}", line.id);
    let mut fail = |message: String| errors.push(Issue::new(&at, message));
    if role != NodeRole::Ap {
        fail(format!(
            "The node carries backup line {}, which only an access point can",
            line.id
        ));
        return None;
    }
    let mut needs = vec![ManagedPackage::Network, ManagedPackage::Firewall];
    if matches!(line.uplink, Uplink::Wifi { .. }) {
        needs.push(ManagedPackage::Wireless);
    }
    let missing: Vec<&str> = needs
        .iter()
        .filter(|p| !config.managed.contains(p))
        .map(|p| p.name())
        .collect();
    if !missing.is_empty() {
        fail(format!(
            "The node carries backup line {}, so it must manage {}",
            line.id,
            missing.join(" and ")
        ));
    }
    let Some((_, ap)) = line.addresses(site.wan.transit) else {
        fail(format!("The transit has no /30 for line {}", line.id));
        return None;
    };
    let mut planned = Line {
        spec: line,
        ap,
        device: None,
        vlan_device: None,
        radio: None,
    };
    match &line.uplink {
        Uplink::Wifi { band, .. } => {
            if let Some(radio) = line.client_radio(&facts.radios, mesh, Some(config)) {
                planned.radio = Some(radio);
            } else {
                let candidate = facts
                    .radios
                    .iter()
                    .find(|radio| radio.band == *band && Some(radio.name.as_str()) != mesh);
                if let Some(radio) = candidate {
                    fail(format!(
                        "The node's radio {} is turned off: the line's Wi-Fi client needs it on",
                        radio.name
                    ));
                } else {
                    fail(
                        "The node has no radio of the line's band that the mesh doesn't use: the \
                             line's radio follows the upstream's channel"
                            .to_owned(),
                    );
                }
            }
        }
        Uplink::Port { port, vlan } => {
            if !crate::ports::port_names(role, facts).contains(port) || port.contains(':') {
                fail(format!("The node has no Ethernet port {port} of its own"));
            }
            match vlan {
                Some(vid) => {
                    planned.device = Some(format!("{port}.{vid}"));
                    planned.vlan_device = Some((port.clone(), *vid));
                }
                None => planned.device = Some(port.clone()),
            }
        }
        Uplink::Usb { device } => planned.device = Some(device.clone()),
    }
    Some(planned)
}

/// The `network` sections: the gateway's `wanl<id>`, or the AP's transit, uplink, rule and
/// unreachable default.
pub(crate) fn network(plan: &Plan<'_>) -> Vec<Section> {
    if plan.role == NodeRole::Gateway {
        return plan
            .lines
            .iter()
            .filter_map(|line| {
                let (gateway, ap) = line.addresses(plan.site.wan.transit)?;
                Some(
                    Section::named("interface", line.interface())
                        .with("device", format!("{BRIDGE}.{}", line.vlan))
                        .with("proto", "static")
                        .list("ipaddr", [format!("{gateway}/30")])
                        .with("gateway", ap.to_string())
                        .with("metric", metric(line).to_string()),
                )
            })
            .collect();
    }
    let Some(line) = &plan.line else {
        return Vec::new();
    };
    let table = UPLINK_TABLE.to_string();
    let device = line.vlan_device.as_ref().map(|(port, vid)| {
        Section::anonymous("device")
            .with("type", "8021q")
            .with("ifname", port.as_str())
            .with("vid", vid.to_string())
            .with("name", format!("{port}.{vid}"))
    });
    let transit = Section::named("interface", TRANSIT)
        .with("device", format!("{BRIDGE}.{}", line.spec.vlan))
        .with("proto", "static")
        .list("ipaddr", [format!("{}/30", line.ap)]);
    let uplink = Section::named("interface", UPLINK).maybe("device", line.device.clone());
    let uplink = match &line.spec.proto {
        BackupProto::Dhcp => uplink.with("proto", "dhcp").with("peerdns", "0"),
        // The upstream's DNS servers aren't the AP's: it resolves through the gateway.
        BackupProto::Static {
            address, gateway, ..
        } => uplink
            .with("proto", "static")
            .list("ipaddr", [address.to_string()])
            .with("gateway", gateway.to_string()),
    };
    device
        .into_iter()
        .chain([
            transit,
            uplink.with("ip4table", table.as_str()),
            Section::anonymous("rule")
                .with("in", TRANSIT)
                .with("lookup", table.as_str()),
            Section::anonymous("route")
                .with("interface", TRANSIT)
                .with("type", "unreachable")
                .with("target", "0.0.0.0/0")
                .with("table", table.as_str())
                .with("metric", "65535"),
        ])
        .collect()
}

/// The routing metric of a line's interface on the gateway: after the WAN's and `wanb`'s.
fn metric(line: &ApLine) -> u32 {
    30 + u32::from(line.id)
}

/// The AP's Wi-Fi client of its line.
pub(crate) fn wifi_iface(plan: &mut Plan<'_>) -> Option<Section> {
    let line = plan.line.as_ref()?;
    let radio = line.radio?.name.clone();
    let line_id = line.spec.id;
    let Uplink::Wifi {
        ssid,
        bssid,
        security,
        passphrase,
        ..
    } = &line.spec.uplink
    else {
        return None;
    };
    let (ssid, bssid, security, passphrase) = (ssid.clone(), *bssid, *security, passphrase.clone());
    let sae = plan.facts.capabilities.wifi.contains(&WifiFeature::Sae);
    let (encryption, pmf) = match security {
        UplinkSecurity::Open => ("none", None),
        UplinkSecurity::Wpa2 => ("psk2", None),
        UplinkSecurity::Wpa2Wpa3 if sae => ("sae-mixed", Some("1")),
        UplinkSecurity::Wpa2Wpa3 => {
            plan.warnings.push(Issue::new(
                format!("wan/lines/{line_id}"),
                "The node's hostapd has no WPA3 (SAE): the line joins as WPA2 only",
            ));
            ("psk2", None)
        }
        UplinkSecurity::Wpa3 if sae => ("sae", Some("2")),
        UplinkSecurity::Wpa3 => {
            plan.errors.push(Issue::new(
                format!("wan/lines/{line_id}"),
                "The node's hostapd lacks WPA3 (SAE): install the full wpad",
            ));
            return None;
        }
    };
    let section = Section::named("wifi-iface", UPLINK)
        .with("device", radio)
        .with("mode", "sta")
        .with("network", [UPLINK])
        .with("ssid", ssid.as_str())
        .maybe("bssid", bssid.map(|b| b.to_string()))
        .with("encryption", encryption)
        .maybe("ieee80211w", pmf);
    if !security.needs_passphrase() {
        return Some(section);
    }
    let path = format!("wan/lines/{line_id}/passphrase");
    let key = plan.secret(&path, passphrase.as_ref())?;
    Some(section.with("key", key))
}

/// The AP's firewall with a line: its management network (input accepted, so the controller
/// keeps it; nothing forwarded), the transit (ping only, forwarded to the uplink) and the uplink
/// (nothing in but DHCP renewals, masqueraded), and a rule keeping the upstream's private ranges
/// out of the site's reach.
pub(crate) fn zones(plan: &Plan<'_>) -> Vec<Section> {
    if plan.line.is_none() {
        return Vec::new();
    }
    let zone = |name: &str, network: &str, input: &str| {
        Section::anonymous("zone")
            .with("name", name)
            .with("network", [network])
            .with("input", input)
            .with("output", "ACCEPT")
            .with("forward", "REJECT")
    };
    let rule = |name: &str| Section::anonymous("rule").with("name", name);
    vec![
        zone(plan.mgmt, plan.mgmt, "ACCEPT"),
        zone(TRANSIT, TRANSIT, "REJECT"),
        zone(UPLINK, UPLINK, "DROP")
            .with("masq", "1")
            .with("mtu_fix", "1"),
        Section::anonymous("forwarding")
            .with("src", TRANSIT)
            .with("dest", UPLINK),
        rule("Allow-uw_tr-Ping")
            .with("src", TRANSIT)
            .with("proto", "icmp")
            .with("icmp_type", ["echo-request"])
            .with("family", "ipv4")
            .with("target", "ACCEPT"),
        rule("Allow-uw_up-DHCP-Renew")
            .with("src", UPLINK)
            .with("proto", "udp")
            .with("dest_port", "68")
            .with("family", "ipv4")
            .with("target", "ACCEPT"),
        rule("Reject-uw_tr-upstream-LAN")
            .with("src", TRANSIT)
            .with("dest", UPLINK)
            .with("dest_ip", PRIVATE)
            .with("proto", "all")
            .with("family", "ipv4")
            .with("target", "REJECT"),
    ]
}

/// The gateway's mwan3 interfaces and members for the lines, numbered from `first`, and the
/// members' names.
pub(crate) fn mwan3(plan: &Plan<'_>, first: u32) -> (Vec<Section>, Vec<Section>, Vec<String>) {
    let mut tracks = Vec::new();
    let mut members = Vec::new();
    let mut names = Vec::new();
    for (line, metric) in plan.lines.iter().zip(first..) {
        let interface = line.interface();
        let member = format!("{interface}_m{metric}");
        tracks.push(failover::track(&interface));
        members.push(failover::member(&member, &interface, &metric.to_string()));
        names.push(member);
    }
    (tracks, members, names)
}

/// The drivers a USB uplink needs on its AP.
pub(crate) fn requires(plan: &Plan<'_>) -> Vec<Requirement> {
    match plan.line.as_ref().map(|line| &line.spec.uplink) {
        Some(Uplink::Usb { .. }) => failover::USB_REQUIRES.to_vec(),
        _ => Vec::new(),
    }
}
