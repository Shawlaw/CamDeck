"""Read-only git plumbing over a local mirror of an upstream repository.

The consumer never clones, fetches or executes anything from an upstream repository.
It reads a mirror that an operator already keeps (e.g.
``.agent-local/upstream-sync/mirrors/camdeck.git``) with four plumbing commands and
nothing else:

* ``git symbolic-ref`` — resolve the mirror's default branch;
* ``git rev-parse`` — resolve a full ref to a commit SHA;
* ``git merge-base --is-ancestor`` — fast-forward vs. history rewrite;
* ``git rev-list`` — the commit range, bounded;
* ``git cat-file -e`` — does the stored cursor still exist?

No ``git show``, ``git diff``, ``git log``, hooks, filters, submodules or pager are used,
so untrusted commit messages/diffs can never become scanner input.  This module does not
interpret file contents at all.
"""

from __future__ import annotations

import subprocess
from dataclasses import dataclass, field
from pathlib import Path

MAX_COMMITS_PER_QUERY = 250
GIT_TIMEOUT_SECONDS = 120

#: The only git subcommands this consumer may run (asserted by the hostile-input test).
ALLOWED_SUBCOMMANDS = ("symbolic-ref", "rev-parse", "merge-base", "rev-list", "cat-file")


class MirrorError(Exception):
    """The mirror is missing/unreadable or a git plumbing call failed."""


@dataclass
class GitMirror:
    """A local bare (or normal) repository used as the read-only upstream view."""

    path: Path
    commands: list[tuple[str, ...]] = field(default_factory=list)

    def __post_init__(self) -> None:
        self.path = Path(self.path)
        if not self.path.is_dir():
            raise MirrorError(f"{self.path}: mirror directory does not exist")

    def _run(self, *args: str) -> str:
        subcommand = args[0] if args else ""
        if subcommand not in ALLOWED_SUBCOMMANDS:
            raise MirrorError(f"refusing to run git {subcommand!r}: not an allowed read-only probe")
        self.commands.append(args)
        completed = subprocess.run(
            ["git", *args],
            cwd=str(self.path),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=GIT_TIMEOUT_SECONDS,
            check=False,
        )
        if completed.returncode != 0:
            message = (completed.stderr or "").strip().splitlines()
            detail = message[0] if message else f"git exited {completed.returncode}"
            raise MirrorError(f"git {' '.join(args)} failed in {self.path}: {detail}")
        return completed.stdout.strip()

    # -- refs --------------------------------------------------------------
    def default_ref(self) -> str:
        """Resolve the mirror's symbolic ``HEAD`` to a fully qualified branch ref."""
        ref = self._run("symbolic-ref", "HEAD")
        if not ref.startswith("refs/heads/"):
            raise MirrorError(f"{self.path}: HEAD does not point at a local branch ({ref!r})")
        return ref

    def resolve(self, ref: str) -> str:
        """Resolve ``refs/heads/*``/``refs/tags/*`` (annotated tags are peeled) to a commit."""
        if not ref.startswith(("refs/heads/", "refs/tags/")):
            raise MirrorError(f"refusing to resolve non-allowlisted ref {ref!r}")
        sha = self._run("rev-parse", "--verify", f"{ref}^{{commit}}")
        return sha.strip()

    def head(self) -> str:
        return self._run("rev-parse", "--verify", "HEAD^{commit}").strip()

    # -- history -----------------------------------------------------------
    def object_exists(self, sha: str) -> bool:
        try:
            self._run("cat-file", "-e", f"{sha}^{{commit}}")
            return True
        except MirrorError:
            return False

    def is_ancestor(self, older: str, newer: str) -> bool:
        """``True`` when ``older`` is reachable from ``newer`` (fast-forward)."""
        self.commands.append(("merge-base", "--is-ancestor", older, newer))
        completed = subprocess.run(
            ["git", "merge-base", "--is-ancestor", older, newer],
            cwd=str(self.path),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=GIT_TIMEOUT_SECONDS,
            check=False,
        )
        if completed.returncode == 0:
            return True
        if completed.returncode == 1:
            return False
        message = (completed.stderr or "").strip().splitlines()
        raise MirrorError(
            f"git merge-base failed in {self.path}: {message[0] if message else completed.returncode}"
        )

    def commits_between(self, from_sha: str | None, to_sha: str, limit: int) -> list[str]:
        """Commits reachable from ``to_sha`` but not ``from_sha``, oldest first.

        ``from_sha=None`` means "no known baseline": the window is the single newest
        commit, because enumerating an unbounded first-run history is not a task.
        """
        if from_sha is None:
            return [to_sha]
        if not self.object_exists(from_sha):
            raise MirrorError(
                f"{from_sha}: stored cursor no longer exists in {self.path} (history rewrite)"
            )
        output = self._run("rev-list", "--reverse", f"{from_sha}..{to_sha}")
        commits = [line.strip() for line in output.splitlines() if line.strip()]
        return commits[:limit]

    # -- evidence ----------------------------------------------------------
    def used_only_allowed_subcommands(self) -> bool:
        return all(command and command[0] in ALLOWED_SUBCOMMANDS for command in self.commands)
