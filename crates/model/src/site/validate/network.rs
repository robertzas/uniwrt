//! The address plan and the networks: ids, VLANs, subnets, DHCP pools and reservations.

use std::{
    collections::{BTreeMap, BTreeSet},
    net::Ipv4Addr,
};

use uniwrt_core::Ipv4Net;

use super::{Issues, names};
use crate::site::{
    SiteConfig,
    adoption::AdoptionPort,
    gateway::{BackupProto, WanProto},
    network::{Ipv4Config, Ipv6Clients, Ipv6Mode, Network, Purpose},
};

pub(super) const CGNAT: Ipv4Net = Ipv4Net::new_assert(Ipv4Addr::new(100, 64, 0, 0), 10);
pub(super) const FACTORY: Ipv4Net = Ipv4Net::new_assert(Ipv4Addr::new(192, 168, 1, 0), 24);

pub(super) fn addressing(config: &SiteConfig, issues: &mut Issues) {
    let plan = &config.addressing;
    if !plan.ipv4.addr().is_private() || plan.ipv4.addr() != plan.ipv4.network() {
        issues.error(
            "addressing/ipv4",
            "The address space is a private (RFC 1918) prefix, such as 10.0.0.0/16",
        );
    }
    if !(8..=24).contains(&plan.ipv4.prefix_len()) {
        issues.error(
            "addressing/ipv4",
            "The address space is a /8 to /24 prefix, such as 10.0.0.0/16",
        );
    }
    if let Some(ula) = plan.ula
        && (ula.prefix_len() != 48
            || ula.addr().segments()[0] & 0xff00 != 0xfd00
            || ula.addr() != ula.network())
    {
        issues.error("addressing/ula", "The ULA is an fdxx:xxxx:xxxx::/48 prefix");
    }
}

/// Network ids that render's own UCI interfaces and firewall zones use, besides the `uw_`
/// prefix.
pub(super) const RESERVED_IDS: [&str; 6] = ["loopback", "wan", "wan6", "wan_6", "wanb", "bat0"];

/// Whether a network id is one render or the controller reserves: its own interface names, the
/// `uw_` prefix and a backup line's `wanl<digits>` ([`ApLine`](super::lines::ApLine)).
pub fn is_reserved_id(id: &str) -> bool {
    RESERVED_IDS.contains(&id) || id.starts_with("uw_") || is_line_interface(id)
}

