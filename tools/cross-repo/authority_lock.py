#!/usr/bin/env python3
"""Pinned cross-repository authority lock for CamDeck Fork (C13).

This module is the **offline** half of the cross-repo wiring.  It answers one question
without touching the network: *is everything this repository claims to consume still the
exact bytes and exact commit the reviewed lock records?*

The lock (``tools/cross-repo/authority-lock.json``) is a snapshot of what was observed with
read-only ``gh api`` probes.  It is committed so CI never depends on a mutable remote
(``main``, ``latest``, a tag that can be re-pointed); re-verifying it against the live
authorities is a maintainer action, and any difference is either a reviewed lock update or
a failure.

Sources of truth this module cross-checks (all must name the same commit/bytes):

* ``contracts/issue-task/v1/SHA256SUMS`` (the vendored manifest itself);
* ``contracts/issue-task/VENDORED.md`` (the recorded pin, human readable);
* ``contracts/issue-task/verify_vendored.py`` (the existing verifier's constants);
* ``tools.lock.toml`` ``[protocols]`` (the repository-wide pin table);
* this lock.

Exit codes of the CLI below: ``0`` verified, ``1`` verification failure, ``2`` lock
unreadable/malformed.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path
from typing import Any

TOOL_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOL_DIR.parents[1]
DEFAULT_LOCK = TOOL_DIR / "authority-lock.json"
DEFAULT_CONTRACT_DIR = REPO_ROOT / "contracts" / "issue-task" / "v1"
VENDORED_DOC = REPO_ROOT / "contracts" / "issue-task" / "VENDORED.md"
VERIFY_VENDORED = REPO_ROOT / "contracts" / "issue-task" / "verify_vendored.py"
TOOLS_LOCK = REPO_ROOT / "tools.lock.toml"

LOCK_SCHEMA = "camdeck.cross-repo.authority-lock/v1"
SUMS_FILE = "SHA256SUMS"
HEX40 = re.compile(r"^[0-9a-f]{40}$")
HEX64 = re.compile(r"^[0-9a-f]{64}$")
# Independent expectations: these are the values the C12 vendoring review approved.  The
# lock must reproduce them and verify_vendored.py must still assert the same commit; a
# disagreement means a pin was changed without the reviewed re-vendor.
EXPECTED_AUTHORITY_COMMIT = "f9a36ced026acfc596de4193cd2715e1fb7c3f85"
EXPECTED_SUMS_SHA256 = "bdaff671c15819434da84adce211ec20ffad945ab4de9ec4d433c95e3ec61240"
EXPECTED_CONTRACT_VERSION = "1.0.0"
EXPECTED_FILE_COUNT = 13


class ContractViolation(Exception):
    """A lock/contract invariant was violated (exit code 1)."""


class LockError(Exception):
    """The lock file is missing or malformed (exit code 2)."""


# --------------------------------------------------------------------------- utilities
def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(256 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _require(condition: bool, message: str, *, error: type[Exception] = LockError) -> None:
    if not condition:
        raise error(message)


def _expect_str(container: dict, key: str, where: str, pattern: re.Pattern[str] | None = None) -> str:
    value = container.get(key)
    _require(isinstance(value, str) and bool(value), f"{where}.{key}: expected a non-empty string")
    if pattern is not None:
        _require(pattern.match(value) is not None, f"{where}.{key}: {value!r} has the wrong shape")
    return value


# ------------------------------------------------------------------------------- lock
def load_lock(path: Path = DEFAULT_LOCK) -> dict[str, Any]:
    """Load and structurally validate the authority lock (offline, no schema library)."""
    try:
        raw = path.read_text(encoding="utf-8")
    except OSError as exc:
        raise LockError(f"{path}: cannot read lock: {exc}") from exc
    try:
        lock = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise LockError(f"{path}: lock is not valid JSON: {exc}") from exc
    _require(isinstance(lock, dict), f"{path}: lock root must be an object")
    _require(lock.get("schema") == LOCK_SCHEMA, f"{path}: unexpected schema {lock.get('schema')!r}")
    _require(lock.get("lock_version") == 1, f"{path}: unsupported lock_version {lock.get('lock_version')!r}")
    contract = lock.get("contract")
    _require(isinstance(contract, dict), f"{path}: missing contract section")
    for key in ("protocol", "version", "authority_repository", "authority_path", "authority_commit"):
        _expect_str(contract, key, "contract")
    _require(
        HEX40.match(contract["authority_commit"]) is not None,
        "contract.authority_commit must be a full 40-hex commit SHA",
    )
    _expect_str(contract, "sha256sums_sha256", "contract", HEX64)
    _require(
        isinstance(contract.get("file_count"), int) and contract["file_count"] == EXPECTED_FILE_COUNT,
        f"contract.file_count must be {EXPECTED_FILE_COUNT}",
    )
    files = contract.get("files")
    _require(isinstance(files, dict) and files, "contract.files must be a non-empty object")
    for name, digest in files.items():
        _require(isinstance(name, str) and name, f"contract.files: bad name {name!r}")
        _require(isinstance(digest, str) and HEX64.match(digest) is not None, f"contract.files[{name}]: bad digest")
    compatibility = contract.get("compatibility")
    _require(isinstance(compatibility, dict), "contract.compatibility must be an object")
    for key in ("version", "min_supported", "policy"):
        _expect_str(compatibility, key, "contract.compatibility")
    _require(
        compatibility.get("revendor_required_on_any_contract_byte_change") is True,
        "contract.compatibility.revendor_required_on_any_contract_byte_change must be true "
        "(v1 schemas use additionalProperties=false; there is no automatic compatibility)",
    )
    authorities = lock.get("authorities")
    _require(isinstance(authorities, dict), "lock.authorities must be an object")
    for key in ("upstreamsync", "agentloop"):
        entry = authorities.get(key)
        _require(isinstance(entry, dict), f"authorities.{key} must be an object")
        _expect_str(entry, "repository", f"authorities.{key}")
        _expect_str(entry, "default_branch", f"authorities.{key}")
        _expect_str(entry, "observed_head", f"authorities.{key}", HEX40)
        _expect_str(entry, "observed_at_utc", f"authorities.{key}")
        _require(isinstance(entry.get("tags"), list), f"authorities.{key}.tags must be a list")
        _require(isinstance(entry.get("releases"), list), f"authorities.{key}.releases must be a list")
        workflows = entry.get("workflows")
        _require(isinstance(workflows, list) and workflows, f"authorities.{key}.workflows must be a non-empty list")
        for workflow in workflows:
            _require(isinstance(workflow, dict), f"authorities.{key}.workflows entries must be objects")
            _expect_str(workflow, "path", f"authorities.{key}.workflows")
            _expect_str(workflow, "sha256", f"authorities.{key}.workflows", HEX64)
            _require(
                isinstance(workflow.get("workflow_call"), bool),
                f"authorities.{key}.workflows[{workflow['path']}].workflow_call must be a boolean",
            )
        reusable = entry.get("reusable_workflow")
        if reusable is None:
            _require(
                all(workflow.get("workflow_call") is False for workflow in workflows),
                f"authorities.{key}.workflows: an entry claims workflow_call=true but "
                "authorities.<key>.reusable_workflow is null",
            )
        else:
            # A published reusable workflow may only be recorded by the reviewed install PR,
            # which must also record the owner authorization for exactly that caller/workflow.
            _require(isinstance(reusable, dict), f"authorities.{key}.reusable_workflow must be an object")
            for field_name in ("path", "sha", "reviewed_at_utc", "reviewed_by"):
                _expect_str(reusable, field_name, f"authorities.{key}.reusable_workflow")
            if "tag" in reusable:
                _expect_str(reusable, "tag", f"authorities.{key}.reusable_workflow")
            _require(
                HEX40.match(reusable["sha"]) is not None,
                f"authorities.{key}.reusable_workflow.sha must be a full 40-hex commit SHA",
            )
            _require(
                reusable.get("workflow_call") is True,
                f"authorities.{key}.reusable_workflow.workflow_call must be true",
            )
            matches = [workflow for workflow in workflows if workflow["path"] == reusable["path"]]
            _require(
                len(matches) == 1 and matches[0]["workflow_call"] is True,
                f"authorities.{key}.reusable_workflow.path {reusable['path']!r} is not a "
                "workflow_call workflow at the observed head",
            )
            authorizations = lock.get("install_authorization")
            _require(
                isinstance(authorizations, list)
                and any(
                    isinstance(item, dict)
                    and item.get("owner_authorized") is True
                    and item.get("reusable_workflow_path") == reusable["path"]
                    and item.get("authority_repository") == entry["repository"]
                    for item in authorizations
                ),
                f"authorities.{key}.reusable_workflow needs a matching install_authorization "
                "entry (owner_authorized=true) recorded by the same reviewed install PR",
            )
    authorizations = lock.get("install_authorization")
    _require(isinstance(authorizations, list), "lock.install_authorization must be a list")
    for item in authorizations:
        _require(isinstance(item, dict), "install_authorization entries must be objects")
        for field_name in ("caller", "authority_repository", "reusable_workflow_path", "authorized_at_utc"):
            _expect_str(item, field_name, "install_authorization")
        _require(
            item.get("owner_authorized") is True,
            "install_authorization entries must record owner_authorized=true",
        )
        for field_name in ("live_execution_authorized", "allow_expression_inputs"):
            if field_name in item:
                _require(
                    isinstance(item[field_name], bool),
                    f"install_authorization.{field_name} must be a boolean",
                )
        if "sandbox_repository" in item:
            _expect_str(item, "sandbox_repository", "install_authorization")
    if "agentloop" in authorities:
        agentloop = authorities["agentloop"]
        _require(
            isinstance(agentloop.get("license_file_present"), bool),
            "authorities.agentloop.license_file_present must be a boolean",
        )
        _require(
            isinstance(agentloop.get("repository_level_license_file_present"), bool),
            "authorities.agentloop.repository_level_license_file_present must be a boolean",
        )
        _expect_str(agentloop, "license_scope", "authorities.agentloop")
        license_files = agentloop.get("license_files")
        _require(
            isinstance(license_files, list),
            "authorities.agentloop.license_files must be a list (tree enumeration, may be empty)",
        )
        for item in license_files:
            _require(isinstance(item, dict), "authorities.agentloop.license_files entries must be objects")
            _expect_str(item, "path", "authorities.agentloop.license_files")
            _expect_str(item, "sha256", "authorities.agentloop.license_files", HEX64)
            _require(
                isinstance(item.get("repository_level"), bool),
                "authorities.agentloop.license_files[].repository_level must be a boolean",
            )
            _require(
                item["repository_level"] == ("/" not in item["path"]),
                f"authorities.agentloop.license_files[{item['path']}]: repository_level disagrees with the path",
            )
        expected_scope = (
            "repository"
            if any(item.get("repository_level") is True for item in license_files)
            else ("vendored-contract-only" if license_files else "none")
        )
        _require(
            agentloop["license_scope"] == expected_scope,
            f"authorities.agentloop.license_scope is {agentloop['license_scope']!r}, expected {expected_scope!r}",
        )
        _require(
            agentloop["license_file_present"] == bool(license_files),
            "authorities.agentloop.license_file_present disagrees with license_files",
        )
    blocked = lock.get("blocked_dependencies")
    _require(isinstance(blocked, list) and blocked, "lock.blocked_dependencies must be a non-empty list")
    for item in blocked:
        _require(isinstance(item, dict), "blocked_dependencies entries must be objects")
        for key in ("id", "repository", "required_artifact", "unblock_condition", "issue"):
            _expect_str(item, key, "blocked_dependencies")
    return lock


# ------------------------------------------------------------------ vendored contract
def read_sums(contract_dir: Path) -> dict[str, str]:
    sums_path = contract_dir / SUMS_FILE
    try:
        text = sums_path.read_text(encoding="utf-8")
    except OSError as exc:
        raise ContractViolation(f"{sums_path}: cannot read: {exc}") from exc
    sums: dict[str, str] = {}
    for line_no, line in enumerate(text.splitlines(), start=1):
        if not line.strip():
            continue
        parts = line.split("  ", 1)
        if len(parts) != 2:
            raise ContractViolation(f"{sums_path}:{line_no}: malformed line")
        digest, name = parts
        if HEX64.match(digest) is None:
            raise ContractViolation(f"{sums_path}:{line_no}: malformed digest")
        if name in sums:
            raise ContractViolation(f"{sums_path}:{line_no}: duplicate entry {name!r}")
        sums[name] = digest
    if not sums:
        raise ContractViolation(f"{sums_path}: manifest is empty")
    return sums


def manifest_files(contract_dir: Path) -> list[str]:
    if not contract_dir.is_dir():
        raise ContractViolation(f"{contract_dir}: contract directory is missing")
    return [path.relative_to(contract_dir).as_posix() for path in sorted(contract_dir.rglob("*")) if path.is_file()]


def declared_contract_version(contract_dir: Path) -> str:
    """Read the version from ``PROTOCOL.md`` without trusting the lock's own claim."""
    protocol = contract_dir / "PROTOCOL.md"
    try:
        first_line = protocol.read_text(encoding="utf-8").splitlines()[0]
    except (OSError, IndexError) as exc:
        raise ContractViolation(f"{protocol}: cannot read protocol version: {exc}") from exc
    match = re.search(r"(\d+\.\d+\.\d+)", first_line)
    if not match:
        raise ContractViolation(f"{protocol}: first line does not declare a semantic version")
    return match.group(1)


