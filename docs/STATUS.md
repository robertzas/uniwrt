# Status

**Milestone:** M10 — Hygiene, the hardware proof and the controller as a gateway package (D-160; 2FA set aside, D-163). M9 is done but for the 1.0 tag, which follows the owner's hardware run (M1.7b/M1.8b acceptance): `just hw-acceptance` (M10.1) is ready for it.
**Next WP:** M10.3c4 its own reboots and firmware (ROADMAP M10.3c; D-166): a reboot or firmware upgrade of the gateway the controller runs on resumes after the controller comes back (a resume record; the controller stopped cleanly before the flash): lift `runner::UNTIL_RESUME`'s refusals and the backup restore's; the keep list trimmed to the database, keys, binary and the feed's key and line (not the caches, nor `bin/rollback`); ASU builds without `uniwrt`; `just hw-acceptance`'s ⚠️ checks; the guide (sysupgrade, `owut`). Docs: lifecycle.md (Firmware, Controller self-update), features/adoption.md Path F, `packaging/openwrt/`, FOLLOWUPS.md (Gateway package).
**Last done:** M10.3c3 the self-upgrade in the package's layout (2026-12-09, D-166): room checked before an install, before its restart and before the trial's copy of the database (a failed copy rejects the trial unstarted instead of stopping the launcher); a package as new as the staged release wins; self-upgrade off keeps a newer staged release running (owner's picks); a launcher killed outright takes its controller along (`follow_launcher`); `test-package.sh` runs the launcher under procd with a release build.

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
- 2026-12-09 — M10.3c3 done (owner's picks, D-166: self-upgrade off keeps a newer staged release; a package as new as it wins). Found: a trial whose database copy failed made the launcher exit, so procd would restart it into the same failure for good; a launcher killed outright (procd's 15 s stop, the OOM killer) left its controller holding the ports. The procd checks need a release build (`UNIWRT_VERSION=0.999.0 just cross x86_64-unknown-linux-musl`). No owner question.
- 2026-12-09 — M10.3c2 done. Found: the restore job's verify has the same loopback blind spot as the apply's (refused on that node until c4; a revision restore is proven); BusyBox `ping` is the only probe every image carries, so hosts that drop pings are no witnesses (FOLLOWUPS.md, Gateway package). No owner question.
- 2026-12-09 — BTM lab flake fixed, reproduced on CI from a temporary branch (the local lab can't load hwsim until a reboot). Found: in a bad lab the gateway's requests go out and the client's kernel hands each back at once (an air capture on `hwsim0`), so wpa_supplicant never registered for them; restarting that radio fixes it but stops b's mesh point, so the lab starts afresh instead. No owner question.
- 2026-12-08 — M10.3c1 done (owner's picks, D-166: local one-click adoption, the apply's LAN proof by the other nodes then the browser or neighbours, its own firmware upgrade resumed after the reboot); M10.3c split c1–c4. Found: dropbear's `DirectInterface` binds one device, so SSH hardening would shut loopback out (c2). No owner question.
- 2026-12-08 — M10.3b done (owner's picks, D-165: agent-made keys in a main-only environment, offline copy in `~/.config/uniwrt/feed-keys/`; last 3 releases). Found: Alpine's `apk mkndx` refuses unsigned packages without `--allow-untrusted`; apk ignores bytes appended to a package (its index pins the control block, which hashes every file), so the tamper test swaps in a rebuilt package. No owner question.