/// Whether a network id is a backup line's gateway interface (`wanl1`, `wanl2`, …; D-169).
fn is_line_interface(id: &str) -> bool {
    id.strip_prefix("wanl").is_some_and(|digits| {
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

/// The WAN's static subnet, if it has one.
pub(crate) fn wan_subnet(config: &SiteConfig) -> Option<Ipv4Net> {
    match &config.wan.proto {
        WanProto::Static { address, .. } => Some(address.trunc()),
        _ => None,
    }
}

/// The backup line's static subnet, if it has one.
pub(crate) fn failover_subnet(config: &SiteConfig) -> Option<Ipv4Net> {
    match &config.wan.failover.as_ref()?.proto {
        BackupProto::Static { address, .. } => Some(address.trunc()),
        BackupProto::Dhcp => None,
    }
}

/// Each backup line's static uplink subnet, by line id.
pub(crate) fn line_subnets(config: &SiteConfig) -> impl Iterator<Item = (u8, Ipv4Net)> + '_ {
    config
        .wan
        .lines
        .iter()
        .filter_map(|line| match &line.proto {
            BackupProto::Static { address, .. } => Some((line.id, address.trunc())),
            BackupProto::Dhcp => None,
        })
}

/// The VPN tunnel's subnet, if the server is configured.
pub(super) fn tunnel_subnet(config: &SiteConfig) -> Option<Ipv4Net> {
    config
        .vpn
        .wireguard
        .as_ref()
        .map(|wireguard| wireguard.address.trunc())
}

pub(super) fn networks(config: &SiteConfig, issues: &mut Issues) {
    let mut ids = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut vlans = BTreeMap::new();
    let mut subnets: Vec<(&str, Ipv4Net)> = Vec::new();
    let defaults = config
        .networks
        .iter()
        .filter(|network| network.purpose == Purpose::Default)
        .count();
    if defaults != 1 {
        issues.error(
            "networks",
            "The site has exactly one network with the default purpose",
        );
    }
    let expected = "The management network needs an IPv4 subnet: APs get their address by DHCP";
    let management = config
        .networks
        .iter()
        .find(|network| network.purpose == Purpose::Mgmt)
        .or_else(|| {
            config
                .networks
                .iter()
                .find(|network| network.purpose == Purpose::Default)
        });
    if let Some(management) = management {
        let at = format!("networks/{}/ipv4", management.id);
        match &management.ipv4 {
            None => issues.error(&at, expected),
            Some(ipv4) if ipv4.dhcp.is_none() => issues.warn(
                format!("{at}/dhcp"),
                "The management network has no DHCP pool: APs get their address by DHCP from \
                 this network's DHCP server, which may be another one",
            ),
            Some(_) => {}
        }
    }
    for network in &config.networks {
        let at = format!("networks/{}", network.id);
        if !names::is_id(&network.id) {
            issues.error(
                &at,
                format!(
                    "Network id {:?} must be a lowercase letter, then up to 11 lowercase \
                     letters, digits or underscores",
                    network.id
                ),
            );
        }
        if is_reserved_id(&network.id) {
            issues.error(
                &at,
                format!(
                    "The network id {} is reserved for uniwrt's own interfaces",
                    network.id
                ),
            );
        }
        if !ids.insert(network.id.as_str()) {
            issues.error(&at, format!("Two networks have the id {}", network.id));
        }
        let name = network.name.trim();
        if name.is_empty() || name.chars().count() > 32 {
            issues.error(
                format!("{at}/name"),
                "A network needs a name of up to 32 characters",
            );
        } else if !names.insert(name.to_lowercase()) {
            issues.error(
                format!("{at}/name"),
                format!("Two networks are named {name}"),
            );
        }
        network_vlan(config, network, &at, issues);
        if let Some(other) = vlans.insert(network.vlan, network.id.as_str()) {
            let what = network
                .vlan
                .map_or_else(|| "untagged".to_owned(), |vlan| format!("on VLAN {vlan}"));
            issues.error(
                format!("{at}/vlan"),
                format!("Network {other} is {what} too"),
            );
        }
        if let Some(ipv4) = &network.ipv4 {
            ipv4_config(config, &at, ipv4, issues);
            let subnet = ipv4.address.trunc();
            if let Some((other, _)) = subnets.iter().find(|(_, other)| overlap(*other, subnet)) {
                issues.error(
                    format!("{at}/ipv4/address"),
                    format!("Its subnet {subnet} overlaps network {other}'s"),
                );
            }
            subnets.push((network.id.as_str(), subnet));
        }
        ipv6(config, network, &at, issues);
    }
}

/// Checks a network's VLAN range and that it isn't the WAN's.
fn network_vlan(config: &SiteConfig, network: &Network, at: &str, issues: &mut Issues) {
    let Some(vlan) = network.vlan else {
        return;
    };
    if !(1..=4094).contains(&vlan) {
        issues.error(format!("{at}/vlan"), "A VLAN ID is 1 to 4094");
    } else if config.wan.vlan == Some(vlan) {
        issues.error(format!("{at}/vlan"), format!("VLAN {vlan} is the WAN's"));
    }
}

/// Checks a subnet against the site's other static subnets: the WAN, the backup line, the
/// lines' static uplinks, the VPN tunnel and the transit.
fn overlaps_other_subnets(config: &SiteConfig, subnet: Ipv4Net, path: &str, issues: &mut Issues) {
    if let Some(other) = wan_subnet(config)
        && overlap(subnet, other)
    {
        issues.error(path, format!("The subnet overlaps the WAN's {other}"));
    }
    if let Some(other) = failover_subnet(config)
        && overlap(subnet, other)
    {
        issues.error(
            path,
            format!("The subnet overlaps the backup line's {other}"),
        );
    }
    for (id, other) in line_subnets(config) {
        if overlap(subnet, other) {
            issues.error(
                path,
                format!("The subnet overlaps backup line {id}'s {other}"),
            );
        }
    }
    if let Some(other) = tunnel_subnet(config)
        && overlap(subnet, other)
    {
        issues.error(
            path,
            format!("The subnet overlaps the VPN tunnel's {other}"),
        );
    }
    if config.adoption_port.is_some() && overlap(subnet, AdoptionPort::SUBNET) {
        issues.error(
            path,
            format!(
                "The subnet overlaps the adoption port's {}",
                AdoptionPort::SUBNET
            ),
        );
    }
    if !config.wan.lines.is_empty() && overlap(subnet, config.wan.transit) {
        issues.error(
            path,
            format!(
                "The subnet overlaps the backup lines' transit {}",
                config.wan.transit
            ),
        );
    }
}

fn ipv4_config(config: &SiteConfig, at: &str, ipv4: &Ipv4Config, issues: &mut Issues) {
    let path = format!("{at}/ipv4/address");
    let subnet = ipv4.address.trunc();
    let gateway = ipv4.address.addr();
    if !(8..=30).contains(&ipv4.address.prefix_len()) {
        issues.error(&path, "A network's prefix is /8 to /30");
        return;
    }
    if !gateway.is_private() {
        issues.error(&path, "A network uses private (RFC 1918) addresses");
    }
    if gateway == subnet.network() || gateway == subnet.broadcast() {
        issues.error(
            &path,
            format!(
                "The gateway's address is a host of {subnet}, such as {}",
                host(subnet, 1)
            ),
        );
    }
    if overlap(subnet, CGNAT) {
        issues.error(
            &path,
            "The subnet overlaps CGNAT space (100.64.0.0/10) that ISPs use",
        );
    }
    overlaps_other_subnets(config, subnet, &path, issues);
    if overlap(subnet, FACTORY) {
        issues.warn(
            &path,
            "Keep 192.168.1.0/24 free: factory-default OpenWrt devices use it until adopted",
        );
    }
    if !config.addressing.ipv4.contains(&subnet) {
        issues.warn(
            &path,
            format!(
                "The subnet is outside the site's space {}",
                config.addressing.ipv4
            ),
        );
    }
    let Some(dhcp) = &ipv4.dhcp else { return };
    let inside =
        |ip: Ipv4Addr| subnet.contains(&ip) && ip != subnet.network() && ip != subnet.broadcast();
    for (field, ip) in [("start", dhcp.start), ("end", dhcp.end)] {
        if !inside(ip) {
            issues.error(
                format!("{at}/ipv4/dhcp/{field}"),
                format!("The pool's {field} {ip} is not a host of {subnet}"),
            );
        }
    }
    if dhcp.start > dhcp.end {
        issues.error(
            format!("{at}/ipv4/dhcp/end"),
            "The pool ends before it starts",
        );
    } else if (dhcp.start..=dhcp.end).contains(&gateway) {
        issues.error(
            format!("{at}/ipv4/dhcp/start"),
            format!("The pool holds the gateway's address {gateway}"),
        );
    }
    if dhcp.lease_time_s < 120 {
        issues.error(
            format!("{at}/ipv4/dhcp/lease_time_s"),
            "Leases last 2 minutes at least",
        );
    }
    super::dhcp::options(at, &dhcp.options, issues);
    let (mut macs, mut ips) = (BTreeSet::new(), BTreeSet::new());
    for reservation in &dhcp.reservations {
        let path = format!("{at}/ipv4/dhcp/reservations/{}", reservation.mac);
        if !macs.insert(reservation.mac) {
            issues.error(&path, format!("{} has two reservations", reservation.mac));
        }
        if !inside(reservation.ip) || reservation.ip == gateway {
            issues.error(
                format!("{path}/ip"),
                format!("{} is not a free host of {subnet}", reservation.ip),
            );
        } else if !ips.insert(reservation.ip) {
            issues.error(
                format!("{path}/ip"),
                format!("{} is reserved twice", reservation.ip),
            );
        }
        if let Some(name) = &reservation.name
            && !names::is_hostname(name)
        {
            issues.error(
                format!("{path}/name"),
                format!("{name:?} is not a host name"),
            );
        }
    }
}

fn ipv6(config: &SiteConfig, network: &Network, at: &str, issues: &mut Issues) {
    let (ula, delegated) = match network.ipv6 {
        Ipv6Mode::Off => (false, false),
        Ipv6Mode::Ula => (true, false),
        Ipv6Mode::Delegated => (false, true),
        Ipv6Mode::Both => (true, true),
    };
    if ula && config.addressing.ula.is_none() {
        issues.error(
            format!("{at}/ipv6"),
            "The site has no ULA prefix to hand out",
        );
    }
    if (ula || delegated) && network.ipv6_clients == Ipv6Clients::Stateful {
        issues.warn(
            format!("{at}/ipv6_clients"),
            "Android has no DHCPv6 client: without SLAAC its devices get no IPv6 address",
        );
    }
    if delegated && !config.wan.ipv6.is_on() {
        issues.warn(
            format!("{at}/ipv6"),
            "IPv6 is off on the WAN, so no prefix is delegated",
        );
    }
}

pub(super) fn overlap(a: Ipv4Net, b: Ipv4Net) -> bool {
    a.contains(&b.network()) || b.contains(&a.network())
}

/// The `n`th host of `subnet`.
fn host(subnet: Ipv4Net, n: u32) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(subnet.network()).saturating_add(n))
}

/// mDNS reflection: the repeater serves at most [`MDNS_NETWORKS`] networks.
pub(super) fn mdns(config: &SiteConfig, issues: &mut Issues) {
    use crate::site::network::MDNS_NETWORKS;
    let on = config.networks.iter().filter(|n| n.mdns).count();
    if on > MDNS_NETWORKS {
        issues.error(
            "networks",
            format!("mDNS reflection serves at most {MDNS_NETWORKS} networks ({on} have it on)"),
        );
    }
}
