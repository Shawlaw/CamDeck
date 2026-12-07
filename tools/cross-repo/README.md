# `cross-repo` — UpstreamSync contract consumer + AgentLoop caller contracts (C13)

Offline wiring between CamDeck Fork and its two sibling authorities:

| Authority | What it publishes today | What CamDeck consumes |
|---|---|---|
| [`Shawlaw/UpstreamSync`](https://github.com/Shawlaw/UpstreamSync) | the frozen `contracts/issue-task/v1` protocol (commit `f9a36ce`, no tags/releases, no `workflow_call`) | the vendored contract, verified byte for byte against a pinned authority lock; the authority CLI's `contract verify` where an installed CLI exists |
| [`Shawlaw/AgentLoop`](https://github.com/Shawlaw/AgentLoop) | its own CI only (`tests.yml`/`contract.yml`, no `workflow_call`) | the caller contract we will use once it publishes a reusable workflow — recorded and tested now |

Full status, observed SHAs and the installer plan:
[`docs/integration/cross-repo.md`](../../docs/integration/cross-repo.md). Both caller
workflows are **`BLOCKED_DEPENDENCY`**: no authority publishes a `workflow_call` workflow and
UpstreamSync publishes no tag/release, so nothing is installed and no schedule exists.

## Files

| File | Responsibility |
|---|---|
| `authority-lock.json` | Committed fixture of the observed authority state (pinned commit + per-file SHA-256, heads, tags, releases, workflow bytes, `workflow_call` flags, blocked-dependency table). CI reads only this, never the network. |
| `authority_lock.py` | Fail-closed loader + independent verifier: lock schema, the one-to-one `install_authorization` binding, vendored file set/hashes, `SHA256SUMS` digest, declared version, and agreement with `verify_vendored.py`, `VENDORED.md`, `tools.lock.toml`. |
| `contract_consumer.py` | CLI: offline verification by default; `--authority` pinned-checkout byte-identity; `--cli` authority `contract verify`; `--require-cli` makes a missing published CLI fatal. |
| `callers.py` | The caller contracts (inputs/outputs, permissions, failure semantics, versioning), readiness evaluation, install plan, and a renderer that refuses anything but a full 40-hex SHA. |
| `integration_policy.py` | 9 offline policy checks (see the integration doc) with `--json` evidence output. |
| `tests/` | 67 stdlib `unittest` cases, including the tampered-fixture, unpinned-reference and round-4 identity/tag/sandbox/expression negatives. |

## Usage

```console
# Consumer (offline; add --authority <pinned clone> and/or --cli <upstream-sync> for the
# byte-identity and authority-CLI checks):
python tools/cross-repo/contract_consumer.py \
  --authority .agent-local/build/C12/authority-UpstreamSync

# Policy + tests (what the `contract` CI job runs):
python tools/cross-repo/integration_policy.py --json .agent-local/evidence/C13/integration-policy.json
python -m unittest discover -s tools/cross-repo/tests -v

# Caller readiness + install plan:
python tools/cross-repo/callers.py --json .agent-local/evidence/C13/callers.json
```

## Rules this module enforces

* The authority commit and every contract byte are pinned; `main`/`latest`/tags are never
  execution dependencies.
* `--authority` must be a **git checkout at the pinned commit**; a byte-identical directory
  without history is refused, because bytes alone cannot prove which commit they came from.
* A bump needs a **reviewed re-vendor** (bytes + `SHA256SUMS` + `VENDORED.md` +
  `verify_vendored.py` + `tools.lock.toml` + this lock + tests, in one PR) — the negative
  tests prove a partial bump is rejected.
* No workflow may reference an unpinned action, and no authority reusable workflow may be
  referenced before the authority publishes one at a full commit SHA (a reviewed install, not
  a pin edit). The lock only accepts a published reusable workflow together with exactly one
  `install_authorization` entry bound to the full reviewed identity — caller id **and**
  authority repository **and** reusable-workflow path. Extra or crossed entries (e.g. an
  owner-authorized entry for another repository) are rejected, two entries for the same
  published workflow are rejected, and `live_execution_authorized` /
  `allow_expression_inputs` / `sandbox_repository` are only read from the bound entry. The
  loader also fails closed on the lock's own schema fields (`schema`, `lock_version`,
  `contract`, `blocked_dependencies`, `consumer_repository`, `recorded_at_utc`,
  `recorded_by`); `scripts/ci/validate_workflows.py` loads the lock through the same
  `authority_lock.load_lock`, so a malformed lock fails both layers.
* The reusable-workflow permission gate is derived from **parsed YAML**: workflow-level
  permissions are exactly `contents: read`, `issues: write` is allowed only on the reviewed
  reusable-workflow job, a caller contains no ordinary jobs, `secrets`/`secrets: inherit` is
  rejected, `schedule` is allowed only in a reviewed caller, and a pinned-looking string in a
  comment or `run:` block grants nothing. `integration_policy.py` runs this as an independent
  `permission-scope` check.
* A caller is tied to its reviewed `CallerSpec` and the bound `install_authorization`:
  exactly one job named after the caller, triggers exactly the spec's (`workflow_dispatch`
  mandatory, `schedule` only for the watch caller, never `pull_request`/`push`), and `with:`
  keys/values exactly the reviewed inputs (`dry-run: true` until
  `live_execution_authorized`, `target-repository: Shawlaw/CamDeck`, and the AgentLoop
  sandbox — which is always required and must equal the recorded
  `sandbox_repository`; an expression never satisfies it). `allow_expression_inputs` stays
  strictly owner-flag gated on the bound entry. `scripts/ci/validate_workflows.py` and the
  `permission-scope` policy check share this enforcement (`callers.caller_contract_problems`
  + `callers.lock_binding_problems`).
* Reusable-workflow pins are anchored to `owner/repo/.github/workflows/<name>.yml@<sha>`; the
  optional authority-lock tag participates in the mapping (it must equal the
  `tools.lock.toml` tag; the SHA remains authoritative). The offline pin check validates
  shape + lock coverage, while the full `verify_action_pins.py` run resolves the tag to its
  commit (API + `git ls-remote`) and proves the workflow exists at the pinned SHA.
* Licences are recorded as observed: AgentLoop ships an MIT `contracts/issue-task/LICENSE` for
  the vendored contract (byte-identical to UpstreamSync's) but has **no repository-level
  licence** for its own source/workflow — the blocker says so instead of claiming "no licence".
* A missing artifact is reported as `BLOCKED_DEPENDENCY` with its evidence; it is never
  simulated and never counted as a pass.
