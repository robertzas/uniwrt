# Engineering conventions

These apply to humans and agents alike. Read only the section you need.

## Architecture rules

- Layering and allowed dependencies are defined in [ARCHITECTURE.md](../ARCHITECTURE.md#crates-and-layering). Pure (L0) crates use no tokio, do no IO, and never read the wall clock; inject a `Clock` instead. `just arch-check` enforces both from that table; exempt lines carry `// arch-check: allow (<reason>)` (the system clock, and the ISP build script's compile-time reads).
- One crate, one responsibility, with a minimal public API.
- Every `lib.rs` starts with a `//!` **contract** covering purpose, public API summary, invariants, dependencies and how to test. Its first line is the one-line summary that `docs/MAP.md` picks up.
- Rust is the source of truth for cross-language types. DTOs derive `TS`, and `just gen` writes them to `web/src/api/gen/`. Never hand-edit generated files. `core` and `model` types derive it behind their `ts` feature (`#[cfg_attr(feature = "ts", derive(ts_rs::TS))]`); ts-rs's serde warnings are off, so a type with custom serde (`try_from`, a hand-written `Serialize`, a foreign field type) needs `ts(type = "…")` or `ts(as = "…")` (D-041).
- Node-side code lives in `node-agent/` (ucode plus POSIX sh). Arguments travel as JSON or argv arrays and are never interpolated into shell strings. The one exception is a checked integer formatted with `%d` where `popen` takes no argv (logread's line count, D-036).

## Rust

- Edition 2024 on the stable toolchain pinned in `rust-toolchain.toml`. `#![forbid(unsafe_code)]` unless an exception is justified in the crate contract.
- Errors: `thiserror` in libraries (typed, with context fields) and `anyhow` only in the binary. No `unwrap()` outside tests (linted by `clippy::unwrap_used`); `expect()` only with a stated invariant (not yet lint-enforced; `docs/FOLLOWUPS.md`, Rust `expect()` lint).
- Async: tokio. Never block in async code; SQLite runs on its own thread or actor. Loops must be cancellation-safe. `tracing` spans carry `node_id` and `job_id`.
- Lints: clippy with `-D warnings`, using workspace-level lint configuration.
- Keep files to about 400 lines or fewer and organize modules by concept. No `utils.rs` grab-bags.
- Tests live next to the code (`#[cfg(test)]`). Use snapshots via `insta` (review with `cargo insta review`) and property tests via `proptest` for parsers, IPAM and the planner.
- Performance: share large facts through `Arc` instead of cloning them, use bounded channels, and batch DB writes.
- Dependencies: take the newest release, majors included, with no cooldown (D-049). A crate held back is held by another crate's requirement (such as tokio-tungstenite at the version axum pins); note why where it is pinned.

## TypeScript / Solid

- Strict TypeScript and no `any` (enforced by Biome). Named exports. Components go in PascalCase files, one per file in `features/`; primitives go in `ui/`.
- Fetch data only through `lib/api` (the typed client) with solid-query. Live updates come through `lib/ws` subscriptions.
- Styling: Tailwind utilities plus tokens. No ad-hoc colors: Tailwind's default palette is removed, so only the tokens in `ui/tokens.css` exist. No inline styles except dynamic geometry set through the CSSOM (style props); the CSP blocks style attributes in markup.
- User-facing strings live in string modules, so the UI is ready for translation (D-162): one module per section, each a typed `as const` object. A section only one feature uses lives in `features/<area>/strings.ts`, which re-exports the shared table; the rest live in `lib/strings/` (one file per section, a folder of parts past ~400 lines, re-exported by its `index.ts`). Import the table as a namespace (`import * as strings from "./strings"` in a feature that has its own module, else from `lib/strings`) and read `strings.<section>.<key>`, so the bundler loads each section with the chunks that read it. A section file holds plain literals: a spread or a call at its top level is a side effect, which keeps the module in every chunk that imports the barrel. Icons are `lucide` data rendered by `ui/Icon`; interactive primitives (dialogs, radio groups, menus) come from Kobalte.
- Import directions (`just arch-check` enforces them): features never import other features, and only a feature's tests import `app/`; `ui/` imports only `lib/strings` from outside itself; `lib/` imports only `api/`; `viz/` imports only `ui/`, `lib/` and `api/`.
- Solid 2 (D-045, D-135) is not Solid 1: before writing components, read `web/node_modules/solid-js/CHEATSHEET.md` (about 7k tokens; its last section lists what changed). The usual traps: `createEffect(compute, apply)` has two arguments, no signal writes inside a component body or a memo, props are values (`<X v={count()} />`) and never destructured, and `class={[...,{ on: cond }]}` replaces `classList`.
- Reads that track (D-158; a test fails on a `STRICT_READ_UNTRACKED` or `ASYNC_OUTSIDE_LOADING_BOUNDARY` diagnostic): a `queryFn` takes its arguments from `queryKey` or captures them with the key, never reading props or signals itself; an effect's callback uses what its compute returned, and wraps anything else it must read as it fires in `untrack`; a dialog or editor that mounts per open seeds its draft inside `untrack` (`snapshot()` for a document it keeps); a `<Show>` or `<For>` callback reads its accessor in JSX, a fragment for text (`{(v) => <> · {v()}</>}`), or a memo, not at its top; a hook takes an accessor, not a value. Run `bunx vitest run --silent=false` to see the reports in full.
- Tests: Vitest + Testing Library for components that contain logic; Playwright for user flows (against demo mode). jsdom has no layout, so `src/test/setup.ts` stubs what Kobalte needs; components that use the router are tested inside `createAppRouter(memoryHistory(path))`.

## ucode / shell (node-agent)

- Target the ucode in OpenWrt 24.10 and later. Feature-detect modules (`require` inside `try`) and fall back to CLI tools.
- stdout carries exactly one JSON object per line and nothing else. Debug output goes to stderr.
- Write persistently only in the transaction and guard paths (`/etc/uniwrt`). Everything else goes under `/var/run/uniwrt` (or `/var/run/uniwrt-*`), never straight into `/tmp`, which anyone on the node may write (D-150).
- Each collector is its own file exporting `collect(ctx)`, registered in `collect/index.uc`.

## Feature recipe (the cheap, repeatable path)

`just new-feature <area> [--path /page] [--telemetry]` scaffolds steps 2, 5 and 6 (and 4 with `--telemetry`): a placeholder type, route, DTO, page and their tests, wired in and compiling, with `TODO(new-feature)` markers where the real work goes. It writes nothing if any target exists already, and lists the steps it leaves. `just test-new-feature` (CI and `just check`) runs it in a throwaway worktree, so the templates keep up with the code.

1. **Spec:** add or extend the section in `docs/features/<area>.md`. Record any decision in DECISIONS.md.
2. **Model:** types in `crates/model/src/<area>.rs` (desired state and/or facts), plus validation, plus a migration if the schema changes.
3. **Render:** a module in `crates/render/src/<package>/` with golden tests (fixtures in `crates/render/tests/fixtures/`). The scaffold skips it until the crate exists.
4. **Telemetry** (if needed): a collector in `node-agent/collect/<set>.uc`, listed in `crates/node/src/bundle.rs`, and its parser in `crates/node/src/facts/<set>.rs` with a fixture. Making it a collect set takes a variant of `proto::ops::Set`, its line in `node-agent/collect.uc`'s `SETS`, a `SetFacts` variant and the `NodeFacts` field it fills.
5. **API:** routes in `crates/api/src/<area>` (a module per area, such as `auth/`, `nodes.rs`, `ws/`) with DTOs that derive `TS`, then run `just gen`. Live data goes out as a WS topic (`ws/topic.rs`, `ws/subs.rs`).
6. **UI:** `web/src/features/<area>/` (page plus components) built from `ui/` primitives, with its lazy-loaded route registered in `app/routes.tsx` for a page in `app/nav.ts`, its client in `lib/api.ts` and its strings in `features/<area>/strings.ts` (sections other areas share move to `lib/strings/`).
7. **Docs:** update the page's chapter in the user guide (`docs/guide/`) where what a user sees or does changes (a new page or `?tab=` gets its section in `web/src/lib/help.ts`, the in-app help's map, where the scaffold puts the guide's contents until then; its test checks the anchor exists), tick the WP in ROADMAP and update STATUS. `docs/MAP.md` regenerates automatically.

## Commits

- Format: [Conventional Commits](https://www.conventionalcommits.org/) as `type(scope): summary`.
- Types: feat, fix, perf, refactor, docs, test, build, ci, chore. Mark breaking changes with `!` or a `BREAKING CHANGE:` footer.
- Scope: a crate or area, for example `feat(render): …` or `fix(web/topology): …`.
- One logical change per commit. Commit once a significant change is complete and `just check` passes. The type drives the release version (see BUILD.md).
