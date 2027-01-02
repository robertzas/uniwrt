<div align="center">

# uniwrt

**A UniFi-class controller for OpenWrt mesh networks.**

Adopt, configure, visualize, troubleshoot and upgrade every OpenWrt router in your home from one fast, modern web app.

[![CI](https://github.com/robertzas/uniwrt/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/robertzas/uniwrt/actions/workflows/ci.yml?query=branch%3Amain)
[![Release](https://img.shields.io/github/v/release/robertzas/uniwrt?sort=semver)](https://github.com/robertzas/uniwrt/releases/latest)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

</div>

> [!NOTE]
> **Status: heading for 1.0.** Every feature milestone through M10 is implemented, pending the owner's hardware acceptance run, including the controller's OpenWrt gateway package and signed feed; M11 (backup lines at access points) is under way. The 2026-12-22 review's fixes (D-170) are on `main`; the follow-up multi-angle hardening rounds (D-171–D-174), the dependency sweep and their review follow-ups are split into stacked PRs #67–#81, and the 2027-01-01 adversarial review round (D-175, 116 findings) is fixed in stacked PRs #82–#92, not yet merged. The 1.0 release waits for a run on real hardware. Track progress in [docs/STATUS.md](docs/STATUS.md) and [docs/ROADMAP.md](docs/ROADMAP.md).

## Why

OpenWrt is the best firmware you can run on a router. Running *several* OpenWrt routers as one home mesh is harder: you SSH into each one, hand-edit UCI files, keep Wi-Fi, roaming and mesh settings consistent by yourself, and never get a single view of what is connected where. uniwrt brings the single-pane-of-glass experience of commercial controllers to OpenWrt, without lock-in and without the cloud.

## Highlights

- **Adopt in minutes.** Watch your existing nodes read-only first. Add new devices with zero-touch firmware images, a bench adoption port, or a one-line bootstrap.
- **Mesh made easy.** batman-adv over encrypted 802.11s, with automatic failover between wired and wireless backhaul and VLANs carried across the mesh.
- **Seamless roaming.** 802.11r/k/v with controller-distributed neighbor reports, plus band and AP steering.
- **Automatic RF planning.** Channel, width and transmit power chosen from real scans and node-to-node measurements, with an explainable score and coordinated changes.
- **Guided ISP setup.** Presets such as Lumen/Quantum Fiber IPoE (VLAN 201), Deutsche Telekom, KPN, BT, Bell Fibe and Aussie Broadband, plus generic DHCP, PPPoE, static, 6rd and DHCPv6-PD profiles and a live connectivity test before anything is committed.
- **See everything.** A live animated topology, which client is on which node, a roaming timeline, a spectrum view and a floor-plan coverage heatmap.
- **Troubleshoot fast.** Searchable logs aggregated from every node, metrics, events and alerts. Run ping, traceroute, iperf3 or a packet capture from any node. A per-client "connection doctor" and a WAN quality monitor round it out.
- **Safe changes.** Site changes are reviewed as a per-node diff and applied as a transaction. If a node loses contact, it rolls back automatically. Full revision history.
- **Rolling upgrades.** Firmware is built with each node's exact package set (Attended Sysupgrade). Nodes upgrade one at a time, from the edge of the mesh to the gateway, with health checks between steps.
- **Never SSH again.** DHCP, DNS, firewall, port forwards, WireGuard, Tailscale, SQM, DDNS, schedules and a package manager. A built-in browser terminal and raw UCI editor cover the rare edge case.
- **Runs on your gateway.** Install the controller on the OpenWrt gateway itself as an apk (25.12+) or ipk (24.10) on arm64, armv7 or x86_64, from a signed package feed. It adopts its own router over loopback, updates itself with verified releases (or by `apk`/`opkg`), and survives a firmware upgrade through sysupgrade's keep list.
- **Tiny and fast.** One static Rust binary with the UI embedded, shipped as a `FROM scratch` image for amd64, 386, arm/v7 and arm64.

## How it works

```mermaid
flowchart LR
  user["Browser<br/>SolidJS UI"] -- "HTTPS + WebSocket" --> api
  subgraph ctl["uniwrt controller (FROM scratch container)"]
    api["API + auth"] --> engine["Engine<br/>node actors, live state, jobs"]
    engine --> db[("SQLite")]
    syslog["Syslog ingest"] --> db
  end
  engine -- "SSH: ephemeral ucode agent" --> gw["Gateway<br/>OpenWrt"]
  engine -- "SSH" --> ap1["Mesh AP"]
  engine -- "SSH" --> ap2["Mesh AP"]
  gw -. mesh backhaul .-> ap1
  ap1 -. mesh backhaul .-> ap2
  gw -- "syslog (if set)" --> syslog
  engine -- "HTTPS" --> asu["OpenWrt Attended Sysupgrade"]
```

- The controller keeps one SSH session open per node and runs an **ephemeral ucode agent** over it. (ucode is the scripting runtime built into OpenWrt.) The agent speaks JSON-RPC and pushes events in real time. It installs nothing permanent and works on every CPU architecture.
- The controller owns the **desired state**. It renders each node's UCI config, diffs it against the node, and applies it as a **transaction**. A dead-man timer on the node rolls the change back if the controller can't confirm it.
- Logs arrive through the agent, which follows each node's log with no change on the node, or through OpenWrt's built-in remote syslog if you configure it on the node yourself; other devices can send syslog too. Firmware images come from OpenWrt's Attended Sysupgrade service.

Details: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Quick start

```sh
docker run -d --name uniwrt --restart unless-stopped \
  --network host -v uniwrt-data:/data \
  ghcr.io/robertzas/uniwrt:latest
```

Then open `https://<host>:8443` and create the admin account. The [user guide](https://robertzas.github.io/uniwrt/guide/) takes it from there; on an OpenWrt gateway, its [install chapter](https://robertzas.github.io/uniwrt/guide/install.html#run-it-on-your-openwrt-gateway) installs the controller from the signed apk/ipk feed instead. For safety, setup is open only during the first 10 minutes after a start without users; if you miss it, restart the container. Host networking is recommended because it makes discovery and log ingest simple. With bridge networking, publish `8443/tcp`, `8080/tcp` (redirect and health), `5514/tcp+udp` (syslog) and, for throughput tests, `5201/tcp` — see the guide's [Ports table](https://robertzas.github.io/uniwrt/guide/install.html#ports) — and on the first run name the host's address for the certificate (`-e UNIWRT_TLS_NAMES=192.168.1.10`).

The controller makes its own local CA, limited to local names and private addresses. Download it from `https://<host>:8443/api/v1/tls/ca.crt`, check its SHA-256 against the one the log prints, and trust it on your devices: the certificate warnings are gone until the CA is replaced (when it expires or is close to expiry); re-download and re-trust it if the log says the CA rotated (a controller booted before its clock is set, as on a router before NTP, keeps its stored CA and warns instead). Secrets (SSH keys, passwords) are encrypted under `/data/master.key`; back that file up apart from the data, or keep it outside the volume with `UNIWRT_MASTER_KEY_FILE`. Once an admin sets a backup passphrase, the controller backs itself up every night into `/data/backups`, as [age](https://age-encryption.org)-encrypted files holding the database and that key; `-e UNIWRT_BACKUP_DIR=/backups` with another volume keeps a copy elsewhere. `uniwrt restore FILE` (or the first-run screen of a new install) brings one back. Behind a reverse proxy that terminates TLS, let it reach port 8080 and list it in `UNIWRT_TRUSTED_PROXIES`. To keep the data in a host directory rather than the named volume, make that directory writable by UID 65532 first (`chown 65532:65532 <dir>`).

To try it without a network of your own, add `-e UNIWRT_DEMO=1` (or run `uniwrt serve --demo`). That simulates a gateway, 3 mesh access points and 30 clients that roam, come and go, and now and then reboot an access point. The last access point waits under Devices → Discovered for you to adopt it (its root password is `demo`). Demo mode keeps its own database and deletes it at exit; log in as `demo`, password `demo`. `--demo-access-points N` and `--demo-clients N` size the fleet. With `--demo-factory` (`-e UNIWRT_DEMO_FACTORY=1`) it simulates a factory-default router alone instead, with no user: create the admin, and the first-run wizard sets the router up, as on a new network.

## Compatibility

| | Supported |
|---|---|
| Controller host | Any Linux container host: x86_64, x86 (i686), arm32 (armv7), arm64 |
| Managed nodes | OpenWrt 25.12 (primary target) and 24.10 (best effort), on any CPU architecture; a release OpenWrt has ended may be dropped in a minor release, announced one minor ahead |
| Upgrades | From 1.0, any 1.x upgrades in place from any earlier 1.x, and its site files and backups restore on any later 1.x; breaking changes wait for 2.0 ([details](docs/features/lifecycle.md#compatibility-1x-m94d-d-152)) |
| Scale | Designed for 1–50 nodes and up to 1,000 clients; tuned on a gateway plus 3 APs |

## Documentation

| Doc | Contents |
|---|---|
| [User guide](https://robertzas.github.io/uniwrt/guide/) ([source](docs/guide/README.md)) | Installing and using uniwrt, page by page, with screenshots; also in the app under Help |
| [PRODUCT](docs/PRODUCT.md) | Vision, scope, principles, capability catalog |
| [ARCHITECTURE](docs/ARCHITECTURE.md) | Components, node protocol, data flow, persistence, budgets |
| [ROADMAP](docs/ROADMAP.md) · [STATUS](docs/STATUS.md) | Milestones and work packages · current progress |
| [DECISIONS](docs/DECISIONS.md) | Accepted decisions and open options |
| [features/](docs/features/) | Specs: adoption, WAN/ISP, networks, Wi-Fi & RF, mesh, observability, lifecycle, UI, security |
| [dev/](docs/dev/) | Conventions, build & release, testing |
| [AGENTS.md](AGENTS.md) | Working agreement for AI coding agents |

## Contributing

Issues and ideas are welcome. Start with [docs/dev/CONVENTIONS.md](docs/dev/CONVENTIONS.md). Commits follow [Conventional Commits](https://www.conventionalcommits.org/), and every push to `main` ships a release. Building from source needs rustup, bun, just and Docker: `just setup` installs the cargo tools, `just dev` runs the backend with a live-reloading UI, and `just check` runs everything CI gates on. Details are in [docs/dev/BUILD.md](docs/dev/BUILD.md).

## License

Licensed under either the [Apache License 2.0](LICENSE-APACHE) or the [MIT license](LICENSE-MIT), at your option. Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in this work, as defined in the Apache-2.0 license, is dual-licensed as above, without any additional terms or conditions.

*uniwrt is an independent project, not affiliated with Ubiquiti Inc. or the OpenWrt project. UniFi is a trademark of Ubiquiti Inc.*
