"""Shared harness for the upstream-sync dry-run tests.

No network: the "upstream" is a real local bare git repository and the "GitHub API" is
an in-process fake.  ``independent_task_id`` deliberately re-implements the protocol
hash from :file:`PROTOCOL.md` with plain ``hashlib``/``json`` so a bug in
``scan.compute_task_id`` cannot make its own test pass.
"""

from __future__ import annotations

import hashlib
import json
import subprocess
import sys
from dataclasses import dataclass, field
from datetime import datetime, timedelta, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
TOOL_DIR = HERE.parent
REPO_ROOT = TOOL_DIR.parents[1]
if str(TOOL_DIR) not in sys.path:
    sys.path.insert(0, str(TOOL_DIR))


def find_shared_agent_local() -> Path | None:
    """Locate the shared ``.agent-local`` directory (works from a git worktree too)."""
    for base in (REPO_ROOT, *REPO_ROOT.parents):
        for candidate in (base / ".agent-local", base):
            if candidate.name == ".agent-local" and (candidate / "taskpack").is_dir():
                return candidate
    return None

import config as consumer_config  # noqa: E402
import disposition  # noqa: E402
import gh_client  # noqa: E402
import ledger as ledger_module  # noqa: E402
import mirror as mirror_module  # noqa: E402
import scan as scan_module  # noqa: E402

TARGET_REPO = "Shawlaw/CamDeck"
UPSTREAM_REPO = "lovemelong1/CamDeck"


def note(message: str) -> None:
    """Print an assertion/reason line so the raw unittest log is self-explanatory."""
    print(message)
    sys.stdout.flush()


