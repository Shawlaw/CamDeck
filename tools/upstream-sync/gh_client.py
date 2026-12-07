"""GitHub API boundary for the CamDeck upstream-sync consumer.

Two interchangeable backends:

* ``MockBackend`` — an **in-process** fake GitHub REST API.  No socket, no token, no
  network.  Tests drive the production code path through it, including pagination
  ``Link`` headers, 401/403/429/5xx responses and injected crashes.
* ``CliBackend`` — a thin wrapper over the real ``gh api`` command.  It is read-only by
  default: ``create_issue`` refuses unless the caller explicitly opted in with
  ``--allow-create``.  Tokens stay in the ``gh`` credential store; they never appear in
  argv, the environment, logs or fixtures.

Response classification is shared by both backends and is a security boundary, not a
convenience: a rate limit or a 5xx must never be mistaken for "no upstream changes",
and a 401 must never be retried as if it were transient.
"""

from __future__ import annotations

import json
import re
import subprocess
from collections.abc import Iterator, Mapping, Sequence
from dataclasses import dataclass
from typing import Any
from urllib.parse import parse_qs, urlparse

API_HOST = "api.github.com"
API_ROOT = f"https://{API_HOST}"
DEFAULT_PER_PAGE = 30
MAX_PAGINATION_PAGES = 1000


# --------------------------------------------------------------------------
# errors
# --------------------------------------------------------------------------
class GitHubError(Exception):
    """Base class for GitHub boundary failures."""


class NetworkError(GitHubError):
    """Transport-level failure (no usable HTTP response)."""


class Unauthorized(GitHubError):
    """401/403 authentication failure; retrying will not help."""


class Forbidden(GitHubError):
    """403 that is not a rate limit; a policy refusal."""


class RateLimited(GitHubError):
    """429, or 403 with rate-limit headers/secondary-limit body."""

    def __init__(self, message: str, *, retry_after: int | None = None) -> None:
        super().__init__(message)
        self.retry_after = retry_after


class NotFound(GitHubError):
    """404."""


class ServerError(GitHubError):
    """5xx or an unusable success payload."""

    def __init__(self, message: str, *, status: int = 0) -> None:
        super().__init__(message)
        self.status = status


class ReadOnlyRefusal(GitHubError):
    """Write attempted without an explicit ``--allow-create`` opt-in."""


class CrashInjected(BaseException):
    """Simulated process death inside the fake API (tests only).

    Derives from ``BaseException`` on purpose: production code must not be able to
    swallow it with ``except Exception``; the test asserts that no ledger write follows.
    """


# --------------------------------------------------------------------------
# value objects
# --------------------------------------------------------------------------
@dataclass(frozen=True, slots=True)
class Response:
    status: int
    headers: dict[str, str]
    payload: Any

    def header(self, name: str) -> str | None:
        lowered = name.lower()
        for key, value in self.headers.items():
            if key.lower() == lowered:
                return value
        return None


@dataclass(frozen=True, slots=True)
class Issue:
    number: int
    title: str
    body: str
    state: str
    html_url: str
    labels: tuple[str, ...] = ()

    def as_dict(self) -> dict[str, Any]:
        return {
            "number": self.number,
            "title": self.title,
            "body": self.body,
            "state": self.state,
            "html_url": self.html_url,
            "labels": list(self.labels),
        }


# --------------------------------------------------------------------------
# response classification (shared boundary)
# --------------------------------------------------------------------------
_RATE_LIMIT_BODY = re.compile(
    r"rate limit|secondary rate|abuse detection|too many requests", re.IGNORECASE
)


def parse_retry_after(value: str | None) -> int | None:
    """Accept delta-seconds or an HTTP-date; return seconds (best effort)."""
    if not value:
        return None
    value = value.strip()
    if value.isdigit():
        return int(value)
    # HTTP-date form: "Wed, 21 Oct 2015 07:28:00 GMT" — compute a non-negative delta.
    from datetime import datetime, timezone
    from email.utils import parsedate_to_datetime

    try:
        moment = parsedate_to_datetime(value)
    except (TypeError, ValueError):
        return None
    if moment.tzinfo is None:
        moment = moment.replace(tzinfo=timezone.utc)
    delta = (moment - datetime.now(timezone.utc)).total_seconds()
    return max(0, int(delta))


