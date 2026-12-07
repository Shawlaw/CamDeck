#!/usr/bin/env python3
"""Executable cross-repo integration policy for CamDeck Fork (C13).

Runs offline.  Every check corresponds to a claim the cross-repo wiring makes, so a policy
drift becomes a red job instead of a review miss:

``vendored-contract``     the vendored ``issue-task/v1`` tree still equals the pinned lock
                          (file set, every SHA-256, ``SHA256SUMS`` digest, declared version);
``pin-consistency``       the pin recorded in ``verify_vendored.py``, ``VENDORED.md``,
                          ``tools.lock.toml`` and ``tools/upstream-sync/tests`` agrees with
                          the lock — one authority commit, one manifest digest;
``observed-state``        the recorded observations (licence scope, planned-workflow source)
                          are the ones the probes found;
``reviewed-revendor``     a bumped authority commit / changed contract byte / added file /
                          changed version is *rejected* and demands a reviewed re-vendor;
``action-pins``           no workflow references an unpinned action; no workflow references
                          an authority reusable workflow (none is published yet — that is
                          exactly ``BLOCKED_DEPENDENCY``);
``permission-scope``      parsed-YAML audit: workflow-level permissions exactly
                          ``contents: read``, every job read-only, ``issues: write`` only on
                          the reviewed reusable-workflow job (comments/``run:`` text cannot
                          grant a write scope);
``version-compatibility`` the frozen contract version is stable and the compatibility policy
                          is recorded (v1 is strict: any byte change needs a re-vendor);
``caller-blocked``        both caller contracts are honestly ``BLOCKED_DEPENDENCY`` with
                          evidence and an exact unblock condition, and nothing is installed;
``docs``                  ``docs/integration/cross-repo.md`` records the observed state,
                          the blocked conditions and the install plan.

Usage::

    python tools/cross-repo/integration_policy.py
    python tools/cross-repo/integration_policy.py --json evidence.json

Exit codes: ``0`` all checks pass, ``1`` a policy violation, ``2`` the lock is unreadable.
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
import sys
import tempfile
from pathlib import Path
from typing import Any

TOOL_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOL_DIR.parents[1]
if str(TOOL_DIR) not in sys.path:
    sys.path.insert(0, str(TOOL_DIR))

import authority_lock  # noqa: E402
import callers  # noqa: E402

try:  # PyYAML is hash-locked in requirements-ci.txt and installed in the contract job
    import yaml
except ModuleNotFoundError:  # pragma: no cover - CI installs it
    yaml = None  # type: ignore[assignment]

SCHEMA = "camdeck.cross-repo.integration-policy/v1"
WORKFLOW_DIR = REPO_ROOT / ".github" / "workflows"
TOOLS_LOCK = REPO_ROOT / "tools.lock.toml"
DOC = REPO_ROOT / "docs" / "integration" / "cross-repo.md"
UPSTREAM_SYNC_TESTS = REPO_ROOT / "tools" / "upstream-sync" / "tests" / "test_contract.py"

USES_RE = re.compile(
    r"^\s*(?:-\s*)?uses:\s*[\"']?(?P<uses>[^\s\"'#]+)[\"']?\s*(?:#.*)?$", re.M
)
ACTION_REF_RE = re.compile(r"^(?P<slug>[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)@(?P<sha>[0-9a-f]{40})$")
# Anchored to .github/workflows: a `src/watch.yml` path must not pass as a reusable workflow.
WORKFLOW_REF_RE = re.compile(
    r"^(?P<slug>[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/\.github/workflows/"
    r"(?P<path>[^@\s]+\.ya?ml)@(?P<sha>[0-9a-f]{40})$"
)
HEX40 = re.compile(r"^[0-9a-f]{40}$")
AUTHORITY_SLUGS = {"Shawlaw/UpstreamSync", "Shawlaw/AgentLoop"}


class CheckFailure(Exception):
    """One policy check failed; the message is the review finding."""


def load_tools_lock_pins() -> dict[str, str]:
    import tomllib

    with TOOLS_LOCK.open("rb") as handle:
        data = tomllib.load(handle)
    table = data.get("github_actions")
    if not isinstance(table, dict) or not table:
        raise CheckFailure(f"{TOOLS_LOCK}: missing [github_actions] pins")
    return {str(key): str(value) for key, value in table.items()}


# --------------------------------------------------------------------------- checks
def check_vendored(lock: dict[str, Any], contract_dir: Path | None = None) -> dict[str, Any]:
    try:
        report = authority_lock.verify_vendored(lock, contract_dir or authority_lock.DEFAULT_CONTRACT_DIR)
    except authority_lock.ContractViolation as exc:
        raise CheckFailure(str(exc)) from exc
    return {"status": "PASS", "detail": report}


def check_pin_consistency(lock: dict[str, Any]) -> dict[str, Any]:
    try:
        report = authority_lock.verify_pin_consistency(lock)
    except authority_lock.ContractViolation as exc:
        raise CheckFailure(str(exc)) from exc
    tests_text = UPSTREAM_SYNC_TESTS.read_text(encoding="utf-8")
    for name in ("PINNED_AUTHORITY_COMMIT", "PINNED_SUMS_SHA256"):
        expected = lock["contract"]["authority_commit"] if name.endswith("COMMIT") else lock["contract"]["sha256sums_sha256"]
        if f'{name} = "{expected}"' not in tests_text:
            raise CheckFailure(f"{UPSTREAM_SYNC_TESTS}: {name} does not equal the lock value {expected}")
    report["checked"].append(str(UPSTREAM_SYNC_TESTS.relative_to(REPO_ROOT)))
    return {"status": "PASS", "detail": report}


def check_observed_state(lock: dict[str, Any]) -> dict[str, Any]:
    """The recorded observed state must be the state the probes actually found (C13-R01/R05)."""
    us = lock["authorities"]["upstreamsync"]
    al = lock["authorities"]["agentloop"]
    source = us.get("planned_reusable_workflow", {}).get("source", "")
    if "README.md" not in source:
        raise CheckFailure(
            "authorities.upstreamsync.planned_reusable_workflow.source must cite the authority "
            f"README.md milestone table (got {source!r})"
        )
    license_files = al.get("license_files") or []
    vendored = [item for item in license_files if item["path"] == "contracts/issue-task/LICENSE"]
    if not vendored:
        raise CheckFailure("agentloop.license_files must include contracts/issue-task/LICENSE (MIT)")
    if vendored[0]["spdx"] != "MIT" or vendored[0]["repository_level"] is not False:
        raise CheckFailure("contracts/issue-task/LICENSE must be recorded as MIT, scope=vendored-contract-only")
    if al.get("repository_level_license_file_present") is not False:
        raise CheckFailure(
            "agentloop.repository_level_license_file_present must be false (no repository licence) "
            "while license_file_present reflects the vendored contract licence"
        )
    if al.get("license_file_present") is not True:
        raise CheckFailure("agentloop.license_file_present must be true (the vendored contract ships a LICENSE)")
    if al.get("license_scope") != "vendored-contract-only":
        raise CheckFailure("agentloop.license_scope must be 'vendored-contract-only'")
    for name, authority in (("upstreamsync", us), ("agentloop", al)):
        if len(authority.get("observed_head", "")) != 40:
            raise CheckFailure(f"authorities.{name}.observed_head is not a full 40-hex commit")
    return {
        "status": "PASS",
        "detail": {
            "planned_workflow_source": source,
            "agentloop_license_scope": al["license_scope"],
            "agentloop_license_files": [item["path"] for item in license_files],
            "upstreamsync_head": us["observed_head"],
            "agentloop_head": al["observed_head"],
        },
    }


def check_reviewed_revendor(lock: dict[str, Any]) -> dict[str, Any]:
    """Prove a bump without a reviewed re-vendor cannot pass the consumer."""
    contract_dir = authority_lock.DEFAULT_CONTRACT_DIR
    evidence: dict[str, Any] = {"rejected": []}

    def expect_violation(label: str, mutated_lock: dict[str, Any], mutated_dir: Path) -> None:
        try:
            authority_lock.verify_vendored(mutated_lock, mutated_dir)
        except authority_lock.ContractViolation as exc:
            evidence["rejected"].append({"case": label, "reason": str(exc)})
            return
        raise CheckFailure(f"{label}: the consumer accepted a contract it must reject")

    with tempfile.TemporaryDirectory() as scratch:
        root = Path(scratch)
        copy = root / "v1"
        shutil.copytree(contract_dir, copy)
        # 1. a hand edit to a vendored byte
        tampered = copy / "PROTOCOL.md"
        tampered.write_bytes(tampered.read_bytes() + b"\n<!-- hand edit -->\n")
        expect_violation("tampered-vendored-byte", lock, copy)

        # 2. an extra file (the __pycache__ failure mode the authority verifier also rejects)
        clean = root / "v1-clean"
        shutil.copytree(contract_dir, clean)
        (clean / "NOTES.md").write_text("stray file\n", encoding="utf-8")
        expect_violation("unexpected-file", lock, clean)

        # 3. the authority commit "bumped" in the lock without re-vendoring
        bumped = json.loads(json.dumps(lock))
        bumped["contract"]["authority_commit"] = bumped["authorities"]["upstreamsync"]["observed_head"]
        expect_violation("authority-commit-bump-without-revendor", bumped, contract_dir)

        # 4. the contract version bumped in the lock while the vendored bytes stay 1.0.0
        version_bumped = json.loads(json.dumps(lock))
        version_bumped["contract"]["version"] = "1.1.0"
        expect_violation("contract-version-bump-without-revendor", version_bumped, contract_dir)

        # 5. the manifest digest bumped in the lock (a new SHA256SUMS without new bytes)
        sums_bumped = json.loads(json.dumps(lock))
        sums_bumped["contract"]["sha256sums_sha256"] = "0" * 64
        expect_violation("manifest-digest-bump-without-revendor", sums_bumped, contract_dir)

    if lock["contract"]["compatibility"].get("revendor_required_on_any_contract_byte_change") is not True:
        raise CheckFailure("the lock does not require a reviewed re-vendor on any contract byte change")
    for reason in evidence["rejected"]:
        if "re-vendor" not in reason["reason"] and "re-vendor" not in json.dumps(reason).lower():
            # The first two cases are hash/file-set mismatches; the bump cases must name the
            # reviewed re-vendor requirement explicitly.
            if reason["case"].endswith("without-revendor"):
                raise CheckFailure(f"{reason['case']}: rejection message does not require a reviewed re-vendor")
    return {"status": "PASS", "detail": evidence}


def scan_uses(
    pins: dict[str, str],
    has_reusable: bool,
    workflows: dict[str, str],
    allowed_workflow_refs: set[str] | None = None,
) -> dict[str, Any]:
    """Pure `uses:` policy scan (no filesystem) so the rule itself is unit-testable."""
    allowed_workflow_refs = allowed_workflow_refs or set()
    problems: list[str] = []
    seen: list[dict[str, str]] = []
    for name, text in workflows.items():
        for match in USES_RE.finditer(text):
            ref = match.group("uses")
            line = text[: match.start()].count("\n") + 1
            seen.append({"file": name, "line": str(line), "uses": ref})
            if "@" not in ref:
                problems.append(f"{name}:{line}: {ref!r} has no ref")
                continue
            action = ACTION_REF_RE.match(ref)
            workflow = WORKFLOW_REF_RE.match(ref)
            if action is not None:
                slug = action.group("slug")
                if slug in AUTHORITY_SLUGS:
                    problems.append(
                        f"{name}:{line}: {ref!r} references an authority action; CamDeck consumes "
                        "the published workflow, never an action, and only after publication"
                    )
                elif ref not in pins:
                    problems.append(f"{name}:{line}: {ref!r} is not recorded in tools.lock.toml")
            elif workflow is not None:
                if not has_reusable:
                    problems.append(
                        f"{name}:{line}: {ref!r} calls a reusable workflow, but neither authority "
                        "publishes a `workflow_call` workflow (BLOCKED_DEPENDENCY "
                        "BD-UPSTREAMSYNC-REUSABLE-WORKFLOW / BD-AGENTLOOP-REUSABLE-WORKFLOW); "
                        "installing a caller is a reviewed change, not a pin edit"
                    )
                elif workflow.group("slug") not in AUTHORITY_SLUGS:
                    problems.append(
                        f"{name}:{line}: {ref!r} is not an authority reusable workflow; only the two "
                        "reviewed authorities may be called"
                    )
                elif ref not in allowed_workflow_refs:
                    problems.append(
                        f"{name}:{line}: {ref!r} is not the reviewed reusable workflow recorded in "
                        "tools/cross-repo/authority-lock.json + tools.lock.toml [reusable_workflows]"
                    )
            else:
                problems.append(
                    f"{name}:{line}: {ref!r} is neither a full-SHA action nor a full-SHA reusable "
                    "workflow reference (mutable refs are forbidden)"
                )
    return {"problems": problems, "references": seen}


def _read_workflows(workflow_dir: Path | None = None) -> dict[str, str]:
    directory = workflow_dir or WORKFLOW_DIR
    if not directory.is_dir():
        raise CheckFailure(f"{directory}: workflow directory is missing")
    return {
        path.name: path.read_text(encoding="utf-8")
        for path in sorted(directory.glob("*.yml")) + sorted(directory.glob("*.yaml"))
    }


def _locked_workflow_refs(lock: dict[str, Any]) -> set[str]:
    refs: set[str] = set()
    for authority in lock["authorities"].values():
        reusable = authority.get("reusable_workflow")
        if reusable is not None:
            refs.add(f"{authority['repository']}/{reusable['path']}@{reusable['sha']}")
    return refs


def check_action_pins(lock: dict[str, Any], workflow_dir: Path | None = None) -> dict[str, Any]:
    """Every `uses:` must be a full-SHA action in tools.lock.toml; authority refs are blocked."""
    pins = load_tools_lock_pins()
    has_reusable = any(
        authority["reusable_workflow"] is not None for authority in lock["authorities"].values()
    )
    scan = scan_uses(pins, has_reusable, _read_workflows(workflow_dir), _locked_workflow_refs(lock))
    if scan["problems"]:
        raise CheckFailure("; ".join(scan["problems"]))
    return {"status": "PASS", "detail": {"references": scan["references"], "pins": len(pins)}}


def check_version_compatibility(lock: dict[str, Any]) -> dict[str, Any]:
    contract = lock["contract"]
    compatibility = contract["compatibility"]
    if contract["version"] != callers.CONTRACT_VERSION_REQUIRED:
        raise CheckFailure(
            f"contract version {contract['version']} != the caller requirement "
            f"{callers.CONTRACT_VERSION_REQUIRED}"
        )
    if not re.fullmatch(r"\d+\.\d+\.\d+", compatibility["min_supported"]):
        raise CheckFailure("compatibility.min_supported is not a semantic version")
    if compatibility["min_supported"] != contract["version"]:
        raise CheckFailure("compatibility.min_supported must equal the frozen contract version")
    protocol = (authority_lock.DEFAULT_CONTRACT_DIR / "PROTOCOL.md").read_text(encoding="utf-8")
    first_line = protocol.splitlines()[0]
    if contract["version"] not in first_line or "major" not in protocol:
        raise CheckFailure(
            "PROTOCOL.md must declare the frozen version and the breaking-change (new major) rule"
        )
    vendored_doc = authority_lock.VENDORED_DOC.read_text(encoding="utf-8")
    for token in ("re-vendor", "reviewed"):
        if token not in vendored_doc:
            raise CheckFailure(f"VENDORED.md does not state the {token!r} rule")
    return {
        "status": "PASS",
        "detail": {
            "version": contract["version"],
            "compatibility": compatibility,
            "policy": "v1 is strict: additionalProperties=false means even additive fields need a "
            "negotiated reviewed re-vendor; breaking changes need a new major contract",
        },
    }


def load_reusable_workflow_pins(path: Path = TOOLS_LOCK) -> dict[str, str]:
    import tomllib

    with path.open("rb") as handle:
        data = tomllib.load(handle)
    table = data.get("reusable_workflows") or {}
    return {str(key): str(value) for key, value in table.items()} if isinstance(table, dict) else {}


def check_permission_scope(lock: dict[str, Any], workflow_dir: Path | None = None) -> dict[str, Any]:
    """Independent audit: write scopes + caller contract (triggers, inputs, single job).

    Derived from parsed YAML, never from comments/`run:` text, so a pinned-looking string
    cannot grant `issues: write` (review findings C13-R2-01/R2-02/R2-04). The caller
    contract (exact triggers, reviewed `with:` inputs, exactly one named authorized job) is
    enforced by the same `callers` function the workflow validator uses (C13-R3).
    """
    if yaml is None:
        raise CheckFailure(
            "PyYAML is required for the permission-scope check: install requirements-ci.txt"
        )
    locked_refs = _locked_workflow_refs(lock)
    workflow_pins = load_reusable_workflow_pins()
    problems: list[str] = []
    # C13-R4-01/residual (a): the same full-identity binding the workflow validator enforces.
    # An authorization may only drive caller flags when its caller + authority_repository +
    # reusable_workflow_path equal the published workflow; extras/crossed entries and a
    # divergent reusable-workflow tag are rejected here too, not just in the file loader.
    problems.extend(callers.lock_binding_problems(lock, workflow_pins))
    summary: list[dict[str, Any]] = []
    for name, text in _read_workflows(workflow_dir).items():
        try:
            workflow = yaml.safe_load(text)
        except yaml.YAMLError as exc:
            problems.append(f"{name}: YAML does not parse: {exc}")
            continue
        if not isinstance(workflow, dict):
            problems.append(f"{name}: workflow root is not a mapping")
            continue
        jobs = workflow.get("jobs") or {}
        reviewed = {
            str(job_id)
            for job_id, job in jobs.items()
            if isinstance(job, dict) and isinstance(job.get("uses"), str) and job["uses"] in locked_refs
        }
        workflow_permissions = workflow.get("permissions")
        if workflow_permissions != {"contents": "read"}:
            problems.append(
                f"{name}: workflow-level permissions must be exactly {{'contents': 'read'}} "
                f"(found {workflow_permissions!r}); a write scope is never inherited"
            )
        for job_id, job in jobs.items():
            job_id = str(job_id)
            job = job if isinstance(job, dict) else {}
            job_permissions = job.get("permissions") or {}
            if not isinstance(job_permissions, dict):
                problems.append(f"{name}: jobs.{job_id}.permissions is not a mapping")
                continue
            for scope, value in job_permissions.items():
                if scope == "contents" and value in ("read", "none"):
                    continue
                if job_id in reviewed and scope == "issues" and value == "write":
                    continue
                if value in ("read", "none"):
                    continue
                problems.append(
                    f"{name}: jobs.{job_id}: permission {scope}: {value!r} is not read-only "
                    "(only the reviewed reusable-workflow job may request issues: write)"
                )
        if reviewed:
            extra = sorted(str(job_id) for job_id in jobs if str(job_id) not in reviewed)
            if extra:
                problems.append(
                    f"{name}: a reviewed caller workflow must consist only of its reusable-workflow "
                    f"job(s); ordinary job(s) present: {', '.join(extra)}"
                )
        # Caller contract: exact triggers, reviewed inputs, exactly one named/authorized job.
        problems.extend(callers.validate_caller_contract(workflow, workflow_pins, lock, name))
        summary.append(
            {
                "workflow": name,
                "reviewed_caller_jobs": sorted(reviewed),
                "workflow_permissions": workflow_permissions,
            }
        )
    if problems:
        raise CheckFailure("; ".join(problems))
    return {"status": "PASS", "detail": {"workflows": summary}}


def check_caller_blocked(lock: dict[str, Any], workflow_dir: Path | None = None) -> dict[str, Any]:
    workflows = _read_workflows(workflow_dir)
    blocked_ids = {item["id"] for item in lock["blocked_dependencies"]}
    reports = []
    problems: list[str] = []
    for spec in callers.CALLERS:
        report = callers.evaluate(spec, lock)
        workflow_name = spec.install_workflow_path.rsplit("/", 1)[-1]
        installed_text = workflows.get(workflow_name)
        reports.append(
            {
                "caller_id": report["caller_id"],
                "status": report["status"],
                "missing": report["missing"],
                "blocked_dependency_ids": list(spec.blocked_dependency_ids),
                "installed": installed_text is not None,
            }
        )
        if report["status"] == "BLOCKED_DEPENDENCY":
            if installed_text is not None:
                problems.append(
                    f"{report['caller_id']}: caller workflow {workflow_name} is installed while the "
                    "authority reusable workflow is missing"
                )
            for dependency_id in spec.blocked_dependency_ids:
                if dependency_id not in blocked_ids:
                    problems.append(
                        f"{report['caller_id']}: blocked dependency {dependency_id} is not in the lock"
                    )
            for dependency in report["blocked_dependencies"]:
                if len(dependency["unblock_condition"]) < 40:
                    problems.append(f"{dependency['id']}: unblock condition is not specific enough")
        else:
            # READY means the lock records the reviewed published workflow + owner authorization;
            # then the installed caller must reference exactly that pinned reusable workflow.
            if installed_text is None:
                problems.append(
                    f"{report['caller_id']}: status {report['status']} but {workflow_name} is not installed"
                )
                continue
            locked_refs = _locked_workflow_refs(lock)
            if not any(ref in installed_text for ref in locked_refs):
                problems.append(
                    f"{report['caller_id']}: installed caller does not reference the reviewed "
                    f"reusable workflow ({sorted(locked_refs)})"
                )
    if problems:
        raise CheckFailure("; ".join(problems))
    return {"status": "PASS", "detail": {"callers": reports}}


def check_docs(lock: dict[str, Any], doc_path: Path | None = None) -> dict[str, Any]:
    doc = doc_path or DOC
    if not doc.is_file():
        raise CheckFailure(f"{doc}: missing integration document")
    text = doc.read_text(encoding="utf-8")
    required = [
        lock["authorities"]["upstreamsync"]["repository"],
        lock["authorities"]["upstreamsync"]["observed_head"],
        lock["authorities"]["agentloop"]["repository"],
        lock["authorities"]["agentloop"]["observed_head"],
        lock["contract"]["authority_commit"],
        "BLOCKED_DEPENDENCY",
        "workflow_call",
        "permissions",
        "issues: write",
        "owner",
        "re-vendor",
        "compatibility",
        "install_authorization",
        "contracts/issue-task/LICENSE",
    ]
    missing = [token for token in required if token not in text]
    if missing:
        raise CheckFailure(f"{doc}: missing required content: {missing}")
    return {"status": "PASS", "detail": {"path": str(doc), "tokens": len(required)}}


CHECKS = (
    ("vendored-contract", check_vendored),
    ("pin-consistency", check_pin_consistency),
    ("observed-state", check_observed_state),
    ("reviewed-revendor", check_reviewed_revendor),
    ("action-pins", check_action_pins),
    ("permission-scope", check_permission_scope),
    ("version-compatibility", check_version_compatibility),
    ("caller-blocked", check_caller_blocked),
    ("docs", check_docs),
)


def run_all(
    lock: dict[str, Any], contract_dir: Path | None = None, workflow_dir: Path | None = None
) -> list[dict[str, Any]]:
    """Run every check and return per-check results; never raise for a policy violation.

    `authority_lock.ContractViolation` (a tampered contract or a stale pin) is a policy
    failure like any other: it is converted to a FAIL result so the JSON report is still
    written and the operator sees which check failed.
    """
    results: list[dict[str, Any]] = []
    for name, check in CHECKS:
        try:
            if name == "vendored-contract":
                detail = check(lock, contract_dir)  # type: ignore[call-arg]
            elif name in {"action-pins", "permission-scope", "caller-blocked"}:
                detail = check(lock, workflow_dir)  # type: ignore[call-arg]
            else:
                detail = check(lock)
            results.append({"name": name, **detail})
        except (CheckFailure, authority_lock.ContractViolation) as exc:
            results.append({"name": name, "status": "FAIL", "detail": str(exc)})
    return results


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Cross-repo integration policy checks")
    parser.add_argument("--lock", type=Path, default=authority_lock.DEFAULT_LOCK)
    parser.add_argument("--contract-dir", type=Path, default=None, help="override the vendored contract tree")
    parser.add_argument("--workflows", type=Path, default=None, help="override the workflow directory")
    parser.add_argument("--json", type=Path, default=None)
    args = parser.parse_args(argv)
    try:
        lock = authority_lock.load_lock(args.lock)
    except authority_lock.LockError as exc:
        print(f"FAIL lock invalid: {exc}", file=sys.stderr)
        return 2

    results = run_all(lock, contract_dir=args.contract_dir, workflow_dir=args.workflows)
    report = {"schema": SCHEMA, "checks": results, "ok": all(item["status"] == "PASS" for item in results)}
    if args.json is not None:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    for result in results:
        print(f"{result['status']:<4} {result['name']}")
        if result["status"] != "PASS":
            print(f"     {result['detail']}")
    failures = [item for item in results if item["status"] != "PASS"]
    if failures:
        print(f"\nRESULT FAIL: {len(failures)} cross-repo policy check(s) failed", file=sys.stderr)
        return 1
    print(f"\nRESULT PASS: {len(results)} cross-repo integration policy checks")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
