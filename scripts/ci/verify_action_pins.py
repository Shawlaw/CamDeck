#!/usr/bin/env python3
"""Independently verify every GitHub Action pin used by this repository.

GitHub Actions are the one dependency that can execute arbitrary code with the
repository's token, so every ``uses:`` must name a full 40-character commit SHA of the
action's *own* repository and that SHA must be the commit the recorded tag actually
points at.  A copied SHA is worthless: this script resolves the tag again from GitHub
and from ``git ls-remote`` and compares.

What it checks (all must pass):

1. ``tools.lock.toml`` ``[github_actions]`` maps ``owner/repo@<40-hex>`` to a tag;
2. every ``uses:`` in ``.github/workflows/*.yml`` is present in that table and no
   floating tag/branch is referenced anywhere (no ``@v4``, no ``@main``);
3. the table covers every action used by the workflows;
4. the tag still resolves to the pinned commit (GitHub API, annotated tags peeled);
5. ``git ls-remote`` agrees (independent transport, no API);
6. the pinned commit exists in the action repository (``GET /commits/<sha>``).

Network is required for checks 3-6; run it on a machine that has ``gh auth login``
(or set ``GITHUB_TOKEN``) and ``git``.  It deliberately does not run inside the CI
workflows: CI must not depend on an unpinned moving API, and a reviewer re-runs this
command locally to reproduce the pin table in ``docs/ci/README.md``.

Usage::

    python scripts/ci/verify_action_pins.py                 # human table
    python scripts/ci/verify_action_pins.py --json out.json # + machine evidence
    python scripts/ci/verify_action_pins.py --workflows-only # offline syntax/lock check

Exit codes: 0 = every pin verified, 1 = mismatch/unpinned reference, 2 = usage error.
"""

from __future__ import annotations

import argparse
import http.client
import json
import os
import re
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
LOCK_FILE = REPO_ROOT / "tools.lock.toml"
WORKFLOW_DIR = REPO_ROOT / ".github" / "workflows"
API_ROOT = "https://api.github.com"

# owner/repo@<hex>  (the value is the tag, parsed separately)
PIN_KEY_RE = re.compile(r"^(?P<slug>[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)@(?P<sha>[0-9a-f]{40})$")
# owner/repo/.github/workflows/<name>.yml@<hex>: a reusable workflow, pinned the same way.
# The path is anchored to .github/workflows so a `src/watch.yml` masquerade is rejected.
REUSABLE_KEY_RE = re.compile(
    r"^(?P<slug>[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/\.github/workflows/"
    r"(?P<path>[^@\s]+\.ya?ml)@(?P<sha>[0-9a-f]{40})$"
)
USES_RE = re.compile(r"^\s*(?:-\s*)?uses:\s*[\"']?(?P<uses>[^\s\"'#]+)[\"']?\s*(?:#.*)?$", re.M)


class VerifyError(RuntimeError):
    """A pin could not be verified."""


def load_lock(path: Path = LOCK_FILE) -> dict[str, str]:
    import tomllib

    with path.open("rb") as handle:
        data = tomllib.load(handle)
    table = data.get("github_actions")
    if not isinstance(table, dict) or not table:
        raise VerifyError(f"{path}: missing or empty [github_actions] table")
    pins: dict[str, str] = {}
    for key, tag in table.items():
        if not isinstance(tag, str):
            raise VerifyError(f"{path}: {key!r} tag must be a string")
        match = PIN_KEY_RE.match(key)
        if not match:
            raise VerifyError(f"{path}: {key!r} is not 'owner/repo@<40-hex commit sha>'")
        pins[key] = tag
    return pins


def collect_uses(workflow_dir: Path = WORKFLOW_DIR) -> list[dict[str, str]]:
    if not workflow_dir.is_dir():
        raise VerifyError(f"no workflow directory at {workflow_dir}")
    found: list[dict[str, str]] = []
    for path in sorted(workflow_dir.glob("*.yml")) + sorted(workflow_dir.glob("*.yaml")):
        text = path.read_text(encoding="utf-8")
        for line_no, line in enumerate(text.splitlines(), start=1):
            match = USES_RE.match(line)
            if match:
                found.append(
                    {"file": path.name, "line": str(line_no), "uses": match.group("uses")}
                )
    return found


