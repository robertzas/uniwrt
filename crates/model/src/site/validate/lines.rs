//! Backup lines at access points (features/wan.md, Lines at access points; D-169): each line's
//! id, AP, VLAN and uplink, and the transit their /30s come from. That the AP is a managed AP
//! whose radio of the band doesn't carry the mesh, render checks with the node's facts.

use std::collections::BTreeSet;

use uniwrt_core::NodeId;

use super::{
    Issues,
    gateway::{device_name, static_address},
    network::{CGNAT, FACTORY, failover_subnet, line_subnets, overlap, tunnel_subnet, wan_subnet},
};
use crate::{
    site::{
        SiteConfig,
        gateway::{BackupProto, WanProto},
        lines::{ApLine, MAX_LINE_ID, MAX_LINES, Uplink},
    },
    wifi::Band,
};

pub(super) fn lines(config: &SiteConfig, adopted: &BTreeSet<NodeId>, issues: &mut Issues) {
    let wan = &config.wan;
    transit(config, issues);
    if wan.lines.is_empty() {
        return;
    }
    if wan.lines.len() > MAX_LINES {
        issues.error(
            "wan/lines",
            format!("A site has at most {MAX_LINES} backup lines"),
        );
    }
    if matches!(wan.proto, WanProto::None) {
        issues.error(
            "wan/lines",
            "Backup lines back up the WAN's IPv4, which an IPv6-only WAN lacks",
        );
    }
    let (mut ids, mut nodes, mut vlans) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for (index, line) in wan.lines.iter().enumerate() {
        let at = format!("wan/lines/{}", line.id);
        if !(1..=MAX_LINE_ID).contains(&line.id) {
            issues.error(&at, format!("A line's id is 1 to {MAX_LINE_ID}"));
        } else if line.subnet(wan.transit).is_none() {
            issues.error(
                &at,
                format!(
                    "The transit {} has no /30 for line {}",
                    wan.transit, line.id
                ),
            );
        }
        if !ids.insert(line.id) {
            issues.error(&at, format!("Two lines have the id {}", line.id));
        }
        if !adopted.contains(&line.node) {
            issues.error(
                format!("{at}/node"),
                format!("Node {} is not adopted", line.node),
            );
        } else if !nodes.insert(line.node) {
            issues.error(
                format!("{at}/node"),
                format!(
                    "Node {} already carries a line: one per access point",
                    line.node
                ),
            );
        }
        vlan(config, line.vlan, &at, &mut vlans, issues);
        uplink(&line.uplink, &at, issues);
        line_static(config, line, index, &at, issues);
    }
}

/// A line's static uplink subnet, its address and DNS, checked against the site's other static
/// subnets and the earlier lines.
fn line_static(config: &SiteConfig, line: &ApLine, index: usize, at: &str, issues: &mut Issues) {
    let BackupProto::Static {
        address, gateway, ..
    } = &line.proto
    else {
        return;
    };
    static_address(&format!("{at}/proto"), *address, *gateway, issues);
    let path = format!("{at}/proto/address");
    let subnet = address.trunc();
    for network in &config.networks {
        if let Some(ipv4) = &network.ipv4
            && overlap(ipv4.address.trunc(), subnet)
        {
            issues.error(
                &path,
                format!("The line's {} overlaps network {}'s", subnet, network.id),
            );
        }
    }
    if let Some(other) = wan_subnet(config)
        && overlap(subnet, other)
    {
        issues.error(
            &path,
            format!("The line's {subnet} overlaps the WAN's {other}"),
        );
    }
    if let Some(other) = failover_subnet(config)
        && overlap(subnet, other)
    {
        issues.error(
            &path,
            format!("The line's {subnet} overlaps the backup line's {other}"),
        );
    }
    if let Some(other) = tunnel_subnet(config)
        && overlap(subnet, other)
    {
        issues.error(
            &path,
            format!("The line's {subnet} overlaps the VPN tunnel's {other}"),
        );
    }
    for (id, other) in config
        .wan
        .lines
        .iter()
        .take(index)
        .filter_map(|line| match &line.proto {
            BackupProto::Static { address, .. } => Some((line.id, address.trunc())),
            BackupProto::Dhcp => None,
        })
    {
        if overlap(subnet, other) {
            issues.error(
                &path,
                format!("The line's {subnet} overlaps line {id}'s {other}"),
            );
        }
    }
}

