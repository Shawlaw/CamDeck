# Upstream porting tracker (independent baseline)

This tracker is the human-owned record of what CamDeck Fork has actually done about each
upstream change. It is **independent of the consumer's scan cursor**: a scan noticing a
commit never advances this page, and this page never advances the consumer's cursor
(`.agent-local/upstream-sync/ledger/`, gitignored). Only a reviewable PR that links the
downstream commit/PR and its test evidence may move a row out of `pending`.

Machine-readable form: [`upstream/tracker.json`](../../upstream/tracker.json).
Recorded `2026-12-07T08:05:00Z` by C12 (review repair round 1); the previous observation
`2026-12-07T06:50:00Z` is preserved below instead of being overwritten.

## Pinned baseline

| Item | Value |
|---|---|
| Target repository (receives tasks) | `Shawlaw/CamDeck` |
| Porting baseline tag | `v0.4.4` (annotated tag object `b9afd9bc41a999818999afd129d6564f652498cd`) |
| **Porting baseline commit** | **`8c5312809f805c6e5caa08323ac07c88eaab0b14`** |
| Baseline source | [`tools.lock.toml`](../../tools.lock.toml) `[upstreams]`, [`docs/fork/BASELINE.md`](../fork/BASELINE.md) |
| Evaluated upstream main (fork time) | `be68b26d6b93ec5e33c216408e757112561f0b0d` (= `v0.4.5`) |
| Upstream main observed 2026-12-07T08:05Z | `f6f7a46c9599a2804925a4e6960b22aed081ddfb` (= new `v0.4.6`) |
| Previous observation 2026-12-07T06:45Z | `27203584b9b301e5ee4c9981336f9047206a45d4` (former `v0.4.6` tag target) |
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
| `8165e0cfce5db69a42c60141f14d66f186a868af` | 2026-12-07T05:23:58Z | release: v0.4.6 fix 24s desktop RTSP reconnect… | `pending` | — | not evaluated |
| `27203584b9b301e5ee4c9981336f9047206a45d4` | 2026-12-07T06:28:27Z | fix(ui): default status badges OFF… | `pending` | — | **former** `v0.4.6` tag target (tag object `463c28e9`, since replaced); no longer upstream main |
| `f6f7a46c9599a2804925a4e6960b22aed081ddfb` | 2026-12-07T07:05:28Z | fix(nas-web): use canonical CamDeck emerald logo & favicon | `pending` | — | upstream main head and new `v0.4.6` tag target at 08:05Z observation |

Tags observed after the baseline:

| Tag | Tag object | Target commit | Status | Note |
|---|---|---|---|---|
| `v0.4.5` | `68c7032674a0136a173da02316882706366d1916` | `be68b26d…` | `pending` | unchanged |
| `v0.4.6` | `87fd10baed26eae7e9c4147c0cdad46ad6e15e85` | `f6f7a46c…` | `pending` | re-created `2026-12-07T07:05:28Z`; previously tag object `463c28e99e454202def7080bb4862d9464d1d062` → `27203584…` |

## History-reset events observed

| Event | From | To | Observed | Status |
|---|---|---|---|---|
| `refs/tags/v0.4.6` re-point (annotated tag re-created) | tag `463c28e9…` → commit `27203584…` | tag `87fd10ba…` → commit `f6f7a46…` | `2026-12-07T07:05:28Z` (reported at 08:05Z) | `pending` |

This is exactly the class of event the consumer is designed to detect: a non-fast-forward
ref update must produce **one** `upstream.history-reset` task, must keep the prior
observation, and must **not** advance the ported baseline. No baseline movement is claimed
here.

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
   task; they never silently discard old rows or move the baseline. New observations are
   appended; previous tag objects/targets are preserved.

## How to refresh the observation

Read-only GitHub API calls (never clone, never execute upstream code):

```console
gh api repos/lovemelong1/CamDeck/commits/main --jq '.sha'
gh api 'repos/lovemelong1/CamDeck/compare/8c5312809f805c6e5caa08323ac07c88eaab0b14...main' \
  --jq '.commits[] | "\(.sha) \(.commit.committer.date) \(.commit.message | split("\n")[0])"'
gh api repos/lovemelong1/CamDeck/git/refs/tags --jq '.[] | "\(.ref) \(.object.sha)"'
gh api repos/lovemelong1/CamDeck/git/ref/tags/v0.4.6 --jq '{object:.object.sha,type:.object.type}'
gh api repos/lovemelong1/CamDeck/git/tags/<tag-object-sha> --jq '{tag:.tag,target:.object.sha,tagger:.tagger.date}'
gh api repos/AlexxIT/go2rtc/commits/master --jq '.sha'
```

A refresh is documentation only: it updates the observed columns, never the dispositions.