def classify(response: Response) -> Any:
    """Return the response payload or raise the matching error; the single classifier."""
    status = response.status
    if 200 <= status < 300:
        if response.payload is None:
            raise ServerError(f"HTTP {status} with an empty payload")
        return response.payload
    if status in (401,):
        raise Unauthorized(f"GitHub rejected the credentials (HTTP {status})")
    if status == 403:
        retry_after = parse_retry_after(response.header("retry-after"))
        remaining = response.header("x-ratelimit-remaining")
        body_text = response.payload if isinstance(response.payload, str) else json.dumps(
            response.payload, ensure_ascii=True
        )
        if retry_after is not None or (remaining is not None and remaining.strip() == "0") or (
            _RATE_LIMIT_BODY.search(body_text or "")
        ):
            raise RateLimited(
                f"GitHub rate limit (HTTP 403); retry after {retry_after} seconds",
                retry_after=retry_after,
            )
        raise Forbidden("GitHub refused the request (HTTP 403)")
    if status == 429:
        raise RateLimited(
            f"GitHub rate limit (HTTP {status})",
            retry_after=parse_retry_after(response.header("retry-after")),
        )
    if status == 404:
        raise NotFound("GitHub resource not found (HTTP 404)")
    if 500 <= status < 600:
        raise ServerError(f"GitHub server error (HTTP {status})", status=status)
    raise ServerError(f"unexpected GitHub response (HTTP {status})", status=status)


def parse_link_next(header: str | None, *, allowed_host: str = API_HOST) -> str | None:
    """Extract the ``rel="next"`` URL from a Link header, rejecting off-host URLs."""
    if not header:
        return None
    for part in header.split(","):
        match = re.match(r'\s*<([^>]+)>\s*;\s*(.*)', part)
        if not match:
            continue
        url, params = match.group(1), match.group(2)
        if 'rel="next"' not in params and "rel=next" not in params:
            continue
        parsed = urlparse(url)
        if parsed.scheme != "https" or parsed.netloc != allowed_host:
            raise NetworkError(
                f"refusing pagination link outside {allowed_host!r}: {parsed.scheme}://{parsed.netloc}"
            )
        return url
    return None


def parse_api_raw(raw: str) -> Response:
    """Parse ``gh api --include`` output: status line, headers, JSON body."""
    head, _, body = raw.partition("\r\n\r\n")
    if not body:
        head, _, body = raw.partition("\n\n")
    lines = head.replace("\r\n", "\n").split("\n")
    status_line = lines[0].strip()
    match = re.match(r"HTTP/\d(?:\.\d)?\s+(\d{3})", status_line)
    if not match:
        raise NetworkError(f"unparsable gh api output: {status_line[:80]!r}")
    status = int(match.group(1))
    headers: dict[str, str] = {}
    for line in lines[1:]:
        if ":" not in line:
            continue
        name, value = line.split(":", 1)
        headers[name.strip()] = value.strip()
    body = body.strip()
    payload: Any
    if not body:
        payload = None
    else:
        try:
            payload = json.loads(body)
        except json.JSONDecodeError:
            payload = body
    return Response(status=status, headers=headers, payload=payload)


