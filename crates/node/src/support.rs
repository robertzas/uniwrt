//! A node's part of the support bundle (features/observability.md, Troubleshooting assistants;
//! D-144): one exec of a fixed script ([`snapshot`]) prints each command's output under a
//! `=== <name>` line, read back as named sections ([`sections`]), with the options whose
//! names say they hold a secret masked wherever a section is JSON ([`mask_json`], as the UCI
//! explorer masks them).

use std::time::Duration;

use serde_json::Value;
use uniwrt_model::explorer::is_masked_option;

use crate::ExecRequest;

/// What stands for a masked value.
pub const MASK: &str = "********";
const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OUTPUT: usize = 8 << 20;

/// The commands, each under its section's name; a constant, so nothing is interpolated. The
/// sections that are JSON end in `.json`. The bridge FDB uses `bridge fdb show` when the
/// ip-bridge package is installed and otherwise reads the kernel's `/sys/class/net/*/brforward`
/// with its `brif/*/port_no` names (as the agent's non-rtnl collector does), so a stock node
/// still has its forwarding tables rather than `bridge: not found`.
pub const SCRIPT: &str = r#"s() { printf '\n=== %s\n' "$1"; shift; "$@" 2>&1; }
fdb() {
	if command -v bridge >/dev/null 2>&1 && bridge fdb show 2>/dev/null; then
		return 0
	fi
	found=''
	for dir in /sys/class/net/*; do
		[ -f "$dir/brforward" ] || continue
		[ -d "$dir/brif" ] || continue
		br=${dir##*/}
		ports=''
		for p in "$dir"/brif/*; do
			[ -f "$p/port_no" ] || continue
			n=$(cat "$p/port_no" 2>/dev/null) || continue
			case $n in
			0x* | 0X*) n=$((n)) ;;
			*) continue ;;
			esac
			ports="$ports $n:${p##*/}"
		done
		[ -n "$ports" ] || continue
		found=1
		hexdump -v -e '16/1 "%02x " "\n"' "$dir/brforward" 2>/dev/null |
		while read -r b1 b2 b3 b4 b5 b6 low local _ _ _ _ high _; do
			[ "$local" = 00 ] || continue
			[ $((0x$b1 & 1)) -eq 0 ] || continue
			case $low$high in
			'' | *[!0-9a-fA-F]*) continue ;;
			esac
			port=$((0x$high$low))
			port_name=''
			for mapping in $ports; do
				case $mapping in
				"$port:"*) port_name=${mapping#*:}; break ;;
				esac
			done
			[ -n "$port_name" ] || continue
			printf '%s:%s:%s:%s:%s:%s dev %s master %s\n' \
				"$b1" "$b2" "$b3" "$b4" "$b5" "$b6" "$port_name" "$br"
		done
	done
	[ -n "$found" ] || printf '%s\n' "no bridge forwarding tables"
}
s board.json ubus call system board
s system.json ubus call system info
s wireless.json ubus call network.wireless status
s interfaces.json ubus call network.interface dump
s addresses.txt ip addr
s routes.txt ip route
s routes6.txt ip -6 route
s neighbors.txt ip neigh
s bridges.txt fdb
s disk.txt df -h
s processes.txt top -b -n 1
s dmesg.txt dmesg
s logread.txt logread
exit 0"#;

/// The snapshot's exec request.
pub fn snapshot() -> ExecRequest {
    ExecRequest {
        argv: ["sh", "-c", SCRIPT].map(str::to_owned).to_vec(),
        stdin: None,
        timeout: TIMEOUT,
        max_output: MAX_OUTPUT,
    }
}

/// The sections' names, in the script's order.
fn names() -> impl Iterator<Item = &'static str> {
    SCRIPT
        .lines()
        .filter_map(|line| line.strip_prefix("s ")?.split_whitespace().next())
}

/// The sections the snapshot printed, by name, in order; JSON sections masked and pretty. A
/// header is the next section's name only, so a log line that looks like one stays in its text.
pub fn sections(stdout: &str) -> Vec<(String, String)> {
    let mut expected = names().peekable();
    let mut sections: Vec<(String, String)> = Vec::new();
    for line in stdout.split_inclusive('\n') {
        if let Some(&next) = expected.peek()
            && line.strip_prefix("=== ").map(str::trim) == Some(next)
        {
            sections.push((next.to_owned(), String::new()));
            expected.next();
            continue;
        }
        if let Some((_, text)) = sections.last_mut() {
            text.push_str(line);
        }
    }
    for (name, text) in &mut sections {
        // The blank line the next section's header starts with.
        if text.ends_with('\n') && text.len() > 1 && text[..text.len() - 1].ends_with('\n') {
            text.pop();
        }
        if std::path::Path::new(name.as_str())
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
            && let Ok(mut value) = serde_json::from_str::<Value>(text)
        {
            mask_json(&mut value);
            *text = serde_json::to_string_pretty(&value).unwrap_or_default() + "\n";
        }
    }
    sections
}

