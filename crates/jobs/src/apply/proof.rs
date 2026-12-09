//! The LAN proof of an apply that changes the gateway this controller runs on (features/
//! lifecycle.md, Render → diff → apply; D-166). Over loopback the controller always reaches that
//! gateway, so its usual verify would confirm a change that cut its LAN off. Before anything
//! changes the survey finds witnesses: every other adopted node that takes a login; with none,
//! the applying admin's browser when it answers a ping from the gateway; with neither, the
//! gateway's LAN neighbours that answer one (at most [`NEIGHBOURS`] tried). Once the gateway has
//! applied and is healthy, its verify waits for the same proof again: every witness node takes a
//! new login (at the address it moves to, or where it was), the browser answers, or one of the
//! neighbours does. Without a witness the plan refuses the gateway's change; without the proof
//! within the verify's window, the apply rolls back.

use std::net::IpAddr;

use futures_util::future::join_all;
use uniwrt_model::{facts::NodeFacts, node::Node};
use uniwrt_node::ExecRequest;

use super::survey;
use crate::{Remote, runner::Shared};

/// At most this many of the gateway's LAN neighbours are tried.
const NEIGHBOURS: usize = 8;

/// An adopted node the proof logs in to, at the addresses it may answer at, in order.
#[derive(Debug, Clone)]
pub(crate) struct Witness {
    pub(crate) node: Node,
    pub(crate) hosts: Vec<String>,
}

/// What proves the gateway's LAN once it has applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Proof {
    /// Every one of these nodes takes a new login, by name with its addresses.
    Nodes(Vec<(Node, Vec<String>)>),
    /// The applying admin's browser answers a ping from the gateway.
    Browser(IpAddr),
    /// One of these LAN neighbours answers a ping from the gateway.
    Neighbours(Vec<IpAddr>),
}

impl Proof {
    /// Finds the witnesses: the `nodes` that take a login now; else `browser`, if it answers a
    /// ping from the gateway over `remote`; else the LAN neighbours in `facts` that do. `None`
    /// when nothing answers.
    pub(crate) async fn gather(
        shared: &Shared,
        remote: &dyn Remote,
        facts: &NodeFacts,
        nodes: Vec<Witness>,
        browser: Option<IpAddr>,
    ) -> Option<Self> {
        let online = join_all(
            nodes
                .iter()
                .map(|witness| logs_in(shared, &witness.node, &witness.hosts)),
        )
        .await;
        let online: Vec<(Node, Vec<String>)> = nodes
            .into_iter()
            .zip(online)
            .filter(|(_, online)| *online)
            .map(|(witness, _)| (witness.node, witness.hosts))
            .collect();
        if !online.is_empty() {
            return Some(Self::Nodes(online));
        }
        if let Some(ip) = browser.filter(|ip| usable(*ip))
            && ping(remote, ip).await
        {
            return Some(Self::Browser(ip));
        }
        let candidates = neighbours(facts, browser);
        let answered = join_all(candidates.iter().map(|ip| ping(remote, *ip))).await;
        let found: Vec<IpAddr> = candidates
            .into_iter()
            .zip(answered)
            .filter_map(|(ip, answered)| answered.then_some(ip))
            .collect();
        (!found.is_empty()).then_some(Self::Neighbours(found))
    }

    /// What is missing while the proof doesn't hold, pinging from the gateway over `remote`.
    pub(crate) async fn missing(&self, shared: &Shared, remote: &dyn Remote) -> Option<String> {
        match self {
            Self::Nodes(nodes) => {
                let online = join_all(
                    nodes
                        .iter()
                        .map(|(node, hosts)| logs_in(shared, node, hosts)),
                )
                .await;
                let lost: Vec<&str> = nodes
                    .iter()
                    .zip(online)
                    .filter(|(_, online)| !online)
                    .map(|((node, _), _)| node.name.as_str())
                    .collect();
                (!lost.is_empty()).then(|| {
                    format!(
                        "{} took a login before the change but not since",
                        lost.join(", ")
                    )
                })
            }
            Self::Browser(ip) => (!ping(remote, *ip).await).then(|| {
                format!("Your browser's address {ip} answered before the change but not since")
            }),
            Self::Neighbours(ips) => {
                let answered = join_all(ips.iter().map(|ip| ping(remote, *ip))).await;
                (!answered.contains(&true)).then(|| {
                    format!(
                        "None of the LAN hosts that answered before the change answers since ({})",
                        list(ips)
                    )
                })
            }
        }
    }

    /// How the apply proves the LAN, for the plan's review.
    pub(crate) fn describe(&self) -> String {
        let how = match self {
            Self::Nodes(nodes) => {
                let names: Vec<&str> = nodes.iter().map(|(node, _)| node.name.as_str()).collect();
                format!("logs in to {} anew", names.join(", "))
            }
            Self::Browser(ip) => format!("pings your browser's address {ip}"),
            Self::Neighbours(ips) => format!("waits for one of {} to answer a ping", list(ips)),
        };
        format!(
            "This controller runs on it: once it applies, the apply {how} to prove its LAN, or \
             rolls back"
        )
    }
}

