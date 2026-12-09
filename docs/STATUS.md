# Status

**Milestone:** M10 — Hygiene, the hardware proof and the controller as a gateway package (D-160; 2FA set aside, D-163): done but for the owner's hardware run. M9 is done but for the 1.0 tag, which follows that run (M1.7b/M1.8b acceptance): `just hw-acceptance` (M10.1, with M10.3c4c's `local-*` checks) is ready for it.
**Next WP:** none planned: the owner picks (open question below). The default is a hygiene pass: the red Dependabot updates (#39 actions, #41 web, #42 cargo) and new CodeQL alerts, then the backlog's next item (ROADMAP, Backlog).
**Last done:** M10.3c4c hardware checks and the guide (2026-12-09, D-166), so M10.3 is done: `scripts/hw-acceptance/gateway.sh` adds 8 checks on the gateway the controller runs on (its two SSH servers, the launcher under procd, the keep list; the overlay's room, sysupgrade's backup, the launcher killed, a restart and a firmware upgrade, each asked), reached at `--gateway-host` since the controller records it at 127.0.0.1; the guide's *Upgrade the gateway's firmware by hand* (stop the controller, sysupgrade or `owut upgrade --remove uniwrt`, then `apk add uniwrt`).

## Open questions for the owner

- **Reboot this machine** when convenient: kernel 7.3.8 is installed but 7.3.7 runs, whose modules are gone (`mac80211_hwsim` among them), so `just test-wifi` can't start the lab locally.
- **What next?** M10 is planned out: a hygiene pass (default), or an item from the backlog (PPSK, 2FA, the Home Assistant add-on, …).
- **Run `just hw-acceptance`** against the gateway and the 3 APs (your SSH key on each; `HW_PASSWORD` or a prompt for the controller; `--read-only` first if you like; with the controller on the gateway, `--gateway-host <its LAN address>` when the controller URL isn't that address) and paste the report's summary block: the ⚠️ marks get flipped from it, failures fixed, then the 1.0 tag (BUILD.md, Releasing 1.0).
- Dependabot #39 (wifi), #41 (rust, web) and #42 (rust, system 24.10.8) are red: not folded (D-030); a hygiene pass should look.
- Router models and OpenWrt versions of the gateway and the 3 nodes, and the mesh/backhaul setup (batman? 802.11s? wired?). Captures from them would complement the hwsim fixtures. Also: open options O-4, O-6 and O-8 in `docs/DECISIONS.md` (O-1 became D-077, O-2 D-090, O-3 D-095, O-5 D-046; O-7 and O-9 dropped, D-157). Defaults apply until the owner decides.

## Where things live

- Environment notes for the owner's machine (toolchain, the docker wrapper, the Wi-Fi lab, local-only failures, visual checks): `docs/dev/ENVIRONMENT.md`. Read it before running containers, labs, e2e or screenshots locally.
- Known gaps, untested paths and flakes, one section per area: `docs/FOLLOWUPS.md`. Read only the sections the WP touches.
- CodeQL doesn't gate the release: look at new alerts at each checkpoint (`gh api repos/robertzas/uniwrt/code-scanning/alerts?state=open`).

## Session log (newest first; keep ≤ 5 entries)
- 2026-12-09 — M10.3c4c done, so M10.3. Found: the controller records its own gateway at 127.0.0.1, so `hw-acceptance` would have SSHed into the owner's machine for it (now `--gateway-host`, and `reboot` leaves that node to `local-reboot`, whose job outlives the controller's absence). No owner question but what comes next.
- 2026-12-09 — M10.3c4b done. Found: opkg refuses to write over files no package owns, which is what sysupgrade leaves of a package an image lacks, so the reinstall forces it (apk writes over them); in a container, restoring sysupgrade's backup over `/` fails on Docker's bind-mounted `/etc/hosts`, so the package test restores through a directory. No owner question.
- 2026-12-09 — M10.3c4a done; M10.3c4 split a–c (owner's picks, D-166: the upgrade reinstalls `uniwrt` from its feed after a flash without it; local controller backups not kept). Found: uptime against the clock can't prove a restart of a router without an RTC, so the boot id does; sysupgrade keeps only changed conffiles, so the keep list must name `/etc/config/uniwrt` and itself. No owner question.
- 2026-12-09 — M10.3c3 done (owner's picks, D-166: self-upgrade off keeps a newer staged release; a package as new as it wins). Found: a trial whose database copy failed made the launcher exit, so procd would restart it into the same failure for good; a launcher killed outright (procd's 15 s stop, the OOM killer) left its controller holding the ports. The procd checks need a release build (`UNIWRT_VERSION=0.999.0 just cross x86_64-unknown-linux-musl`). No owner question.
- 2026-12-09 — M10.3c2 done. Found: the restore job's verify has the same loopback blind spot as the apply's (refused on that node until c4; a revision restore is proven); BusyBox `ping` is the only probe every image carries, so hosts that drop pings are no witnesses (FOLLOWUPS.md, Gateway package). No owner question.
