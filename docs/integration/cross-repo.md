# Cross-repository integration: UpstreamSync and AgentLoop

Status: **consumer + policy tests implemented and green locally; both caller workflows remain
`BLOCKED_DEPENDENCY`.** No caller, schedule or tag/release exists. GitHub Actions is still
disabled on `Shawlaw/CamDeck`, so nothing here has run (or can run) on GitHub yet.

Repair round 1 (C13-R01…R06) corrected the AgentLoop licence record (it ships MIT for the
vendored contract, not for its own source), made the authority checkout prove its commit,
made a tampered contract a reported policy FAIL, completed the install-PR change list, fixed
the planned-workflow source citation, and replaced the reconstructed clean-environment
evidence with a real captured run.

Repair round 2 (C13-R2-01…R06) hardened the reusable-workflow permission gate: it is derived
from **parsed YAML** (a pinned-looking string in a comment or `run:` block grants nothing),
every job's permissions are validated, `secrets`/`secrets: inherit` are rejected, a caller
may contain only its reviewed reusable-workflow job, reusable paths are anchored to
`.github/workflows/`, the full pin verifier resolves the tag/commit/workflow over the network,
and the renderer emits the locked tag comment so its output passes the validator. A second
independent `permission-scope` policy check runs the same audit in CI.

Repair round 3 (C13-R3-01…03) ties a caller to its reviewed `CallerSpec` and the lock's
`install_authorization`: exactly one caller job named after the caller id, triggers exactly
the spec's (`workflow_dispatch` mandatory, `schedule` only for the watch caller, never
`pull_request`/`push`), and `with:` inputs exactly the reviewed values (`dry-run: true` until
`live_execution_authorized: true`, `target-repository: Shawlaw/CamDeck`, owner sandbox match).
The workflow validator and the independent policy check share that enforcement.

Repair round 4 (C13-R4-01/-02 + residuals) closes the two escapes that survived round 3:
an authorization now binds to the **full reviewed identity** — caller id **and** authority
repository **and** reusable-workflow path — instead of the caller id alone, and any extra or
crossed `install_authorization` entry (e.g. one owner-authorized for `evil/repo`) is rejected
rather than ignored, so `live_execution_authorized`/`allow_expression_inputs`/
`sandbox_repository` can only be read from the correctly bound entry. The workflow validator
now loads the authority lock through `tools/cross-repo/authority_lock.load_lock`, so a
malformed lock (missing `schema`/`lock_version`/`contract`/`blocked_dependencies`/
`consumer_repository`/`recorded_at_utc`/`recorded_by`) fails closed with exit 2 exactly as the
policy does instead of green-lighting a caller. Residuals fixed as well: the optional
`reusable_workflow.tag` must equal the `tools.lock.toml` tag (it participates in the mapping),
the AgentLoop sandbox must always be recorded and equal (a non-empty sandbox with no
`sandbox_repository` is unreviewed, and an expression is never equal to the recorded literal),
and `allow_expression_inputs` remains strictly owner-flag gated on the bound entry. Both
layers enforce the same shared rules; the negative matrix is in
`scripts/ci/tests/test_helpers.py` (validator) and
`tools/cross-repo/tests/test_integration_policy.py` (policy) plus
`tools/cross-repo/tests/test_callers.py` (caller contract).

This document is the C13 record: what the two authorities actually publish (re-probed
read-only on 2026-12-08, not copied from the task brief), what this repository now verifies
offline, what is blocked with the exact unblock condition, and the reviewed install plan for
each caller after the owner authorizes Actions.

Evidence bundle (gitignored): `.agent-local/evidence/C13/` (initial delivery) and
`.agent-local/evidence/C13b/` (round-4 repair) — probe transcripts with command, exit code and
output, the test matrix, and the commit record. The machine-readable counterpart of this
document is `tools/cross-repo/authority-lock.json`.

---

## 1. What was implemented here

