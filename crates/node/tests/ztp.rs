//! The first-boot script of zero-touch images on OpenWrt (features/adoption.md, Path B; D-102),
//! run by `scripts/test-agent.sh` per image (`UNIWRT_ZTP_IMAGE`): a stand-in controller
//! (dnsmasq giving leases and `uniwrt.lan`, uhttpd over TLS answering the hello) and a device
//! booted with the script in `/etc/uci-defaults`, a second network giving it a WAN port. The
//! device must take a lease on its LAN bridge (its WAN port in it), serve no DHCP, trust the
//! controller's key, lock root's password, call home past an address that fails, and disable
//! its service once adopted. The one-liner (Path D, D-103) runs the same script on a live
//! device with a token: a hash that doesn't match runs nothing; one that does leaves the device
//! the same, its hello carrying the token.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    env,
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

use uniwrt_model::{node::NodeRole, ztp::ZtpHello};
use uniwrt_node::{
    ControllerKey, HostKey,
    ztp::{Endpoint, first_boot, one_liner},
};

/// Each test's networks: `172.31.<net>.0/24`, the controller at `.2`.
fn controller_ip(net: u8) -> String {
    format!("172.31.{net}.2")
}

/// The stand-in controller: a certificate, the hello's CGI (keeps each body, which uclient-fetch
/// sends chunked, and answers `adopted`), dnsmasq, then uhttpd.
const CONTROLLER: &str = r#"
set -e
px5g selfsigned -newkey ec -pkeyopt ec_paramgen_curve:P-256 -days 2 -keyout /tmp/key -out /tmp/cert \
  -subj /CN=uniwrt.lan 2>/dev/null
mkdir -p /www/api/v1/ztp /tmp/hellos
cat >/www/api/v1/ztp/hello <<'CGI'
#!/bin/sh
n=$(ls /tmp/hellos | wc -l)
cat >"/tmp/hellos/$n.json"
printf 'Status: 200 OK\r\nContent-Type: application/json\r\n\r\n{"state":"adopted"}'
CGI
chmod 755 /www/api/v1/ztp/hello
dnsmasq --port=53 --no-resolv --address=/uniwrt.lan/172.31.77.2 \
  --dhcp-range=172.31.77.100,172.31.77.150,255.255.255.0,1h --dhcp-leasefile=/tmp/leases --pid-file= --user=root
exec uhttpd -f -s 0.0.0.0:443 -C /tmp/cert -K /tmp/key -h /www -x /api/v1/ztp
"#;

/// The device boots as OpenWrt does: its resolver follows `/tmp/resolv.conf` (Docker mounts its
/// own over `/etc/resolv.conf`; unmounting it needs `SYS_ADMIN`).
const DEVICE: &str = "umount /etc/resolv.conf && ln -sf /tmp/resolv.conf /etc/resolv.conf \
    && exec /sbin/init";

struct Lab {
    names: Vec<(&'static str, String)>,
}

impl Lab {
    fn new() -> Self {
        Self { names: Vec::new() }
    }

