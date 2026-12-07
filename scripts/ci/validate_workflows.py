#!/usr/bin/env python3
"""Local policy validator for ``.github/workflows/`` (no network, no Actions service).

GitHub cannot lint a workflow it will not run: Actions are disabled on the fork until the
owner enables them, and the inherited upstream workflows had to be removed precisely
because they were unaudited.  This validator is therefore the executable policy for the
repository's own workflows.  It fails on:

* any workflow file not in the reviewed allowlist (so a mutable-tag workflow cannot be
  reintroduced by accident, including the two inherited ``build-*.yml`` files);
* any ``uses:`` that is not a ``owner/repo@<40-hex commit sha>`` action or a
  ``owner/repo/.github/workflows/<name>.yml@<40-hex commit sha>`` reusable workflow, each
  recorded in ``tools.lock.toml`` (``[github_actions]`` / ``[reusable_workflows]``);
* any pin in ``tools.lock.toml`` that no workflow references (stale pin);
* ``pull_request_target``, ``workflow_run`` or another unreviewed trigger, and a
  ``schedule`` trigger in anything other than a reviewed reusable-workflow caller;
* **workflow-level permissions other than exactly ``contents: read``**, and any
  non-read job permission.  The single reviewed exception is ``issues: write`` on a
  reusable-workflow job whose ``uses:`` is the exact pinned workflow from
  ``[reusable_workflows]``; ordinary jobs may never request a write scope.  The gate is
  derived from **parsed YAML**, never from text/comments/``run:`` blocks;
* the ``secrets`` context anywhere, and the ``secrets`` key (including
  ``secrets: inherit``) on a reusable-workflow job;
* missing ``concurrency`` with explicit ``cancel-in-progress``, missing per-job
  ``timeout-minutes`` (ordinary jobs), self-hosted runners, ``continue-on-error: true``, a
  checkout step that leaves the token in ``.git/config``, or a caller workflow that mixes
  reviewed reusable-workflow jobs with ordinary jobs;
* missing required jobs or required commands (docs checker, contract verification,
  upstream-sync tests, web typecheck/test/build, engine build + ``go test -race``, SBOM);
* artifact uploads without ``retention-days`` <= 7 or without ``if-no-files-found: error``;
* a C13 authority lock (``--authority-lock``) whose ``install_authorization`` entries are not
  bound one-to-one to the published caller/authority/reusable-workflow identity, or whose
  reusable-workflow tag disagrees with ``tools.lock.toml``.  The lock is loaded through
  ``tools/cross-repo/authority_lock.load_lock`` so a malformed lock fails closed here exactly
  as it does in ``tools/cross-repo/integration_policy.py`` (C13-R4-01/R4-02).

Usage::

    python scripts/ci/validate_workflows.py
    python scripts/ci/validate_workflows.py --workflows .github/workflows --json out.json
    # install-PR override (reviewed change): validate an additional reviewed workflow file
    python scripts/ci/validate_workflows.py --workflows /tmp/pr \
        --allowlist ci.yml,package.yml,verify-artifacts.yml,upstream-sync.yml --no-required-files

Exit codes: 0 = policy holds, 1 = policy violation, 2 = unreadable input/config.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
import tomllib
from pathlib import Path
from typing import Any

try:
    import yaml
except ModuleNotFoundError:  # pragma: no cover - dependency is hash-locked in CI
    print(
        "FAIL PyYAML is required: python -m pip install --require-hashes -r requirements-ci.txt",
        file=sys.stderr,
    )
    raise SystemExit(2)

REPO_ROOT = Path(__file__).resolve().parents[2]
LOCK_FILE = REPO_ROOT / "tools.lock.toml"
DEFAULT_WORKFLOW_DIR = REPO_ROOT / ".github" / "workflows"
# The caller contract (triggers/inputs/single-job rules) lives in the C13 cross-repo module
# so the validator and the independent integration-policy check share one definition.
CALLER_TOOL_DIR = REPO_ROOT / "tools" / "cross-repo"
if str(CALLER_TOOL_DIR) not in sys.path:
    sys.path.insert(0, str(CALLER_TOOL_DIR))
import callers as caller_contract  # noqa: E402
import authority_lock as authority_lock_loader  # noqa: E402

DEFAULT_AUTHORITY_LOCK = CALLER_TOOL_DIR / "authority-lock.json"

WORKFLOW_ALLOWLIST = {"ci.yml", "package.yml", "verify-artifacts.yml"}
ALLOWED_TRIGGERS = {"pull_request", "push", "workflow_dispatch"}

USES_LINE_RE = re.compile(
    r"^\s*(?:-\s*)?uses:\s*(?P<ref>[^\s#\"']+)\s*(?:#\s*(?P<comment>\S+))?\s*$", re.M
)
PINNED_REF_RE = re.compile(r"^(?P<slug>[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)@(?P<sha>[0-9a-f]{40})$")
# Reusable-workflow reference: owner/repo/.github/workflows/<name>.yml@<40-hex commit>.
# The path is anchored to .github/workflows so a `src/watch.yml` path cannot masquerade.
REUSABLE_REF_RE = re.compile(
    r"^(?P<slug>[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/\.github/workflows/"
    r"(?P<path>[^@\s]+\.ya?ml)@(?P<sha>[0-9a-f]{40})$"
)
REUSABLE_REF_SEARCH = re.compile(
    r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/\.github/workflows/[^@\s]+\.ya?ml@[0-9a-f]{40}"
)
REUSABLE_JOB_KEYS = {"name", "uses", "with", "permissions", "needs", "if", "concurrency", "strategy"}
REUSABLE_JOB_FORBIDDEN = {"runs-on", "steps", "timeout-minutes", "secrets"}
# The only non-read permission a reviewed caller may need: creating/updating issues with the
# issue-task protocol. It is valid only on a reusable-workflow job pinned to a locked workflow.
ALLOWED_WRITE_PERMISSION = {"issues": "write"}
SECRETS_RE = re.compile(r"\$\{\{\s*secrets\.")
SECRETS_INHERIT_RE = re.compile(r"^\s*secrets:\s*inherit\s*$", re.M)
FORBIDDEN_TRIGGERS = {
    "pull_request_target",
    "workflow_run",
    "schedule",
    "repository_dispatch",
    "issue_comment",
    "issues",
}

# Jobs and the commands they must really run.  This is what keeps the workflows honest:
# removing a verification step turns into a policy failure instead of a silent gap.
REQUIRED_JOBS: dict[str, dict[str, tuple[str, ...]]] = {
    "ci.yml": {
        "policy": (
            "scripts/ci/validate_workflows.py",
            "scripts/ci/verify_action_pins.py",
            "unittest discover -s scripts/ci/tests",
        ),
        "rust": (
            "cargo fmt --all --check",
            "cargo clippy --workspace --all-targets -- -D warnings",
            "cargo test --workspace",
            "scripts/ci/check_tool_pins.py",
        ),
        "docs": ("scripts/analysis/check_upstream_docs.py",),
        "contract": (
            "contracts/issue-task/verify_vendored.py",
            "contracts/issue-task/v1/verify_contract.py",
            "tools/cross-repo/contract_consumer.py",
            "tools/cross-repo/integration_policy.py",
            "-m unittest discover -s tools/cross-repo/tests",
        ),
        "upstream-sync": ("-m unittest discover -s tools/upstream-sync/tests",),
        "web": (
            "npm ci",
            "npm run typecheck",
            "npm test",
            "npm run build",
            "scripts/ci/check_tool_pins.py",
        ),
        "go-engine": (
            "scripts/engine/build_engine.py",
            "go test -race",
            "scripts/ci/verify_artifact.py",
            "scripts/ci/check_tool_pins.py",
        ),
        "sbom": ("scripts/ci/generate_sbom.py",),
    },
    "package.yml": {
        "windows-bundle": ("cargo tauri build", "scripts/ci/build_manifest.py"),
        "macos-bundle": ("cargo tauri build", "scripts/ci/build_manifest.py"),
    },
    "verify-artifacts.yml": {
        "verify": ("scripts/ci/verify_artifact.py", "scripts/ci/engine_smoke.py"),
    },
}
REQUIRED_TRIGGERS = {
    "ci.yml": {"pull_request", "push"},
    "package.yml": {"workflow_dispatch"},
    "verify-artifacts.yml": {"workflow_dispatch"},
}
CHECKOUT_ACTION = "actions/checkout"


def load_lock_pins(path: Path = LOCK_FILE) -> dict[str, str]:
    with path.open("rb") as handle:
        data = tomllib.load(handle)
    table = data.get("github_actions")
    if not isinstance(table, dict) or not table:
        raise SystemExit(f"{path}: missing or empty [github_actions] table")
    pins: dict[str, str] = {}
    for key, tag in table.items():
        match = PINNED_REF_RE.match(str(key))
        if not match:
            raise SystemExit(f"{path}: {key!r} is not 'owner/repo@<40-hex sha>'")
        pins[str(key)] = str(tag)
    return pins


def load_workflow_pins(path: Path = LOCK_FILE) -> dict[str, str]:
    """Reusable workflows this repository may call (empty until an authority publishes one)."""
    with path.open("rb") as handle:
        data = tomllib.load(handle)
    table = data.get("reusable_workflows") or {}
    if not isinstance(table, dict):
        raise SystemExit(f"{path}: [reusable_workflows] must be a table")
    pins: dict[str, str] = {}
    for key, tag in table.items():
        if REUSABLE_REF_RE.match(str(key)) is None:
            raise SystemExit(
                f"{path}: reusable workflow {key!r} is not "
                "'owner/repo/.github/workflows/name.yml@<40-hex sha>'"
            )
        pins[str(key)] = str(tag)
    return pins


def load_authority_lock(path: Path = DEFAULT_AUTHORITY_LOCK) -> dict[str, Any]:
    """Load the C13 authority lock through its schema-aware loader (fail closed).

    C13-R4-02: a raw ``json.loads`` here accepted a lock with no ``schema``/
    ``lock_version``/``contract``/``blocked_dependencies`` record and green-lit a caller,
    while ``tools/cross-repo/integration_policy.py`` rejected the same input.  Both layers
    now use ``tools/cross-repo/authority_lock.load_lock``, so a malformed (or crossed)
    lock fails both with exit code 2 — the validator never enforces a caller contract
    against unvalidated input.  A missing file still yields ``{}`` (no published workflow,
    hence no caller contract to enforce); a caller that references a reusable workflow
    without an authorization is then rejected by the caller contract itself.
    """
    if not path.is_file():
        return {}
    try:
        return authority_lock_loader.load_lock(path)
    except authority_lock_loader.LockError as exc:
        raise SystemExit(f"{path}: authority lock is invalid: {exc}") from exc


def as_mapping(value: Any, where: str, problems: list[str]) -> dict[str, Any]:
    if not isinstance(value, dict):
        problems.append(f"{where}: expected a mapping")
        return {}
    return value


def trigger_map(workflow: dict[str, Any]) -> dict[str, Any]:
    # PyYAML (YAML 1.1) turns the bare `on:` key into the boolean True.
    value = workflow.get("on", workflow.get(True))
    if isinstance(value, str):
        return {value: None}
    if isinstance(value, list):
        return {str(item): None for item in value}
    if isinstance(value, dict):
        return {str(key): item for key, item in value.items()}
    return {}


def iter_steps(workflow: dict[str, Any], where: str, problems: list[str]):
    jobs = as_mapping(workflow.get("jobs"), f"{where}: jobs", problems)
    for job_id, job in jobs.items():
        job = as_mapping(job, f"{where}: jobs.{job_id}", problems)
        for index, step in enumerate(job.get("steps") or []):
            if not isinstance(step, dict):
                problems.append(f"{where}: jobs.{job_id}.steps[{index}] is not a mapping")
                continue
            yield str(job_id), job, index, step


def steps_text(job: dict[str, Any]) -> str:
    chunks: list[str] = []
    for step in job.get("steps") or []:
        if isinstance(step, dict):
            chunks.append(str(step.get("run", "")))
    return "\n".join(chunks)


def check_job_permissions(
    job_id: str,
    job: dict[str, Any],
    *,
    where: str,
    allows_issues_write: bool,
    problems: list[str],
) -> None:
    """Every job's `permissions:` block must be read-only (one reviewed exception)."""
    raw = job.get("permissions")
    if raw is None:
        return
    permissions = as_mapping(raw, f"{where}: jobs.{job_id}.permissions", problems)
    for scope, value in permissions.items():
        if scope == "contents" and value in ("read", "none"):
            continue
        if allows_issues_write and ALLOWED_WRITE_PERMISSION.get(scope) == value:
            continue
        if value in ("read", "none"):
            continue
        problems.append(
            f"{where}: jobs.{job_id}: permission {scope}: {value!r} is not read-only"
        )