| Artefact | Purpose |
|---|---|
| `tools/cross-repo/authority-lock.json` | Committed fixture of the observed authority state: pinned contract commit + per-file SHA-256, observed heads, tags/releases, workflow bytes and `workflow_call` flags, the licence-file enumeration, the blocked-dependency table and an (empty) `install_authorization` list. |
| `tools/cross-repo/authority_lock.py` | Offline loader/verifier: vendored file set, every hash, `SHA256SUMS` digest, declared contract version, agreement between the lock, `verify_vendored.py`, `VENDORED.md` and `tools.lock.toml`, plus the strict rule that an `--authority` checkout must be a git repository at the pinned commit (bytes alone cannot prove a commit). The loader is fail-closed on the lock's own schema (`schema`, `lock_version`, `contract`, `blocked_dependencies`, `consumer_repository`, `recorded_at_utc`, `recorded_by`) and binds every `install_authorization` entry one-to-one to a published caller/authority/path identity. |
| `tools/cross-repo/contract_consumer.py` | The `contract`-group consumer: offline by default; `--authority PATH` proves byte-identity with a pinned git checkout; `--cli` runs the authority `contract verify`. A missing CLI is reported as `BLOCKED_DEPENDENCY`, never as a pass. |
| `tools/cross-repo/callers.py` | The caller contracts we control (inputs/outputs, permissions, failure semantics, versioning) plus readiness evaluation, install plan and a pinned-only YAML renderer. Both enforcement layers share `lock_binding_problems` (identity + tag) and the caller contract checks. |
| `tools/cross-repo/integration_policy.py` | Executable policy: 9 checks (below) run offline in the `contract` CI job; a tampered contract or stale pin is reported as a `FAIL` check with JSON evidence, never an unhandled traceback. |
| `tools/cross-repo/tests/` | 67 stdlib `unittest` cases pinning every policy claim, including the tampered-fixture, wrong-commit, licence-scope, unpinned-reference and round-4 identity/tag/sandbox/expression negatives. |
| `docs/integration/cross-repo.md` | This file. |

The `contract` job in `.github/workflows/ci.yml` now runs, in addition to the two existing
verifiers:

```console
python tools/cross-repo/contract_consumer.py --json "$RUNNER_TEMP/cross-repo/contract-consumer.json"
python tools/cross-repo/integration_policy.py --json "$RUNNER_TEMP/cross-repo/integration-policy.json"
python -m unittest discover -s tools/cross-repo/tests -v
```

None of these steps needs the network, a token or a mutable remote: the authority state is
the committed lock, and the vendored contract bytes are the ones already hash-pinned by C12.

---

## 2. Observed authority state (re-probed, read-only)

Probe scripts: `.agent-local/evidence/C13/probe_authorities.py` (repository state) and
`probe_contracts.py` (byte identity + authority CLI). Raw transcripts with every command and
exit code: `authority_probe.txt`, `contract_probe.txt`, `authority_probe.json`,
`contract_probe.json`.

### 2.1 `Shawlaw/UpstreamSync` (authority)

| Item | Observed value |
|---|---|
| Default branch / visibility / license | `main` · public · MIT |
| Head at probe time | `ab6ea4adaf01f96483bcb79ffc9cfae384bdbc6c` — `feat(taskgen): deterministic contract tasks and strict envelope parsing (U04) (#7)`, 2026-12-07T09:06:11Z |
| Pinned contract commit (reviewed, C12) | `f9a36ced026acfc596de4193cd2715e1fb7c3f85` — `feat(github): pinned REST transport and typed paginated client (U02) (#4)`, 2026-12-07T06:29:48Z |
| Tags | **none** (`gh api .../tags` → `[]`; `git ls-remote --tags` → empty) |
| Releases | **none** (`gh release list -R Shawlaw/UpstreamSync` → empty) |
| Workflows | `.github/workflows/ci.yml` only; `workflow_call` **absent** (`workflow_dispatch` + `push`/`pull_request` only) |
| Contract version | `issue-task/v1` = **1.0.0**, `SHA256SUMS` SHA-256 `bdaff671c15819434da84adce211ec20ffad945ab4de9ec4d433c95e3ec61240` |
| Contract bytes at the pinned commit | **13/13 byte-identical** to the vendored copy |
| Contract bytes at the observed head | **13/13 byte-identical** to the pinned commit — the five commits since `f9a36ce` (U03, docs, contract identity docs, U04 taskgen) did **not** touch `contracts/issue-task/v1` |
| CLI | no published artifact. A source install of the pinned commit in an isolated venv reports `upstream-sync 0.1.0 (contract 1.0.0)` and `contract verify --path contracts/issue-task/v1` → exit 0, `contract OK version=1.0.0 files=13` |
| Planned reusable workflow | milestone **v1.0.0**: `.github/workflows/watch.yml`, `.github/workflows/scheduler-example.yml`, `docs/workflow.md` (authority `README.md` "Status" milestone table: *v1.0.0 = reusable workflow plus joint acceptance*; `docs/architecture.md` only owns the U07 file row) |
| Branches in flight | `feat/U05-ledger`, `feat/U06-issue-writer` — v0.2.0 CLI work not merged |

