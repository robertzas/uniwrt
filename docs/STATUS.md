# Status

**Milestone:** M10 — Hygiene, the hardware proof and two-factor sign-in (D-160: the owner's picks from a project review, 2026-12-07). M9 is done but for the 1.0 tag, which follows the owner's hardware run (M1.7b/M1.8b acceptance), which M10.1 scripts.
**Next WP:** M10.1 a hardware acceptance script (`just hw-acceptance`), then M10.2 strings.ts split, M10.3 TOTP and passkeys.
**Last done:** M10.0 hygiene (2026-12-07): Dependabot #38–#40 folded; pin-project-lite off its yanked 0.2.17 (it failed `cargo deny` on every branch); serde_json 1.0.157 (RUSTSEC-2026-0649 and a stack-overflow advisory); RUSTSEC-2026-0620's ignore dropped (curve25519-dalek 5.1.0); CodeQL's `rust/cleartext-logging` on `reset_admin.rs` dismissed (printing the new password is the command's purpose); STATUS.md slimmed: follow-ups to `docs/FOLLOWUPS.md`, environment notes to `docs/dev/ENVIRONMENT.md`.

## Open questions for the owner

- Router models and OpenWrt versions of the gateway and the 3 nodes, and the mesh/backhaul setup (batman? 802.11s? wired?). Captures from them would complement the hwsim fixtures. Also: open options O-4, O-6 and O-8 in `docs/DECISIONS.md` (O-1 became D-077, O-2 D-090, O-3 D-095, O-5 D-046; O-7 and O-9 dropped, D-157). Defaults apply until the owner decides.

## Where things live

- Environment notes for the owner's machine (toolchain, the docker wrapper, the Wi-Fi lab, local-only failures, visual checks): `docs/dev/ENVIRONMENT.md`. Read it before running containers, labs, e2e or screenshots locally.
- Known gaps, untested paths and flakes, one section per area: `docs/FOLLOWUPS.md`. Read only the sections the WP touches.
- CodeQL doesn't gate the release: look at new alerts at each checkpoint (`gh api repos/robertzas/uniwrt/code-scanning/alerts?state=open`).

## Session log (newest first; keep ≤ 5 entries)
- 2026-12-07 — Project review (owner's request): suggestions given; the owner picked all four (D-160), M10 planned. M10.0 done. No owner question open.
- 2026-11-30 — Hygiene (owner's pick): Dependabot #35 folded in (Solid 2.0.4, its failure was the networks flake); the DNS card reads an empty range again after 15 s instead of 60 s (the likely cause of that flake); five of the M9.4a UI findings fixed. No owner question.
- 2026-11-30 — CI was red on c4b1168: the first-run e2e's review rows stayed empty (locally too, every run). Probes showed the head query's `status` pending in a transition that never settles; the wizard now follows `live.config.head` with an effect and reads the site itself, keeping the newer revision. Which async never settles is unknown: other pages read their site query the same way (watch for held lists). No owner question.
- 2026-11-29 — M9.8d done; M9.8 complete. Found: the adoption port's devices can't be adopted before the gateway's first apply (Configure needs its revision), and the factory demo plugs its bench device in during the wizard: the Devices step leaves them out. CI's first-run e2e (only there, twice) found the review's rows empty: solid-query's `data` waits while the head query fetches; the wizard reads the head only once it has settled. No owner question.
- 2026-11-29 — M9.8c done. Found: the cards' "Review and apply" link would lead out of the wizard, and a card edited but not saved would be dropped by Continue: one context fixes both. No owner question.
