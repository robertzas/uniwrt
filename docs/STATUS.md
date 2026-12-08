# Status

**Milestone:** M10 — Hygiene, the hardware proof and the controller as a gateway package (D-160; 2FA set aside, D-163). M9 is done but for the 1.0 tag, which follows the owner's hardware run (M1.7b/M1.8b acceptance): `just hw-acceptance` (M10.1) is ready for it.
**Next WP:** M10.3c running on its own gateway (self-adoption over loopback, the self-upgrade in the package's layout and its interplay with `apk upgrade`/`opkg upgrade`, surviving sysupgrade/ASU, ⚠️ checks in `just hw-acceptance`; D-164). The guide says self-adoption isn't supported yet (`guide/install.md`, On the gateway): update it there.
**Last done:** M10.3b the signed feed (2026-12-08, D-165): releases carry the packages; the `feed` job (environment `openwrt-feed`, main only) signs the indexes of the last three releases' packages (`scripts/feed.sh`), published with the guide at https://robertzas.github.io/uniwrt/openwrt/; the guide's install chapter has the steps.

## Open questions for the owner

- **Run `just hw-acceptance`** against the gateway and the 3 APs (your SSH key on each; `HW_PASSWORD` or a prompt for the controller; `--read-only` first if you like) and paste the report's summary block: the ⚠️ marks get flipped from it, failures fixed, then the 1.0 tag (BUILD.md, Releasing 1.0).
- Dependabot #39 (wifi), #41 (rust, web) and #42 (rust, system 24.10.8) are red: not folded (D-030); a hygiene pass should look.
- Router models and OpenWrt versions of the gateway and the 3 nodes, and the mesh/backhaul setup (batman? 802.11s? wired?). Captures from them would complement the hwsim fixtures. Also: open options O-4, O-6 and O-8 in `docs/DECISIONS.md` (O-1 became D-077, O-2 D-090, O-3 D-095, O-5 D-046; O-7 and O-9 dropped, D-157). Defaults apply until the owner decides.

## Where things live

- Environment notes for the owner's machine (toolchain, the docker wrapper, the Wi-Fi lab, local-only failures, visual checks): `docs/dev/ENVIRONMENT.md`. Read it before running containers, labs, e2e or screenshots locally.
- Known gaps, untested paths and flakes, one section per area: `docs/FOLLOWUPS.md`. Read only the sections the WP touches.
- CodeQL doesn't gate the release: look at new alerts at each checkpoint (`gh api repos/robertzas/uniwrt/code-scanning/alerts?state=open`).

## Session log (newest first; keep ≤ 5 entries)
- 2026-12-08 — M10.3b done (owner's picks, D-165: agent-made keys in a main-only environment, offline copy in `~/.config/uniwrt/feed-keys/`; last 3 releases). Found: Alpine's `apk mkndx` refuses unsigned packages without `--allow-untrusted`; apk ignores bytes appended to a package (its index pins the control block, which hashes every file), so the tamper test swaps in a rebuilt package. No owner question.
- 2026-12-08 — M10.3a done. Found: apk-tools 3 drops the caller's environment for scripts and installs despite a failed pre-install (REFERENCE.md, Package manager), so the install check's override is a file and a refusal keeps the service off; OpenWrt's apk can't build packages (Alpine's apk-tools 3.0.9 does). No owner question.
- 2026-12-08 — Planning (owner's picks): 2FA set aside (D-163; M10.3 to the backlog), O-10 kept at 200 kB, and the gateway package (O-6 a) planned as M10.3 a | b | c (D-164). No owner question.
- 2026-12-08 — M10.2 done. Found: an object spread in a string module is a side effect, so the barrel kept those sections in the start chunk (158.9 kB until rebuilt from plain references). vitest's setup-wizard test flakes under the full suite at HEAD too (FOLLOWUPS.md, Flakes). Owner question: O-10.
- 2026-12-08 — M10.1 done (owner's picks, D-161: bash + API + SSH; report local). The lab found that a container's `/sys` is read-only, so the AP port's multicast_to_unicast reads 0 there (REFERENCE.md): the checks skip on a read-only mount. The local Wi-Fi lab comes up again (kernel 7.3.7). Owner question: the hardware run.