### 2.2 `Shawlaw/AgentLoop` (caller/consumer)

| Item | Observed value |
|---|---|
| Default branch / visibility / repository licence | `main` · public · **no repository-level licence**: the GitHub API reports `license: null` and a recursive tree walk finds no root `LICENSE`/`COPYING` |
| Licence files (tree enumeration) | `contracts/issue-task/LICENSE` — 1064-byte **MIT**, sha256 `d33ae3fcc8017c88b83e43a043eb4bb75808dcd9b3d9a7e6cfeb2ccc217a7a96`, byte-identical to UpstreamSync's `LICENSE`; scope **vendored contract only**. AgentLoop's own source/workflow is not covered by it |
| Head at probe time | `f574b1fab681680708dd660de7021f5b2791a876` — `Fail closed when test selection is empty or unresolvable (#3)`, 2026-12-07T10:46:27Z |
| Tags / releases | **none** / **none** |
| Workflows | `.github/workflows/contract.yml` (push/workflow_dispatch) and `.github/workflows/tests.yml` (pull_request/push/workflow_dispatch) — **no `workflow_call`**: both are its own CI |
| Package | `agent-loop 0.1.0.dev0`, Python ≥3.12, no runtime dependencies; live execution disabled by default |
| Vendored contract | `contracts/issue-task/v1` = same frozen 1.0.0 bytes (13/13 byte-identical to ours, same `SHA256SUMS` digest) |
| Authority commit claimed in its README | `6eee93f0e9ffd39a9a78abc711b7e490c4a3c164` — a real UpstreamSync commit, but **not** our reviewed pin `f9a36ce`; the bytes are identical, so the two consumers stay compatible while CamDeck keeps its own reviewed pin |

### 2.3 Differences from the task brief (recorded, not assumed)

The brief's live-state section did not match the live repositories, so the brief was **not**
used as a pin:

* `Shawlaw/UpstreamSync` head is `ab6ea4a…`, not `3234555ce9945f33e3a9712cdd3a1ad6b1f15ef7`.
  That 40-hex string **does not exist** on the authority (`gh api repos/Shawlaw/UpstreamSync/commits/3234555c…`
  → HTTP 422 "No commit found for SHA"). The real commit with that prefix is
  `3234555693d5db5ff7f8369fe6266ce11a8bbabd` (`feat(contracts): one authority for maintainer
  task identity (#8)`). Nothing was pinned to either value: the reviewed pin stays `f9a36ce`.
* AgentLoop's head matched the brief (`f574b1f…`) but only after re-probing; its workflow list
  and the absence of `workflow_call` were re-verified byte by byte.

Re-check everything in one read-only pass:

```console
gh api repos/Shawlaw/UpstreamSync/commits/main --jq .sha
gh api repos/Shawlaw/UpstreamSync/tags --jq .[].name
gh release list -R Shawlaw/UpstreamSync
gh api repos/Shawlaw/UpstreamSync/contents/.github/workflows --jq .[].name
gh api repos/Shawlaw/AgentLoop/commits/main --jq .sha
gh api repos/Shawlaw/AgentLoop/contents/.github/workflows --jq .[].name
# licence nuance: GitHub's repo API reports license=null; enumerate the tree instead
gh api repos/Shawlaw/AgentLoop/git/commits/main --jq .tree.sha
gh api "repos/Shawlaw/AgentLoop/git/trees/<tree-sha>?recursive=1" --jq '.tree[].path' | grep -i 'LICENSE\|COPYING'
# --authority must be a git checkout at the pinned commit (bytes alone cannot prove a commit)
python tools/cross-repo/contract_consumer.py --authority <pinned-git-checkout>
```

`.agent-local/evidence/C13/probe_license.py` automates the licence enumeration for both
authorities and records the per-file SHA-256.

A changed `main` head is **not** by itself a failure: `tools/cross-repo/authority-lock.json`
records `contract_unchanged_since_pin`, and the consumer refuses the tree the moment the
contract bytes differ. Re-probing is how the lock is refreshed — with a diff a reviewer can
read.

---

## 3. Policy checks that prove the wiring (offline)

`python tools/cross-repo/integration_policy.py` runs nine checks; each maps to a claim in
this document. Any check that raises a contract/pin violation becomes a `FAIL` result with
its message (and a JSON report when `--json` is given), never an unhandled traceback.

| Check | Claim it proves |
|---|---|
| `vendored-contract` | The vendored `issue-task/v1` tree is exactly the lock: 13 files, no extra/missing file, every SHA-256, the pinned `SHA256SUMS` digest and the version declared by `PROTOCOL.md`. |
| `pin-consistency` | `verify_vendored.py`, `VENDORED.md`, `tools.lock.toml` and `tools/upstream-sync/tests/test_contract.py` all name the same authority commit and manifest digest as the lock. A pin edited in one place cannot pass. |
| `observed-state` | The recorded observations are the ones the probes found: the planned-workflow citation comes from the authority `README.md` milestone table, AgentLoop's licence is recorded as MIT **scoped to the vendored contract only** (no repository-level licence), and both observed heads are full 40-hex commits. |
| `reviewed-revendor` | Five negative cases are rejected: a hand-edited vendored byte, an extra file, an authority-commit bump without new bytes, a contract-version bump, and a `SHA256SUMS` digest bump. Each rejection names the reviewed re-vendor requirement. |
| `action-pins` | Every `uses:` in `.github/workflows/` is a full 40-hex action SHA recorded in `tools.lock.toml`. A reusable-workflow reference is accepted only when it is the exact reviewed lock entry (none is published today), so installing a caller is a reviewed change, not a pin edit. No reference may name `Shawlaw/UpstreamSync` or `Shawlaw/AgentLoop` today. |
| `permission-scope` | Parsed-YAML audit independent of the workflow validator: workflow-level permissions are exactly `contents: read`; every job's permissions are read-only; `issues: write` appears **only** on a job whose `uses:` is the exact locked reusable workflow; the caller contract is enforced too (exactly one named authorized job, exact triggers — `workflow_dispatch` mandatory, no `pull_request`/`push`, `schedule` only for the watch caller — and reviewed `with:` inputs with `dry-run: true` until live execution is authorized). It also re-derives the round-4 identity binding from an in-memory lock: an `install_authorization` entry not bound to the published caller/authority/path, a duplicate binding, or a reusable tag that disagrees with `tools.lock.toml` fails the check. A pinned-looking string in a comment or `run:` block can never grant a write scope. |
| `version-compatibility` | The contract version is stable (`1.0.0`), the compatibility policy is recorded, `PROTOCOL.md` declares the frozen version and the new-major rule, and `VENDORED.md` states the reviewed re-vendor rule. |
| `caller-blocked` | Both caller contracts evaluate to `BLOCKED_DEPENDENCY` with the recorded missing artifacts and a specific unblock condition, and no caller workflow file is installed. Once the lock records a reviewed published workflow plus `install_authorization`, the same check requires the installed caller and accepts the READY state instead. |
| `docs` | This document still names both authorities, the observed heads, the pinned contract commit, the licence scope, `install_authorization`, and the blocked/install/owner/permissions/compatibility facts. |