def verify_vendored(lock: dict[str, Any], contract_dir: Path = DEFAULT_CONTRACT_DIR) -> dict[str, Any]:
    """Prove the vendored tree equals the lock: file set, hashes, manifest digest, version.

    Deliberately re-implements the check instead of importing
    ``contracts/issue-task/verify_vendored.py``: a defect in one verifier must not be able
    to make the other pass silently.
    """
    contract = lock["contract"]
    sums = read_sums(contract_dir)
    actual = manifest_files(contract_dir)
    expected_files = set(contract["files"]) | {SUMS_FILE}
    missing = sorted(expected_files - set(actual))
    unexpected = sorted(set(actual) - expected_files)
    if missing:
        raise ContractViolation("files recorded in the lock are missing: " + ", ".join(missing))
    if unexpected:
        raise ContractViolation(
            "unexpected files (hand edit or stray __pycache__?) not recorded in the lock: "
            + ", ".join(unexpected)
        )
    if set(sums) != set(contract["files"]):
        raise ContractViolation(
            "SHA256SUMS entries differ from the lock: "
            f"only-in-manifest={sorted(set(sums) - set(contract['files']))} "
            f"only-in-lock={sorted(set(contract['files']) - set(sums))}"
        )
    for name in sorted(contract["files"]):
        found = sha256_file(contract_dir / name)
        if found != contract["files"][name]:
            raise ContractViolation(
                f"{name}: lock expects {contract['files'][name]}, found {found} "
                "(a re-vendor bumps the lock and VENDORED.md in the same reviewed change)"
            )
        if found != sums[name]:
            raise ContractViolation(f"{name}: SHA256SUMS says {sums[name]}, found {found}")
    sums_digest = sha256_file(contract_dir / SUMS_FILE)
    if sums_digest != contract["sha256sums_sha256"]:
        raise ContractViolation(
            f"{SUMS_FILE}: lock expects {contract['sha256sums_sha256']}, found {sums_digest}; "
            "a manifest digest change needs a reviewed re-vendor, not a lock edit"
        )
    if sums_digest != EXPECTED_SUMS_SHA256:
        raise ContractViolation(
            f"{SUMS_FILE}: found {sums_digest}, but the reviewed C12 vendoring approved "
            f"{EXPECTED_SUMS_SHA256}; re-vendoring needs a reviewed lock update"
        )
    version = declared_contract_version(contract_dir)
    if version != contract["version"]:
        raise ContractViolation(
            f"PROTOCOL.md declares version {version}, lock says {contract['version']}; "
            "a version change needs a reviewed re-vendor, not a lock edit"
        )
    if contract["version"] != EXPECTED_CONTRACT_VERSION:
        raise ContractViolation(
            f"lock contract version {contract['version']} != reviewed {EXPECTED_CONTRACT_VERSION}; "
            "a contract bump needs a reviewed re-vendor (vendored bytes + lock + docs in one PR)"
        )
    if contract["authority_commit"] != EXPECTED_AUTHORITY_COMMIT:
        raise ContractViolation(
            f"lock authority commit {contract['authority_commit']} != reviewed "
            f"{EXPECTED_AUTHORITY_COMMIT}; a pin bump needs a reviewed re-vendor, not a lock edit"
        )
    return {
        "contract_dir": str(contract_dir),
        "file_count": len(actual),
        "sha256sums_sha256": sums_digest,
        "contract_version": version,
        "authority_commit": contract["authority_commit"],
        "files": {name: contract["files"][name] for name in sorted(contract["files"])},
    }


