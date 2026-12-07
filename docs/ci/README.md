# CI, packaging and artifact verification (CamDeck Fork)

Status: **workflows are written, locally validated, and NOT enabled.** GitHub Actions on
`Shawlaw/CamDeck` is disabled at the repository level (`gh api
repos/Shawlaw/CamDeck/actions/permissions` → `{"enabled":false,"sha_pinning_required":false}`,
checked 2026-12-07). This document is the enablement plan plus the evidence that the
commands in the workflows are the commands that were actually run locally.

Nothing here pushes, tags, publishes or signs anything. Until the owner follows
[Enable Actions](#8-enable-actions-owner-step), any statement about a GitHub-side run is
**BLOCKED**, not "verified".

---

## 1. What was removed and why

The fork inherited two upstream workflows. They were **unaudited for this fork and are
removed in this PR** (`.github/workflows/build-docker.yml`,
`.github/workflows/build-macos.yml`):

| Inherited workflow | Audit finding | Verdict |
|---|---|---|
| `build-docker.yml` ("Build & Publish NAS Docker Image") | Every action is a **mutable major tag** (`actions/checkout@v4`, `docker/setup-qemu-action@v3`, `docker/setup-buildx-action@v3`, `docker/build-push-action@v6`, `docker/login-action@v3`); holds `packages: write` and logs in to `ghcr.io` with `GITHUB_TOKEN`; publishes `:latest` on every `v*` tag; uses `cache-to: type=gha,mode=max`; runs a container smoke test with a plaintext `CAMDECK_PASSWORD` env value; no `concurrency`; builds the upstream Python/Docker stack, not the fork's Rust/Tauri product. | Removed |
| `build-macos.yml` ("Build macOS ARM64 DMG") | **Mutable tags** (`actions/checkout@v4`, `actions/setup-go@v5`, `actions/upload-artifact@v4`); declares `permissions: contents: write` and calls `gh release upload --clobber` + rewrites `SHA256SUMS.txt` on a release, i.e. **publishes releases from CI without explicit owner authorization** (violates `AGENTS.md` "Releases are tag-driven and require explicit owner authorization; until then artifacts are drafts only"); builds the upstream PySide6/mpv app, not the fork's Tauri app; no `concurrency`. | Removed |

Both files were upstream artifacts whose actions, release side effects and product
identity do not match this fork. Replacing them (rather than editing them) is the
smallest reviewable change: the new workflows are reviewed from scratch, every action is
SHA-pinned, and no job can publish anything.

Two upstream-docs citations pointed at the removed files
(`docs/upstream/unconfirmed.md` U6/U20). They were updated in the same PR to name the
upstream repository and to record that the workflow no longer exists in this fork, so the
documentation stays true instead of citing deleted paths.

The inherited files are **deleted, not disabled**: leaving a mutable-tag workflow in the
tree would be re-enabled the moment Actions is enabled. `scripts/ci/validate_workflows.py`
now fails if any workflow outside the reviewed allowlist (`ci.yml`, `package.yml`,
`verify-artifacts.yml`) appears.

---

## 2. Workflows at a glance

All three files share the same policy: **workflow-level** permissions are exactly
`contents: read` (the only non-read scope anywhere is the verifier's `actions: read`, and it
is job-scoped in `verify-artifacts.yml`), SHA-pinned actions, `timeout-minutes` on every
ordinary job, no `secrets` context anywhere (`secrets: inherit` is rejected too),
no `pull_request_target`, no self-hosted runners, no `continue-on-error`, and an exact
tool-version assertion in every tool job. A reusable-workflow caller may put `issues: write`
only on its reviewed reusable-workflow job; the validator derives that from parsed YAML, so a
pinned-looking comment or `run:` string grants nothing.

### `ci.yml` — pull_request + push to main

| Job | Runner | Timeout | Commands |
|---|---|---|---|
| `policy` | ubuntu-latest | 10 | `check_tool_pins.py --tool python`, `validate_workflows.py`, `verify_action_pins.py --workflows-only`, `unittest discover -s scripts/ci/tests`, hash-locked pip install |
| `rust` (matrix) | ubuntu-latest, windows-latest | 40 | `check_tool_pins.py --tool rust`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`; Windows-only step runs the `camdeck-security` suite (Credential Manager backend) |
| `docs` | ubuntu-latest | 10 | `python scripts/analysis/check_upstream_docs.py` |
| `contract` | ubuntu-latest | 10 | `contracts/issue-task/verify_vendored.py` **and** `contracts/issue-task/v1/verify_contract.py` (two independent implementations), `tools/cross-repo/contract_consumer.py` (C13 offline authority lock), `tools/cross-repo/integration_policy.py`, and the `tools/cross-repo/tests` suite |
| `upstream-sync` | ubuntu-latest | 20 | `python -m unittest discover -s tools/upstream-sync/tests -v` |
| `web` | ubuntu-latest | 20 | `check_tool_pins.py --tool node`, `npm ci`, `npm run typecheck` (`vue-tsc --noEmit`), `npm test` (vitest), `npm run build` |
| `go-engine` | ubuntu-latest | 40 | `check_tool_pins.py --tool go`, layered `scripts/engine/build_engine.py --target linux/amd64`, second independent build + byte-identical comparison, `go test -race -count=1 ./internal/... ./pkg/...`, SHA-256 manifest, artifact upload |
| `sbom` (`needs: go-engine`) | ubuntu-latest | 20 | `scripts/ci/generate_sbom.py` (CycloneDX 1.6) + `--verify`, manifest, artifact upload |

`web` deliberately does **not** run `npm run build:flag16`: that script exists only to
produce dev evidence for a UI experiment and is not a shipping configuration.

### `package.yml` — `workflow_dispatch` only

| Job | Runner | Timeout | Output |
|---|---|---|---|
| `windows-bundle` | windows-latest | 60 | web build, generated icon, pinned `tauri-cli 2.13.0` (`cargo install --locked`), `cargo tauri build` → NSIS + MSI, `SHA256SUMS`, `BUILD-INFO.txt` |
| `macos-bundle` | macos-latest | 60 | web build, generated icon, pinned `tauri-cli`, `cargo tauri build --bundles dmg` → DMG, `SHA256SUMS`, `BUILD-INFO.txt` |

Phase-1 packaging is **unsigned and unreleased**: no `contents: write`, no `gh release`,
no tag creation, no artifact attestation. Every bundle directory carries a `BUILD-INFO.txt`
that states `UNSIGNED`, and the artifacts are retained for 7 days only. Signing and
release publishing are a separate, owner-authorized change (section 9).

### `verify-artifacts.yml` — `workflow_dispatch` only

Inputs: `artifact` (default `engine-linux-amd64`), `run_id` (the producing run),
`kind` (`engine-binary` or `bundle`). Steps:

1. fresh checkout on a fresh runner (independent of the build job);
2. `gh run download <run_id> -n <artifact>` using the read-only `github.token`;
3. `scripts/ci/verify_artifact.py` — every file must be listed in `SHA256SUMS`, every
   manifest entry must exist, every hash must match, **extra files are rejected**, path
   traversal is rejected, and a file-count ceiling guards against a surprise payload;
4. for `engine-binary`: `scripts/ci/engine_smoke.py` starts the binary and probes it
   (section 6) before exiting;
5. the unsigned/un-attested status of the artifact is printed.

Note on the brief's "query `/api/streams`" smoke test: the minimised engine (C10) **removed**
`/api/streams`; the smoke test therefore asserts the stronger, current contract — the
signed loopback control API answers with a valid server proof, and `/api/streams` is
**404 (fail-closed)** rather than 200. A 200 there would be a security regression, so the
assertion is written that way.

---

## 3. Failure modes deliberately avoided

| Failure mode | How this repository avoids it |
|---|---|
| Mutable action tags (`uses: actions/checkout@v4`) | Every `uses:` must be `owner/repo@<40-hex>`; `validate_workflows.py` and `verify_action_pins.py` both fail otherwise, and the verifier re-resolves the tag upstream. |
| `pull_request_target` / `workflow_run` privilege escalation (pwn-request) | Forbidden triggers; the validator rejects them. PR code only ever runs with a read-only token and no secrets. |
| Secrets exposed to fork PRs | No `secrets.*` context exists in any workflow (validator rule); jobs install from lockfiles, not from authenticated registries. |
| Write tokens on PR jobs | Workflow permissions are exactly `contents: read`; a release scope would live only in a separate, environment-protected release workflow (section 9). |
| A caller workflow drifting from its reviewed contract (write token on `pull_request`, wrong event, unexpected input, second job) | The validator maps the pinned `uses:` to the C13 `CallerSpec` + the `install_authorization` entry bound to the full identity (caller id + authority repository + reusable-workflow path; extra/crossed entries are rejected and flags are only read from the bound entry): exactly one named authorized job, exact triggers (`workflow_dispatch` mandatory, `schedule` only for the watch caller, never `pull_request`/`push`), exact `with:` inputs (`dry-run: true` until live execution is authorized), and the same audit again in the independent `permission-scope` policy check. The authority lock is loaded through the shared fail-closed loader, so a malformed lock fails both layers. |
| CI publishing releases without authorization | `package.yml` has no `contents: write`, no `gh release`, no tag creation; release publishing is a separate owner-authorized change. |
| Unsigned artifacts described as signed | `BUILD-INFO.txt` states `UNSIGNED`; the verifier warns for bundles; the SBOM records `camdeck:unsigned=true`; no attestation is claimed. |
| Artifact poisoning / swapped uploads | `verify-artifacts.yml` is a separate workflow, fresh checkout, downloads from the producing run, requires the SHA-256 manifest to cover **exactly** the files present, rejects extra files and path traversal. |
| Floating installers | `npm ci` against committed `package-lock.json`, `pip --require-hashes`, `cargo install --locked`, exact Node/Go/Rust pins, and `check_tool_pins.py` assertions in every tool job. |
| Cache poisoning | pip caches are hash-verified, npm caches are keyed by the committed lockfile, Rust/Go caches are not used, and PR caches cannot write the main-branch cache. |
| Silent failures | No `continue-on-error`; the validator asserts the required commands are present in each job; artifacts use `if-no-files-found: error`. |
| Shell injection from workflow inputs | Event inputs are passed through `env:` and referenced as shell variables in `run:` blocks rather than interpolated into the script text. |
| Green run on the wrong commit | Every job checks out `github.event.pull_request.head.sha` (or the dispatched ref), `persist-credentials: false`, and prints `git rev-parse HEAD` so the log names the tested commit. |
| Self-hosted runner exposure | `runs-on` must be a GitHub-hosted label; the validator rejects `self-hosted`. |
| A pin that can never match (e.g. `node = "24"` vs `node --version` = `24.23.0`) | Tool pins are exact `x.y.z` for node/go/rust and compared for equality; `scripts/ci/tests` contains a regression test that a major-only pin must fail (review finding C11-R01). |

---

## 4. Action pin table (independently verified)

Every `uses:` is a full 40-hex commit SHA of the action's own repository. The tag recorded
next to each SHA is what the SHA was verified against on **2026-12-07**, using three
independent checks per action:

```console
# 1. GitHub API: does the tag resolve to the pinned commit?
gh api repos/<owner>/<repo>/git/ref/tags/<tag> --jq '.object.type + " " + .object.sha'
# 2. Independent transport: what does the remote ref advertise?
git ls-remote https://github.com/<owner>/<repo> refs/tags/<tag> 'refs/tags/<tag>^{}'
# 3. Does the pinned commit exist in that repository?
gh api repos/<owner>/<repo>/commits/<sha> --jq .sha
```

All of it is automated (and re-runnable) by `scripts/ci/verify_action_pins.py`, which
also fails if a workflow references an action that is not in `tools.lock.toml` or if the
`# vX.Y.Z` comment disagrees with the locked tag:

```console
python scripts/ci/verify_action_pins.py
RESULT PASS: 6 action pins independently verified against their tags
```

`--workflows-only` is the offline mode used in the `policy` job: it checks pin shape and
lock coverage only and says so in its output. The full run additionally resolves reusable
workflow pins: it resolves the tag to its commit (API + `git ls-remote`), proves the commit
exists, and fetches `.github/workflows/<name>.yml` at the pinned SHA, so a fabricated SHA or
a missing workflow fails instead of passing offline.

| Action | Tag | Pinned commit SHA | Verification result (2026-12-07) |
|---|---|---|---|
| `actions/checkout` | `v7.0.1` | `3d3c42e5aac5ba805825da76410c181273ba90b1` | API ref `commit 3d3c42e5…`, `git ls-remote` `3d3c42e5…`, commit exists |
| `actions/setup-python` | `v7.1.0` | `6d4fd22b20465ccc0f7354476588e8df7c9ca0e0` | API ref `commit 6d4fd22b…`, `git ls-remote` `6d4fd22b…`, commit exists |
| `actions/setup-go` | `v7.1.0` | `d8cbb8045d7f43706b9177cceb36c1f91a6644d5` | API ref `commit d8cbb804…`, `git ls-remote` `d8cbb804…`, commit exists |
| `actions/setup-node` | `v7.2.0` | `8fccf151e3ba8038c300f83b40c8fd1e94f9c5ce` | API ref `commit 8fccf151…`, `git ls-remote` `8fccf151…`, commit exists |
| `actions/upload-artifact` | `v7.0.2` | `cf430e030ddbb5b0abf93d22962f4752f3646cd9` | API ref `commit cf430e03…`, `git ls-remote` `cf430e03…`, commit exists |
| `actions/download-artifact` | `v8.0.2` | `9000827ccba6bdab643e8b6fd33ac0654aef8333` | API ref `commit 9000827c…`, `git ls-remote` `9000827c…`, commit exists |

Evidence record: `.agent-local/evidence/C11/action-pins.json` (gitignored local evidence;
regenerate with `--json <path>`). A pin counts as verified only when **both** transports
answer and the commit exists; if the local network to `github.com` degrades, the script
retries three times and then reports a transport failure — it never downgrades a failed
check to a pass.

Raw verification transcript for one action (the others are identical in shape):

```console
$ gh api repos/actions/checkout/git/ref/tags/v7.0.1 --jq '.object.type + " " + .object.sha'
commit 3d3c42e5aac5ba805825da76410c181273ba90b1
$ git ls-remote https://github.com/actions/checkout refs/tags/v7.0.1
3d3c42e5aac5ba805825da76410c181273ba90b1	refs/tags/v7.0.1
$ gh api repos/actions/checkout/commits/3d3c42e5aac5ba805825da76410c181273ba90b1 --jq .sha
3d3c42e5aac5ba805825da76410c181273ba90b1
```

### Why these versions

* Only **first-party `actions/*`** actions are used. There is no third-party action, no
  Docker action and no `./` composite action in the tree, so the repository's action
  allowlist can be set to "GitHub-owned only" (section 8).
* The majors above are the current stable lines. Candidate pins offered during review
  (`actions/checkout@v4.3.1 = 34e114876b0b11c390a56381ad16ebd13914f8d5`,
  `actions/setup-python@v6.2.0 = a309ff8b426b58ec0e2a45f0f869d46889d02405`) were resolved
  the same way and **do** match those tags — they were superseded, not wrong: `checkout`
  v4/v5/v6 are older majors (v6 changed credential persistence, v7 blocks fork checkouts
  under `pull_request_target`/`workflow_run`, which this repository never uses) and
  `setup-python` v7 removed the unused `pip-install` input and migrated to ESM. Using the
  newest verified patch keeps the runtime current (Node 24 LTS) while every pin stays
  explicit and re-verifiable.
* `tools.lock.toml` `[github_actions]` is the single source of truth; the workflows, the
  lock and the verifier are updated in the same PR that bumps a pin.

### Runtime pins (`tools.lock.toml` `[ci]`)

| Tool | CI pin | Comparison | Local toolcache pin | Why the difference |
|---|---|---|---|---|
| Python | `3.14` | minor-line prefix (`3.14.x`) | `3.14.3` | `setup-python` chooses the patch level, so a prefix match is the sound comparison |
| Node.js | `24.23.0` | **exact** | `25.8.1` | CI uses the current Node 24 LTS patch; the local helper needs `-NodePath`/`NODE_DIR` pointing at a 24.23.0 build (see section 7) |
| Go | `1.27.4` | **exact** | `1.27.4` | identical |
| Rust | `1.95.0` | **exact** | `1.95.0` | identical, also enforced by `rust-toolchain.toml` |

The node/go/rust pins are exact `x.y.z` values and `check_tool_pins.py` compares them for
**equality**: a major-only pin such as `node = "24"` can never equal `node --version`
(`24.23.0`) and would have made the web job red by construction (review finding
C11-R01). `scripts/ci/tests/test_helpers.py` locks that behaviour in: a `"24"` pin must
fail, `24.23.0` must pass.

Each tool job runs `scripts/ci/check_tool_pins.py --tool <name>`, so a runner image change
or an action default that silently installs another version fails the job instead of
producing a green run on an unpinned toolchain. The pin checker's own logic is tested in
the same pipeline (`policy` job) rather than trusted.

Python packages are hash-locked in `requirements-ci.txt` and installed with
`pip install --require-hashes`: `jsonschema 4.26.0` (contract + upstream-sync tests) and
`PyYAML 6.0.4` (the workflow policy validator), plus their pinned transitive
dependencies. Everything else in CI is stdlib-only by design.

---

## 5. Cache strategy

| Ecosystem | Cache | Key | Rationale |
|---|---|---|---|
| npm | `actions/setup-node` built-in `cache: npm` | `apps/web/package-lock.json` hash | Fast `npm ci`; the lockfile is committed, so a cache entry cannot change what is installed. Fork PRs can read caches but cannot write the main-branch cache. |
| pip | `actions/setup-python` built-in `cache: pip` | `requirements-ci.txt` hash | Cache is an optimization only: every wheel is hash-verified against `requirements-ci.txt`, so a poisoned cache entry fails the install. |
| Cargo | **none** | — | A cached `target/` can serve stale artifacts and hides whether a clean build works; the Rust job is the correctness gate, not a speed record. |
| Go | **none** | — | The engine is built in a materialised clone at a pinned commit, so there is no repository-level `go.sum` cache key; upstream module downloads happen inside the build. |
| Secrets | never cached | — | No job has a secret to cache. |

---

## 6. Artifact, SBOM and unsigned-build policy

* Every uploaded artifact directory contains a `SHA256SUMS` manifest written by
  `scripts/ci/build_manifest.py` (GNU coreutils format, sorted, POSIX paths) and is
  verified by `scripts/ci/verify_artifact.py` **before** upload.
* `verify-artifacts.yml` re-verifies an artifact on a fresh runner in a different
  workflow: manifest completeness, exact file set (no extra files), every hash.
* Retention is `retention-days: 7` on every upload; `if-no-files-found: error` so a silent
  empty artifact cannot pass.
* SBOM: `scripts/ci/generate_sbom.py` emits CycloneDX **1.6** JSON from the committed
  lockfiles (`Cargo.lock`, `apps/web/package-lock.json`, `requirements-ci.txt`), the
  engine's `go.sum` (from the same materialised tree that produced the binary), and the
  pinned GitHub Actions in `tools.lock.toml`. It is fully determined by its two inputs —
  the commit SHA and the timestamp:

  ```console
  $ python scripts/ci/generate_sbom.py --output sbom/cdx.json \
      --commit 2552d587770aac84dead82445080c9aca555da16 \
      --source-date-epoch 1796652490 --go-sum <engine>/go.sum
  wrote sbom/cdx.json (434 components, sha256 a3bb8c63be7a8f0d9e61e589408481cccfb79237583906d2da0cf14b2b26aec5,
                        serial urn:uuid:71de6959-66b9-5768-993d-167c38810e31)
  # second run with the same arguments: identical payload hash and serial
  # (on-disk file SHA-256 on Windows, where write_text emits CRLF: 369d6ba5…)
  ```

  Components are sorted by `bom-ref`, the serial number is a UUIDv5 over the content, and
  the output is fully determined by the two literal arguments above (`--commit` and
  `--source-date-epoch`) plus the committed lockfiles/go.sum, so the values are
  reproducible on any machine. A different commit or commit time produces a different
  serial by design, so the SBOM of the final repair head has a different serial than the
  reviewed-base example above — quote the command with its arguments rather than the bare
  hash, and the reproduction is exact. No third-party SBOM action and no network are
  involved.
* **Unsigned is disclosed, never claimed otherwise.** Binaries and installers carry no
  code signature. Windows bundles have no Authenticode/MSI signature, the macOS DMG has no
  Developer ID signature and is not notarized, and **no GitHub artifact attestation is
  produced** because the attestation action would be a new unpinned action (and cannot run
  while Actions is disabled). `BUILD-INFO.txt` in every artifact says so; the verifier
  prints a warning for bundle artifacts. SHA-256 verification proves integrity of the
  transfer, not authorship.
* The engine job proves reproducibility rather than asserting it: two independent
  `build_engine.py` runs from the pinned commit must produce byte-identical binaries, and
  the job fails otherwise.

---

## 7. Local reproduction and results

Local reproduction is the only executable evidence available while Actions is disabled.
Two helpers mirror the jobs, including the tool-pin assertions:

```console
# Windows (the pin checks need the exact CI tool versions)
pwsh scripts/ci/local_ci.ps1 -Python .agent-local\venv-ci\Scripts\python.exe `
  -NodePath .agent-local\toolcache\node\node-v24.23.0-win-x64

# same, using an existing pinned go2rtc clone when the local network cannot clone GitHub
pwsh scripts/ci/local_ci.ps1 -SkipRust -EngineClone <pinned-clone> -NodePath <node-24>

# Linux/macOS
NODE_DIR=/opt/node-v24.23.0 bash scripts/ci/local_ci.sh
```

Both run the same commands as the workflows (including `check_tool_pins.py` for
python/rust/node/go and the `scripts/ci/tests` suite) and print one line per step with its
exit code. Point the helpers at the pinned tools with `-Python`, `-NodePath` and
`-GoPath` (PowerShell) or `PYTHON`, `NODE_DIR` and `GO` (bash); the pin checks resolve the
tools through `PATH`, so the helpers prepend those directories themselves.
`-SkipToolPins` / `--skip-tool-pins` exists only for a machine that cannot install the
pinned versions; it is printed as skipped, never as a pass. `validate_workflows.py` needs
PyYAML from the hash-locked `requirements-ci.txt`
(`pip install --require-hashes -r requirements-ci.txt`), otherwise it exits 2. Results recorded
on 2026-12-07 in worktree `task/c11-ci` at head
`813de55db3e0c09f12100f8228014a4bd8ca080a` (the results table below includes the
repair-round rows, so it cannot be reproduced at the earlier `2552d58`):

| Job | Command | Exit | Note |
|---|---|---|---|
| `policy` | `check_tool_pins.py --tool python` | 0 | `expected 3.14, found 3.14` |
| `policy` | `python scripts/ci/validate_workflows.py` | 0 | `RESULT PASS: 3 workflows, 11 jobs, 83 steps, 28 pinned action references, 6 pins in tools.lock.toml, 0 reusable-workflow pins` |
| `policy` | `python scripts/ci/verify_action_pins.py --workflows-only` | 0 | lock ↔ workflow consistency (offline) |
| `policy` | `python scripts/ci/verify_action_pins.py` | 0 | `RESULT PASS: 6 action pins independently verified against their tags` |
| `policy` | `python -m unittest discover -s scripts/ci/tests` | 0 | 28 tests, `OK` (includes the C11-R01 pin-comparison regression and the C13 caller-contract/permission-gate tests) |
| `rust` | `check_tool_pins.py --tool rust` | 0 | `expected 1.95.0, found 1.95.0` |
| `rust` | `cargo fmt --all --check` | 0 | green since the integrator commit (see history note) |
| `rust` | `cargo clippy --workspace --all-targets -- -D warnings` | 0 | green since the integrator commit (checks were **not** loosened) |
| `rust` | `cargo test --workspace` | 0 | 22 test binaries, 0 failed (the former flaky test is fixed — see section 7) |
| `docs` | `python scripts/analysis/check_upstream_docs.py` | 0 | `RESULT PASS — 512 check(s) passed` (one citation removed with the two deleted workflows) |
| `contract` | `python contracts/issue-task/verify_vendored.py` | 0 | 13 files, `SHA256SUMS` pinned digest, byte-identical to task-pack copy |
| `contract` | `python contracts/issue-task/v1/verify_contract.py` | 0 | `contract hashes, fixtures and task_id OK` |
| `contract` | `python tools/cross-repo/contract_consumer.py` | 0 | `RESULT PASS: vendored contract matches the pinned authority lock`; the authority CLI reports `BLOCKED_DEPENDENCY` where no published CLI exists (C13) |
| `contract` | `python tools/cross-repo/integration_policy.py` | 0 | `RESULT PASS: 9 cross-repo integration policy checks` |
| `contract` | `python -m unittest discover -s tools/cross-repo/tests` | 0 | 55 tests, `OK` (C13) |
| `upstream-sync` | `python -m unittest discover -s tools/upstream-sync/tests` | 0 | 109 tests, `OK` |
| `web` | `check_tool_pins.py --tool node` | 0 | `expected 24.23.0, found 24.23.0` |
| `web` | `npm ci` / `npm run typecheck` / `npm test` / `npm run build` | 0 | typecheck clean, 82 tests passed, `vite build` produced `dist/` |
| `go-engine` | `check_tool_pins.py --tool go` | 0 | `expected 1.27.4, found 1.27.4` |
| `go-engine` | `python scripts/engine/build_engine.py --target linux/amd64 …` | 0 | pinned layers applied; linux/amd64 `sha256=a37ed5f1…`, `size=13623456`; windows/amd64 `sha256=1e9bc42f…`, `size=13965312` (identical to the C10 builds) |
| `go-engine` | `python scripts/ci/engine_smoke.py --binary …` | 0 | engine started; 401 / 200+proof / 404 / 401 / 500 / 403 exactly as asserted |
| `go-engine` | `python scripts/ci/build_manifest.py` + `verify_artifact.py` | 0 | files hashed and re-verified |
| `sbom` | `python scripts/ci/generate_sbom.py … && --verify` | 0 | 434 components; deterministic (section 6) |

The full runs finished with `21 step(s) run, 0 failed` (SBOM skipped via `-SkipSbom`) and
`22 step(s) run, 0 failed` (including the SBOM); one earlier run hit the known flaky test
below.

**Static workflow lint (independent of the policy validator):** `actionlint` v1.7.12 was
downloaded from its release page, its SHA-256 was checked against the published
`actionlint_1.7.12_checksums.txt`
(`6e7241b51e6817ea6a047693d8e6fed13b31819c9a0dd6c5a726e1592d22f6e9`, match), and it was
run over all three workflows:

```console
$ actionlint -no-color .github/workflows/ci.yml .github/workflows/package.yml .github/workflows/verify-artifacts.yml
$ echo $?
0          # no findings
```

The custom validator remains necessary because it encodes this repository's policy (pin
table, allowed triggers, required jobs/commands), which a generic linter cannot know.

**Local network limitation (not a CI failure):** `build_engine.py` without `--clone`
clones `https://github.com/AlexxIT/go2rtc.git`; from this machine that clone is reset
mid-transfer (`curl 56 Recv failure / curl 28`), so the *fresh-clone* path is BLOCKED
locally. The same command with `--clone <pinned clone>` (which still verifies the pinned
base commit and every patch hash) passes, and the materialised tree it produces is what
was smoke-tested and hashed. GitHub-hosted runners have reliable egress, so `ci.yml`
keeps the fresh-clone behaviour (it is the stronger property: the build does not depend on
a local cache).

### History: the C00 skeleton's fmt/clippy failures (fixed upstream of this PR)

At the original C11 head `4976dc8`, `cargo fmt --all --check` exited 1
(`crates/core/src/layout.rs:205`) and `cargo clippy --workspace --all-targets -- -D
warnings` exited 101 (`crates/core/src/layout.rs:113`, `clippy::collapsible_if`). Both
were pre-existing C00 skeleton defects; this PR reported them instead of weakening the
checks. They were fixed by the integrator commit `2552d58` ("fix(core): make fmt/clippy
green"), and at `2552d58` both commands exit 0 with the **unchanged** `-D warnings` and
`--all-targets` flags. The history is kept here so the green state is not mistaken for
"the checks were relaxed".

### Former flake: fixed deterministically at `813de55`

While validating this CI, repeated runs exposed a pre-existing ~5 % flake (5/100 runs) in
`crates/security/src/token.rs::tests::tampering_is_rejected`:

```text
assertion `left == right` failed
  left: Malformed
 right: InvalidMac
```

Root cause: the test flipped the **last** base64url character of a 32-byte MAC. 256 bits
encode to 43 characters, so the last character carries non-canonical trailing bits; when it
was `A`, flipping it to `B` changed only those bits, the strict decoder rejected the
encoding as `Malformed`, and the `assert_eq!(…, InvalidMac)` failed. The token was
**rejected** in both paths, so it was a test defect, not an authentication bypass.

Fixed by the integrator commit `813de55` ("test(security): make tampering_is_rejected
deterministic"): the `InvalidMac` case now flips a character in the middle of the MAC, and a
separate assertion requires the non-canonical trailing-character encoding to be rejected
(`Malformed | InvalidMac`). The fix **strengthens** the test — it was not solved with
retries and no checker was relaxed. Evidence: 60/60 consecutive runs of the single test
pass, `cargo test --workspace` is green, and `cargo fmt`/`clippy -D warnings` stay green.

### What is BLOCKED here

| Blocked item | Why |
|---|---|
| Any GitHub-side run of `ci.yml`, `package.yml`, `verify-artifacts.yml` | Actions is disabled on the fork by design; the owner must enable it (section 8). |
| `windows-bundle` / `macos-bundle` build validation | Actions is disabled, and no Windows/macOS runner or signing material is available locally; the Tauri CLI invocation and bundler output are unproven until the first owner-dispatched run. See known gaps in section 10. |
| Artifact attestations (`gh attestation verify`) | No attestation is produced while Actions is disabled; adding an attestation action requires a new verified pin and `id-token: write`, which is a release-phase decision (section 9). |
| Cross-repo reusable-workflow callers (C13) | `Shawlaw/UpstreamSync` publishes no tags/releases and no `workflow_call` reusable workflow; `Shawlaw/AgentLoop` publishes only its own `tests.yml`/`contract.yml` (`f574b1f`), no reusable workflow. C13 stays `BLOCKED_DEPENDENCY` until those repos publish pinned, reusable workflows; this PR does not depend on either. |
| GitHub-hosted macOS/Windows engine binaries | The engine job builds and tests linux/amd64 only (the C10 target); cross-platform engine builds belong to the platform packaging phase. |

---

## 8. Enable Actions (owner step)

Actions must stay **disabled** until the owner reviews and merges this PR. The exact
steps, in order:

```console
# 0. Preconditions
#    - the PR is merged to main and the three workflow files are on the default branch
#    - a recent local reproduction is green (section 7)
gh auth status

# 1. Enable Actions with the default token read-only
gh api -X PUT repos/Shawlaw/CamDeck/actions/permissions -F enabled=true
gh api -X PUT repos/Shawlaw/CamDeck/actions/permissions/workflow \
  -f default_workflow_permissions=read -F can_approve_pull_request_reviews=false

# 2. Restrict actions to GitHub-owned only (this repo uses only actions/*)
gh api -X PUT repos/Shawlaw/CamDeck/actions/permissions -F enabled=true -f allowed_actions=selected
gh api -X PUT repos/Shawlaw/CamDeck/actions/permissions/selected-actions \
  -F github_owned_allowed=true -F verified_allowed=false

# 3. Confirm the state before pushing anything else
gh api repos/Shawlaw/CamDeck/actions/permissions
gh api repos/Shawlaw/CamDeck/actions/permissions/workflow
```

(`-F` sends a JSON boolean/typed field; `-f` would send the string `"true"` and the
repository-permissions endpoint expects a boolean.)

Then:

4. **Branch protection for `main`** (or a ruleset): require the `ci` checks and forbid
   force-pushes/deletions. Required contexts (job names, exactly as shown in the UI):
   `workflow policy (SHA pins, permissions, no secrets)`, `rust (ubuntu-latest)`,
   `rust (windows-latest)`, `docs citations`, `vendored issue-task contract`,
   `upstream-sync tool tests`, `web (typecheck, vitest, build)`,
   `engine build + race tests (linux/amd64)`, `CycloneDX SBOM`.
5. **Open a trivial follow-up PR** to prove the pipeline runs on the exact head commit:
   confirm every job ran, `git rev-parse HEAD` in each job log equals
   `github.event.pull_request.head.sha`, and no job is skipped.
6. **Record the evidence**: save run ids/URLs and the `gh run view --log` output under
   `.agent-local/evidence/C11/github-runs/` (gitignored). A green badge is not evidence;
   the run id and commit SHA are.
7. **Dispatch the optional workflows once** to prove they work, then delete their runs if
   empty:
   ```console
   gh workflow run package.yml
   gh run list --workflow package.yml --limit 1
   gh workflow run verify-artifacts.yml -f artifact=engine-linux-amd64 -f run_id=<ci-run-id>
   ```
8. Keep `AGENTS.md` rule in force: no auto-merge, releases only with explicit owner
   authorization. Enabling Actions does **not** authorize publishing anything.

To disable again: `gh api -X PUT repos/Shawlaw/CamDeck/actions/permissions -F enabled=false`.

---

## 9. Publishing a release later (C15 steps)

Nothing in this PR can publish. When the owner authorizes a release, the change is a
**separate reviewed PR** that adds `.github/workflows/release.yml` plus signing, and it
must satisfy:

1. **Version and content freeze** — bump `workspace.package.version`, `apps/web`
   `package.json`, `apps/desktop/src-tauri/Cargo.toml` + `tauri.conf.json` version,
   `THIRD_PARTY_NOTICES.txt` and the `tools.lock.toml` pins in one reviewed PR
   (independent reviewer names base/head SHAs, per `AGENTS.md`).
2. **Signing material** — Windows Authenticode (EV/OV certificate + RFC 3161 timestamp
   server) and macOS Developer ID + notarization (`notarytool`). Secrets live in a
   protected GitHub **Environment** (`release`) with required reviewers, never in the
   repository; no secret is referenced by any `pull_request` job.
3. **New pins** — every new action (`actions/attest-build-provenance`, any signing action)
   is resolved, verified and recorded in `tools.lock.toml` **before** first use; the
   verifier and the validator must still pass.
4. **Workflow shape** — `on: push: tags: ["v*"]` (plus `workflow_dispatch` with a tag
   input), `permissions: {contents: write, id-token: write, attestations: write}` scoped to
   the release job only, `environment: release`, `concurrency` without
   `cancel-in-progress`, `timeout-minutes` everywhere, `fetch-depth: 0`, checkout of the
   **tag object** (verify the tag's commit equals the reviewed SHA).
5. **Draft first** — `gh release create <tag> --draft --verify-tag`, attach installers,
   `SHA256SUMS`, the CycloneDX SBOM and a `provenance.json`; never `--clobber` a
   published asset; publish only after the owner's manual verification.
6. **Verification before publishing** (recorded in the release issue):
   ```console
   sha256sum -c SHA256SUMS.txt             # in a clean directory
   gh attestation verify <file> --repo Shawlaw/CamDeck
   signtool verify /pa /all <installer>.exe   # Windows
   codesign --verify --deep --strict --verbose=2 "CamDeck Fork.app" && spctl -a -vv ...
   ```
   plus a smoke test of the installed app on a clean VM with synthetic media only.
7. **Never** rewrite a tag, force-push or re-sign an existing release; a bad release gets a
   new version.

---

## 10. Known gaps and follow-ups

* ~~`token::tests::tampering_is_rejected` is flaky (~5 %)~~ — resolved at `813de55`
  deterministically (middle-MAC mutation plus an explicit non-canonical-encoding case); see
  section 7. No retry policy was added.
* `package.yml` has never run: the `tauri-cli 2.13.0` invocation, NSIS/MSI output and the
  macOS DMG step (which needs an `.icns`; only `icon.ico` is generated today) are unproven
  until the first owner-dispatched run. Fix the macOS icon in the packaging task rather
  than weakening the job.
* `cargo install tauri-cli --locked` compiles from crates.io; a future improvement is a
  prebuilt CLI download with a `tools.lock.toml` SHA-256 pin (like the Go toolchain pin).
* Artifact attestations and signing are deferred to the release phase (section 9).
* `tools.lock.toml` `[ci]` and `requirements-ci.txt` must be updated together whenever a
  version moves; the pin-check job and the hash lock make a silent drift fail loudly. The
  local `[toolchains]` node pin (`25.8.1`) intentionally differs from the CI pin
  (`24.23.0`): local reproduction of the web job needs `-NodePath`/`NODE_DIR`, and the
  helper prints the pin check result instead of silently using the local Node.
* C13 (caller integration with UpstreamSync/AgentLoop reusable workflows) is implemented as
  far as the authorities allow: the offline contract consumer, the caller contracts and the
  cross-repo policy tests now run in the `contract` job
  (`tools/cross-repo/`, [`docs/integration/cross-repo.md`](../integration/cross-repo.md)).
  Installing either caller remains `BLOCKED_DEPENDENCY`: neither sibling repository
  publishes a pinned `workflow_call` reusable workflow, and UpstreamSync publishes no
  tag/release. This CI does not depend on them.