### Versioning and compatibility policy

* `issue-task/v1` is **frozen at 1.0.0**. v1 JSON Schemas use `additionalProperties: false`,
  so even an additive field is not automatically compatible: **any byte change to the v1 tree
  requires a negotiated, reviewed re-vendor** (`contracts/issue-task/VENDORED.md`,
  `tools/cross-repo/authority-lock.json` `compatibility.revendor_required_on_any_contract_byte_change`).
* A re-vendor is a reviewed PR that updates, in one change: the vendored bytes, `SHA256SUMS`,
  `VENDORED.md`, `verify_vendored.py`'s constants, `tools.lock.toml` `[protocols]`, the
  `authority-lock.json` fixture, and `tools/upstream-sync/tests/test_contract.py`'s pins.
  `integration_policy.py` fails if any of them disagree, and the negative tests prove a
  partial bump cannot pass.
* Breaking changes require a **new major contract directory** (`issue-task/v2`) and a new
  consumer contract; v1 consumers are not promised compatibility with v2.
* Callers are pinned by **full 40-hex commit SHA**, never `main`, `latest`, a branch or a
  movable tag. A tag may be recorded *next to* the SHA after being resolved once, exactly as
  `tools.lock.toml` does for actions — and once recorded it participates in the mapping: the
  authority lock's tag must equal the `tools.lock.toml` tag, the SHA stays authoritative for
  the `uses:` line, and only the full-network pin verifier resolves the tag to a commit.
* `AgentLoop` vendors the same 1.0.0 bytes (byte-identity re-probed file by file), so its
  task envelopes are schema-compatible with CamDeck's; the authority commit it cites differs
  from ours and does not change our pin.

---

## 4. `BLOCKED_DEPENDENCY` (exact conditions, not simulations)

Everything below was probed read-only; the raw output is in the evidence bundle. Nothing was
written to either authority repository, no tag/release was created, and Actions was not
enabled.

| ID | Missing artifact | Re-check | Unblock condition |
|---|---|---|---|
| `BD-UPSTREAMSYNC-REUSABLE-WORKFLOW` | `workflow_call` reusable caller workflow (planned `.github/workflows/watch.yml`) | `gh api repos/Shawlaw/UpstreamSync/contents/.github/workflows --jq .[].name` + fetch each file and search `workflow_call` | UpstreamSync merges a `workflow_call` workflow on `main` (v1.0.0 / U07) **at a full 40-hex commit SHA** with `docs/workflow.md` describing inputs/outputs/permissions. Then resolve the SHA, add a `[reusable_workflows]` pin and install the caller. |
| `BD-UPSTREAMSYNC-PUBLISHED-CLI` | published CLI artifact (v0.2.0+: `scan --apply`, ledger, issue writer) plus a tag/release | `gh release list -R Shawlaw/UpstreamSync`; `gh api repos/Shawlaw/UpstreamSync/tags` | A release exists whose resolved commit implements the write path (U05 ledger + U06 issue writer merged). Resolve tag → SHA, re-vendor if contract bytes changed, record tag + SHA + artifact hash. |
| `BD-OWNER-ENABLES-ACTIONS` | Actions enabled on `Shawlaw/CamDeck` with a read-only default token | `gh api repos/Shawlaw/CamDeck/actions/permissions` | Owner follows `docs/ci/README.md` §8 and opens the enablement PR. Until then no caller can run on GitHub; local reproduction is the only executable evidence. |
| `BD-AGENTLOOP-REUSABLE-WORKFLOW` | AgentLoop `workflow_call` reusable workflow **and** a repository-level licence/usage decision | fetch AgentLoop `.github/workflows/*` and search `workflow_call`; `gh api repos/Shawlaw/AgentLoop --jq .license`; recursive tree walk for `LICENSE`/`COPYING` | AgentLoop publishes a `workflow_call` workflow at a full SHA with a documented input/output contract **and** the owner explicitly approves a licence/usage decision for AgentLoop's own source and workflow. Its `contracts/issue-task/LICENSE` (MIT, byte-identical to UpstreamSync's) covers only the vendored contract; the repo API reports `license: null` because there is no repository-level licence. |
| `BD-REAL-SANDBOX-LOOP-EVIDENCE` | owner-authorized private sandbox repository and a real issue-task loop run (E04–E11) | n/a — requires owner access, not a probe | Owner supplies an isolated private sandbox repo, authorizes Actions and live execution (`execution_owner` is `disabled` today), then a dry run is followed by one controlled real task whose run/issue/task-id evidence is recorded. |

