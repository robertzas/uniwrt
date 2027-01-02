//! The radio, mesh and batman-adv settings the simulated nodes follow from their
//! `/etc/config/wireless` and `/etc/config/network`.

use uniwrt_uci::{Package, Section};

use super::{Node, Radio};
use crate::render::{
    config::{AccessPoints, aps_from_package, iface_name},
    wifi::SSID,
};

/// Applies the node's current `wireless` and `network` files to its radios, mesh point and
/// batman-adv settings.
pub(crate) fn apply_config(node: &mut Node, wireless: Option<&str>, network: Option<&str>) {
    if let Some(package) = wireless.and_then(|text| uniwrt_uci::parse("wireless", text).ok()) {
        let aps = aps_from_package(&package);
        radios(&mut node.radios, &package, &aps);
        mesh(node, &package);
    }
    if let Some(package) = network.and_then(|text| uniwrt_uci::parse("network", text).ok()) {
        batman(node, &package);
    }
}

fn radios(radios: &mut [Radio; 2], package: &Package, aps: &AccessPoints) {
    for device in package.sections_of("wifi-device") {
        let Some(index) = radio_index(device) else {
            continue;
        };
        let Some(radio) = radios.get_mut(index) else {
            continue;
        };
        if let Some(channel) = device.option("channel").and_then(|c| c.parse::<u8>().ok()) {
            radio.channel = channel;
        }
        if let Some(htmode) = device.option("htmode") {
            radio.htmode = String::from(htmode);
            radio.width_mhz = width(htmode).unwrap_or(radio.width_mhz);
        }
        radio.disabled = flag(device.option("disabled"), false);
        radio.txpower = match device.option("txpower") {
            Some(power) => power.parse::<u8>().map_or(radio.txpower, |dbm| dbm.min(30)),
            None => radio.band.default_txpower(),
        };
    }
    for (index, radio) in radios.iter_mut().enumerate() {
        radio.aps = if aps.any_iface {
            let device = format!("radio{index}");
            aps.list
                .iter()
                .filter(|(_, on, _)| *on == device)
                .map(|(_, _, ssid)| ssid.clone())
                .collect()
        } else {
            vec![SSID.to_owned()]
        };
    }
}

fn radio_index(section: &Section) -> Option<usize> {
    match section.option("band") {
        Some("2g") => return Some(0),
        Some("5g") => return Some(1),
        _ => {}
    }
    let index = section
        .name
        .as_deref()?
        .strip_prefix("radio")?
        .parse()
        .ok()?;
    (index < 2).then_some(index)
}

fn width(htmode: &str) -> Option<u32> {
    if htmode == "NOHT" {
        return Some(20);
    }
    let digits: String = htmode
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let width = digits.parse::<u32>().ok()?;
    matches!(width, 20 | 40 | 80 | 160 | 320).then_some(width)
}

fn flag(value: Option<&str>, default: bool) -> bool {
    match value {
        Some("1" | "on" | "true" | "yes" | "enabled") => true,
        Some("0" | "off" | "false" | "no" | "disabled") => false,
        _ => default,
    }
}

fn mesh(node: &mut Node, package: &Package) {
    let found = package
        .sections_of("wifi-iface")
        .enumerate()
        .find_map(|(position, iface)| {
            if iface.option("mode") != Some("mesh") || flag(iface.option("disabled"), false) {
                return None;
            }
            let radio = iface
                .option("device")?
                .strip_prefix("radio")?
                .parse::<usize>()
                .ok()?;
            if radio >= 2 || node.radios[radio].disabled {
                return None;
            }
            Some((
                radio,
                iface_name(iface, position),
                iface
                    .option("mesh_id")
                    .unwrap_or(crate::render::wifi::MESH_ID)
                    .to_owned(),
                iface
                    .get("network")
                    .and_then(|network| network.items().first().cloned()),
            ))
        });
    if let Some((radio, section, id, network)) = found {
        node.mesh_radio = Some(radio);
        node.mesh_section = Some(section);
        node.mesh_id = Some(id);
        node.mesh_network = network;
    } else {
        node.mesh_radio = None;
        node.mesh_section = None;
        node.mesh_id = None;
        node.mesh_network = None;
    }
}