def load_workflow_pins(path: Path = LOCK_FILE) -> dict[str, str]:
    """Reusable workflows the repository is allowed to call (empty until one is published)."""
    import tomllib

    with path.open("rb") as handle:
        data = tomllib.load(handle)
    table = data.get("reusable_workflows") or {}
    if not isinstance(table, dict):
        raise VerifyError(f"{path}: [reusable_workflows] must be a table")
    pins: dict[str, str] = {}
    for key, tag in table.items():
        if not isinstance(tag, str):
            raise VerifyError(f"{path}: {key!r} tag must be a string")
        if REUSABLE_KEY_RE.match(key) is None:
            raise VerifyError(
                f"{path}: {key!r} is not 'owner/repo/.github/workflows/name.yml@<40-hex sha>'"
            )
        pins[key] = tag
    return pins


def check_uses(
    pins: dict[str, str],
    workflow_pins: dict[str, str],
    uses_entries: list[dict[str, str]],
) -> list[str]:
    problems: list[str] = []
    used_actions: set[str] = set()
    used_workflows: set[str] = set()
    for entry in uses_entries:
        ref = entry["uses"]
        where = f"{entry['file']}:{entry['line']}"
        if ref.startswith("./") or ref.startswith("docker://"):
            # Local composite actions are reviewed as source; container actions are not
            # used by this repository at all (and a reusable workflow is not a container).
            problems.append(f"{where}: unsupported uses reference {ref!r}")
            continue
        if REUSABLE_KEY_RE.match(ref):
            if ref not in workflow_pins:
                problems.append(
                    f"{where}: reusable workflow {ref!r} is not recorded in "
                    "tools.lock.toml [reusable_workflows]"
                )
                continue
            used_workflows.add(ref)
            continue
        name, _, rev = ref.partition("@")
        key = f"{name}@{rev}"
        if not rev:
            problems.append(f"{where}: {ref!r} has no ref")
            continue
        if not re.fullmatch(r"[0-9a-f]{40}", rev):
            problems.append(f"{where}: {ref!r} is not pinned to a 40-hex commit SHA")
            continue
        if key not in pins:
            problems.append(f"{where}: {ref!r} is not recorded in tools.lock.toml")
            continue
        used_actions.add(ref)
    unused_actions = sorted(set(pins) - used_actions)
    if unused_actions:
        problems.append(
            "tools.lock.toml pins actions not used by any workflow: " + ", ".join(unused_actions)
        )
    unused_workflows = sorted(set(workflow_pins) - used_workflows)
    if unused_workflows:
        problems.append(
            "tools.lock.toml reusable-workflow pins not used by any workflow: "
            + ", ".join(unused_workflows)
        )
    return problems


def _request(url: str, token: str | None) -> dict:
    request = urllib.request.Request(url)
    request.add_header("Accept", "application/vnd.github+json")
    request.add_header("X-GitHub-Api-Version", "2022-11-28")
    request.add_header("User-Agent", "camdeck-fork-ci-pin-verifier")
    if token:
        request.add_header("Authorization", f"Bearer {token}")
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return json.loads(response.read().decode("utf-8"))
    except urllib.error.HTTPError as exc:  # pragma: no cover - network dependent
        body = exc.read().decode("utf-8", "replace")[:200]
        raise VerifyError(f"GET {url} -> HTTP {exc.code}: {body}") from exc
    except urllib.error.URLError as exc:  # pragma: no cover - network dependent
        raise VerifyError(f"GET {url} failed: {exc.reason}") from exc
    except (OSError, http.client.HTTPException) as exc:  # pragma: no cover - network dependent
        # RemoteDisconnected/ConnectionReset are not URLError subclasses; report them as a
        # transport failure instead of crashing with a traceback.
        raise VerifyError(f"GET {url} failed: {type(exc).__name__}: {exc}") from exc