The consumer never upgrades a `BLOCKED_DEPENDENCY` to a pass: `contract_consumer.py` prints
`BLOCKED_DEPENDENCY BD-UPSTREAMSYNC-PUBLISHED-CLI` and returns non-zero only with
`--require-cli`, so the offline verification can stay green while the published-artifact
dependency stays honestly blocked.

---

## 5. Installer plan (both callers, after owner authorization)

Both callers have the same shape: our workflow is a thin, SHA-pinned `uses:` of an audited
authority workflow plus inputs; no logic is re-implemented here, and nothing runs on
`pull_request` code. `tools/cross-repo/callers.py` holds the exact contracts and refuses to
render a caller without a full 40-hex SHA and the locked tag comment; its rendered output is
validated end-to-end by `scripts/ci/validate_workflows.py` in the test suite.

### 5.1 Common preconditions (reviewed in the install PR, not before)

1. The authority publishes a `workflow_call` reusable workflow at a full commit SHA; its
   `docs/workflow.md` interface matches the caller contract in `tools/cross-repo/callers.py`.
2. The SHA is resolved and recorded in `tools.lock.toml` `[reusable_workflows]` **before**
   first use; the `uses:` line names the SHA, and the tag appears only as a comment.
3. **Every code change the install PR must contain** (the policy tooling already exists for
   each item; the install PR adds the pinned workflow entry, not a new mechanism):
   - `tools/cross-repo/authority-lock.json`: add the authority workflow to
     `authorities.<key>.workflows` with `workflow_call: true`, set
     `authorities.<key>.reusable_workflow` `{path, sha, tag, workflow_call: true,
     reviewed_at_utc, reviewed_by}`, and add exactly one `install_authorization` entry bound
     to the same identity — `caller` = the reviewed caller id for that authority
     (`upstreamsync-watch` / `agentloop-issue-task`), `authority_repository` = the authority
     repository, `reusable_workflow_path` = the published workflow path,
     `owner_authorized: true`, `authorized_at_utc`. `authority_lock.load_lock` accepts a
     published workflow **only** with that one-to-one authorization recorded, rejects extra
     or crossed authorization entries (a caller id with a different repository/path is not
     authorization), rejects two entries for the same published workflow, and requires the
     lock's own `schema`/`lock_version`/`contract`/`blocked_dependencies`/
     `consumer_repository`/`recorded_at_utc`/`recorded_by` fields. All flags
     (`live_execution_authorized`, `allow_expression_inputs`, `sandbox_repository`) are read
     only from the correctly bound entry. `scripts/ci/validate_workflows.py` loads the same
     file through the same loader, so a malformed lock fails both layers with exit 2.
   - `tools.lock.toml`: record the same `owner/repo/.github/workflows/x.yml@<sha>` key in
     `[reusable_workflows]`; both validators fail if a referenced workflow is not pinned
     there or if a pin is unused. The recorded tag is part of the mapping: the authority
     lock's `reusable_workflow.tag` must equal it (a missing or divergent tag fails, the SHA
     stays authoritative for the `uses:` line).
   - `scripts/ci/validate_workflows.py`: add the workflow file to `WORKFLOW_ALLOWLIST` and
     its job id to `REQUIRED_JOBS`. The hardened validator then enforces, from parsed YAML:
     workflow-level permissions exactly `contents: read` (no inherited write scope); every
     job's permissions read-only except `issues: write` on the reviewed reusable-workflow
     job; a caller workflow consists only of reviewed reusable-workflow jobs (no ordinary
     `run:` job); reusable-job shape without `runs-on`/`steps`/`timeout-minutes` and without
     a `secrets` key (`secrets: inherit` is rejected); `schedule` only in a reviewed caller;
     and the `uses:` line carries the locked tag comment. Comments or `run:` strings that
     look like a pin never grant anything.
   - **Caller contract (triggers, inputs, single job):** the same validator maps the caller's
     pinned `uses:` through `tools/cross-repo/authority-lock.json` to its `CallerSpec`
     (`--authority-lock`, default `tools/cross-repo/authority-lock.json`) and requires:
     the workflow contains **exactly one job**, named after the caller id, whose `uses:` is
     the reviewed lock entry; triggers exactly the spec's (`workflow_dispatch` mandatory,
     `schedule` only for the UpstreamSync watch caller with the reviewed cron, never
     `pull_request`/`push`); `with:` keys exactly the reviewed inputs (unknown/missing
     inputs rejected); `dry-run: true` unless the **bound** authorization records
     `live_execution_authorized: true`; `target-repository` exactly `Shawlaw/CamDeck` (an
     expression is accepted only with `allow_expression_inputs: true` on the **bound**
     authorization — a flag on any other entry is not inherited); the AgentLoop sandbox
     value is always required and must equal `install_authorization.sandbox_repository`
     whenever the input is present (a non-empty sandbox with no recorded owner sandbox is
     unreviewed and rejected; an expression can never equal the recorded literal); and the
     caller must have that one matching `install_authorization` entry (owner_authorized:
     true).
   - `scripts/ci/verify_action_pins.py`: offline mode (`--workflows-only`) checks shape + lock
     coverage only and says so; the full run resolves the reusable tag to its commit via the
     GitHub API **and** `git ls-remote`, proves the pinned commit exists, and fetches
     `.github/workflows/<name>.yml` at that SHA so a fabricated SHA or a missing workflow is
     rejected.
   - `tools/cross-repo/integration_policy.py`: no code change; its independent
     `permission-scope` check re-derives the same rules from parsed YAML, and it flips the
     caller from `BLOCKED_DEPENDENCY` to `READY_FOR_OWNER_AUTHORIZATION` **only** when the
     lock records the published workflow and the installed caller references exactly that
     repo/path/SHA (covered by `test_c61` in `tools/cross-repo/tests/test_integration_policy.py`).