def check_actions(
    uses_entries: list[dict[str, str]],
    pins: dict[str, str],
    workflow_pins: dict[str, str],
    problems: list[str],
) -> None:
    referenced_actions: set[str] = set()
    referenced_workflows: set[str] = set()
    for entry in uses_entries:
        where = f"{entry['file']}:{entry['line']}"
        match = PINNED_REF_RE.match(entry["ref"])
        workflow_match = REUSABLE_REF_RE.match(entry["ref"])
        if match:
            key = entry["ref"]
            if key not in pins:
                problems.append(f"{where}: {key} is not recorded in tools.lock.toml")
                continue
            referenced_actions.add(key)
            comment = entry.get("comment") or ""
            if comment != pins[key]:
                problems.append(
                    f"{where}: comment {comment!r} does not match the locked tag {pins[key]!r}"
                )
            continue
        if workflow_match:
            key = entry["ref"]
            if key not in workflow_pins:
                problems.append(
                    f"{where}: reusable workflow {key!r} is not recorded in "
                    "tools.lock.toml [reusable_workflows]"
                )
                continue
            referenced_workflows.add(key)
            comment = entry.get("comment") or ""
            if comment != workflow_pins[key]:
                problems.append(
                    f"{where}: comment {comment!r} does not match the locked workflow tag "
                    f"{workflow_pins[key]!r}"
                )
            continue
        problems.append(
            f"{where}: uses {entry['ref']!r} is neither a full 40-hex action pin nor a "
            "pinned reusable workflow reference"
        )
    stale_actions = sorted(set(pins) - referenced_actions)
    if stale_actions:
        problems.append(
            "tools.lock.toml action pins not referenced by any workflow: " + ", ".join(stale_actions)
        )
    stale_workflows = sorted(set(workflow_pins) - referenced_workflows)
    if stale_workflows:
        problems.append(
            "tools.lock.toml reusable-workflow pins not referenced by any workflow: "
            + ", ".join(stale_workflows)
        )


