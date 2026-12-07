# Repository Engineering Rules — CamDeck Fork

This repository is an independent fork of `lovemelong1/CamDeck`. Upstream history and
the MIT license are preserved. The fork develops its own desktop application under an
independent application identifier (currently **CamDeck Fork**) with independent
versioning, and must never present itself as the official upstream product.

## Source of truth

| Item | Pin |
|---|---|
| Porting baseline (upstream release) | `v0.4.4` — commit recorded in `tools.lock.toml` |
| Engine source | `AlexxIT/go2rtc`, commit pinned in `engine_patch/BASE_COMMIT` |
| Engine patch assets | SHA-256 locked in `tools.lock.toml` |
| Public protocol (if vendored) | `contracts/issue-task/v1`, fixed commit + `SHA256SUMS` |

`upstream` and `upstream-engine` remotes are read-only mirrors and have push URLs
disabled locally. All pushes go to `origin` (this fork). Never force-push, never
rewrite upstream tags, never auto-merge `upstream/main`.

## Change workflow

1. `main` is protected: no direct push, no force push, no branch deletion.
2. Every change lands through a pull request from a feature branch.
3. Auto-merge is disabled. Releases are tag-driven and require explicit owner
   authorization; until then artifacts are drafts only.
4. Keep PRs scoped. Do not reformat or relocate unrelated upstream files in the
   same PR as a behavior change.
5. A change that touches security boundaries, release workflow or signing needs a
   separate independent reviewer whose verdict names the reviewed base/head SHAs.

## Testing and evidence

- Every behavior change ships with automated tests: Rust `cargo test`, Go `go test`,
  TypeScript `vitest`, Python `pytest` (reference only).
- CI must run on the exact commit under review; a green run on another SHA is not
  evidence.
- Never mark work "verified" without a command, its exit code and an artifact path.
- Synthetic media (generated H.264/H.265/G.711) is used for automated playback tests.
  Real devices are only touched in an isolated local run authorized by the owner, and
  only de-identified metrics are recorded.

## Security invariants

- Credentials live only in the OS secret store (Windows Credential Manager / DPAPI,
  macOS Keychain). Failure is closed — never fall back to plaintext.
- Account tokens never appear in logs, CLI arguments, environment dumps, crash
  reports, issues, PRs or CI.
- Services bind loopback by default. No generic RTSP API, no arbitrary URL stream
  input, no `exec`/shell surface, no arbitrary file access.
- TLS verification is never disabled. Cloud targets are allowlisted. No telemetry.
  Only business-required egress.
- Public CI and issues use synthetic data only: no real video/audio, device IDs,
  tokens or home addresses.
- Third-party GitHub Actions are pinned by full commit SHA; dependency lockfiles are
  committed and audited.

## Licensing

Upstream MIT license, copyright notices and `THIRD_PARTY_NOTICES.txt` are preserved.
New third-party code is checked for license compatibility and recorded in
`THIRD_PARTY_NOTICES.txt` before release.