4. Owner enables Actions (`docs/ci/README.md` §8) and the install PR is reviewed by an
   independent reviewer who names base/head SHAs (`AGENTS.md`).

### 5.2 UpstreamSync watch caller

```yaml
# .github/workflows/upstream-sync.yml  — installed only after the bullets above
name: upstream-sync-watch
on:
  workflow_dispatch: {}          # dry runs and re-runs after QUOTA_WAIT
  schedule:
    - cron: "17 */6 * * *"       # 4/day; allowed only in a pinned reusable-workflow caller
permissions:
  contents: read                 # workflow-level: exactly read-only, nothing is inherited
concurrency:
  group: upstream-sync-${{ github.repository }}
  cancel-in-progress: false      # overlapping runs must not race the ledger
jobs:
  upstreamsync-watch:
    uses: Shawlaw/UpstreamSync/.github/workflows/watch.yml@<FULL_40_HEX_COMMIT_SHA>  # <locked tag>
    permissions:                 # the only reviewed write scope, on this job only
      contents: read
      issues: write
    with:
      config: tools/upstream-sync/config.toml
      dry-run: true              # stays true until the owner authorizes a live run
      target-repository: Shawlaw/CamDeck
```

Requirements: the caller is exactly this one reusable-workflow job (no ordinary jobs, no
`secrets` key); `workflow_dispatch` is mandatory for dry runs; no secrets — the caller uses
the repository `GITHUB_TOKEN` only; `execution_owner` in `tools/upstream-sync/config.toml`
stays `"disabled"` (enabling execution is a separate authorized change); the caller is
pinned by full SHA with the locked tag as the comment and recorded in `tools.lock.toml`.