    fn keep(&mut self, kind: &'static str, name: &str) {
        self.names.push((kind, name.to_owned()));
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for (kind, name) in self.names.iter().rev() {
            let args: &[&str] = if *kind == "container" {
                &["rm", "-f"]
            } else {
                &["network", "rm"]
            };
            let _ = Command::new("docker").args(args).arg(name).output();
        }
    }
}

fn docker(args: &[&str]) -> Output {
    let output = Command::new("docker").args(args).output().unwrap();
    assert!(
        output.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn exec(container: &str, script: &str) -> Option<String> {
    let output = Command::new("docker")
        .args(["exec", container, "/bin/sh", "-c", script])
        .output()
        .unwrap();
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn wait_for(what: &str, limit: Duration, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < limit, "{what} within {limit:?}");
        thread::sleep(Duration::from_millis(500));
    }
}

/// The stand-in controller, then the device booting `script` from `/etc/uci-defaults` (if
/// any), on networks of their own (`172.31.<net>.0/24` for the LAN): (the controller, the
/// device).
fn boot(lab: &mut Lab, image: &str, script: Option<&str>, net: u8) -> (String, String) {
    let tag = format!("uniwrt-ztp-{}", std::process::id());
    let (lan, wan) = (format!("{tag}-lan"), format!("{tag}-wan"));
    let (controller, device) = (format!("{tag}-controller"), format!("{tag}-device"));

    // Docker hands out .2–.63 only; dnsmasq leases .100–.150.
    docker(&[
        "network",
        "create",
        "--subnet",
        &format!("172.31.{net}.0/24"),
        "--ip-range",
        &format!("172.31.{net}.0/26"),
        &lan,
    ]);
    lab.keep("network", &lan);
    docker(&["network", "create", "--internal", &wan]);
    lab.keep("network", &wan);
    docker(&[
        "run",
        "-d",
        "--network",
        &lan,
        "--ip",
        &controller_ip(net),
        "--cap-add",
        "NET_ADMIN",
        "--name",
        &controller,
        image,
        "/bin/sh",
        "-c",
        &CONTROLLER.replace("172.31.77.", &format!("172.31.{net}.")),
    ]);
    lab.keep("container", &controller);

    // eth0 on the LAN network, eth1 (the WAN port) on the other.
    docker(&[
        "create",
        "--network",
        &lan,
        "--cap-add",
        "NET_ADMIN",
        "--cap-add",
        "SYS_ADMIN",
        "--name",
        &device,
        image,
        "/bin/sh",
        "-c",
        DEVICE,
    ]);
    lab.keep("container", &device);
    docker(&["network", "connect", &wan, &device]);
    if let Some(script) = script {
        copy(script, &format!("{device}:/etc/uci-defaults/99-uniwrt"));
    }
    docker(&["start", &device]);

    (controller, device)
}

/// The device's port on the Docker network whose name ends with `suffix`, found by its MAC.
fn port_on(device: &str, suffix: &str) -> String {
    let template =
        "{{range $name, $net := .NetworkSettings.Networks}}{{$name}} {{$net.MacAddress}}\n{{end}}";
    let output = docker(&["inspect", "-f", template, device]);
    let networks = String::from_utf8_lossy(&output.stdout);
    let mac = networks
        .lines()
        .find_map(|line| {
            line.split_once(' ')
                .filter(|(name, _)| name.ends_with(suffix))
        })
        .map(|(_, mac)| mac.to_lowercase())
        .expect("the device is on the network");
    exec(
        device,
        &format!("grep -l '^{mac}$' /sys/class/net/eth*/address | cut -d/ -f5"),
    )
    .expect("a port with that MAC")
}

/// Writes `text` to `target` (`container:path`).
fn copy(text: &str, target: &str) {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), text).unwrap();
    // uhttpd serves only what everyone may read.
    std::fs::set_permissions(
        file.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o644),
    )
    .unwrap();
    docker(&["cp", file.path().to_str().unwrap(), target]);
}

/// A lease on the bridge with the WAN port in it, no DHCP served, only the controller's key
/// (`line`) let in, and root's password locked.
fn safe_to_plug_in(device: &str, line: &str, net: u8, wan: &str) {
    // Safe to plug in anywhere: a lease on the bridge, the WAN port in it, no DHCP served.
    let uci = |key: &str| exec(device, &format!("uci -q get {key}"));
    assert_eq!(uci("network.lan.proto").as_deref(), Some("dhcp"));
    assert_eq!(uci("network.lan.ipaddr"), None);
    assert_eq!(uci("network.wan"), None);
    assert_eq!(uci("dhcp.lan.ignore").as_deref(), Some("1"));
    assert!(
        uci("network.@device[0].ports")
            .unwrap()
            .split(' ')
            .any(|port| port == wan),
        "the WAN port joins the bridge"
    );
    let address = exec(device, "ip -4 -o addr show dev br-lan").unwrap();
    assert!(
        address.contains(&format!("inet 172.31.{net}.1")),
        "{address}"
    );
    assert_eq!(
        exec(device, "grep -l dhcp-range /var/etc/dnsmasq.conf.*"),
        None,
        "no DHCP served"
    );

    // The directory is root's alone (the adopted service leaves ztp.conf there).
    assert_eq!(
        exec(device, "ls -ld /etc/uniwrt | cut -c1-10").as_deref(),
        Some("drwx------")
    );
    // Existing `/etc/config` files keep their stock modes (config_generate and the stock rootfs
    // create them 0600); the script's umask does not expose or lock them away.
    for file in [
        "/etc/config/network",
        "/etc/config/dhcp",
        "/etc/config/dropbear",
    ] {
        assert_eq!(
            exec(device, &format!("ls -l {file} | cut -c1-10")).as_deref(),
            Some("-rw-------"),
            "{file}"
        );
    }
    assert_eq!(
        exec(device, "ls -l /etc/dropbear/authorized_keys | cut -c1-10").as_deref(),
        Some("-rw-------"),
        "the controller's key stays private"
    );

    // Only the controller's key gets in.
    let keys = exec(device, "cat /etc/dropbear/authorized_keys").unwrap();
    assert!(keys.lines().any(|l| l == line.trim()), "{keys}");
    let root = exec(device, "grep '^root:' /etc/shadow | cut -d: -f2").unwrap();
    assert!(
        root.starts_with('$'),
        "root has a random password: {root:?}"
    );
}

