//! Backup lines that enter the site at an access point (features/wan.md, Lines at access
//! points; D-169): the AP NATs its uplink (a neighbour's Wi-Fi, a port or a USB tether) and hands
//! it to the gateway over a VLAN of its own, where mwan3 fails over to it after the WAN and
//! [`Failover`](super::gateway::Failover)'s backup, in the list's order.

use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};
use uniwrt_core::{Ipv4Net, MacAddr, NodeId};

use super::{SecretRef, gateway::BackupProto, node::NodeConfig};
use crate::{facts::RadioFacts, wifi::Band};

/// The most lines a site has.
pub const MAX_LINES: usize = 8;

/// The highest line id: its /30 is the last whole one of a /24.
pub const MAX_LINE_ID: u8 = 63;

/// The routing table on the AP that what arrives over the transit is routed by.
pub const UPLINK_TABLE: u32 = 100;

/// The subnet the lines' transits come from unless the site says otherwise.
pub const TRANSIT: Ipv4Net = Ipv4Net::new_assert(Ipv4Addr::new(172, 31, 255, 0), 24);

/// The default of `WanConfig::transit`.
pub(super) const fn transit() -> Ipv4Net {
    TRANSIT
}

/// One line at an access point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ApLine {
    /// 1 to [`MAX_LINE_ID`]: it names the gateway's interface (`wanl<id>`) and picks the
    /// line's /30 of the transit.
    pub id: u8,
    /// The access point it enters at.
    pub node: NodeId,
    /// The VLAN that carries it from the AP to the gateway, which nothing else uses.
    pub vlan: u16,
    pub uplink: Uplink,
    /// How the AP gets its address on the uplink.
    pub proto: BackupProto,
}

impl ApLine {
    /// The gateway's address on the transit and the AP's, in the line's /30 of `transit`;
    /// `None` when the transit is too small for the id.
    pub fn addresses(&self, transit: Ipv4Net) -> Option<(Ipv4Addr, Ipv4Addr)> {
        let base = u32::from(transit.network()).checked_add(4 * u32::from(self.id))?;
        let last = base + 3;
        (self.id >= 1 && transit.contains(&Ipv4Addr::from(last)))
            .then(|| (Ipv4Addr::from(base + 1), Ipv4Addr::from(base + 2)))
    }

    /// The line's /30 of `transit`.
    pub fn subnet(&self, transit: Ipv4Net) -> Option<Ipv4Net> {
        let (gateway, _) = self.addresses(transit)?;
        Ipv4Net::new(gateway, 30).ok().map(|net| net.trunc())
    }

    /// The gateway's interface for it.
    pub fn interface(&self) -> String {
        format!("wanl{}", self.id)
    }

    /// The radio a Wi-Fi line's client goes on, of the AP's `radios`: the first enabled radio of
    /// its band that isn't `mesh` (not disabled by a node override in `config` or by the facts),
    /// the radio carrying the mesh. Render puts the client there and the RF planner leaves it
    /// alone, as the upstream sets its channel. `None` for another uplink or no such radio.
    pub fn client_radio<'a>(
        &self,
        radios: &'a [RadioFacts],
        mesh: Option<&str>,
        config: Option<&NodeConfig>,
    ) -> Option<&'a RadioFacts> {
        let Uplink::Wifi { band, .. } = &self.uplink else {
            return None;
        };
        let off = |name: &str| {
            config.is_some_and(|config| {
                config
                    .radios
                    .iter()
                    .any(|radio| radio.radio == name && radio.disabled)
            })
        };
        radios.iter().find(|radio| {
            radio.band == *band
                && Some(radio.name.as_str()) != mesh
                && !radio.disabled
                && !off(&radio.name)
        })
    }
}

/// Where the AP's line comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Uplink {
    /// A Wi-Fi network the AP joins as a client, on its radio of `band`, whose channel then
    /// follows the upstream's.
    Wifi {
        band: Band,
        ssid: String,
        /// Joins only this access point of the network.
        bssid: Option<MacAddr>,
        security: UplinkSecurity,
        /// Required unless the network is open.
        passphrase: Option<SecretRef>,
    },
    /// One of the AP's Ethernet ports, taken out of its bridge, on a VLAN when tagged.
    Port { port: String, vlan: Option<u16> },
    /// A phone or modem tethered over USB (RNDIS or CDC Ethernet), usually `usb0`.
    Usb { device: String },
}

/// How the AP joins a Wi-Fi uplink.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum UplinkSecurity {
    Open,
    /// WPA2-PSK.
    Wpa2,
    /// WPA2/WPA3 transition: SAE where the network offers it, else PSK.
    Wpa2Wpa3,
    /// WPA3-SAE.
    Wpa3,
}

impl UplinkSecurity {
    pub const fn needs_passphrase(self) -> bool {
        !matches!(self, Self::Open)
    }
}
