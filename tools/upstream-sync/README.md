# `upstream-sync` consumer (dry-run, not enabled)

CamDeck Fork's local consumer of the frozen **IssueTask v1** protocol published by
[`Shawlaw/UpstreamSync`](https://github.com/Shawlaw/UpstreamSync) at commit
`f9a36ced026acfc596de4193cd2715e1fb7c3f85`. It watches the two upstream repositories this
fork tracks, turns new upstream history into contract-checked issue tasks, dedupes by the
deterministic task id, and keeps a crash-safe local ledger.

**Status: dry-run only.** The authority CLI at the pinned commit exposes only
`contract verify`; the scan/issue/ledger write path, the reusable caller workflow and the
published CLI are v0.2.0/v1.0.0 upstream work that does not exist yet. This consumer is
therefore proven against a **local bare git upstream + in-process mock GitHub API**, and
real wiring is recorded as `BLOCKED_DEPENDENCY` in
[`docs/protocol/upstream-sync-integration.md`](../../docs/protocol/upstream-sync-integration.md).

## Files

| File | Responsibility |
|---|---|
| `scan.py` | deterministic envelope/identity, strict issue-body parsing, planning + scanning, operator CLI |
| `ledger.py` | append-only JSONL ledger, monotonic revisions, atomic `state.json`, OS lock, crash repair |
| `gh_client.py` | GitHub boundary: in-process mock backend + read-only-by-default `gh api` backend, one classifier for 401/403/429/5xx |
| `disposition.py` | per-commit/event dispositions; `deferred` never counts as done; baseline-advance rules |
| `mirror.py` | read-only git plumbing over local mirrors (five allowlisted subcommands, nothing that reads file content) |
| `config.py` | strict loader for the authority-shaped `config.toml` plus the local `policy.toml` allowlist |
| `config.toml` | authority-compatible configuration, `execution_owner = "disabled"` |
| `policy.toml` | CamDeck-local policy: trusted repo/ref allowlist, rate limits, scan window |
| `tests/` | stdlib `unittest` dry-run harness (local bare git + mock API), no network |

## Safety properties (proven by the test suite)

- **No network.** The "GitHub API" is an in-process fake; tests complete with
  `socket.socket()` poisoned. No test executes `gh`, clones or fetches.
- **No upstream execution.** Only `symbolic-ref`, `rev-parse`, `merge-base`, `rev-list`
  and `cat-file` are allowed over the mirror. Commit messages and diffs are never parsed
  into actions; the plan is a function of config + commit graph + ledger.
- **Untrusted issue text is data only.** A body must contain exactly one marker pair with
  exactly one fenced `json` envelope between the markers; display-only text elsewhere
  (titles, summaries, code blocks) is allowed and ignored, never interpreted. Duplicate
  keys, multiple envelopes, content between the markers, unknown schema and malformed JSON
  are refused; the 64 KiB cap applies to the whole body (see `tests/test_hostile.py`).
- **Fail-closed allowlist.** A repository/ref in `config.toml` that is absent from
  `policy.toml` is refused before any read. `ref = "default"` is resolved from the mirror
  HEAD and the **resolved full ref** is checked against the allowlist before commit data is
  read (a mirror whose HEAD is outside the allowlist is refused).
- **Read-only by default.** `CliBackend.create_issue` raises unless the operator passed
  `--allow-create`; `scan --apply` additionally requires the CLI backend.
- **Execution-owner gate.** `scan --apply` is refused (exit 2) while
  `execution_owner = "disabled"` (the shipped default), and the write path itself refuses a
  real `gh` backend under a disabled/mismatched owner — the flags alone cannot bypass the
  configuration.
- **Crash-safe ordering.** `intent` is appended before the issue write, then
  `issue_created`/`issue_adopted`, then `cursor`; a crash in between converges on rerun
  (dedupe finds the existing issue, including closed ones) without a second issue.
- **Cursor ≠ baseline.** The scan cursor advances when an issue is recorded; the ported
  baseline only advances through `disposition.advance_baseline()` when every covered
  commit has a done disposition. History rewrites create `upstream.history-reset` tasks
  and never silently move the baseline.

## Usage

```console
# Verify the vendored contract (hashes + byte-identity with the task pack/authority).
# Run from the CamDeck workspace root (where .agent-local/ lives).
python contracts/issue-task/verify_vendored.py \
  --taskpack .agent-local/taskpack/contracts/issue-task/v1 \
  --authority .agent-local/build/C12/authority-UpstreamSync/contracts/issue-task/v1

# Dry run: plan only, no GitHub calls, no writes, no lock.
python tools/upstream-sync/scan.py \
  --config tools/upstream-sync/config.toml \
  --policy tools/upstream-sync/policy.toml \
  --ledger-dir .agent-local/upstream-sync/ledger \
  --mirror camdeck=.agent-local/upstream-sync/mirrors/camdeck.git \
  --mirror go2rtc=.agent-local/upstream-sync/mirrors/go2rtc.git \
  --dry-run

# Run the dry-run harness (local bare git + mock API; no network).
python -m unittest discover -s tools/upstream-sync/tests -v
```

The mirrors are operator-provided, read-only, gitignored. Create them with a plain
`git clone --bare` if you want a local dry run; the consumer never clones or fetches.

## Configuration split

`config.toml` has exactly the shape the authority loader accepts (schema 1.0.0, unknown
keys rejected), so it can be handed to the upstream CLI unchanged once that CLI exists.
Consumer-only policy (trusted allowlist, rate-limit floors, scan window) lives in
`policy.toml` because the authority schema has no room for extra keys.

## Ledger

`.agent-local/upstream-sync/ledger/` (gitignored):

- `ledger.jsonl` — one canonical JSON event per line, revision `N+1`, `fsync`ed;
- `state.json` — derived resume snapshot via temp file + `rename`;
- `ledger.lock` — OS-level exclusive lock; a second instance is refused.

Event types: `intent`, `issue_created`, `issue_adopted`, `cursor`, `baseline`,
`disposition`, `state`, `run`. Replay derives everything; the snapshot is only a cache.

## Not implemented here (upstream dependency)

Release/advisory scanning (`track = ["releases", "security"]`) needs the authority GitHub
client and the published scan path; only commit-range and history-reset are proven locally.
Remote state (`state_mode = "remote"`) and the reusable caller workflow are likewise
upstream v0.2.0/v1.0.0 items. See the integration document for the exact missing artifacts
and the re-check commands.