# --------------------------------------------------------------------------
# fake GitHub REST API (in-process, no socket)
# --------------------------------------------------------------------------
class MockGitHub:
    """In-memory model of the small GitHub REST surface the consumer uses.

    ``request`` returns a :class:`Response` (including ``Link`` headers) and can be
    queued with failures or a crash after a successful write.  The consumer code cannot
    tell it apart from a real transport, which is what makes the dry-run meaningful.
    """

    def __init__(self, *, repos: Sequence[str] = (), per_page: int = DEFAULT_PER_PAGE) -> None:
        self.repos: dict[str, dict[str, Any]] = {}
        self._issues: dict[str, list[dict[str, Any]]] = {}
        self._next_number: dict[str, int] = {}
        self.per_page = per_page
        self.requests: list[dict[str, Any]] = []
        self.failures: list[dict[str, Any]] = []
        self.crash_after_create: int | None = None
        self.crash_thrown = False
        for full_name in repos:
            self.add_repo(full_name)

    # -- model management --------------------------------------------------
    def add_repo(self, full_name: str, *, private: bool = False, default_branch: str = "main") -> None:
        self.repos[full_name] = {
            "full_name": full_name,
            "private": private,
            "visibility": "private" if private else "public",
            "default_branch": default_branch,
        }
        self._issues.setdefault(full_name, [])
        self._next_number.setdefault(full_name, 1)

    def seed_issue(
        self,
        repo: str,
        *,
        title: str,
        body: str,
        state: str = "open",
        labels: Sequence[str] = (),
    ) -> Issue:
        if repo not in self.repos:
            raise NotFound(f"{repo}: unknown repository")
        number = self._next_number[repo]
        self._next_number[repo] = number + 1
        record = {
            "number": number,
            "title": title,
            "body": body,
            "state": state,
            "html_url": f"https://github.com/{repo}/issues/{number}",
            "labels": [{"name": label} for label in labels],
        }
        self._issues[repo].append(record)
        return self._to_issue(record)

    def issues(self, repo: str) -> list[Issue]:
        return [self._to_issue(item) for item in self._issues[repo]]

    def close_issue(self, repo: str, number: int) -> None:
        for item in self._issues[repo]:
            if item["number"] == number:
                item["state"] = "closed"
                return
        raise NotFound(f"{repo}#{number}: unknown issue")

    def set_issue_body(self, repo: str, number: int, body: str) -> None:
        """Edit an issue body (e.g. a human appending display-only context)."""
        for item in self._issues[repo]:
            if item["number"] == number:
                item["body"] = body
                return
        raise NotFound(f"{repo}#{number}: unknown issue")

    # -- failure injection -------------------------------------------------
    def enqueue(self, status: int, *, headers: Mapping[str, str] | None = None, payload: Any = None) -> None:
        self.failures.append(
            {"status": status, "headers": dict(headers or {}), "payload": payload}
        )

    def enqueue_crash_after_create(self, times: int = 1) -> None:
        self.crash_after_create = times

    # -- transport ---------------------------------------------------------
    @staticmethod
    def _to_issue(record: Mapping[str, Any]) -> Issue:
        return Issue(
            number=record["number"],
            title=record["title"],
            body=record["body"],
            state=record["state"],
            html_url=record["html_url"],
            labels=tuple(label["name"] for label in record["labels"]),
        )

    def request(self, method: str, url: str, *, body: Mapping[str, Any] | None = None) -> Response:
        parsed = urlparse(url)
        if parsed.netloc != API_HOST:
            raise NetworkError(f"refusing non-GitHub host {parsed.netloc!r}")
        path = parsed.path.rstrip("/")
        query = parse_qs(parsed.query)
        self.requests.append({"method": method, "path": path, "query": query, "url": url})
        if self.failures:
            failure = self.failures.pop(0)
            return Response(failure["status"], failure["headers"], failure["payload"])

        repo_match = re.fullmatch(r"/repos/([^/]+/[^/]+)", path)
        if method == "GET" and repo_match:
            repo = repo_match.group(1)
            if repo not in self.repos:
                return Response(404, {}, {"message": "Not Found"})
            return Response(200, {}, dict(self.repos[repo]))

        issues_match = re.fullmatch(r"/repos/([^/]+/[^/]+)/issues", path)
        if issues_match:
            repo = issues_match.group(1)
            if repo not in self.repos:
                return Response(404, {}, {"message": "Not Found"})
            if method == "GET":
                return self._list_issues(repo, query)
            if method == "POST":
                return self._create_issue(repo, body or {})
        return Response(404, {}, {"message": "Not Found"})

    def _list_issues(self, repo: str, query: Mapping[str, list[str]]) -> Response:
        state = (query.get("state") or ["open"])[0]
        per_page = int((query.get("per_page") or [str(self.per_page)])[0])
        page = int((query.get("page") or ["1"])[0])
        records = self._issues[repo]
        if state != "all":
            records = [item for item in records if item["state"] == state]
        start = (page - 1) * per_page
        window = records[start : start + per_page]
        payload = [
            {
                "number": item["number"],
                "title": item["title"],
                "body": item["body"],
                "state": item["state"],
                "html_url": item["html_url"],
                "labels": item["labels"],
            }
            for item in window
        ]
        headers: dict[str, str] = {}
        if start + per_page < len(records):
            next_url = (
                f"{API_ROOT}/repos/{repo}/issues?state={state}&per_page={per_page}&page={page + 1}"
            )
            headers["Link"] = f'<{next_url}>; rel="next"'
        return Response(200, headers, payload)

    def _create_issue(self, repo: str, body: Mapping[str, Any]) -> Response:
        title = body.get("title")
        issue_body = body.get("body")
        if not isinstance(title, str) or not title or not isinstance(issue_body, str):
            return Response(422, {}, {"message": "Validation Failed"})
        issue = self.seed_issue(
            repo,
            title=title,
            body=issue_body,
            state="open",
            labels=[str(label) for label in body.get("labels", [])],
        )
        payload = {
            "number": issue.number,
            "title": issue.title,
            "body": issue.body,
            "state": issue.state,
            "html_url": issue.html_url,
            "labels": [{"name": label} for label in issue.labels],
        }
        if self.crash_after_create is not None and self.crash_after_create > 0:
            self.crash_after_create -= 1
            self.crash_thrown = True
            raise CrashInjected("simulated process death after issue creation")
        return Response(201, {}, payload)