def api_commit_for_tag(slug: str, tag: str, token: str | None) -> tuple[str, str]:
    """Return (commit sha, ref object type) for ``slug`` tag ``tag``, peeling annotated tags."""
    ref = _request(f"{API_ROOT}/repos/{slug}/git/ref/tags/{tag}", token)
    obj = ref.get("object") or {}
    sha, kind = obj.get("sha"), obj.get("type")
    if kind == "tag":
        annotated = _request(f"{API_ROOT}/repos/{slug}/git/tags/{sha}", token)
        sha, kind = (annotated.get("object") or {}).get("sha"), "annotated-tag"
    if not sha:
        raise VerifyError(f"{slug}: tag {tag} did not resolve to a commit")
    return sha, str(kind)


def git_ls_remote_commit(slug: str, tag: str, attempts: int = 3) -> str:
    if shutil.which("git") is None:
        raise VerifyError("git not found on PATH; cannot run the independent ls-remote check")
    last_error = ""
    for attempt in range(1, attempts + 1):
        try:
            completed = subprocess.run(
                [
                    "git",
                    "ls-remote",
                    f"https://github.com/{slug}.git",
                    f"refs/tags/{tag}",
                    f"refs/tags/{tag}^{{}}",
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
            )
        except subprocess.TimeoutExpired:
            last_error = "git ls-remote timed out after 60s"
            if attempt < attempts:
                time.sleep(2 * attempt)
            continue
        if completed.returncode == 0:
            peeled = None
            direct = None
            for line in completed.stdout.splitlines():
                sha, _, ref = line.partition("\t")
                if ref == f"refs/tags/{tag}^{{}}":
                    peeled = sha
                elif ref == f"refs/tags/{tag}":
                    direct = sha
            commit = peeled or direct
            if not commit:
                raise VerifyError(f"{slug}: git ls-remote has no refs/tags/{tag}")
            return commit
        last_error = completed.stderr.strip()[:200]
        if attempt < attempts:
            time.sleep(2 * attempt)
    raise VerifyError(
        f"git ls-remote {slug} failed after {attempts} attempts (network flake?): {last_error}"
    )


def verify_entry(key: str, tag: str, token: str | None) -> dict[str, object]:
    slug, _, sha = key.partition("@")
    record: dict[str, object] = {"action": slug, "tag": tag, "sha": sha}
    commit, ref_kind = api_commit_for_tag(slug, tag, token)
    record["api_ref_type"] = ref_kind
    record["api_commit"] = commit
    record["api_match"] = commit == sha
    ls_remote = git_ls_remote_commit(slug, tag)
    record["ls_remote_commit"] = ls_remote
    record["ls_remote_match"] = ls_remote == sha
    exists = _request(f"{API_ROOT}/repos/{slug}/commits/{sha}", token).get("sha")
    record["commit_exists"] = exists == sha
    if not (record["api_match"] and record["ls_remote_match"] and record["commit_exists"]):
        raise VerifyError(
            f"{key}: pin mismatch (tag {tag} -> api {commit}, ls-remote {ls_remote})"
        )
    return record


def verify_reusable_entry(key: str, tag: str, token: str | None) -> dict[str, object]:
    """Resolve a reusable-workflow pin over the network: tag, commit and workflow file.

    The offline ``--workflows-only`` mode can only check shape + lock coverage; a fabricated
    SHA or a path that does not exist at the pinned commit is caught here.
    """
    match = REUSABLE_KEY_RE.match(key)
    if match is None:
        raise VerifyError(f"{key!r} is not a reusable-workflow pin")
    slug, filename, sha = match.group("slug"), match.group("path"), match.group("sha")
    path = f".github/workflows/{filename}"
    record: dict[str, object] = {"repository": slug, "path": path, "tag": tag, "sha": sha}
    commit, ref_kind = api_commit_for_tag(slug, tag, token)
    record["api_ref_type"] = ref_kind
    record["api_commit"] = commit
    record["api_match"] = commit == sha
    ls_remote = git_ls_remote_commit(slug, tag)
    record["ls_remote_commit"] = ls_remote
    record["ls_remote_match"] = ls_remote == sha
    record["commit_exists"] = _request(f"{API_ROOT}/repos/{slug}/commits/{sha}", token).get("sha") == sha
    workflow = _request(f"{API_ROOT}/repos/{slug}/contents/{path}?ref={sha}", token)
    record["workflow_exists"] = (
        isinstance(workflow, dict) and workflow.get("type") == "file" and workflow.get("path") == path
    )
    if not (
        record["api_match"]
        and record["ls_remote_match"]
        and record["commit_exists"]
        and record["workflow_exists"]
    ):
        raise VerifyError(
            f"{key}: reusable workflow pin could not be proven (tag {tag} -> api {commit}, "
            f"ls-remote {ls_remote}, workflow_exists={record['workflow_exists']})"
        )
    return record


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--lock", type=Path, default=LOCK_FILE)
    parser.add_argument("--workflows", type=Path, default=WORKFLOW_DIR)
    parser.add_argument("--json", type=Path, default=None, help="write a JSON evidence record")
    parser.add_argument(
        "--workflows-only",
        action="store_true",
        help="offline: only check lock <-> workflow references (no network)",
    )
    parser.add_argument(
        "--token-env",
        default="GITHUB_TOKEN",
        help="environment variable holding a token (falls back to `gh auth token`)",
    )
    args = parser.parse_args(argv)

    try:
        pins = load_lock(args.lock)
        workflow_pins = load_workflow_pins(args.lock)
        uses_entries = collect_uses(args.workflows)
    except VerifyError as exc:
        print(f"FAIL {exc}", file=sys.stderr)
        return 2

    problems = check_uses(pins, workflow_pins, uses_entries)
    records: list[dict[str, object]] = []
    workflow_records: list[dict[str, object]] = []
    if problems:
        for problem in problems:
            print(f"FAIL {problem}", file=sys.stderr)
    elif not args.workflows_only:
        token = os.environ.get(args.token_env) or None
        if token is None and shutil.which("gh"):
            completed = subprocess.run(
                ["gh", "auth", "token"], capture_output=True, text=True, timeout=30
            )
            if completed.returncode == 0:
                token = completed.stdout.strip() or None
        for key, tag in sorted(pins.items()):
            try:
                record = verify_entry(key, tag, token)
            except VerifyError as exc:
                problems.append(str(exc))
                print(f"FAIL {exc}", file=sys.stderr)
                continue
            records.append(record)
            print(
                f"OK   {record['action']} {tag} = {record['sha']} "
                f"(api {record['api_commit']}, ls-remote {record['ls_remote_commit']})"
            )
        for key, tag in sorted(workflow_pins.items()):
            try:
                record = verify_reusable_entry(key, tag, token)
            except VerifyError as exc:
                problems.append(str(exc))
                print(f"FAIL {exc}", file=sys.stderr)
                continue
            workflow_records.append(record)
            print(
                f"OK   reusable {record['repository']}/{record['path']} {tag} = {record['sha']} "
                f"(api {record['api_commit']}, ls-remote {record['ls_remote_commit']}, "
                f"workflow_exists={record['workflow_exists']})"
            )

    evidence = {
        "schema": "camdeck.ci.action-pins/v1",
        "lock_file": str(args.lock.relative_to(REPO_ROOT)) if args.lock.is_relative_to(REPO_ROOT) else str(args.lock),
        "workflow_uses": uses_entries,
        "pins": records,
        "reusable_workflow_pins": workflow_pins,
        "reusable_workflow_records": workflow_records,
        "problems": problems,
        "verified": not problems,
        "checked_remotely": bool(records or workflow_records),
        "offline_only": args.workflows_only,
    }
    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(json.dumps(evidence, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    if problems:
        print(f"\nRESULT FAIL: {len(problems)} problem(s)", file=sys.stderr)
        return 1
    if args.workflows_only:
        print(
            f"\nRESULT PASS (offline): {len(pins)} action pins, {len(workflow_pins)} reusable "
            f"workflow pins, {len(uses_entries)} uses references consistent. Offline mode checks "
            "shape + lock coverage only; a full run resolves each tag to its commit and proves "
            "the workflow exists at the pinned SHA."
        )
    else:
        print(
            f"\nRESULT PASS: {len(records)} action pins and {len(workflow_records)} reusable "
            "workflow pins independently verified against their tags"
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
