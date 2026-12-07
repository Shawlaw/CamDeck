# UpstreamSync integration for CamDeck Fork

Status: **contract vendored and verified; consumer proven locally in dry-run; real caller
wiring is `BLOCKED_DEPENDENCY`.**

C13 added the caller-side half of this wiring: the offline authority-lock consumer, the
caller contracts and the cross-repo policy tests live in
[`tools/cross-repo/`](../../tools/cross-repo/README.md) and are documented in
[`docs/integration/cross-repo.md`](../integration/cross-repo.md). The authority state below
was re-probed read-only on 2026-12-08; UpstreamSync's `main` head moved to `ab6ea4a…` while
`contracts/issue-task/v1` stayed byte-identical to the reviewed pin `f9a36ced026acfc596de4193cd2715e1fb7c3f85`.

This document is the wiring contract for tasks C11/C13. It records exactly what exists,
what is missing, how to re-check availability, and the dry-run → owner-authorization →
enable sequence. Nothing in this file authorizes a merge, a release or a schedule.

## 1. Authority pin (read-only cross-repository dependency)

| Item | Value |
|---|---|
| Repository | [`Shawlaw/UpstreamSync`](https://github.com/Shawlaw/UpstreamSync) — public, MIT, default branch `main` |
| **Pinned commit SHA** | `f9a36ced026acfc596de4193cd2715e1fb7c3f85` |
| Commit | `feat(github): pinned REST transport and typed paginated client (U02) (#4)` |
| Commit date (UTC) | `2026-12-07T06:29:48Z` |
| Tags / releases at that commit | **none** (no tag, no release; a commit SHA is the execution dependency) |
| Contract tree SHA | `ad6252f515da0b1a1d8d717a0d251de217485010` (`contracts/issue-task/v1`) |
| `SHA256SUMS` SHA-256 | `bdaff671c15819434da84adce211ec20ffad945ab4de9ec4d433c95e3ec61240` |
| Vendored copy | [`contracts/issue-task/v1`](../../contracts/issue-task/v1) + [`VENDORED.md`](../../contracts/issue-task/VENDORED.md) |
| Installed CLI | `upstream-sync 0.1.0 (contract 1.0.0)` in isolated venv `.agent-local/venv-upstreamsync` |

Verified 2026-12-07 by C12:

- the authority tree at the pinned commit is **byte-identical** to both the task-pack copy
  and the vendored copy (13/13 files, per-file SHA-256 comparison);
- `upstream-sync --version` → exit 0;
- `upstream-sync contract verify --path contracts/issue-task/v1` → exit 0,
  `contract OK  version=1.0.0  files=13`;
- the vendored copy is protected by `contracts/issue-task/verify_vendored.py` (hash
  manifest + byte-identity against task pack/authority) and by the test suite.

The authority `README.md` at this commit states that only the `contract` command group is
implemented (v0.1.0); `init/validate/scan/status/export/reconcile` and the reusable caller
workflow are v0.2.0/v1.0.0 work. `git ls-tree` confirms that at the pinned commit the only
workflow is `.github/workflows/ci.yml`; there is no reusable consumer workflow.

### Cross-repository finding F1 (reported, not patched)

`pip install` byte-compiles the wheel's embedded `verify_contract.py`, which makes the
authority CLI's *no-`--path`* self-check fail after a normal install:

```console
$ pip install <authority checkout at f9a36ce>
$ upstream-sync contract verify
upstream-sync: contract: contract directory contains files absent from SHA256SUMS
  detail: __pycache__/verify_contract.cpython-314.pyc     # exit 3
$ rm -rf <site-packages>/upstream_sync/_contracts/issue-task/v1/__pycache__
$ upstream-sync contract verify
contract OK  version=1.0.0  files=13                       # exit 0
```

Cause: `pip`'s post-install byte-compilation creates a file the hash manifest does not
list, and the verifier correctly rejects unlisted files. Impact is limited to the embedded
self-check after a wheel install; a source checkout and `contract verify --path …` are
unaffected (the pinned verification used `--path`). CamDeck does **not** modify the
authority repository; this is reported upstream and recorded in the C12 evidence bundle.

## 2. What C12 proved locally (dry-run harness)

Harness: local **bare git** repository as synthetic upstream + **in-process mock GitHub
REST API**; no socket is opened (a test poisons `socket.socket()`), no `gh` call, no
secrets. Command: `python -m unittest discover -s tools/upstream-sync/tests -v`
(exit 0; raw output in `.agent-local/evidence/C12/`).

| INTEGRATION row | Scenario | Result |
|---|---|---|
| E01 | synthetic upstream + two commits → exactly one `commit-range` issue, deterministic task id | **PASS** (local) |
| E02 | repeat scan, pagination >30, crash-after-create rerun, closed-issue dedupe | **PASS** (local) |
| E03 | force-push / tag re-point → `history-reset`, no silent baseline advance | **PASS** (local); rate-limit/cooldown part in E09; *unpublished* security advisories: **BLOCKED** (needs authority API) |
| E08 | hostile issue/diff/commit text cannot add commands/permissions/runner/secrets | **PASS** (local) |
| E09 | 403+Retry-After / 429 → `QUOTA_WAIT` + cooldown, 401 → `BLOCKED`, 5xx → backoff, no busy loop | **PASS** (local, mock HTTP semantics) |
| E04–E07, E10–E13 | claim/executor switch, reviewer/CI/merge, sandbox repo, real device | **out of scope for C12** (C13/C15) |

Real GitHub E2E remains **BLOCKED** (see §3), exactly as `INTEGRATION.md` requires when no
sandbox repository permission exists.

## 3. `BLOCKED_DEPENDENCY` table

| Missing artifact | Why it is required | Re-check command | Proven locally meanwhile |
|---|---|---|---|
| Authority **reusable caller workflow** (path per authority `docs/architecture.md` U07, e.g. `.github/workflows/watch.yml`; not present at `f9a36ce`) | the caller in this repository must be a thin, SHA-pinned `uses:` of the audited workflow; we do not re-implement its write path | `gh api repos/Shawlaw/UpstreamSync/contents/.github/workflows --jq '.[].name'` | caller design + permissions + dry-run sequence in §4; full local consumer semantics in `tools/upstream-sync` |
| **Audited workflow SHA** (full 40-char commit) + `tools.lock.toml` `[github_actions]` entry | AGENTS.md forbids mutable refs; CI needs a full SHA | `gh api repos/Shawlaw/UpstreamSync/commits/main --jq .sha` then diff the workflow file | pin recorded here as `f9a36ce…`; `tools.lock.toml` update belongs to C11/C13 |
| Published **CLI v0.2.0+** (`scan --apply`, ledger, issue writer; `status`/`export`/`reconcile`) | real scanning and issue creation must run the authority implementation, not this dry-run consumer | `gh release list -R Shawlaw/UpstreamSync` and `gh api repos/Shawlaw/UpstreamSync/tags --jq '.[].name'` | this consumer's semantics proven against the mock API; CLI v0.1.0 installed and `contract verify` green |
| Published **tag/release** at all | releases are the only immutable publication mechanism; none exist yet | `git ls-remote --tags git@github.com:Shawlaw/UpstreamSync.git` (expect empty today) | commit-SHA pin `f9a36ce…` is used in the meantime |
| Remote state mode (`upstream-state` ref) | cloud callers need shareable state; local ledger is a different deployment | authority `docs/architecture.md` §`ledger/` | local JSONL ledger + OS lock proven (E02/E09) |
| Release / security-advisory scanning | `track = ["releases","security"]` | authority release notes / `README.md` status table | commit-range + history-reset proven; release/security envelopes build-validated only |

Re-check the whole dependency set in one go (read-only):

```console
gh repo view Shawlaw/UpstreamSync --json defaultBranchRef,pushedAt,licenseInfo
gh api repos/Shawlaw/UpstreamSync/commits/main --jq .sha
gh api repos/Shawlaw/UpstreamSync/contents/.github/workflows --jq '.[].name'
gh release list -R Shawlaw/UpstreamSync
gh api repos/Shawlaw/UpstreamSync/tags --jq '.[].name'
.agent-local/venv-upstreamsync/Scripts/upstream-sync.exe --version
```

When every one of those shows the v0.2.0/v1.0.0 artifacts, update
`tools.lock.toml` (`[github_actions]`, `[protocols]`) with the full SHAs in one reviewed PR.

## 4. Wiring C13/C11 will add (not enabled by C12)

Two small caller workflows in this repository; no logic beyond a pinned `uses:` + inputs.
Neither is committed by C12 because both invoke an artifact that does not exist yet.

1. **Contract pin check** (safe, runs on every PR): call the authority `contract verify` at
   the pinned SHA against `contracts/issue-task/v1` (or run
   `contracts/issue-task/verify_vendored.py`), failing on any hash drift.
2. **Watch caller** (scheduled + manual): call the authority reusable workflow.

Requirements for the watch caller:

```yaml
on:
  workflow_dispatch:        # always available for dry runs
  schedule:
    - cron: "17 */6 * * *"  # 4/day; authority example uses 6h
permissions:
  contents: read            # read the pinned caller + contract only
  issues: write             # the only write scope the consumer needs
concurrency:
  group: upstream-sync-${{ github.repository }}
  cancel-in-progress: false
# uses: Shawlaw/UpstreamSync/.github/workflows/watch.yml@<FULL_40_CHAR_SHA>
# with:
#   config: tools/upstream-sync/config.toml
#   dry-run: true            # until owner authorization
```

- `workflow_dispatch` is mandatory for dry runs and for re-running after a `QUOTA_WAIT`.
- No secrets: the caller uses the repository `GITHUB_TOKEN`; no PAT, no token input, no
  environment dump, no issue-body echo.
- `execution_owner` in `config.toml` stays `"disabled"`; enabling execution is a separate,
  explicitly authorized change. The C12 consumer enforces this on the write path:
  `scan --apply` exits 2 while `execution_owner = "disabled"` (or when it does not match the
  selected backend), and a real `gh` backend refuses to create an issue under a disabled
  owner **or an owner/backend mismatch** even if the flags are passed.
- The authority action/workflow reference is pinned by full commit SHA; `tools.lock.toml`
  records it. Never `@main`, never a tag until the tag is resolved to a reviewed SHA.
- Config path: `tools/upstream-sync/config.toml` (authority schema 1.0.0); local policy
  `tools/upstream-sync/policy.toml` is used only by the local consumer.

## 5. Dry-run → owner authorization → enable

1. **Pin**: record the authority commit + workflow SHA in `tools.lock.toml`
   (`[github_actions]`, `[protocols]`); vendor the new contract if the version changed and
   re-run `contracts/issue-task/verify_vendored.py` (expect exit 0).
2. **Install**: create the isolated venv at the pinned SHA and run
   `upstream-sync contract verify --path contracts/issue-task/v1` (exit 0 recorded).
3. **Dry run (owner-authorized sandbox only)**: dispatch the watch caller with
   `dry-run: true` against an owner-authorized private sandbox repository first (E11), then
   against `Shawlaw/CamDeck` with `execution_owner = "disabled"`. Expect one task per new
   upstream range, no duplicate on re-run, and a visible `state=QUOTA_WAIT` only when GitHub
   says so.
4. **Evidence review**: owner reviews the dry-run ledger/issue evidence (task ids, dedupe,
   dispositions, no secret/token in logs). No merge authority is implied by this step.
5. **Authorize**: owner approves the enable PR (workflow schedule turned on,
   `execution_owner` set to `local` or `cloud` in a separate reviewed change). Record the
   approval SHA in the PR.
6. **Enable** and watch the first scheduled run; keep the caller's `concurrency` group, so
   overlapping runs cannot create duplicates. A second instance is refused by the ledger OS
   lock/lease.
7. **Rollback**: disable the workflow or set `execution_owner = "disabled"`; never force-push
   the ledger, never delete issues to "reset" dedupe. Old issues are the dedupe record.

## 6. Security invariants for this integration

- The authority repository is read-only for CamDeck; never modified, never executed.
- Upstream refs/repos come only from the trusted allowlist (`policy.toml`); issue and
  commit text is never interpreted as instructions, permissions, runner names, secret
  names or merge authorization.
- Only public/data-minimized content goes into issues: no tokens, no session logs, no raw
  prompts, no private upstream content.
- Public CI and issues use synthetic data only.
- `issues: write` is the only write permission; no `pull-requests`, `contents`, `actions`
  or `packages` write scopes.
- No TLS-verification bypass and no arbitrary host: the GitHub client is pinned to
  `api.github.com` and refuses off-host pagination links.