fn batman(node: &mut Node, package: &Package) {
    // Defaults when the config has no bat0, or a bat0 section omits an option: keep no stale
    // setting from the config it replaced.
    "BATMAN_IV".clone_into(&mut node.routing_algo);
    "off".clone_into(&mut node.gw_mode);
    let Some(bat0) = package
        .sections_of("interface")
        .find(|section| section.name.as_deref() == Some("bat0"))
    else {
        node.bat0 = false;
        return;
    };
    node.bat0 = true;
    if let Some(algo) = bat0.option("routing_algo") {
        algo.clone_into(&mut node.routing_algo);
    }
    if let Some(mode) = bat0.option("gw_mode") {
        mode.clone_into(&mut node.gw_mode);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SimConfig;
    use crate::world::{World, radio::Band};
    use uniwrt_core::Timestamp;

    #[test]
    fn radios_mesh_and_batman_follow_the_files() {
        let mut world = World::new(
            &SimConfig::default(),
            Timestamp::from_unix_ms(1_793_245_539_000),
        );
        let node = &mut world.nodes[1];
        let wireless = "
config wifi-device 'radio0'
	option band '2g'
	option channel '11'
	option htmode 'HT40'
config wifi-device 'radio1'
	option band '5g'
	option channel '149'
	option htmode 'HE80'
	option disabled '1'
config wifi-iface
	option device 'radio0'
	option mode 'mesh'
	option mesh_id 'new-mesh'
	option network 'uw_mesh'
";
        let network = "
config interface 'bat0'
	option proto 'batadv'
	option routing_algo 'BATMAN_V'
	option gw_mode 'off'
";
        apply_config(node, Some(wireless), Some(network));
        assert_eq!(
            (
                node.radios[0].channel,
                node.radios[0].width_mhz,
                node.radios[0].disabled
            ),
            (11, 40, false)
        );
        assert_eq!(
            (
                node.radios[1].channel,
                node.radios[1].width_mhz,
                node.radios[1].disabled
            ),
            (149, 80, true)
        );
        assert_eq!(node.mesh_radio, Some(0));
        assert_eq!(node.mesh_band(), Some(Band::G2));
        assert_eq!(node.mesh_id.as_deref(), Some("new-mesh"));
        assert_eq!(node.mesh_network.as_deref(), Some("uw_mesh"));
        assert_eq!(node.routing_algo, "BATMAN_V");
        assert_eq!(node.gw_mode, "off");
        assert!(node.bat0);
    }

    #[test]
    fn a_stale_mesh_on_a_disabled_radio_yields_to_an_enabled_one() {
        let mut world = World::new(
            &SimConfig::default(),
            Timestamp::from_unix_ms(1_793_245_539_000),
        );
        let node = &mut world.nodes[1];
        let wireless = "
config wifi-device 'radio0'
	option band '2g'
	option channel '6'
	option htmode 'HT20'
config wifi-device 'radio1'
	option band '5g'
	option channel '36'
	option htmode 'HE80'
	option disabled '1'
config wifi-iface 'stale_mesh'
	option device 'radio1'
	option mode 'mesh'
	option mesh_id 'stale'
config wifi-iface 'working_mesh'
	option device 'radio0'
	option mode 'mesh'
	option mesh_id 'working'
	option network 'uw_mesh'
";
        apply_config(node, Some(wireless), None);
        assert_eq!(node.mesh_radio, Some(0));
        assert_eq!(node.mesh_section.as_deref(), Some("working_mesh"));
        assert_eq!(node.mesh_id.as_deref(), Some("working"));
        assert_eq!(node.mesh_network.as_deref(), Some("uw_mesh"));
        assert_eq!(node.mesh_ifname().as_deref(), Some("phy0-mesh0"));

        // Only a mesh on the disabled radio: no mesh comes up.
        let stale_only = wireless
            .split("config wifi-iface 'working_mesh'")
            .next()
            .unwrap_or(wireless);
        apply_config(node, Some(stale_only), None);
        assert_eq!(node.mesh_radio, None);
        assert_eq!(node.mesh_id, None);
        assert_eq!(node.mesh_ifname(), None);
    }

    #[test]
    fn txpower_from_wireless_reaches_the_radio_and_its_signals() {
        let mut world = World::new(
            &SimConfig::default(),
            Timestamp::from_unix_ms(1_793_245_539_000),
        );
        let spot = world.clients[0].pos;
        let before_client = world.signal_at(1, Band::G5, spot, 0.0);
        let before_mesh = world.mesh_signal(1, 0);
        let node = &mut world.nodes[1];
        apply_config(
            node,
            Some(
                "config wifi-device 'radio0'\n\toption band '2g'\n\toption channel '6'\n\
                 \toption htmode 'HT20'\n\toption txpower '12'\n\
                 config wifi-device 'radio1'\n\toption band '5g'\n\toption channel '36'\n\
                 \toption htmode 'HE80'\n\toption txpower '10'\n\
                 config wifi-iface 'mesh'\n\toption device 'radio1'\n\toption mode 'mesh'\n\
                 \toption mesh_id 'm'\n",
            ),
            None,
        );
        assert_eq!((node.radios[0].txpower, node.radios[1].txpower), (12, 10));
        let after_client = world.signal_at(1, Band::G5, spot, 0.0);
        let after_mesh = world.mesh_signal(1, 0);
        assert!((after_client - before_client + 13.0).abs() < 1e-6);
        assert!((after_mesh - before_mesh + 13.0).abs() < 1e-6);
    }

    #[test]
    fn removing_bat0_resets_batman_and_readding_restores_it() {
        let mut world = World::new(
            &SimConfig::default(),
            Timestamp::from_unix_ms(1_793_245_539_000),
        );
        let node = &mut world.nodes[1];
        let network = "
config interface 'bat0'
	option proto 'batadv'
	option routing_algo 'BATMAN_V'
	option gw_mode 'server'
";
        apply_config(node, None, Some(network));
        assert!(node.bat0);
        assert_eq!(
            (node.routing_algo.as_str(), node.gw_mode.as_str()),
            ("BATMAN_V", "server")
        );

        // A batch removal leaves no bat0 section: it is gone and no stale options remain.
        let without = "
config interface 'lan'
	option device 'br-lan'
	option proto 'static'
";
        apply_config(node, None, Some(without));
        assert!(!node.bat0);
        assert_eq!(
            (node.routing_algo.as_str(), node.gw_mode.as_str()),
            ("BATMAN_IV", "off")
        );

        // Re-adding bat0 without options uses batman-adv's defaults, not the old values.
        apply_config(
            node,
            None,
            Some("config interface 'bat0'\n\toption proto 'batadv'\n"),
        );
        assert!(node.bat0);
        assert_eq!(
            (node.routing_algo.as_str(), node.gw_mode.as_str()),
            ("BATMAN_IV", "off")
        );
    }
}
