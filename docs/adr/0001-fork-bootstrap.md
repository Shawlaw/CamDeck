# ADR-0001 — Fork bootstrap and repository layout

- Status: accepted (provisional interfaces)
- Date: 2026-12-07
- Tasks: C00

## Context

We fork `lovemelong1/CamDeck` (MIT) and build an independent desktop application
("CamDeck Fork") in Rust + Tauri 2 + Vue 3, replacing the upstream Python/Qt desktop
shell while keeping the upstream go2rtc-based engine. Phase 0 has to create the
repository, pin every input, and establish ownership boundaries before parallel work
starts.

Evidence for this decision lives in `docs/fork/BASELINE.md` and `tools.lock.toml`
(SHAs, hashes, audited workflow disposition).

## Decisions

1. **Baseline = latest stable upstream release, not `main` HEAD.**
   Porting baseline is `v0.4.4` → `8c5312809f805c6e5caa08323ac07c88eaab0b14`
   (annotated tag object `b9afd9b…`). Upstream `main` at fork time
   (`1c49596…`, `v0.4.4-1`) is kept only for diffing. The baseline is preserved as
   branch `baseline/upstream-v0.4.4` and tag `fork-baseline/v0.4.4`; upstream tags are
   never modified.
2. **Remote policy.** `origin` = `Shawlaw/CamDeck` (writable). `upstream` and
   `upstream-engine` are read-only mirrors whose push URLs are set to a sentinel so an
   accidental push fails. `gh repo set-default Shawlaw/CamDeck` is applied.
3. **Engine is vendored by pin, not by binary.** The engine is built from the pinned
   go2rtc commit (`e220416…` = `v1.10.0`) plus hashed CamDeck patch assets. No
   prebuilt engine binary enters the repository; `bin/` stays gitignored.
4. **Inherited CI is not enabled.** Both upstream workflows (`build-docker.yml`,
   `build-macos.yml`) reference third-party actions by mutable tag and publish
   artifacts. GitHub Actions is disabled on the fork until this repository owns
   SHA-pinned workflows (task C11).
5. **Workspace layout.** `crates/{core,micloud,engine,security,storage,player}` are a
   cargo workspace. Interfaces live in their owning crate (`SecretStore` in
   `security`, `CloudClient` in `micloud`, `EngineSupervisor` in `engine`,
   `PlayerBackend` in `player`) rather than in `core`, so each task can define and test
   its own contract without editing a shared file in parallel.
6. **`core` is dependency-light.** `camdeck-core` carries the shared vocabulary
   (`Camera`, `Capabilities`, `CameraState`, `Layout`, `GridSize`, ids, domain error)
   with no I/O, no async and no UI dependency; `rustc`-level redaction of device ids is
   built in (`CameraId`'s `Debug`/`Display` print a redacted form).
7. **Desktop shells are added by their owning tasks.** `apps/web` is created by C07 and
   `apps/desktop/src-tauri` by C07/C08; the PoC app for C03 lives under `poc/` so it
   cannot collide with the real application tree.
8. **Toolchain pins.** Rust `1.95.0` (MSVC), Go `1.27.4` (checksum-verified portable
   toolcache), Node `25.8.1`, pnpm `10.12.1`, Python `3.14.3`. CI must resolve the same
   versions from `rust-toolchain.toml` / `tools.lock.toml`.

## Consequences

- Parallel tasks can start without contending for the same files.
- The provisional interfaces in `core` may change; changes require an ADR update and,
  where they cross a security boundary, a high-tier review.
- Release remains blocked until real-device and macOS evidence exists (C14) and the
  owner authorizes it (C15). Nothing in this ADR authorizes publishing.
