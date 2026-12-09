# Status

**Milestone:** M11 — Lines at access points (D-169): backup lines that enter at an AP (a neighbour's Wi-Fi, a port, a USB tether), NATed there and handed to the gateway's mwan3 over a VLAN of their own. M10 is done but for the owner's hardware run; M9 is done but for the 1.0 tag, which follows that run.
**Next WP:** M11.1a2 — import: lines read back from the gateway (`wanl<id>`, mwan3) and their APs (`uw_tr`, `uw_up`, the client, the zones); `render(import(x)) ≡ x` with a line on the fleet. Load: wan.md (Lines at access points), `crates/import/src/lib.rs`'s contract, `import/src/{uplink,wan,dumb,fit}.rs`, `render/src/lines.rs`.
**Last done:** M11.1a1 (2026-12-09): schema v23 `wan.lines`/`wan.transit` (`uniwrt_model::site::lines`, `validate/lines.rs`), `uniwrt_render::lines` (the VLAN on every node's trunks, `bat0` and swconfig CPU ports; `wanl<id>` + mwan3 on the gateway; `uw_tr`, `uw_up` in table 100 ending `unreachable`, the STA and three firewall zones on the AP), `render/tests/lines.rs`; the web's WAN draft keeps the lines. Until a2, import drops lines (`import/src/wan.rs`).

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
- 2026-12-09 — M11.1a1 done; M11 planned (owner's picks, D-169: multi-WAN at APs as remote backup lines, all three uplinks, failover in order, internet only); M11.1a split a1 | a2 for context. Found: the bridge must go VLAN-aware for a line even on a site with no tagged network, and the untagged network's internal VID must skip the lines' VLANs; a line's port must be claimed in the backhaul's view too. Folded Dependabot #39. Owner question: which backlog item (multi-WAN at APs).
- 2026-12-09 — Hygiene pass. Found: rustls 0.23.48 deprecates its ring provider (no ML-KEM; owner kept ring, D-168, FOLLOWUPS.md, TLS provider); rcgen 0.14.11 would have silently made the certificates P-384 (now pinned and tested); #39's red was the downloads.openwrt.org outage already in FOLLOWUPS.md. Owner question: ring or aws-lc-rs (ring).
- 2026-12-09 — M10.3c4c done, so M10.3. Found: the controller records its own gateway at 127.0.0.1, so `hw-acceptance` would have SSHed into the owner's machine for it (now `--gateway-host`, and `reboot` leaves that node to `local-reboot`, whose job outlives the controller's absence). No owner question but what comes next.
- 2026-12-09 — M10.3c4b done. Found: opkg refuses to write over files no package owns, which is what sysupgrade leaves of a package an image lacks, so the reinstall forces it (apk writes over them); in a container, restoring sysupgrade's backup over `/` fails on Docker's bind-mounted `/etc/hosts`, so the package test restores through a directory. No owner question.
- 2026-12-09 — M10.3c4a done; M10.3c4 split a–c (owner's picks, D-166). Found: uptime against the clock can't prove a restart of a router without an RTC, so the boot id does; sysupgrade keeps only changed conffiles, so the keep list must name `/etc/config/uniwrt` and itself. No owner question.