def compare_authority_tree(lock: dict[str, Any], authority_dir: Path) -> dict[str, Any]:
    """Compare a local authority checkout of ``contracts/issue-task/v1`` byte for byte."""
    if not authority_dir.is_dir():
        raise ContractViolation(f"{authority_dir}: authority checkout is missing")
    actual = set(manifest_files(authority_dir))
    expected = set(lock["contract"]["files"]) | {SUMS_FILE}
    if actual != expected:
        raise ContractViolation(
            f"{authority_dir}: file set differs from the lock "
            f"(only-authority={sorted(actual - expected)}, only-lock={sorted(expected - actual)})"
        )
    expected_digests = dict(lock["contract"]["files"])
    expected_digests[SUMS_FILE] = lock["contract"]["sha256sums_sha256"]
    mismatched = [
        name for name in sorted(expected) if sha256_file(authority_dir / name) != expected_digests[name]
    ]
    if mismatched:
        raise ContractViolation(f"{authority_dir}: byte-identity failed for {', '.join(mismatched)}")
    return {"authority_dir": str(authority_dir), "identical": True, "file_count": len(expected)}


def head_commit(path: Path) -> str | None:
    """Return ``git rev-parse HEAD`` for a checkout, or ``None`` when it is not a repo."""
    if not (path / ".git").exists():
        return None
    completed = subprocess.run(
        ["git", "-C", str(path), "rev-parse", "HEAD"],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if completed.returncode != 0:
        raise ContractViolation(f"{path}: git rev-parse HEAD failed: {completed.stderr.strip()}")
    return completed.stdout.strip()


def verify_authority_checkout(lock: dict[str, Any], path: Path) -> dict[str, Any]:
    """Verify a pinned authority clone: it must be a git checkout at the locked commit.

    A plain directory whose bytes happen to match cannot prove *which* authority commit it
    came from, so it is refused rather than accepted on bytes alone.
    """
    pinned = lock["contract"]["authority_commit"]
    if not (path / ".git").exists():
        raise ContractViolation(
            f"{path}: not a git checkout; the pinned authority commit {pinned} cannot be proven "
            "from bytes alone. Clone Shawlaw/UpstreamSync and check out the pinned commit, or "
            "omit --authority (the committed lock is the offline source of truth)."
        )
    head = head_commit(path)
    if head is None:
        raise ContractViolation(f"{path}: git checkout has no resolvable HEAD")
    if head != pinned:
        raise ContractViolation(
            f"{path}: HEAD {head} != pinned authority commit {pinned}; "
            "check out the pinned commit before comparing bytes"
        )
    contract_dir = path / "contracts" / "issue-task" / "v1"
    return {"path": str(path), "head": head, **compare_authority_tree(lock, contract_dir)}


# ---------------------------------------------------------- consistency of the pin table
def verify_pin_consistency(lock: dict[str, Any]) -> dict[str, Any]:
    """Every committed place that names the authority pin must agree with the lock."""
    commit = lock["contract"]["authority_commit"]
    sums_digest = lock["contract"]["sha256sums_sha256"]
    problems: list[str] = []

    verify_source = VERIFY_VENDORED.read_text(encoding="utf-8")
    if f'EXPECTED_AUTHORITY_COMMIT = "{commit}"' not in verify_source:
        problems.append(f"{VERIFY_VENDORED}: does not assert authority commit {commit}")
    if f'EXPECTED_SUMS_SHA256 = "{sums_digest}"' not in verify_source:
        problems.append(f"{VERIFY_VENDORED}: does not assert SHA256SUMS digest {sums_digest}")

    vendored_doc = VENDORED_DOC.read_text(encoding="utf-8")
    if f"`{commit}`" not in vendored_doc and f"| `{commit}` |" not in vendored_doc:
        problems.append(f"{VENDORED_DOC}: does not record the pinned commit {commit}")
    if f"`{sums_digest}`" not in vendored_doc:
        problems.append(f"{VENDORED_DOC}: does not record the SHA256SUMS digest {sums_digest}")

    import tomllib

    with TOOLS_LOCK.open("rb") as handle:
        tools_lock = tomllib.load(handle)
    protocols = tools_lock.get("protocols", {})
    if protocols.get("issue_task_v1_authority_commit") != commit:
        problems.append(
            f"{TOOLS_LOCK}: [protocols].issue_task_v1_authority_commit is "
            f"{protocols.get('issue_task_v1_authority_commit')!r}, lock says {commit!r}"
        )
    if protocols.get("issue_task_v1_sha256sums") != sums_digest:
        problems.append(f"{TOOLS_LOCK}: [protocols].issue_task_v1_sha256sums disagrees with the lock")

    authorities = lock["authorities"]
    if authorities["upstreamsync"].get("contract_unchanged_since_pin") is not True:
        problems.append(
            "lock.authorities.upstreamsync.contract_unchanged_since_pin is not true: a new "
            "authority head that changes contract bytes requires a reviewed re-vendor"
        )
    if problems:
        raise ContractViolation("; ".join(problems))
    return {
        "authority_commit": commit,
        "sha256sums_sha256": sums_digest,
        "checked": [
            str(VERIFY_VENDORED.relative_to(REPO_ROOT)),
            str(VENDORED_DOC.relative_to(REPO_ROOT)),
            str(TOOLS_LOCK.relative_to(REPO_ROOT)),
        ],
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Verify the pinned cross-repo authority lock and vendored contract")
    parser.add_argument("--lock", type=Path, default=DEFAULT_LOCK)
    parser.add_argument("--contract-dir", type=Path, default=DEFAULT_CONTRACT_DIR)
    parser.add_argument("--json", action="store_true", help="machine-readable result")
    args = parser.parse_args(argv)
    report: dict[str, Any] = {"schema": "camdeck.cross-repo.authority-lock-check/v1", "ok": False}
    try:
        lock = load_lock(args.lock)
        report["vendored"] = verify_vendored(lock, args.contract_dir)
        report["pin_consistency"] = verify_pin_consistency(lock)
        report["ok"] = True
    except LockError as exc:
        report["error"] = str(exc)
        if args.json:
            print(json.dumps(report, indent=2, sort_keys=True))
        else:
            print(f"LOCK INVALID: {exc}", file=sys.stderr)
        return 2
    except ContractViolation as exc:
        report["error"] = str(exc)
        if args.json:
            print(json.dumps(report, indent=2, sort_keys=True))
        else:
            print(f"CONTRACT VIOLATION: {exc}", file=sys.stderr)
        return 1
    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    else:
        vendored = report["vendored"]
        print(
            f"authority lock OK  contract={vendored['contract_version']} "
            f"commit={vendored['authority_commit']} files={vendored['file_count']} "
            f"SHA256SUMS={vendored['sha256sums_sha256']}"
        )
        for path in report["pin_consistency"]["checked"]:
            print(f"  pin consistent: {path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