/// The transit: private, big enough for a /30, and clear of the site's other subnets.
fn transit(config: &SiteConfig, issues: &mut Issues) {
    let transit = config.wan.transit;
    let path = "wan/transit";
    if transit.prefix_len() > 30 || !transit.network().is_private() {
        issues.error(
            path,
            "The transit is a private (RFC 1918) subnet of /30 or larger",
        );
    }
    // The transit is unused without backup lines: its overlaps only matter once one exists, so a
    // site with no lines may still use 172.31.0.0/16 for a network.
    if config.wan.lines.is_empty() {
        return;
    }
    if let Some(network) = config.networks.iter().find(|network| {
        network
            .ipv4
            .as_ref()
            .is_some_and(|ipv4| overlap(ipv4.address.trunc(), transit))
    }) {
        issues.error(
            path,
            format!("The transit overlaps network {}'s", network.id),
        );
    }
    if let Some(other) = tunnel_subnet(config)
        && overlap(transit, other)
    {
        issues.error(
            path,
            format!("The transit overlaps the VPN tunnel's {other}"),
        );
    }
    if overlap(transit, CGNAT) || overlap(transit, FACTORY) {
        issues.error(
            path,
            "The transit stays clear of CGNAT space and 192.168.1.0/24",
        );
    }
    if let Some(other) = wan_subnet(config)
        && overlap(transit, other)
    {
        issues.error(path, format!("The transit overlaps the WAN's {other}"));
    }
    if let Some(other) = failover_subnet(config)
        && overlap(transit, other)
    {
        issues.error(
            path,
            format!("The transit overlaps the backup line's {other}"),
        );
    }
    for (id, other) in line_subnets(config) {
        if overlap(transit, other) {
            issues.error(path, format!("The transit overlaps line {id}'s {other}"));
        }
    }
}

fn vlan(config: &SiteConfig, vid: u16, at: &str, seen: &mut BTreeSet<u16>, issues: &mut Issues) {
    let path = format!("{at}/vlan");
    if !(2..=4094).contains(&vid) {
        issues.error(path, "A line's VLAN ID is 2 to 4094");
    } else if vid == config.mesh.wired_vlan {
        issues.error(path, format!("VLAN {vid} carries the wired backhaul"));
    } else if config.wan.vlan == Some(vid) {
        issues.error(path, format!("VLAN {vid} is the WAN's"));
    } else if let Some(network) = config.networks.iter().find(|n| n.vlan == Some(vid)) {
        issues.error(path, format!("VLAN {vid} is network {}'s", network.id));
    } else if !seen.insert(vid) {
        issues.error(path, format!("Two lines take VLAN {vid}"));
    }
}

fn uplink(uplink: &Uplink, at: &str, issues: &mut Issues) {
    let path = format!("{at}/uplink");
    match uplink {
        Uplink::Wifi {
            band,
            ssid,
            security,
            passphrase,
            ..
        } => {
            if ssid.is_empty() || ssid.len() > 32 {
                issues.error(format!("{path}/ssid"), "An SSID is 1 to 32 bytes");
            }
            if *band == Band::G60 {
                issues.error(format!("{path}/band"), "A line joins on 2.4, 5 or 6 GHz");
            }
            if security.needs_passphrase() && passphrase.is_none() {
                issues.error(
                    format!("{at}/passphrase"),
                    "The network's passphrase is missing",
                );
            }
        }
        Uplink::Port { port, vlan } => {
            if vlan.is_some_and(|vid| !(1..=4094).contains(&vid)) {
                issues.error(format!("{path}/vlan"), "A VLAN ID is 1 to 4094");
            }
            if !device_name(port) {
                issues.error(
                    path,
                    "A device name is 1 to 15 letters, digits, '-', '_' or '.'",
                );
            }
        }
        Uplink::Usb { device } => {
            if !device_name(device) {
                issues.error(
                    path,
                    "A device name is 1 to 15 letters, digits, '-', '_' or '.'",
                );
            }
        }
    }
}
