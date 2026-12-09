# Status

**Milestone:** M10 — Hygiene, the hardware proof and the controller as a gateway package (D-160; 2FA set aside, D-163). M9 is done but for the 1.0 tag, which follows the owner's hardware run (M1.7b/M1.8b acceptance): `just hw-acceptance` (M10.1) is ready for it.
**Next WP:** M10.3c2 managed over loopback (ROADMAP M10.3c; D-166): lift the refusal in `Jobs::manage` for `Node::is_local`, the apply's LAN proof for that gateway (fresh logins to the other nodes online before; else the applying admin's browser address or the LAN neighbours that answered before; else rollback), SSH hardening keeping a loopback server (render `dropbear.rs`: `DirectInterface` binds one device, so a second section bound to `loopback`; check it in the agent containers), the `uniwrt.<domain>` record (apply `controller.rs` reads 127.0.0.1), the address never moved off loopback (apply `address.rs`), the `uniwrt` package locked (`packages/locks.rs`), decommission/replace/reset of that node refused. Then c3 (self-upgrade in the package's layout) and c4 (its own reboots and firmware). Docs: features/adoption.md Path F, lifecycle.md.
**Last done:** the Wi-Fi lab's BTM flake (2026-12-09): 25.12's wpa_supplicant boots about 1 lab in 4 without its action-frame registrations on the client's 2.4 GHz radio; `wifi-lab.sh up` now checks the client answers a transition request on each uplink and starts the lab again if not (FOLLOWUPS.md, Flakes). Before it: M10.3c1 local adoption (2026-12-08, D-166).

## Open questions for the owner

- **Reboot this machine** when convenient: kernel 7.3.8 is installed but 7.3.7 runs, whose modules are gone (`mac80211_hwsim` among them), so `just test-wifi` can't start the lab locally.
- **Run `just hw-acceptance`** against the gateway and the 3 APs (your SSH key on each; `HW_PASSWORD` or a prompt for the controller; `--read-only` first if you like) and paste the report's summary block: the ⚠️ marks get flipped from it, failures fixed, then the 1.0 tag (BUILD.md, Releasing 1.0).
- Dependabot #39 (wifi), #41 (rust, web) and #42 (rust, system 24.10.8) are red: not folded (D-030); a hygiene pass should look.
- Router models and OpenWrt versions of the gateway and the 3 nodes, and the mesh/backhaul setup (batman? 802.11s? wired?). Captures from them would complement the hwsim fixtures. Also: open options O-4, O-6 and O-8 in `docs/DECISIONS.md` (O-1 became D-077, O-2 D-090, O-3 D-095, O-5 D-046; O-7 and O-9 dropped, D-157). Defaults apply until the owner decides.

## Where things live

- Environment notes for the owner's machine (toolchain, the docker wrapper, the Wi-Fi lab, local-only failures, visual checks): `docs/dev/ENVIRONMENT.md`. Read it before running containers, labs, e2e or screenshots locally.
- Known gaps, untested paths and flakes, one section per area: `docs/FOLLOWUPS.md`. Read only the sections the WP touches.
- CodeQL doesn't gate the release: look at new alerts at each checkpoint (`gh api repos/robertzas/uniwrt/code-scanning/alerts?state=open`).

## Session log (newest first; keep ≤ 5 entries)
- 2026-12-09 — BTM lab flake fixed, reproduced on CI from a temporary branch (the local lab can't load hwsim until a reboot). Found: in a bad lab the gateway's requests go out and the client's kernel hands each back at once (an air capture on `hwsim0`), so wpa_supplicant never registered for them; restarting that radio fixes it but stops b's mesh point, so the lab starts afresh instead. No owner question.
- 2026-12-08 — M10.3c1 done (owner's picks, D-166: local one-click adoption, the apply's LAN proof by the other nodes then the browser or neighbours, its own firmware upgrade resumed after the reboot); M10.3c split c1–c4. Found: dropbear's `DirectInterface` binds one device, so SSH hardening would shut loopback out (c2). No owner question.
- 2026-12-08 — M10.3b done (owner's picks, D-165: agent-made keys in a main-only environment, offline copy in `~/.config/uniwrt/feed-keys/`; last 3 releases). Found: Alpine's `apk mkndx` refuses unsigned packages without `--allow-untrusted`; apk ignores bytes appended to a package (its index pins the control block, which hashes every file), so the tamper test swaps in a rebuilt package. No owner question.
- 2026-12-08 — M10.3a done. Found: apk-tools 3 drops the caller's environment for scripts and installs despite a failed pre-install (REFERENCE.md, Package manager), so the install check's override is a file and a refusal keeps the service off; OpenWrt's apk can't build packages (Alpine's apk-tools 3.0.9 does). No owner question.
- 2026-12-08 — Planning (owner's picks): 2FA set aside (D-163; M10.3 to the backlog), O-10 kept at 200 kB, and the gateway package (O-6 a) planned as M10.3 a | b | c (D-164). No owner question.