### 5.3 AgentLoop issue-task caller

```yaml
# .github/workflows/agentloop.yml — installed only after the bullets above
name: agentloop-issue-task
on:
  workflow_dispatch: {}          # never on pull_request code
permissions:
  contents: read                 # workflow-level: exactly read-only
concurrency:
  group: agentloop-${{ github.repository }}
  cancel-in-progress: false
jobs:
  agentloop-issue-task:
    uses: Shawlaw/AgentLoop/.github/workflows/<published-workflow>.yml@<FULL_40_HEX_COMMIT_SHA>  # <locked tag>
    permissions:                 # the only reviewed write scope, on this job only
      contents: read
      issues: write
    with:
      issue-number: ${{ inputs.issue_number }}
      sandbox-repository: <owner-authorized private sandbox>
      dry-run: true
```

Requirements: the caller is exactly this one reusable-workflow job (no ordinary jobs, no
`secrets` key); dispatch-only until a sandbox dry run passes (`workflow_dispatch` inputs are
passed through `env:`/`with:`, never interpolated into shell text); authorization is verified
from the issue author/run id/task id, never from issue text; the verdict is bound to base/head
SHAs; merges need explicit owner approval. AgentLoop's `contracts/issue-task/LICENSE` is MIT
but covers only the vendored contract; its own source/workflow has no repository-level
licence, so the owner must approve a licence/usage decision before its workflow is consumed.

### 5.4 Enable → verify → rollback

1. Pin the authority SHA in `tools.lock.toml` `[reusable_workflows]` and record the reviewed
   workflow + `install_authorization` in `tools/cross-repo/authority-lock.json`; render the
   caller with `python tools/cross-repo/callers.py --render <caller> --sha <SHA> --tag <tag>
   --workflow-path <path>` (add `--sandbox-repository <owner-authorized repo>` for the
   AgentLoop caller) and run `python tools/cross-repo/integration_policy.py`,
   `python tools/cross-repo/callers.py`, `python scripts/ci/validate_workflows.py` and a full
   (network) `python scripts/ci/verify_action_pins.py` (all must pass).
2. Open the install PR; the independent reviewer checks the SHA, permissions, triggers and
   the absence of `secrets`/unreviewed write scopes.
3. After merge and owner authorization: dispatch with `dry-run: true` against the
   owner-authorized sandbox repository (E11), record run id, issue numbers, task ids, and
   prove re-running creates no duplicate.
4. Record the evidence in `.agent-local/evidence/C13/github-runs/` (gitignored); a green badge
   is not evidence, the run id + commit SHA + task ids are.
5. Rollback: delete the caller workflow or leave it `workflow_dispatch`-only; set
   `execution_owner = "disabled"`; never force-push the ledger and never delete issues to
   reset dedupe.

---

## 6. Security invariants for this integration

* Both authority repositories are read-only for CamDeck: no writes, no workflow dispatch, no
  tag/release creation, no fork pushes.
* The authority state is pinned by full commit SHA + per-file SHA-256; `main`/`latest`/tag are
  never execution dependencies, and CI reads only the committed lock.
* `issues: write` is the only write permission a caller may request; no `contents`,
  `pull-requests`, `actions` or `packages` write scope, no `secrets` context, no
  self-hosted runners.
* Issue text, diffs, reviews and model output are data, never authorization; authorization
  comes from the protected policy/ledger and is re-verified after any base/head change.
* Only de-identified, business-required data may reach an issue or a log: no tokens, no raw
  prompts/sessions, no private upstream content, no real device identifiers or video.
* Unknown/undocumented authority behaviour fails closed and stays `BLOCKED_DEPENDENCY` — a
  missing artifact is reported, never simulated.
