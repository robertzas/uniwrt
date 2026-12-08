# Status

**Milestone:** M10 — Hygiene, the hardware proof and two-factor sign-in (D-160: the owner's picks from a project review, 2026-12-07). M9 is done but for the 1.0 tag, which follows the owner's hardware run (M1.7b/M1.8b acceptance): `just hw-acceptance` (M10.1) is ready for it.
**Next WP:** M10.2 split `web/src/lib/strings.ts` per feature, then M10.3 TOTP and passkeys.
**Last done:** M10.1 the hardware acceptance script (2026-12-08, D-161): `scripts/hw-acceptance.sh` (`just hw-acceptance`), 27 checks of the ⚠️ items (read-only first, a scan asked once, client steps, each change asked and undone), the controller's jobs over its API and the nodes over the owner's SSH; a local report in `data/hw-acceptance/` with a summary safe to share. Tested on captured text (`scripts/hw-acceptance.test.sh`, in `just check`), read-only in the Wi-Fi lab (CI's `wifi` job), and its API calls against `serve --demo`; the changing checks first run on the owner's hardware (FOLLOWUPS.md, Hardware acceptance).

## Open questions for the owner

- **Run `just hw-acceptance`** against the gateway and the 3 APs (your SSH key on each; `HW_PASSWORD` or a prompt for the controller; `--read-only` first if you like) and paste the report's summary block: the ⚠️ marks get flipped from it, failures fixed, then the 1.0 tag (BUILD.md, Releasing 1.0).
- Dependabot #39 (wifi), #41 (rust, web) and #42 (rust, system 24.10.8) are red: not folded (D-030); a hygiene pass should look.
- Router models and OpenWrt versions of the gateway and the 3 nodes, and the mesh/backhaul setup (batman? 802.11s? wired?). Captures from them would complement the hwsim fixtures. Also: open options O-4, O-6 and O-8 in `docs/DECISIONS.md` (O-1 became D-077, O-2 D-090, O-3 D-095, O-5 D-046; O-7 and O-9 dropped, D-157). Defaults apply until the owner decides.

## Where things live

- Environment notes for the owner's machine (toolchain, the docker wrapper, the Wi-Fi lab, local-only failures, visual checks): `docs/dev/ENVIRONMENT.md`. Read it before running containers, labs, e2e or screenshots locally.
- Known gaps, untested paths and flakes, one section per area: `docs/FOLLOWUPS.md`. Read only the sections the WP touches.
- CodeQL doesn't gate the release: look at new alerts at each checkpoint (`gh api repos/robertzas/uniwrt/code-scanning/alerts?state=open`).

## Session log (newest first; keep ≤ 5 entries)
- 2026-12-08 — M10.1 done (owner's picks, D-161: bash + API + SSH; report local). The lab found that a container's `/sys` is read-only, so the AP port's multicast_to_unicast reads 0 there (REFERENCE.md): the checks skip on a read-only mount. The local Wi-Fi lab comes up again (kernel 7.3.7). Owner question: the hardware run.
- 2026-12-07 — Project review (owner's request): suggestions given; the owner picked all four (D-160), M10 planned. M10.0 done. No owner question open.
- 2026-11-30 — Hygiene (owner's pick): Dependabot #35 folded in (Solid 2.0.4, its failure was the networks flake); the DNS card reads an empty range again after 15 s instead of 60 s (the likely cause of that flake); five of the M9.4a UI findings fixed. No owner question.
- 2026-11-30 — CI was red on c4b1168: the first-run e2e's review rows stayed empty (locally too, every run). Probes showed the head query's `status` pending in a transition that never settles; the wizard now follows `live.config.head` with an effect and reads the site itself, keeping the newer revision. Which async never settles is unknown: other pages read their site query the same way (watch for held lists). No owner question.
- 2026-11-29 — M9.8d done; M9.8 complete. Found: the adoption port's devices can't be adopted before the gateway's first apply (Configure needs its revision), and the factory demo plugs its bench device in during the wizard: the Devices step leaves them out. CI's first-run e2e (only there, twice) found the review's rows empty: solid-query's `data` waits while the head query fetches; the wizard reads the head only once it has settled. No owner question.
