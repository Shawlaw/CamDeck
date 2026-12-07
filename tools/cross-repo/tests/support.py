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