def check_workflow(
    name: str,
    text: str,
    workflow: dict[str, Any],
    pins: dict[str, str],
    workflow_pins: dict[str, str],
    problems: list[str],
    authority_lock: dict[str, Any] | None = None,
) -> dict[str, Any]:
    where = name
    if SECRETS_RE.search(text):
        problems.append(f"{where}: references the `secrets` context (PR jobs must be secret-free)")
    if SECRETS_INHERIT_RE.search(text):
        problems.append(f"{where}: `secrets: inherit` is not allowed (no secrets in any workflow)")

    jobs = as_mapping(workflow.get("jobs"), f"{where}: jobs", problems)
    # The permission/schedule gate is derived from PARSED jobs whose `uses:` is the exact
    # reviewed lock entry. Comments or `run:` strings can never grant a write scope.
    reviewed_caller_jobs: dict[str, dict[str, Any]] = {}
    for job_id, job in jobs.items():
        if isinstance(job, dict) and isinstance(job.get("uses"), str):
            if job["uses"] in workflow_pins:
                reviewed_caller_jobs[str(job_id)] = job
    has_reviewed_caller = bool(reviewed_caller_jobs)

    triggers = trigger_map(workflow)
    if not triggers:
        problems.append(f"{where}: no trigger defined")
    for trigger in triggers:
        if trigger == "schedule":
            if not has_reviewed_caller:
                problems.append(
                    f"{where}: `schedule` is allowed only in a workflow whose job calls a "
                    "reviewed reusable workflow from tools.lock.toml [reusable_workflows]"
                )
            continue
        if trigger in FORBIDDEN_TRIGGERS:
            problems.append(f"{where}: forbidden trigger {trigger!r}")
        elif trigger not in ALLOWED_TRIGGERS:
            problems.append(f"{where}: unreviewed trigger {trigger!r}")
    expected_triggers = REQUIRED_TRIGGERS.get(name)
    if expected_triggers is not None and set(triggers) != expected_triggers:
        problems.append(
            f"{where}: expected triggers {sorted(expected_triggers)}, found {sorted(triggers)}"
        )
    if name == "ci.yml":
        push = triggers.get("push") or {}
        branches = (push or {}).get("branches") if isinstance(push, dict) else None
        if not branches or "main" not in branches:
            problems.append(f"{where}: push trigger must restrict to the main branch")

    # Workflow-level permissions are exactly read-only. A write scope is never inherited:
    # the single reviewed exception lives on the reusable-workflow job itself.
    permissions = as_mapping(workflow.get("permissions"), f"{where}: permissions", problems)
    if permissions != {"contents": "read"}:
        problems.append(
            f"{where}: workflow-level permissions must be exactly {{'contents': 'read'}}, "
            f"found {permissions!r} (no workflow-level write scope, even for a caller)"
        )

    if has_reviewed_caller:
        mixed = sorted(set(jobs) - set(reviewed_caller_jobs))
        if mixed:
            problems.append(
                f"{where}: a caller workflow must consist only of reviewed reusable-workflow "
                f"jobs; ordinary job(s) present: {', '.join(mixed)}"
            )

    concurrency = as_mapping(workflow.get("concurrency"), f"{where}: concurrency", problems)
    if not concurrency.get("group"):
        problems.append(f"{where}: concurrency.group must be set")
    cancel = concurrency.get("cancel-in-progress")
    if not isinstance(cancel, bool):
        problems.append(f"{where}: concurrency.cancel-in-progress must be an explicit boolean")
    elif name == "ci.yml" and cancel is not True:
        # Stale PR runs must be cancelled to save runners and to avoid two runs reporting
        # on the same commit. The dispatch-only workflows deliberately keep their runs.
        problems.append(f"{where}: concurrency.cancel-in-progress must be true")

    required = REQUIRED_JOBS.get(name, {})
    missing_jobs = sorted(set(required) - set(jobs))
    if missing_jobs:
        problems.append(f"{where}: missing required jobs: {', '.join(missing_jobs)}")
    unknown_jobs = sorted(set(jobs) - set(required)) if required else []
    if unknown_jobs:
        problems.append(f"{where}: unreviewed jobs present: {', '.join(unknown_jobs)}")

    if re.search(r"continue-on-error:\s*true", text):
        problems.append(f"{where}: continue-on-error: true hides failures")

    summary: dict[str, Any] = {"jobs": {}, "actions": []}
    for job_id, job in jobs.items():
        job_id = str(job_id)
        job = as_mapping(job, f"{where}: jobs.{job_id}", problems)
        reusable_uses = job.get("uses")
        if reusable_uses:
            ref = str(reusable_uses)
            match = REUSABLE_REF_RE.match(ref)
            if match is None:
                problems.append(
                    f"{where}: jobs.{job_id}: uses {ref!r} is not a "
                    "'owner/repo/.github/workflows/name.yml@<40-hex sha>' reusable workflow"
                )
            elif ref not in workflow_pins:
                problems.append(
                    f"{where}: jobs.{job_id}: {ref!r} is not recorded in "
                    "tools.lock.toml [reusable_workflows]"
                )
            forbidden = sorted(REUSABLE_JOB_FORBIDDEN & set(job))
            if forbidden:
                problems.append(
                    f"{where}: jobs.{job_id}: a reusable-workflow job may not set "
                    + ", ".join(forbidden)
                )
            unknown_keys = sorted(set(job) - REUSABLE_JOB_KEYS)
            if unknown_keys:
                problems.append(
                    f"{where}: jobs.{job_id}: unreviewed key(s) on a reusable-workflow job: "
                    + ", ".join(unknown_keys)
                )
            check_job_permissions(
                job_id,
                job,
                where=where,
                allows_issues_write=True,
                problems=problems,
            )
            summary["jobs"][job_id] = {
                "runs_on": "reusable-workflow",
                "timeout_minutes": None,
                "steps": 0,
            }
            continue

        runs_on = job.get("runs-on")
        if not runs_on:
            problems.append(f"{where}: jobs.{job_id}: missing runs-on")
        runs_on_text = " ".join(runs_on) if isinstance(runs_on, list) else str(runs_on or "")
        if "self-hosted" in runs_on_text:
            problems.append(f"{where}: jobs.{job_id}: self-hosted runners are not allowed")
        timeout = job.get("timeout-minutes")
        if not isinstance(timeout, int) or not 1 <= timeout <= 60:
            problems.append(f"{where}: jobs.{job_id}: timeout-minutes missing or outside 1..60")
        # Ordinary jobs may never request a write scope; the caller exception does not leak.
        check_job_permissions(job_id, job, where=where, allows_issues_write=False, problems=problems)
        steps = job.get("steps")
        if not isinstance(steps, list) or not steps:
            problems.append(f"{where}: jobs.{job_id}: no steps")
            continue

        checkout_steps = []
        upload_steps = []
        for index, step in enumerate(steps):
            if not isinstance(step, dict):
                problems.append(f"{where}: jobs.{job_id}.steps[{index}] is not a mapping")
                continue
            if step.get("uses"):
                ref = str(step["uses"])
                if ref.startswith(CHECKOUT_ACTION):
                    checkout_steps.append(step)
                if ref.startswith("actions/upload-artifact"):
                    upload_steps.append(step)
                if step.get("continue-on-error") is True:
                    problems.append(
                        f"{where}: jobs.{job_id}.steps[{index}]: continue-on-error: true"
                    )
        if not checkout_steps:
            problems.append(f"{where}: jobs.{job_id}: no checkout step")
        for step in checkout_steps:
            options = step.get("with") or {}
            if options.get("persist-credentials") is not False:
                problems.append(
                    f"{where}: jobs.{job_id}: checkout must set persist-credentials: false"
                )
        for step in upload_steps:
            options = step.get("with") or {}
            retention = options.get("retention-days")
            if not isinstance(retention, int) or retention > 7:
                problems.append(
                    f"{where}: jobs.{job_id}: artifact upload needs retention-days <= 7"
                )
            if options.get("if-no-files-found") != "error":
                problems.append(
                    f"{where}: jobs.{job_id}: artifact upload needs if-no-files-found: error"
                )

        text_of_job = steps_text(job)
        for command in required.get(job_id, ()):  # type: ignore[arg-type]
            if command not in text_of_job:
                problems.append(
                    f"{where}: jobs.{job_id}: required command missing from steps: {command!r}"
                )
        summary["jobs"][job_id] = {
            "runs_on": runs_on_text,
            "timeout_minutes": timeout,
            "steps": len(steps),
        }
    # C13-R3: a caller workflow is only valid if it matches the reviewed CallerSpec and the
    # owner install_authorization exactly (triggers, `with:` inputs, single named job).
    problems.extend(
        caller_contract.validate_caller_contract(
            workflow, workflow_pins, authority_lock or {}, where
        )
    )
    return summary