# --------------------------------------------------------------------------
# backends
# --------------------------------------------------------------------------
class GitHubBackend:
    """The consumer's only GitHub surface."""

    def get_repo(self, repo: str) -> dict[str, Any]:  # pragma: no cover - interface
        raise NotImplementedError

    def iter_issues(self, repo: str, *, state: str = "all") -> Iterator[Issue]:
        raise NotImplementedError

    def create_issue(
        self, repo: str, *, title: str, body: str, labels: Sequence[str] = ()
    ) -> Issue:
        raise NotImplementedError


class MockBackend(GitHubBackend):
    """Drives :class:`MockGitHub`; fully offline and socket-free."""

    def __init__(self, model: MockGitHub) -> None:
        self.model = model

    def get_repo(self, repo: str) -> dict[str, Any]:
        payload = classify(self.model.request("GET", f"{API_ROOT}/repos/{repo}"))
        return dict(payload) if isinstance(payload, dict) else {}

    def iter_issues(self, repo: str, *, state: str = "all") -> Iterator[Issue]:
        page = 1
        seen_pages = 0
        while True:
            url = f"{API_ROOT}/repos/{repo}/issues?state={state}&per_page={self.model.per_page}&page={page}"
            response = self.model.request("GET", url)
            payload = classify(response)
            if not isinstance(payload, list):
                raise ServerError("issues endpoint returned a non-array payload")
            for item in payload:
                yield Issue(
                    number=item["number"],
                    title=item["title"],
                    body=item["body"],
                    state=item["state"],
                    html_url=item["html_url"],
                    labels=tuple(label["name"] for label in item.get("labels", [])),
                )
            next_url = parse_link_next(response.header("Link"))
            if next_url is None:
                return
            seen_pages += 1
            if seen_pages > MAX_PAGINATION_PAGES:  # pragma: no cover - runaway server
                raise NetworkError("pagination did not terminate")
            page += 1

    def create_issue(self, repo: str, *, title: str, body: str, labels: Sequence[str] = ()) -> Issue:
        response = self.model.request(
            "POST",
            f"{API_ROOT}/repos/{repo}/issues",
            body={"title": title, "body": body, "labels": list(labels)},
        )
        payload = classify(response)
        if not isinstance(payload, dict):
            raise ServerError("issue creation returned a non-object payload")
        return Issue(
            number=payload["number"],
            title=payload["title"],
            body=payload["body"],
            state=payload["state"],
            html_url=payload["html_url"],
            labels=tuple(label["name"] for label in payload.get("labels", [])),
        )