#[test]
#[ignore = "needs Docker and an OpenWrt rootfs image (scripts/test-agent.sh)"]
fn a_first_boot_calls_home_safely_and_stops_once_adopted() {
    let image = env::var("UNIWRT_ZTP_IMAGE").expect("UNIWRT_ZTP_IMAGE=<OpenWrt rootfs image>");
    let mut lab = Lab::new();
    let key = ControllerKey::generate().unwrap();
    let line = key.authorized_key().unwrap();
    let endpoints = [
        Endpoint {
            host: "nowhere.invalid".to_owned(),
            port: 443,
        },
        Endpoint {
            host: "uniwrt.lan".to_owned(),
            port: 443,
        },
    ];
    let script = first_boot(&line, &endpoints, NodeRole::Ap, None).unwrap();
    let (controller, device) = boot(&mut lab, &image, Some(&script), 77);

    wait_for("the hello", Duration::from_secs(120), || {
        exec(&controller, "test -s /tmp/hellos/0.json").is_some()
    });
    let body = exec(&controller, "cat /tmp/hellos/0.json").unwrap();
    let hello: ZtpHello = serde_json::from_str(&body).unwrap();

    // What it said is what it is.
    let mac = exec(&device, "cat /sys/class/net/br-lan/address").unwrap();
    assert_eq!(hello.mac.to_string(), mac);
    let host_key = exec(
        &device,
        "dropbearkey -y -f /etc/dropbear/dropbear_ed25519_host_key | grep '^ssh-ed25519' | cut -d' ' -f1,2",
    )
    .unwrap();
    assert_eq!(hello.host_key, host_key);
    HostKey::parse(&hello.host_key).unwrap();
    let release = exec(&device, ". /etc/openwrt_release && echo $DISTRIB_RELEASE").unwrap();
    assert_eq!(hello.release, release);
    assert!(!hello.board_name.is_empty() && !hello.model.is_empty());
    assert_eq!(hello.role, Some(NodeRole::Ap));
    let suffix: String = mac.replace(':', "").chars().skip(8).collect();
    // A container keeps Docker's hostname (`/proc/sys` is read-only): the configured one counts.
    assert_ne!(hello.hostname, "");
    let hostname = exec(&device, "uci get system.@system[0].hostname");
    assert_eq!(hostname, Some(format!("uniwrt-{suffix}")));

    safe_to_plug_in(&device, &line, 77, "eth1");

    // `adopted`: the service disables itself and calls no more, keeping its files.
    wait_for("the service disabled", Duration::from_secs(30), || {
        exec(&device, "! /etc/init.d/uniwrt-hello enabled").is_some()
    });
    assert_eq!(exec(&device, "ls /etc/rc.d | grep uniwrt-hello"), None);
    assert!(
        exec(
            &device,
            "test -e /etc/init.d/uniwrt-hello && test -e /usr/sbin/uniwrt-hello \
             && test -e /etc/uniwrt/ztp.conf"
        )
        .is_some()
    );
    thread::sleep(Duration::from_secs(3));
    assert_eq!(
        exec(&controller, "ls /tmp/hellos | grep -c json").as_deref(),
        Some("1")
    );
}