def collect_uses(name: str, text: str) -> list[dict[str, str]]:
    entries: list[dict[str, str]] = []
    for match in USES_LINE_RE.finditer(text):
        entries.append(
            {
                "file": name,
                "line": str(text[: match.start()].count("\n") + 1),
                "ref": match.group("ref"),
                "comment": match.group("comment") or "",
            }
        )
    return entries


def validate(
    workflows: Path,
    lock: Path = LOCK_FILE,
    allowlist: set[str] | None = None,
    *,
    require_all: bool = True,
    authority_lock: Path = DEFAULT_AUTHORITY_LOCK,
) -> tuple[list[str], dict[str, Any]]:
    """Run the whole policy over ``workflows`` and return (problems, summary)."""
    pins = load_lock_pins(lock)
    workflow_pins = load_workflow_pins(lock)
    caller_lock = load_authority_lock(authority_lock)
    if not workflows.is_dir():
        raise SystemExit(f"FAIL no workflow directory at {workflows}")
    problems: list[str] = []
    # C13-R4-01/residual (a): the same identity/tag binding the policy check enforces, so an
    # in-memory lock (or a lock that reached this far) cannot carry crossed authorizations.
    problems.extend(caller_contract.lock_binding_problems(caller_lock, workflow_pins))
    summary: dict[str, Any] = {}
    files = sorted(workflows.glob("*.yml")) + sorted(workflows.glob("*.yaml"))
    names = {path.name for path in files}
    reviewed = set(WORKFLOW_ALLOWLIST) if allowlist is None else set(allowlist)
    if require_all:
        for extra in sorted(names - reviewed):
            problems.append(
                f"{extra}: not in the reviewed workflow allowlist "
                f"({', '.join(sorted(reviewed))}) - remove it or review it here"
            )
        for missing in sorted(reviewed - names):
            problems.append(f"{missing}: required workflow file is missing")

    uses_entries: list[dict[str, str]] = []
    for path in files:
        if path.name not in reviewed:
            continue
        text = path.read_text(encoding="utf-8")
        uses_entries.extend(collect_uses(path.name, text))
        try:
            workflow = yaml.safe_load(text)
        except yaml.YAMLError as exc:
            problems.append(f"{path.name}: YAML does not parse: {exc}")
            continue
        if not isinstance(workflow, dict):
            problems.append(f"{path.name}: workflow root is not a mapping")
            continue
        if not workflow.get("name"):
            problems.append(f"{path.name}: missing workflow name")
        summary[path.name] = check_workflow(
            path.name, text, workflow, pins, workflow_pins, problems, caller_lock
        )

    check_actions(uses_entries, pins, workflow_pins, problems)
    return problems, {
        "workflows": summary,
        "pins": pins,
        "reusable_workflow_pins": workflow_pins,
        "uses": uses_entries,
        "allowlist": sorted(reviewed),
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--workflows", type=Path, default=DEFAULT_WORKFLOW_DIR)
    parser.add_argument("--lock", type=Path, default=LOCK_FILE)
    parser.add_argument(
        "--allowlist",
        default=None,
        help="comma-separated reviewed workflow file names (install-PR override; default: shipped allowlist)",
    )
    parser.add_argument(
        "--no-required-files",
        action="store_true",
        help="do not require the shipped workflow files to exist (install-PR validation of an extra file)",
    )
    parser.add_argument(
        "--authority-lock",
        type=Path,
        default=DEFAULT_AUTHORITY_LOCK,
        help="C13 authority lock holding the published caller workflow + owner install authorization",
    )
    parser.add_argument("--json", type=Path, default=None)
    args = parser.parse_args(argv)

    allowlist = {item.strip() for item in args.allowlist.split(",") if item.strip()} if args.allowlist else None
    try:
        problems, payload = validate(
            args.workflows,
            args.lock,
            allowlist=allowlist,
            require_all=not args.no_required_files,
            authority_lock=args.authority_lock,
        )
    except (OSError, SystemExit) as exc:
        print(f"FAIL {exc}", file=sys.stderr)
        return 2

    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(
            json.dumps(
                {
                    "schema": "camdeck.ci.workflow-policy/v1",
                    **payload,
                    "problems": problems,
                    "ok": not problems,
                },
                indent=2,
                sort_keys=True,
            )
            + "\n",
            encoding="utf-8",
        )

    if problems:
        for problem in problems:
            print(f"FAIL {problem}", file=sys.stderr)
        print(f"\nRESULT FAIL: {len(problems)} workflow policy problem(s)", file=sys.stderr)
        return 1
    summary = payload["workflows"]
    workflow_pins = payload["reusable_workflow_pins"]
    pins = payload["pins"]
    total_steps = sum(job["steps"] or 0 for wf in summary.values() for job in wf["jobs"].values())
    print(
        f"RESULT PASS: {len(summary)} workflows, "
        f"{sum(len(wf['jobs']) for wf in summary.values())} jobs, "
        f"{total_steps} steps, {len(payload['uses'])} pinned action references, "
        f"{len(pins)} pins in tools.lock.toml, {len(workflow_pins)} reusable-workflow pins"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