/// Why a change to the gateway this controller runs on is refused when nothing can prove its
/// LAN, ending with what to do then (`review again`).
pub(crate) fn unprovable(then: &str) -> String {
    format!(
        "This controller runs on it, so after a change only a host on its LAN can prove the LAN \
         still works, and none answered: no other adopted device takes a login, and neither your \
         browser nor a LAN neighbour answers a ping from it. Adopt an access point, or let a \
         wired host answer pings, then {then}"
    )
}

/// Whether `node` takes a login at one of `hosts`.
async fn logs_in(shared: &Shared, node: &Node, hosts: &[String]) -> bool {
    for host in hosts {
        if let Ok((_, remote)) = survey::login(shared, node, host).await {
            remote.close().await;
            return true;
        }
    }
    false
}

/// Whether `ip` answers one ping from the gateway within a second (BusyBox's `ping`).
async fn ping(remote: &dyn Remote, ip: IpAddr) -> bool {
    let family = if ip.is_ipv4() { "-4" } else { "-6" };
    let argv = ["ping", "-c", "1", "-W", "1", family, &ip.to_string()].map(str::to_owned);
    remote
        .exec(ExecRequest::new(argv))
        .await
        .is_ok_and(|output| output.status.success())
}

/// An address a ping can prove anything with: not this host, nor a group, nor link-local (which
/// needs a device).
fn usable(ip: IpAddr) -> bool {
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && match ip {
            IpAddr::V4(v4) => !v4.is_link_local() && !v4.is_broadcast(),
            IpAddr::V6(v6) => !v6.is_unicast_link_local(),
        }
}

/// The gateway's IPv4 neighbours inside its LAN subnets (not the WAN's), the reachable ones
/// first, at most [`NEIGHBOURS`], without `browser`.
fn neighbours(facts: &NodeFacts, browser: Option<IpAddr>) -> Vec<IpAddr> {
    let lan = |ip: &IpAddr| {
        let IpAddr::V4(v4) = ip else { return false };
        facts
            .interfaces
            .iter()
            .filter(|iface| !iface.name.starts_with("wan"))
            .any(|iface| {
                iface
                    .ipv4
                    .iter()
                    .any(|net| net.contains(v4) && net.addr() != *v4)
            })
    };
    let mut found: Vec<&uniwrt_model::facts::NeighborFacts> = facts
        .neighbors
        .iter()
        .filter(|n| usable(n.ip) && lan(&n.ip) && Some(n.ip) != browser)
        .collect();
    found.sort_by_key(|n| n.state != Some(uniwrt_model::facts::NeighborState::Reachable));
    let mut ips: Vec<IpAddr> = Vec::new();
    for neighbour in found {
        if !ips.contains(&neighbour.ip) {
            ips.push(neighbour.ip);
        }
    }
    ips.truncate(NEIGHBOURS);
    ips
}

fn list(ips: &[IpAddr]) -> String {
    ips.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use uniwrt_model::facts::{NeighborFacts, NeighborState, NodeFacts};

    use super::{neighbours, usable};

    fn neighbour(ip: &str, state: Option<NeighborState>) -> NeighborFacts {
        NeighborFacts {
            ip: ip.parse().unwrap(),
            mac: uniwrt_core::MacAddr::new([2, 0, 0, 0, 0, 9]),
            device: "br-lan".to_owned(),
            state,
            router: false,
        }
    }

    #[test]
    fn the_lan_s_neighbours_reachable_first() {
        let mut facts = NodeFacts::default();
        for (name, addr) in [("lan", "10.0.0.1/24"), ("wan", "198.51.100.2/24")] {
            facts.interfaces.push(crate::apply::tests::facts::interface(
                name, addr, true, false,
            ));
        }
        facts.neighbors = vec![
            neighbour("10.0.0.30", Some(NeighborState::Stale)),
            neighbour("198.51.100.1", Some(NeighborState::Reachable)),
            neighbour("10.0.0.20", Some(NeighborState::Reachable)),
            neighbour("10.0.0.30", None),
            neighbour("10.0.0.40", None),
            neighbour("fd12::20", Some(NeighborState::Reachable)),
        ];
        let ips: Vec<String> = neighbours(&facts, "10.0.0.40".parse().ok())
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(ips, ["10.0.0.20", "10.0.0.30"]);
        facts.neighbors = (10..30)
            .map(|i| neighbour(&format!("10.0.0.{i}"), None))
            .collect();
        assert_eq!(neighbours(&facts, None).len(), super::NEIGHBOURS);
    }

    #[test]
    fn only_addresses_a_ping_proves_anything_with() {
        for ip in ["10.0.0.20", "fd12::20", "2001:db8::1"] {
            assert!(usable(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "127.0.0.1",
            "::1",
            "0.0.0.0",
            "224.0.0.1",
            "169.254.1.1",
            "fe80::1",
        ] {
            assert!(!usable(ip.parse().unwrap()), "{ip}");
        }
    }
}