class CliBackend(GitHubBackend):
    """``gh api`` backend: read-only unless ``allow_create`` was explicitly granted.

    ``runner`` is injectable so tests can prove the command shape and the read-only
    guard without executing ``gh`` or touching the network.
    """

    def __init__(
        self,
        *,
        allow_create: bool = False,
        runner: Any | None = None,
        gh_executable: str = "gh",
    ) -> None:
        self.allow_create = allow_create
        self.gh_executable = gh_executable
        self._runner = runner or self._default_runner

    @staticmethod
    def _default_runner(args: Sequence[str], stdin: str | None = None) -> subprocess.CompletedProcess[str]:
        # argv list, never a shell; the token stays in the gh credential store.
        return subprocess.run(
            list(args),
            input=stdin,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )

    def _run(self, args: Sequence[str], stdin: str | None = None) -> Response:
        completed = self._runner(args, stdin)
        raw = completed.stdout or ""
        if completed.returncode != 0 and not raw.lstrip().startswith("HTTP/"):
            detail = (completed.stderr or "").strip().splitlines()
            message = detail[0] if detail else f"gh exited {completed.returncode}"
            raise NetworkError(f"gh api failed: {message}")
        return parse_api_raw(raw)

    def get_repo(self, repo: str) -> dict[str, Any]:
        response = self._run([self.gh_executable, "api", "--include", f"repos/{repo}"])
        payload = classify(response)
        return dict(payload) if isinstance(payload, dict) else {}

    def iter_issues(self, repo: str, *, state: str = "all") -> Iterator[Issue]:
        page = 1
        seen_pages = 0
        while True:
            url = f"{API_ROOT}/repos/{repo}/issues?state={state}&per_page=100&page={page}"
            response = self._run([self.gh_executable, "api", "--include", url])
            payload = classify(response)
            if not isinstance(payload, list):
                raise ServerError("issues endpoint returned a non-array payload")
            for item in payload:
                yield Issue(
                    number=item["number"],
                    title=item["title"],
                    body=item["body"] or "",
                    state=item["state"],
                    html_url=item["html_url"],
                    labels=tuple(label["name"] for label in item.get("labels", [])),
                )
            next_url = parse_link_next(response.header("Link"))
            if next_url is None:
                return
            seen_pages += 1
            if seen_pages > MAX_PAGINATION_PAGES:  # pragma: no cover
                raise NetworkError("pagination did not terminate")
            page += 1

    def create_issue(self, repo: str, *, title: str, body: str, labels: Sequence[str] = ()) -> Issue:
        if not self.allow_create:
            raise ReadOnlyRefusal(
                "issue creation requires the explicit --allow-create opt-in "
                "(the default backend mode is read-only)"
            )
        payload = json.dumps({"title": title, "body": body, "labels": list(labels)})
        response = self._run(
            [
                self.gh_executable,
                "api",
                "--include",
                "--method",
                "POST",
                f"repos/{repo}/issues",
                "--input",
                "-",
            ],
            stdin=payload,
        )
        created = classify(response)
        if not isinstance(created, dict):
            raise ServerError("issue creation returned a non-object payload")
        return Issue(
            number=created["number"],
            title=created["title"],
            body=created.get("body") or "",
            state=created["state"],
            html_url=created["html_url"],
            labels=tuple(label["name"] for label in created.get("labels", [])),
        )


def make_backend(kind: str, *, mock: MockGitHub | None = None, allow_create: bool = False) -> GitHubBackend:
    """Factory used by ``scan.py``'s CLI (and by tests)."""
    if kind == "mock":
        if mock is None:
            raise GitHubError("mock backend requires an in-process MockGitHub model")
        return MockBackend(mock)
    if kind == "cli":
        return CliBackend(allow_create=allow_create)
    raise GitHubError(f"unknown backend {kind!r}; expected 'mock' or 'cli'")
