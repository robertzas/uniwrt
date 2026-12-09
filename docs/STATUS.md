# Status

**Milestone:** M11 — Lines at access points (D-169): backup lines that enter at an AP (a neighbour's Wi-Fi, a port, a USB tether), NATed there and handed to the gateway's mwan3 over a VLAN of their own. M10 is done but for the owner's hardware run; M9 is done but for the 1.0 tag, which follows that run.
**Next WP:** M11.1b — apply, status and the demo: the AP's part before the gateway's WAN round (and after it on removal), the install step's USB drivers on the AP, the RF planner leaving the client's radio alone, the lines' status and events, `uplink_overlap`, the API, a Wi-Fi line on the demo's ap-office. Load: wan.md (Lines at access points), `render/src/lines.rs`, `uniwrt_model::site::lines`, then the engine's apply rounds and the RF planner (MAP.md).
**Last done:** M11.1a2 (2026-12-09), so M11.1a: `import/src/lines.rs` reads each mwan3-tracked `wanl<id>` and the AP whose `uw_tr` is its gateway (uplink from `uw_up`: port, 802.1Q, USB or the Wi-Fi client), in the members' order, the transit from the addresses; networks skip `wanl<id>`; an AP with a line pairs its firewall; keyless anonymous sections (the AP's rule and route) pair by their options. `import/src/tests/lines.rs`: exact round trips. M11.1a1: schema v23, `uniwrt_render::lines`.

## Open questions for the owner

- **Reboot this machine** when convenient: kernel 7.3.8 is installed but 7.3.7 runs, whose modules are gone (`mac80211_hwsim` among them), so `just test-wifi` can't start the lab locally.
- **Run `just hw-acceptance`** against the gateway and the 3 APs (your SSH key on each; `HW_PASSWORD` or a prompt for the controller; `--read-only` first if you like; with the controller on the gateway, `--gateway-host <its LAN address>` when the controller URL isn't that address) and paste the report's summary block: the ⚠️ marks get flipped from it, failures fixed, then the 1.0 tag (BUILD.md, Releasing 1.0).
- Router models and OpenWrt versions of the gateway and the 3 nodes, and the mesh/backhaul setup (batman? 802.11s? wired?). Also: open options O-4, O-6 and O-8 in `docs/DECISIONS.md`. Defaults apply until the owner decides.

## Where things live

- Environment notes for the owner's machine (toolchain, the docker wrapper, the Wi-Fi lab, local-only failures, visual checks): `docs/dev/ENVIRONMENT.md`. Read it before running containers, labs, e2e or screenshots locally.
- Known gaps, untested paths and flakes, one section per area: `docs/FOLLOWUPS.md`. Read only the sections the WP touches.
- CodeQL doesn't gate the release: look at new alerts at each checkpoint (`gh api repos/robertzas/uniwrt/code-scanning/alerts?state=open`).
- Dependabot #43 (web group) was red on `agent` at this checkpoint: look again at the next WP's finish (D-030).

## Session log (newest first; keep ≤ 5 entries)
- 2026-12-09 — M11.1a2 done, so M11.1a. Found: the networks import took `wanl<id>` for a LAN (it's static on `br-lan.<vid>`); render leaves a static uplink's DNS off the AP, so the import keeps the base's. No owner question.
- 2026-12-09 — M11.1a1 done; M11 planned (owner's picks, D-169: multi-WAN at APs as remote backup lines, all three uplinks, failover in order, internet only); M11.1a split a1 | a2 for context. Found: the bridge must go VLAN-aware for a line even on a site with no tagged network, and the untagged network's internal VID must skip the lines' VLANs; a line's port must be claimed in the backhaul's view too. Folded Dependabot #39. Owner question: which backlog item (multi-WAN at APs).
- 2026-12-09 — Hygiene pass. Found: rustls 0.23.48 deprecates its ring provider (no ML-KEM; owner kept ring, D-168, FOLLOWUPS.md, TLS provider); rcgen 0.14.11 would have silently made the certificates P-384 (now pinned and tested); #39's red was the downloads.openwrt.org outage already in FOLLOWUPS.md. Owner question: ring or aws-lc-rs (ring).
- 2026-12-09 — M10.3c4c done, so M10.3. Found: the controller records its own gateway at 127.0.0.1, so `hw-acceptance` would have SSHed into the owner's machine for it (now `--gateway-host`, and `reboot` leaves that node to `local-reboot`, whose job outlives the controller's absence). No owner question but what comes next.
- 2026-12-09 — M10.3c4b done. Found: opkg refuses to write over files no package owns, which is what sysupgrade leaves of a package an image lacks, so the reinstall forces it (apk writes over them); in a container, restoring sysupgrade's backup over `/` fails on Docker's bind-mounted `/etc/hosts`, so the package test restores through a directory. No owner question.