/// Masks, at any depth, the values of keys whose names say they hold a secret.
pub fn mask_json(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                if is_masked_option(key) && !value.is_null() {
                    *value = Value::String(MASK.to_owned());
                } else {
                    mask_json(value);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(mask_json),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt as _, process::Command};

    use serde_json::json;

    use super::{MASK, SCRIPT, mask_json, sections, snapshot};

    #[test]
    fn sections_are_named_and_json_masked() {
        let stdout = "
=== board.json
{\"model\": \"x\"}

=== system.json
{}

=== wireless.json
{\"radio0\": {\"interfaces\": [{\"config\": {\"ssid\": \"home\", \"key\": \"hunter22\", \"sae_password\": \"p\"}}]}}

=== interfaces.json
not JSON
=== logread.txt
=== board.json
line two
";
        let sections = sections(stdout);
        let names: Vec<_> = sections.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "board.json",
                "system.json",
                "wireless.json",
                "interfaces.json"
            ]
        );
        let wireless = &sections[2].1;
        assert!(!wireless.contains("hunter22"), "{wireless}");
        assert!(wireless.contains(MASK));
        assert!(wireless.contains("home"));
        // A name out of turn is text.
        assert_eq!(
            sections[3].1,
            "not JSON\n=== logread.txt\n=== board.json\nline two\n"
        );
    }

    #[test]
    fn masking_reaches_every_depth_and_leaves_other_values() {
        let mut value = json!({ "a": [{ "psk": "x", "n": 1 }], "token": null, "password": "y" });
        mask_json(&mut value);
        assert_eq!(
            value,
            json!({ "a": [{ "psk": MASK, "n": 1 }], "token": null, "password": MASK })
        );
        assert_eq!(snapshot().argv[..2], ["sh", "-c"]);
    }

    /// The snapshot script parses, and its bridge FDB section uses `bridge` when present and
    /// reads the kernel's `brforward` tables and port names when it isn't (stock OpenWrt has no
    /// ip-bridge package).
    #[test]
    fn the_bridge_fdb_falls_back_to_sysfs_without_bridge() {
        let check = Command::new("sh")
            .args(["-n", "-c", SCRIPT])
            .status()
            .unwrap();
        assert!(check.success(), "{SCRIPT}");
        let start = SCRIPT.find("fdb() {").unwrap();
        let end = SCRIPT.find("\ns board.json").unwrap();
        let helper = SCRIPT[start..end].replace("/sys/class/net", "$NET");
        let root = tempfile::tempdir().unwrap();
        let net = root.path().join("net");
        fs::create_dir_all(net.join("br-lan/brif/lan1")).unwrap();
        fs::create_dir_all(net.join("br-lan/brif/lan2")).unwrap();
        fs::write(net.join("br-lan/brif/lan1/port_no"), "0x1\n").unwrap();
        fs::write(net.join("br-lan/brif/lan2/port_no"), "0x2\n").unwrap();
        let entry = |mac: [u8; 6], port: u8, local: u8| {
            let mut bytes = mac.to_vec();
            bytes.extend([port, local, 0, 0, 0, 0, 0, 0, 0, 0]);
            bytes
        };
        let data = [
            entry([0x3c, 0x22, 0xfb, 0x12, 0x34, 0x56], 2, 0),
            entry([0x94, 0x83, 0xc4, 0, 0, 1], 1, 1),
            entry([0x01, 0, 0x5e, 0, 0, 1], 2, 0),
        ]
        .concat();
        fs::write(net.join("br-lan/brforward"), data).unwrap();
        // A PATH with no `bridge` (stock OpenWrt), only what the fallback needs.
        let bin = root.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        for tool in ["sh", "cat", "hexdump"] {
            let found = Command::new("sh")
                .args(["-c", &format!("command -v {tool}")])
                .output()
                .unwrap();
            let target = String::from_utf8(found.stdout).unwrap();
            let target = target.trim();
            assert!(!target.is_empty(), "{tool} is installed");
            std::os::unix::fs::symlink(target, bin.join(tool)).unwrap();
        }
        let run = |extra_bin: Option<&std::path::Path>| {
            let path = match extra_bin {
                Some(dir) => format!("{}:{}", dir.display(), bin.display()),
                None => bin.display().to_string(),
            };
            let out = Command::new("sh")
                .args(["-c", &format!("{helper}\nfdb\n")])
                .env("PATH", path)
                .env("NET", &net)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap()
        };
        let fallback = run(None);
        assert_eq!(
            fallback, "3c:22:fb:12:34:56 dev lan2 master br-lan\n",
            "{fallback}"
        );
        // `bridge fdb show` is used where the package is installed.
        let bridge = root.path().join("bridge-bin");
        fs::create_dir_all(&bridge).unwrap();
        let tool = bridge.join("bridge");
        fs::write(
            &tool,
            "#!/bin/sh\necho '00:11:22:33:44:55 dev lan1 master br-lan'\n",
        )
        .unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let used = run(Some(&bridge));
        assert_eq!(used, "00:11:22:33:44:55 dev lan1 master br-lan\n", "{used}");
    }
}