def git(cwd: Path, *args: str, check: bool = True) -> str:
    completed = subprocess.run(
        ["git", *args],
        cwd=str(cwd),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    if check and completed.returncode != 0:
        raise AssertionError(
            f"git {' '.join(args)} failed in {cwd}: {completed.stderr.strip()}"
        )
    return completed.stdout.strip()


class BareUpstream:
    """A local bare repository plus a work tree used to synthesise commits."""

    def __init__(self, root: Path, *, branch: str = "main") -> None:
        self.root = Path(root)
        self.root.mkdir(parents=True, exist_ok=True)
        self.branch = branch
        self.bare = self.root / "upstream.git"
        self.work = self.root / "work"
        git(self.root, "init", "--bare", "--initial-branch", branch, str(self.bare))
        git(self.root, "init", "--initial-branch", branch, str(self.work))
        for key, value in (
            ("user.name", "Synthetic Upstream"),
            ("user.email", "synthetic@example.invalid"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
            ("init.defaultBranch", branch),
        ):
            git(self.work, "config", key, value)
        git(self.work, "remote", "add", "origin", str(self.bare))
        self._counter = 0

    def commit(self, message: str, *, files: dict[str, str] | None = None) -> str:
        self._counter += 1
        if files is None:
            files = {f"file-{self._counter}.txt": f"content {self._counter}\n"}
        for name, content in files.items():
            target = self.work / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(content, encoding="utf-8")
        git(self.work, "add", "-A")
        git(self.work, "commit", "--no-gpg-sign", "-m", message)
        return git(self.work, "rev-parse", "HEAD")

    def push(self, *, force: bool = False) -> None:
        args = ["push", "origin", f"HEAD:refs/heads/{self.branch}"]
        if force:
            args.insert(1, "--force")
        git(self.work, *args)

    def reset_to(self, sha: str) -> None:
        git(self.work, "reset", "--hard", sha)

    def tag(self, name: str, *, target: str = "HEAD", annotated: bool = True) -> None:
        if annotated:
            git(self.work, "tag", "-a", "-m", f"synthetic tag {name}", name, target)
        else:
            git(self.work, "tag", name, target)

    def move_tag(self, name: str, *, target: str, annotated: bool = True) -> None:
        if annotated:
            git(self.work, "tag", "-f", "-a", "-m", f"synthetic tag {name}", name, target)
        else:
            git(self.work, "tag", "-f", name, target)

    def push_tags(self, *, force: bool = False) -> None:
        args = ["push", "origin", "--tags"]
        if force:
            args.append("--force")
        git(self.work, *args)

    def resolve(self, ref: str) -> str:
        return git(self.work, "rev-parse", "--verify", f"{ref}^{{commit}}")


def independent_task_id(
    *,
    source: str,
    target_repo: str,
    upstream_repo: str,
    ref: str,
    from_sha: str | None,
    to_sha: str,
    event_kind: str,
    event_key: str,
) -> str:
    """Recompute the protocol identity with plain stdlib (test-side, independent)."""
    components = [source, target_repo, upstream_repo, ref, from_sha, to_sha, event_kind, event_key]
    serialized = json.dumps(components, ensure_ascii=True, separators=(",", ":"))
    return "task-" + hashlib.sha256(serialized.encode("utf-8")).hexdigest()


class FakeClock:
    def __init__(self, start: datetime | None = None) -> None:
        self.current = start or datetime(2026, 12, 7, 0, 0, 0, tzinfo=timezone.utc)

    def __call__(self) -> datetime:
        return self.current

    def advance(self, seconds: float) -> None:
        self.current = self.current + timedelta(seconds=seconds)


@dataclass
class Harness:
    """Everything a scanner test needs; built around one local bare upstream."""

    root: Path
    upstream: BareUpstream
    ledger: ledger_module.Ledger
    mock: gh_client.MockGitHub
    backend: gh_client.MockBackend
    config: consumer_config.Config
    policy: consumer_config.Policy
    scanner: scan_module.Scanner
    clock: FakeClock
    upstream_id: str = "camdeck"
    extra_scanners: dict[str, scan_module.Scanner] = field(default_factory=dict)

    def rescan(self) -> scan_module.RunResult:
        return self.scanner.scan()

    def scanner_for(self, upstream_id: str) -> scan_module.Scanner:
        return self.scanner

    def issues(self) -> list[gh_client.Issue]:
        return self.mock.issues(TARGET_REPO)


def make_policy(
    *,
    repositories: tuple[str, ...] = (UPSTREAM_REPO,),
    refs: tuple[str, ...] = ("refs/heads/main", "refs/heads/master"),
    min_cooldown: int = 60,
    max_retry_after: int = 3600,
    server_backoff: int = 300,
    max_commits: int = 250,
    mirrors: dict[str, str] | None = None,
) -> consumer_config.Policy:
    return consumer_config.Policy(
        allowlist_repositories=repositories,
        allowlist_refs=refs,
        rate_limit=consumer_config.RateLimitPolicy(
            min_cooldown_seconds=min_cooldown,
            max_retry_after_seconds=max_retry_after,
            server_error_backoff_seconds=server_backoff,
        ),
        max_commits_per_task=max_commits,
        mirrors=dict(mirrors or {}),
    )


def make_config(
    *,
    target_repo: str = TARGET_REPO,
    upstream_id: str = "camdeck",
    upstream_repo: str = UPSTREAM_REPO,
    ref: str = "refs/heads/main",
    baseline: str = "explicit",
    priority: str = "P2",
    scan_owner: str = "local",
    execution_owner: str = "disabled",
    policy: consumer_config.Policy | None = None,
) -> consumer_config.Config:
    return consumer_config.Config(
        schema_version="1.0.0",
        repository=target_repo,
        scan_owner=scan_owner,
        execution_owner=execution_owner,
        priority=priority,
        state_mode="local",
        watch=consumer_config.WatchConfig(interval_hours=6),
        upstreams=(
            consumer_config.UpstreamConfig(
                id=upstream_id,
                repository=upstream_repo,
                ref=ref,
                track=("commits", "releases", "security"),
                baseline=baseline,
            ),
        ),
        config_path=None,
        policy=policy,
    )


def build_harness(
    tmp: Path,
    *,
    upstream: BareUpstream,
    config: consumer_config.Config | None = None,
    policy: consumer_config.Policy | None = None,
    clock: FakeClock | None = None,
    seed_cursor: str | None = None,
) -> Harness:
    policy = policy or make_policy()
    config = config or make_config(policy=policy)
    clock = clock or FakeClock()
    mock = gh_client.MockGitHub(repos=[config.repository])
    backend = gh_client.MockBackend(mock)
    ledger_dir = Path(tmp) / "ledger"
    ledger = ledger_module.Ledger.open(ledger_dir, now=clock)
    if seed_cursor is not None:
        ledger.append("cursor", {"upstream_id": config.upstreams[0].id, "sha": seed_cursor})
        ledger.append("baseline", {"upstream_id": config.upstreams[0].id, "sha": seed_cursor})
        ledger.write_snapshot()
    mirrors = {config.upstreams[0].id: upstream.bare}
    scanner = scan_module.Scanner(
        config,
        policy=policy,
        ledger=ledger,
        backend=backend,
        mirrors=mirrors,
        now=clock,
    )
    return Harness(
        root=Path(tmp),
        upstream=upstream,
        ledger=ledger,
        mock=mock,
        backend=backend,
        config=config,
        policy=policy,
        scanner=scanner,
        clock=clock,
        upstream_id=config.upstreams[0].id,
    )


def write_config(path: Path, **overrides: object) -> Path:
    """Write an authority-shaped config file (used by CLI tests)."""
    values = {
        "schema_version": "1.0.0",
        "repository": TARGET_REPO,
        "scan_owner": "local",
        "execution_owner": "disabled",
        "priority": "P2",
        "state_mode": "local",
        "interval_hours": 6,
        "upstream_id": "camdeck",
        "upstream_repo": UPSTREAM_REPO,
        "ref": "refs/heads/main",
        "baseline": "explicit",
    }
    values.update(overrides)
    text = (
        'schema_version = "{schema_version}"\n'
        'repository = "{repository}"\n'
        'scan_owner = "{scan_owner}"\n'
        'execution_owner = "{execution_owner}"\n'
        'priority = "{priority}"\n'
        'state_mode = "{state_mode}"\n'
        "\n[watch]\n"
        "interval_hours = {interval_hours}\n"
        "\n[[upstream]]\n"
        'id = "{upstream_id}"\n'
        'repository = "{upstream_repo}"\n'
        'ref = "{ref}"\n'
        'track = ["commits", "releases", "security"]\n'
        'baseline = "{baseline}"\n'
    ).format(**values)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


def write_policy(path: Path, *, repositories: tuple[str, ...] = (UPSTREAM_REPO,), **overrides: object) -> Path:
    values = {
        "repositories": ", ".join(f'"{name}"' for name in repositories),
        "refs": '"refs/heads/main", "refs/heads/master"',
        "min_cooldown_seconds": 60,
        "max_retry_after_seconds": 3600,
        "server_error_backoff_seconds": 300,
        "max_commits_per_task": 250,
    }
    values.update(overrides)
    text = (
        "schema_version = 1\n"
        "\n[allowlist]\n"
        "repositories = [{repositories}]\n"
        "refs = [{refs}]\n"
        "\n[rate_limit]\n"
        "min_cooldown_seconds = {min_cooldown_seconds}\n"
        "max_retry_after_seconds = {max_retry_after_seconds}\n"
        "server_error_backoff_seconds = {server_error_backoff_seconds}\n"
        "\n[scan]\n"
        "max_commits_per_task = {max_commits_per_task}\n"
    ).format(**values)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


def tool_module(name: str):
    return {
        "scan": scan_module,
        "ledger": ledger_module,
        "gh_client": gh_client,
        "disposition": disposition,
        "config": consumer_config,
        "mirror": mirror_module,
    }[name]
