"""Shared harness for the C13 cross-repo tests (stdlib only, offline).

The tests deliberately recompute hashes/pins from the vendored bytes and the committed
lock instead of importing the modules' own constants, so a defect in the consumer cannot
make its own test pass.
"""

from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
TOOL_DIR = HERE.parent
REPO_ROOT = TOOL_DIR.parents[1]
if str(TOOL_DIR) not in sys.path:
    sys.path.insert(0, str(TOOL_DIR))

LOCK_PATH = TOOL_DIR / "authority-lock.json"
CONTRACT_DIR = REPO_ROOT / "contracts" / "issue-task" / "v1"
WORKFLOW_DIR = REPO_ROOT / ".github" / "workflows"
TOOLS_LOCK = REPO_ROOT / "tools.lock.toml"
DOC_PATH = REPO_ROOT / "docs" / "integration" / "cross-repo.md"
WORKTREE = REPO_ROOT

# Values the C12 vendoring review approved; repeated here on purpose (a third copy).
EXPECTED_AUTHORITY_COMMIT = "f9a36ced026acfc596de4193cd2715e1fb7c3f85"
EXPECTED_SUMS_SHA256 = "bdaff671c15819434da84adce211ec20ffad945ab4de9ec4d433c95e3ec61240"
EXPECTED_CONTRACT_VERSION = "1.0.0"


def note(message: str) -> None:
    print(message)
    sys.stdout.flush()


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def load_lock() -> dict:
    return json.loads(LOCK_PATH.read_text(encoding="utf-8"))


def manifest_files(contract_dir: Path = CONTRACT_DIR) -> list[str]:
    return [path.relative_to(contract_dir).as_posix() for path in sorted(contract_dir.rglob("*")) if path.is_file()]


def read_sums(contract_dir: Path = CONTRACT_DIR) -> dict[str, str]:
    sums: dict[str, str] = {}
    for line in (contract_dir / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
        if line.strip():
            digest, name = line.split("  ", 1)
            sums[name] = digest
    return sums


def copy_lock_to(tmp: Path, mutate=None) -> Path:
    document = load_lock()
    if mutate is not None:
        mutate(document)
    target = tmp / "authority-lock.json"
    target.write_text(json.dumps(document, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return target


def copy_contract_to(tmp: Path) -> Path:
    import shutil

    target = tmp / "v1"
    shutil.copytree(CONTRACT_DIR, target)
    return target


REVIEWED_AT_UTC = "2026-12-20T00:00:00Z"
"""Fixed timestamp for the simulated post-publication lock documents."""

AUTHORITY_REPOSITORIES = {
    "upstreamsync": "Shawlaw/UpstreamSync",
    "agentloop": "Shawlaw/AgentLoop",
}
REVIEWED_CALLER_BY_AUTHORITY = {
    "upstreamsync": "upstreamsync-watch",
    "agentloop": "agentloop-issue-task",
}


def published_authority_lock(
    authority_key: str,
    workflow_path: str,
    workflow_sha: str,
    *,
    tag: str = "v1.0.0",
    caller: str | None = None,
    owner_authorized: bool = True,
    live: bool = False,
    allow_expression: bool = False,
    sandbox: str | None = None,
    extra_authorizations: tuple[dict, ...] = (),
) -> dict:
    """A *complete* authority-lock document for the simulated post-publication state.

    Starts from the committed lock (so the fail-closed schema checks of C13-R4-02 are
    exercised with real fields instead of a minimal fixture) and adds the published
    ``workflow_call`` workflow plus its owner authorization.  ``extra_authorizations`` /
    ``caller`` / ``tag`` / ``sandbox`` exist to build the crossed and mismatched inputs the
    round-4 review reproduced.
    """
    document = load_lock()
    repository = AUTHORITY_REPOSITORIES[authority_key]
    authority = document["authorities"][authority_key]
    authority["workflows"] = [
        item
        for item in authority["workflows"]
        if not (isinstance(item, dict) and item.get("path") == workflow_path)
    ]
    authority["workflows"].append(
        {
            "path": workflow_path,
            "sha256": "a" * 64,
            "workflow_call": True,
            "triggers": ["workflow_dispatch"],
        }
    )
    authority["reusable_workflow"] = {
        "path": workflow_path,
        "sha": workflow_sha,
        "tag": tag,
        "workflow_call": True,
        "reviewed_at_utc": REVIEWED_AT_UTC,
        "reviewed_by": "reviewer (base/head named in the install PR)",
    }
    document["install_authorization"] = []
    if owner_authorized:
        entry = {
            "caller": caller or REVIEWED_CALLER_BY_AUTHORITY[authority_key],
            "authority_repository": repository,
            "reusable_workflow_path": workflow_path,
            "owner_authorized": True,
            "authorized_at_utc": REVIEWED_AT_UTC,
        }
        if live:
            entry["live_execution_authorized"] = True
        if allow_expression:
            entry["allow_expression_inputs"] = True
        if sandbox is not None:
            entry["sandbox_repository"] = sandbox
        document["install_authorization"].append(entry)
    document["install_authorization"].extend(extra_authorizations)
    return document


def write_lock_document(tmp: Path, document: dict, name: str = "authority-lock.json") -> Path:
    target = tmp / name
    target.write_text(json.dumps(document, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return target


def find_shared_agent_local() -> Path | None:
    for base in (REPO_ROOT, *REPO_ROOT.parents):
        for candidate in (base / ".agent-local", base):
            if candidate.name == ".agent-local" and (candidate / "taskpack").is_dir():
                return candidate
    return None


def authority_clone() -> Path | None:
    """The C12 pinned authority checkout, when the shared `.agent-local` is present."""
    shared = find_shared_agent_local()
    if shared is None:
        return None
    candidate = shared / "build" / "C12" / "authority-UpstreamSync"
    return candidate if candidate.is_dir() else None
