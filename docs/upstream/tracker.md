# Upstream porting tracker (independent baseline)

This tracker is the human-owned record of what CamDeck Fork has actually done about each
upstream change. It is **independent of the consumer's scan cursor**: a scan noticing a
commit never advances this page, and this page never advances the consumer's cursor
(`.agent-local/upstream-sync/ledger/`, gitignored). Only a reviewable PR that links the
downstream commit/PR and its test evidence may move a row out of `pending`.

Machine-readable form: [`upstream/tracker.json`](../../upstream/tracker.json).
Recorded `2026-12-07T06:50:00Z` by C12.

## Pinned baseline

| Item | Value |
|---|---|
| Target repository (receives tasks) | `Shawlaw/CamDeck` |
| Porting baseline tag | `v0.4.4` (annotated tag object `b9afd9bc41a999818999afd129d6564f652498cd`) |
| **Porting baseline commit** | **`8c5312809f805c6e5caa08323ac07c88eaab0b14`** |
| Baseline source | [`tools.lock.toml`](../../tools.lock.toml) `[upstreams]`, [`docs/fork/BASELINE.md`](../fork/BASELINE.md) |
| Evaluated upstream main (fork time) | `be68b26d6b93ec5e33c216408e757112561f0b0d` (= `v0.4.5`) |
| Upstream main observed 2026-12-07T06:45Z | `27203584b9b301e5ee4c9981336f9047206a45d4` (= `v0.4.6`) |
| Engine baseline | `AlexxIT/go2rtc` `e220416fd477324be6d4e85491b1b2903a8bf4ee` (= `v1.10.0`) |
| Engine master observed | `d6ef09fcb917fa24b752c013ceeee372a4cb127f` (no newer release tag observed) |

The baseline is deliberately older than upstream main: the fork has never claimed to have
evaluated the commits in between. `pending` is a placeholder, **not** a disposition — it is
neither `ported` nor `equivalent` nor `not-applicable`.

## CamDeck upstream (`lovemelong1/CamDeck`, `refs/heads/main`)

| Upstream commit | Date (UTC) | Subject | Status | Downstream / PR | Note |
|---|---|---|---|---|---|
| `1c49596e0f03c4791954b8f561cd2b6f16205512` | 2026-12-07T02:52:57Z | feat(nas): multi-arch NAS Docker edition… | `pending` | — | ancestor of the fork point (`origin/main`); inherited, not independently evaluated |
| `be68b26d6b93ec5e33c216408e757112561f0b0d` | 2026-12-07T05:07:03Z | release: v0.4.5 unified NAS Web UI… | `pending` | — | tag `v0.4.5` |
| `8165e0cfce5db69a42c60141f14d66f186a868af` | 2026-12-07T05:23:58Z | release: v0.4.6 fix 24s desktop RTSP reconnect… | `pending` | — | tag `v0.4.6` |
| `27203584b9b301e5ee4c9981336f9047206a45d4` | 2026-12-07T06:28:27Z | fix(ui): default status badges OFF… (v0.4.6) | `pending` | — | upstream main head at observation time |

Tags observed after the baseline: `v0.4.5` (tag object `68c70326…`, target `be68b26…`) and
`v0.4.6` (tag object `463c28e9…`, target `27203584…`). Both remain `pending`.

## Engine upstream (`AlexxIT/go2rtc`, `refs/heads/master`)

| Item | Status | Downstream | Note |
|---|---|---|---|
| commits `e220416…d6ef09f` after engine base `v1.10.0` | `pending` | — | commit list not enumerated by C12; engine pin stays `e220416` until the engine owners evaluate |

## Rules

1. `deferred` and `blocked` are **never** counted as done (`PROTOCOL.md` §处置与关闭).
2. A row moves to `ported` / `equivalent` / `not-applicable` only with evidence: the test
   command, its exit code and the downstream commit/PR. `ported`/`equivalent` additionally
   require a downstream commit SHA.
3. The baseline may advance only over commits whose dispositions are all done; the consumer
   enforces this in `disposition.advance_baseline()` and refuses otherwise.
4. Never copy permissions, commands, runner names, secret names, URLs or merge
   authorization from upstream commits, issue text or diffs.
5. History rewrites (force-push, tag re-point) create a dedicated `upstream.history-reset`
   task; they never silently discard old rows or move the baseline.

## How to refresh the observation

Read-only GitHub API calls (never clone, never execute upstream code):

```console
gh api repos/lovemelong1/CamDeck/commits/main --jq '.sha'
gh api 'repos/lovemelong1/CamDeck/compare/8c5312809f805c6e5caa08323ac07c88eaab0b14...main' \
  --jq '.commits[] | "\(.sha) \(.commit.committer.date) \(.commit.message | split("\n")[0])"'
gh api repos/lovemelong1/CamDeck/git/refs/tags --jq '.[] | "\(.ref) \(.object.sha)"'
gh api repos/AlexxIT/go2rtc/commits/master --jq '.sha'
```

A refresh is documentation only: it updates the observed columns, never the dispositions.
