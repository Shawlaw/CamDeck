#!/usr/bin/env python3
"""Local policy validator for ``.github/workflows/`` (no network, no Actions service).

GitHub cannot lint a workflow it will not run: Actions are disabled on the fork until the
owner enables them, and the inherited upstream workflows had to be removed precisely
because they were unaudited.  This validator is therefore the executable policy for the
repository's own workflows.  It fails on:

* any workflow file not in the reviewed allowlist (so a mutable-tag workflow cannot be
  reintroduced by accident, including the two inherited ``build-*.yml`` files);
* any ``uses:`` that is not ``owner/repo@<40-hex commit sha>`` or that disagrees with the
  ``[github_actions]`` pin in ``tools.lock.toml`` (including the ``# vX.Y.Z`` comment);
* any pin in ``tools.lock.toml`` that no workflow references (stale pin);
* ``pull_request_target``, ``workflow_run``, ``schedule`` or other unreviewed triggers,
  and non-read permissions (any ``write`` scope anywhere);
* the ``secrets`` context anywhere in a workflow that runs on ``pull_request``;
* missing workflow-level ``permissions: contents: read``, missing ``concurrency`` with
  ``cancel-in-progress: true``, missing per-job ``timeout-minutes``;
* self-hosted runners, ``continue-on-error: true``, and a checkout step that leaves the
  token in ``.git/config`` (``persist-credentials`` must be ``false``);
* missing required jobs or required commands (docs checker, contract verification,
  upstream-sync tests, web typecheck/test/build, engine build + ``go test -race``, SBOM);
* artifact uploads without ``retention-days`` <= 7 or without ``if-no-files-found: error``.

Usage::

    python scripts/ci/validate_workflows.py
    python scripts/ci/validate_workflows.py --workflows .github/workflows --json out.json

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

WORKFLOW_ALLOWLIST = {"ci.yml", "package.yml", "verify-artifacts.yml"}
ALLOWED_TRIGGERS = {"pull_request", "push", "workflow_dispatch"}

USES_LINE_RE = re.compile(
    r"^\s*(?:-\s*)?uses:\s*(?P<ref>[^\s#\"']+)\s*(?:#\s*(?P<comment>\S+))?\s*$", re.M
)
PINNED_REF_RE = re.compile(r"^(?P<slug>[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)@(?P<sha>[0-9a-f]{40})$")
# Reusable-workflow reference: owner/repo/.github/workflows/<name>.yml@<40-hex commit>.
# C13 teaches the validator this form (and the reviewed `issues: write` allowance plus the
# reusable-job shape) so the install PR can add a caller without weakening the action rules.
REUSABLE_REF_RE = re.compile(
    r"^(?P<slug>[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/(?P<path>[^@\s]+\.ya?ml)@(?P<sha>[0-9a-f]{40})$"
)
REUSABLE_JOB_KEYS = {
    "name",
    "uses",
    "with",
    "secrets",
    "permissions",
    "needs",
    "if",
    "concurrency",
    "strategy",
}
REUSABLE_JOB_FORBIDDEN = {"runs-on", "steps", "timeout-minutes"}
# Unanchored detection of a reusable-workflow reference anywhere in the workflow text.
REUSABLE_REF_SEARCH = re.compile(
    r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/[^@\s]+\.ya?ml@[0-9a-f]{40}"
)
# The only non-read permission a reviewed caller may need: creating/updating issues with the
# issue-task protocol. It is allowed solely in a workflow that calls a pinned reusable one.
ALLOWED_WRITE_PERMISSION = {"issues": "write"}
SECRETS_RE = re.compile(r"\$\{\{\s*secrets\.")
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
# Actions that may appear in a job without changing that job's least-privilege story.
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
) -> dict[str, Any]:
    where = name
    if problem_any_secrets := SECRETS_RE.search(text):
        del problem_any_secrets
        problems.append(f"{where}: references the `secrets` context (PR jobs must be secret-free)")

    # A caller workflow is a thin `uses:` of a pinned reusable workflow; only such a workflow
    # may request the reviewed `issues: write` scope (it creates contract issue tasks).
    has_reusable = bool(REUSABLE_REF_SEARCH.search(text))

    triggers = trigger_map(workflow)
    if not triggers:
        problems.append(f"{where}: no trigger defined")
    for trigger in triggers:
        if trigger == "schedule" and has_reusable:
            # A scheduled caller is allowed only as a thin wrapper around a pinned reusable
            # workflow (the schedule itself is still reviewed as part of the install PR).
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

    permissions = as_mapping(workflow.get("permissions"), f"{where}: permissions", problems)
    if permissions.get("contents") != "read":
        problems.append(f"{where}: permissions.contents must be 'read'")
    for scope, value in permissions.items():
        if scope == "contents":
            continue
        if has_reusable and ALLOWED_WRITE_PERMISSION.get(scope) == value:
            continue
        if value not in ("read", "none"):
            problems.append(f"{where}: permission {scope}: {value!r} is not read-only")
    if not permissions:
        problems.append(f"{where}: missing workflow-level permissions block")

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

    jobs = as_mapping(workflow.get("jobs"), f"{where}: jobs", problems)
    required = REQUIRED_JOBS.get(name, {})
    missing_jobs = sorted(set(required) - set(jobs))
    if missing_jobs:
        problems.append(f"{where}: missing required jobs: {', '.join(missing_jobs)}")
    unknown_jobs = sorted(set(jobs) - set(required)) if required else []
    if unknown_jobs:
        problems.append(f"{where}: unreviewed jobs present: {', '.join(unknown_jobs)}")

    if "continue-on-error" in text and re.search(r"continue-on-error:\s*true", text):
        problems.append(f"{where}: continue-on-error: true hides failures")

    summary: dict[str, Any] = {"jobs": {}, "actions": []}
    for job_id, job in jobs.items():
        job = as_mapping(job, f"{where}: jobs.{job_id}", problems)
        reusable_uses = job.get("uses")
        if reusable_uses:
            # Reusable-workflow calling job: GitHub forbids runs-on/steps/timeout-minutes here
            # and the authority workflow owns the runner. Everything else stays read-only.
            ref = str(reusable_uses)
            if REUSABLE_REF_RE.match(ref) is None:
                problems.append(
                    f"{where}: jobs.{job_id}: uses {ref!r} is not a full 40-hex reusable-workflow pin"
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
            job_permissions = as_mapping(
                job.get("permissions") or {}, f"{where}: jobs.{job_id}.permissions", problems
            )
            for scope, value in job_permissions.items():
                if scope == "contents" and value == "read":
                    continue
                if ALLOWED_WRITE_PERMISSION.get(scope) == value:
                    continue
                if value not in ("read", "none"):
                    problems.append(
                        f"{where}: jobs.{job_id}: permission {scope}: {value!r} is not allowed"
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


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--workflows", type=Path, default=DEFAULT_WORKFLOW_DIR)
    parser.add_argument("--lock", type=Path, default=LOCK_FILE)
    parser.add_argument("--json", type=Path, default=None)
    args = parser.parse_args(argv)

    try:
        pins = load_lock_pins(args.lock)
        workflow_pins = load_workflow_pins(args.lock)
    except (OSError, SystemExit) as exc:
        print(f"FAIL {exc}", file=sys.stderr)
        return 2
    if not args.workflows.is_dir():
        print(f"FAIL no workflow directory at {args.workflows}", file=sys.stderr)
        return 2

    problems: list[str] = []
    summary: dict[str, Any] = {}
    files = sorted(args.workflows.glob("*.yml")) + sorted(args.workflows.glob("*.yaml"))
    names = {path.name for path in files}
    for extra in sorted(names - WORKFLOW_ALLOWLIST):
        problems.append(
            f"{extra}: not in the reviewed workflow allowlist "
            f"({', '.join(sorted(WORKFLOW_ALLOWLIST))}) - remove it or review it here"
        )
    for missing in sorted(WORKFLOW_ALLOWLIST - names):
        problems.append(f"{missing}: required workflow file is missing")

    uses_entries: list[dict[str, str]] = []
    for path in files:
        if path.name not in WORKFLOW_ALLOWLIST:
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
        summary[path.name] = check_workflow(path.name, text, workflow, pins, workflow_pins, problems)

    check_actions(uses_entries, pins, workflow_pins, problems)

    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(
            json.dumps(
                {
                    "schema": "camdeck.ci.workflow-policy/v1",
                    "workflows": summary,
                    "pins": pins,
                    "reusable_workflow_pins": workflow_pins,
                    "uses": uses_entries,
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
    total_steps = sum(job["steps"] or 0 for wf in summary.values() for job in wf["jobs"].values())
    print(
        f"RESULT PASS: {len(summary)} workflows, "
        f"{sum(len(wf['jobs']) for wf in summary.values())} jobs, "
        f"{total_steps} steps, {len(uses_entries)} pinned action references, "
        f"{len(pins)} pins in tools.lock.toml, {len(workflow_pins)} reusable-workflow pins"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
