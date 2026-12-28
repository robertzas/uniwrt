//! The first-boot script's shell helpers, run by the host's `sh` against a stub `uci`: on a
//! swconfig board the WAN's user port moves into the LAN `switch_vlan` and the CPU VLAN device
//! (`eth0.2`) is not bridged.

#![allow(clippy::unwrap_used)]

use std::{fs, os::unix::fs::PermissionsExt as _, path::Path, process::Command};

use uniwrt_model::node::NodeRole;
use uniwrt_node::ztp::{Endpoint, first_boot};

const KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIK0wmN/Cr3JXqmLW7u+g9pTh+wyqDHpSQEIQczXkVx9q uniwrt";

const UCI: &str = r#"#!/bin/sh
[ "$1" = "-q" ] && shift
cmd=$1; shift
state=$UCI_STATE
key_of() { pkg=${1%%.*}; rest=${1#*.}; }
case $cmd in
get)
  key_of "$1"; sec=${rest%%.*}; opt=${rest#*.}
  [ -f "$state/$sec.$opt" ] || exit 1
  cat "$state/$sec.$opt"
  ;;
show)
  while read -r sec kind; do
    printf 'network.%s=%s\n' "$sec" "$kind"
  done <"$state/sections"
  ;;
set)
  key=${1%%=*}; value=${1#*=}
  key_of "$key"; sec=${rest%%.*}; opt=${rest#*.}
  printf '%s' "$value" >"$state/$sec.$opt"
  ;;
add_list)
  key=${1%%=*}; value=${1#*=}
  key_of "$key"; sec=${rest%%.*}; opt=${rest#*.}
  if [ -s "$state/$sec.$opt" ]; then
    printf '%s %s' "$(cat "$state/$sec.$opt")" "$value" >"$state/$sec.$opt"
  else
    printf '%s' "$value" >"$state/$sec.$opt"
  fi
  ;;
del_list)
  key=${1%%=*}; value=${1#*=}
  key_of "$key"; sec=${rest%%.*}; opt=${rest#*.}
  [ -f "$state/$sec.$opt" ] || exit 0
  keep=''
  for item in $(cat "$state/$sec.$opt"); do
    [ "$item" = "$value" ] || keep="${keep:+$keep }$item"
  done
  if [ -n "$keep" ]; then
    printf '%s' "$keep" >"$state/$sec.$opt"
  else
    rm -f "$state/$sec.$opt"
  fi
  ;;
delete)
  key_of "$1"
  case $rest in
  *.*)
    sec=${rest%%.*}; opt=${rest#*.}
    rm -f "$state/$sec.$opt"
    ;;
  *)
    grep -v "^$rest " "$state/sections" >"$state/sections.new" &&
      mv "$state/sections.new" "$state/sections"
    rm -f "$state/$rest".*
    ;;
  esac
  ;;
esac
"#;

fn write_prop(dir: &Path, name: &str, value: &str) {
    fs::write(dir.join(name), value).unwrap();
}

#[test]
fn a_swconfig_wan_port_moves_into_the_lan_vlan_and_not_the_bridge() {
    let script = first_boot(
        KEY,
        &[Endpoint {
            host: "uniwrt.lan".to_owned(),
            port: 443,
        }],
        NodeRole::Ap,
        None,
    )
    .unwrap();
    let start = script.find("bridge_wan() {").expect("the helper");
    let end = script
        .find("\nif [ \"$ROLE\" != gateway ]")
        .expect("its call");
    let helper = &script[start..end];

    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(&state).unwrap();
    fs::write(
        state.join("sections"),
        "dev_lan device\nlan interface\nwan interface\nwan6 interface\nsw switch\nv1 switch_vlan\nv2 switch_vlan\nv3 switch_vlan\n",
    )
    .unwrap();
    write_prop(&state, "dev_lan.name", "br-lan");
    // A stock-style bridge that still lists the WAN CPU VLAN device: it must be dropped.
    write_prop(&state, "dev_lan.ports", "eth0.1 eth0.2");
    write_prop(&state, "lan.device", "br-lan");
    write_prop(&state, "wan.device", "eth0.2");
    write_prop(&state, "wan6.device", "eth0.2");
    write_prop(&state, "sw.name", "switch0");
    write_prop(&state, "v1.device", "switch0");
    write_prop(&state, "v1.vlan", "1");
    write_prop(&state, "v1.ports", "2 3 4 5 0t");
    write_prop(&state, "v2.device", "switch0");
    write_prop(&state, "v2.vlan", "2");
    write_prop(&state, "v2.ports", "1 0t");
    // A guest VLAN on the same switch must not receive the WAN port.
    write_prop(&state, "v3.device", "switch0");
    write_prop(&state, "v3.vlan", "3");
    write_prop(&state, "v3.ports", "2t 0t");

    let bin = root.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let uci = bin.join("uci");
    fs::write(&uci, UCI).unwrap();
    fs::set_permissions(&uci, fs::Permissions::from_mode(0o755)).unwrap();
    let helper_file = root.path().join("helper.sh");
    fs::write(&helper_file, format!("{helper}\nbridge_wan\n")).unwrap();

    let output = Command::new("sh")
        .arg(&helper_file)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("UCI_STATE", &state)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // The CPU VLAN device is removed from the bridge; the WAN user port joins VLAN 1, and the
    // WAN VLAN, wan and wan6 go.
    assert_eq!(
        fs::read_to_string(state.join("dev_lan.ports")).unwrap(),
        "eth0.1"
    );
    assert_eq!(
        fs::read_to_string(state.join("v1.ports")).unwrap(),
        "2 3 4 5 0t 1"
    );
    assert_eq!(
        fs::read_to_string(state.join("v3.ports")).unwrap(),
        "2t 0t",
        "the guest VLAN keeps its ports"
    );
    for gone in [
        "v2.device",
        "v2.vlan",
        "v2.ports",
        "wan.device",
        "wan6.device",
    ] {
        assert!(!state.join(gone).exists(), "{gone}");
    }
    let sections = fs::read_to_string(state.join("sections")).unwrap();
    for gone in ["v2 ", "wan ", "wan6 "] {
        assert!(!sections.contains(gone), "{sections}");
    }
}

/// Runs `bridge_wan` from the generated script against the stub `uci` and the state directory.
fn run_bridge_wan(root: &Path, state: &Path) {
    let script = first_boot(
        KEY,
        &[Endpoint {
            host: "uniwrt.lan".to_owned(),
            port: 443,
        }],
        NodeRole::Ap,
        None,
    )
    .unwrap();
    let start = script.find("bridge_wan() {").expect("the helper");
    let end = script
        .find("\nif [ \"$ROLE\" != gateway ]")
        .expect("its call");
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let uci = bin.join("uci");
    fs::write(&uci, UCI).unwrap();
    fs::set_permissions(&uci, fs::Permissions::from_mode(0o755)).unwrap();
    let helper_file = root.join("helper.sh");
    fs::write(
        &helper_file,
        format!("{}\nbridge_wan\n", &script[start..end]),
    )
    .unwrap();
    let output = Command::new("sh")
        .arg(&helper_file)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("UCI_STATE", state)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_dsa_8021q_wan_bridges_its_underlying_port_not_the_vlan_device() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(&state).unwrap();
    fs::write(
        state.join("sections"),
        "dev_lan device\ndev_wan device\nlan interface\nwan interface\nwan6 interface\n",
    )
    .unwrap();
    write_prop(&state, "dev_lan.name", "br-lan");
    write_prop(&state, "dev_lan.ports", "eth0");
    write_prop(&state, "dev_wan.name", "eth1.2");
    write_prop(&state, "dev_wan.type", "8021q");
    write_prop(&state, "dev_wan.ifname", "eth1");
    write_prop(&state, "dev_wan.vid", "2");
    write_prop(&state, "lan.device", "br-lan");
    write_prop(&state, "wan.device", "eth1.2");
    write_prop(&state, "wan6.device", "eth1.2");

    run_bridge_wan(root.path(), &state);
    assert_eq!(
        fs::read_to_string(state.join("dev_lan.ports")).unwrap(),
        "eth0 eth1"
    );
    let sections = fs::read_to_string(state.join("sections")).unwrap();
    for gone in ["wan ", "wan6 "] {
        assert!(
            !sections.lines().any(|line| line.starts_with(gone)),
            "{sections}"
        );
    }
}

#[test]
fn config_modes_preserve_existing_files_without_stat_and_make_new_ones_readable() {
    let script = first_boot(
        KEY,
        &[Endpoint {
            host: "uniwrt.lan".to_owned(),
            port: 443,
        }],
        NodeRole::Ap,
        None,
    )
    .unwrap();
    let start = script.find("config_modes=''").expect("the mode helpers");
    let end = script.find("\nsave_config_modes\n").expect("their call");
    let helper = script[start..end].replace("/etc/config", "\"$CONFIG_DIR\"");
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config");
    fs::create_dir_all(&config).unwrap();
    let file = |name: &str, mode: u32| {
        let path = config.join(name);
        fs::write(&path, "config test\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    };
    file("network", 0o600);
    file("dhcp", 0o600);
    file("dropbear", 0o600);
    file("firewall", 0o644);
    file("wireless", 0o640);
    // A BusyBox-like PATH: the tools the mode helpers need, and no `stat`.
    let bin = root.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    for tool in ["sh", "ls", "cut", "tr", "chmod"] {
        let found = Command::new("sh")
            .args(["-c", &format!("command -v {tool}")])
            .output()
            .unwrap();
        let target = String::from_utf8(found.stdout).unwrap();
        let target = target.trim();
        assert!(!target.is_empty(), "{tool} is installed");
        std::os::unix::fs::symlink(target, bin.join(tool)).unwrap();
    }
    assert!(!bin.join("stat").exists());
    let helper_file = root.path().join("helper.sh");
    fs::write(
        &helper_file,
        format!(
            "CONFIG_DIR='{}'\n{helper}\nsave_config_modes\n\
             chmod 0600 \"$CONFIG_DIR\"/*\n\
             printf 'config new\\n' >\"$CONFIG_DIR/created\"\n\
             chmod 0600 \"$CONFIG_DIR/created\"\n\
             restore_config_modes\n",
            config.display()
        ),
    )
    .unwrap();
    let output = Command::new("sh")
        .arg(&helper_file)
        .env("PATH", &bin)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let mode = |name: &str| {
        fs::metadata(config.join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    for private in ["network", "dhcp", "dropbear"] {
        assert_eq!(
            mode(private),
            0o600,
            "an existing private file stays private: {private}"
        );
    }
    assert_eq!(
        mode("firewall"),
        0o644,
        "an existing readable file is restored"
    );
    assert_eq!(mode("wireless"), 0o640, "an existing mode is kept exactly");
    assert_eq!(mode("created"), 0o644, "a new config file is readable");
}

#[test]
fn a_dotless_declared_non_bridge_wan_bridges_its_ifname() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(&state).unwrap();
    fs::write(
        state.join("sections"),
        "dev_lan device\ndev_wan device\nlan interface\nwan interface\nwan6 interface\n",
    )
    .unwrap();
    write_prop(&state, "dev_lan.name", "br-lan");
    write_prop(&state, "dev_lan.ports", "lan1");
    write_prop(&state, "dev_wan.name", "wan");
    write_prop(&state, "dev_wan.type", "macvlan");
    write_prop(&state, "dev_wan.ifname", "eth1");
    write_prop(&state, "lan.device", "br-lan");
    write_prop(&state, "wan.device", "wan");
    write_prop(&state, "wan6.device", "wan");

    run_bridge_wan(root.path(), &state);
    assert_eq!(
        fs::read_to_string(state.join("dev_lan.ports")).unwrap(),
        "lan1 eth1",
        "as in staging.rs: the declared device's ifname is the port"
    );
    let sections = fs::read_to_string(state.join("sections")).unwrap();
    for gone in ["wan ", "wan6 "] {
        assert!(
            !sections.lines().any(|line| line.starts_with(gone)),
            "{sections}"
        );
    }
}

#[test]
fn a_dotted_wan_without_a_device_section_bridges_its_parent() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(&state).unwrap();
    fs::write(
        state.join("sections"),
        "dev_lan device\nlan interface\nwan interface\nwan6 interface\n",
    )
    .unwrap();
    write_prop(&state, "dev_lan.name", "br-lan");
    write_prop(&state, "dev_lan.ports", "eth0");
    write_prop(&state, "lan.device", "br-lan");
    write_prop(&state, "wan.device", "eth2.7");
    write_prop(&state, "wan6.device", "eth2.7");

    run_bridge_wan(root.path(), &state);
    let ports = fs::read_to_string(state.join("dev_lan.ports")).unwrap();
    assert_eq!(ports, "eth0 eth2");
    assert!(!ports.contains("eth2.7"), "{ports}");
}