#[test]
#[ignore = "needs Docker and an OpenWrt rootfs image (scripts/test-agent.sh)"]
#[allow(clippy::too_many_lines)]
fn a_one_liner_sets_up_a_live_device_and_its_hello_carries_the_token() {
    const NET: u8 = 78;
    let image = env::var("UNIWRT_ZTP_IMAGE").expect("UNIWRT_ZTP_IMAGE=<OpenWrt rootfs image>");
    let mut lab = Lab::new();
    let key = ControllerKey::generate().unwrap();
    let line = key.authorized_key().unwrap();
    let endpoint = Endpoint {
        host: controller_ip(NET),
        port: 443,
    };
    let token = "Xk3_a-9tokenTOKEN0123";
    let script = first_boot(
        &line,
        std::slice::from_ref(&endpoint),
        NodeRole::Ap,
        Some(token),
    )
    .unwrap();
    let (controller, device) = boot(&mut lab, &image, None, NET);

    // The device runs on its defaults (192.168.1.1 on its bridge): an address on the LAN
    // network stands in for its WAN port plugged into the site's LAN.
    wait_for("the device up", Duration::from_secs(60), || {
        exec(
            &device,
            "ubus call network.interface.lan status >/dev/null \
             && test -s /etc/dropbear/dropbear_ed25519_host_key",
        )
        .is_some()
    });
    // Plugged in as Path D says, its WAN port on the site's LAN: whichever port Docker put
    // there (it doesn't keep the order networks were connected in) becomes the WAN port, the
    // other the bridge's, and the WAN port takes a lease from the controller's dnsmasq.
    let wan = port_on(&device, "-lan");
    let other = if wan == "eth0" { "eth1" } else { "eth0" };
    exec(
        &device,
        &format!(
            "uci set network.wan.device={wan} && uci set network.wan6.device={wan} \
             && uci delete network.@device[0].ports && uci add_list network.@device[0].ports={other} \
             && uci commit network && /etc/init.d/network reload"
        ),
    )
    .unwrap();
    wait_for("the WAN port's lease", Duration::from_secs(60), || {
        exec(&device, &format!("ip -4 addr show dev {wan}"))
            .is_some_and(|addr| addr.contains(&format!("inet 172.31.{NET}.1")))
    });
    exec(&controller, "mkdir -p /www/b").unwrap();
    copy(&script, &format!("{controller}:/www/b/{token}"));
    let (command, _) = one_liner(&endpoint, token, &script);

    // A script that isn't the one the command names runs nothing.
    let swapped = script.replace("ROLE='ap'", "ROLE='gateway'");
    copy(&swapped, &format!("{controller}:/www/b/swapped"));
    let to_swapped = command.replace(&format!("/b/{token}"), "/b/swapped");
    // The network settles after boot: fetching works first.
    let probe = format!(
        "uclient-fetch --no-check-certificate -qO /dev/null https://{}/b/swapped",
        controller_ip(NET)
    );
    wait_for("the controller reachable", Duration::from_secs(60), || {
        exec(&device, &probe).is_some()
    });
    assert_eq!(
        exec(&device, &to_swapped),
        None,
        "a swapped script fails the check"
    );
    assert_eq!(
        exec(&device, "test -e /etc/uniwrt/ztp.conf && echo ran"),
        None
    );
    assert_eq!(
        exec(
            &device,
            "ls /var/run/uniwrt.sh /var/run/uniwrt.?????? 2>/dev/null",
        ),
        None,
        "a failed one-liner leaves no fetched script"
    );
    assert_eq!(
        exec(&device, "uci -q get network.lan.proto").as_deref(),
        Some("static")
    );

    // The real one names the host key, then the device reloads and calls home.
    let ran = Command::new("docker")
        .args(["exec", &device, "/bin/sh", "-c", &command])
        .output()
        .unwrap();
    assert!(
        ran.status.success(),
        "the one-liner runs: {command}\n{}{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
    let said = String::from_utf8_lossy(&ran.stdout);
    let fingerprint = exec(
        &device,
        "dropbearkey -y -f /etc/dropbear/dropbear_ed25519_host_key | sed -n 's/^Fingerprint: //p'",
    )
    .unwrap();
    assert!(fingerprint.starts_with("SHA256:"), "{fingerprint}");
    assert!(said.contains(&fingerprint), "{said}");
    assert_eq!(
        exec(
            &device,
            "ls /var/run/uniwrt.sh /var/run/uniwrt.?????? 2>/dev/null",
        ),
        None,
        "the fetched script is removed after Path D"
    );

    wait_for("the hello", Duration::from_secs(120), || {
        exec(&controller, "test -s /tmp/hellos/0.json").is_some()
    });
    let body = exec(&controller, "cat /tmp/hellos/0.json").unwrap();
    let hello: ZtpHello = serde_json::from_str(&body).unwrap();
    assert_eq!(hello.token.as_deref(), Some(token));
    assert_eq!(hello.role, Some(NodeRole::Ap));
    safe_to_plug_in(&device, &line, NET, &wan);

    wait_for("the service disabled", Duration::from_secs(30), || {
        exec(&device, "! /etc/init.d/uniwrt-hello enabled").is_some()
    });
}
