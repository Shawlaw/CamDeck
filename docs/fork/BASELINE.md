# Fork baseline record (Phase 0)

Recorded at fork/bootstrap time: `2026-12-07T05:08Z`.

## Repository topology

| Role | Repository | Notes |
|---|---|---|
| Origin (writable) | `Shawlaw/CamDeck` | public fork, `isFork: true`, parent `lovemelong1/CamDeck` |
| Upstream (read-only) | `lovemelong1/CamDeck` | public, MIT, default branch `main`; push URL disabled locally |
| Engine upstream (read-only) | `AlexxIT/go2rtc` | public, MIT, default branch `master`; push URL disabled locally |

`gh repo set-default Shawlaw/CamDeck` was applied in this working copy so every `gh`
command that needs a repository resolves to the fork.

## Pinned SHAs

| Ref | SHA | Meaning |
|---|---|---|
| `v0.4.4` (annotated tag object) | `b9afd9bc41a999818999afd129d6564f652498cd` | upstream latest stable release tag |
| `v0.4.4^{}` (release commit) | `8c5312809f805c6e5caa08323ac07c88eaab0b14` | **porting baseline** |
| fork point / `origin/main` | `1c49596e0f03c4791954b8f561cd2b6f16205512` | upstream `main` HEAD at fork time (`v0.4.4-1`) |
| upstream `main` observed after fork | `be68b26d6b93ec5e33c216408e757112561f0b0d` | not yet evaluated; mirror only |
| go2rtc engine base | `e220416fd477324be6d4e85491b1b2903a8bf4ee` | equals go2rtc stable `v1.10.0` |

Baseline branch `baseline/upstream-v0.4.4` (pushed to origin) and lightweight tag
`fork-baseline/v0.4.4` preserve the release commit. Upstream tags are not modified.

## License

- Upstream `LICENSE`: MIT, SHA-256 `0e71a598f6b55630f061bc6a06323afe5d76978a02c4afd16456c267f67578ce`.
- `THIRD_PARTY_NOTICES.txt`: SHA-256 `41087e93c6ea65301f28760501d16009bb5220eb951791eb5516bf982279a8d3`.
- go2rtc is MIT; its license text is independent and must be re-verified when the
  engine is vendored/built (recorded with the engine lock).

## Inherited workflows — audit and disposition

The fork received two upstream workflows as files. Both were audited before anything
could run:

| File | Triggers | Permissions | Findings |
|---|---|---|---|
| `.github/workflows/build-docker.yml` | `push` on `v*` tags, `workflow_dispatch` | `contents: read`, `packages: write` | Actions referenced by mutable tag (`actions/checkout@v4`, `docker/*@v3/v6`), publishes to GHCR, runs a Docker smoke test |
| `.github/workflows/build-macos.yml` | `workflow_dispatch` | `contents: write` | mutable tag references (`actions/checkout@v4`, `actions/setup-go@v5`), `gh release upload --clobber`, builds a patched go2rtc via `engine_patch/build_engine.py`, installs Homebrew packages |

Disposition: **GitHub Actions is disabled on the fork** (`repos/Shawlaw/CamDeck/actions/permissions`
→ `enabled: false`) until this fork owns audited, SHA-pinned workflows. Inherited
workflows must not be enabled as-is; they will be replaced under the CI task, not
inherited.

## Local safety measures

- `/.agent-local/` added to `.git/info/exclude` (and `.gitignore`) before any internal
  material was copied in; `git check-ignore` verified; nothing under it is tracked.
- `upstream` / `upstream-engine` push URLs set to a non-existent sentinel so an
  accidental `git push upstream` fails instead of writing to a mirror.
- No repository, tag, release or visibility of an existing repository was modified.
  Only a new public fork was created, which the task explicitly authorizes.
