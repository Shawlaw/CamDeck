"""Mock GitHub API and CLI boundary behaviour (pagination, state, validation, parsing)."""

from __future__ import annotations

import json
import subprocess
import unittest

import support
from support import note

import gh_client
from gh_client import (
    CliBackend,
    MockBackend,
    MockGitHub,
    NotFound,
    ServerError,
    classify,
    make_backend,
    parse_api_raw,
)

TARGET = "Shawlaw/CamDeck"


class MockApiTests(unittest.TestCase):
    def make(self, *, per_page: int = 30, issues: int = 0, state: str = "open") -> MockBackend:
        model = MockGitHub(repos=[TARGET], per_page=per_page)
        for index in range(issues):
            model.seed_issue(TARGET, title=f"issue {index}", body="body", state=state)
        return MockBackend(model)

    def test_p01_repo_lookup_and_not_found(self) -> None:
        backend = self.make()
        repo = backend.get_repo(TARGET)
        note("ASSERT the mock exposes canonical repository metadata")
        self.assertEqual(repo["full_name"], TARGET)
        self.assertEqual(repo["visibility"], "public")
        with self.assertRaises(NotFound):
            backend.get_repo("Nobody/Nothing")

    def test_p02_pagination_walks_all_pages(self) -> None:
        backend = self.make(per_page=2, issues=5)
        issues = list(backend.iter_issues(TARGET, state="all"))
        note(f"ASSERT pagination returns every issue (got {len(issues)} of 5)")
        self.assertEqual([issue.number for issue in issues], [1, 2, 3, 4, 5])
        paths = [request["path"] for request in backend.model.requests]
        self.assertEqual(paths.count(f"/repos/{TARGET}/issues"), 3)

    def test_p03_state_filter(self) -> None:
        backend = self.make(per_page=10)
        backend.model.seed_issue(TARGET, title="open one", body="x", state="open")
        backend.model.seed_issue(TARGET, title="closed one", body="y", state="closed")
        self.assertEqual([issue.state for issue in backend.iter_issues(TARGET, state="open")], ["open"])
        self.assertEqual([issue.state for issue in backend.iter_issues(TARGET, state="closed")], ["closed"])
        self.assertEqual(len(list(backend.iter_issues(TARGET, state="all"))), 2)
        note("ASSERT state=open/closed/all filtering matches GitHub semantics")

    def test_p04_create_and_close(self) -> None:
        backend = self.make()
        issue = backend.create_issue(TARGET, title="hello", body="world", labels=("upstream-sync",))
        note("ASSERT issue creation assigns the next number and records labels")
        self.assertEqual(issue.number, 1)
        self.assertEqual(issue.state, "open")
        self.assertEqual(issue.labels, ("upstream-sync",))
        backend.model.close_issue(TARGET, issue.number)
        self.assertEqual(backend.model.issues(TARGET)[0].state, "closed")

    def test_p05_invalid_create_is_a_server_error(self) -> None:
        backend = self.make()
        note("ASSERT a 422 validation failure is surfaced, never treated as success")
        with self.assertRaises(ServerError):
            backend.create_issue(TARGET, title="", body="x")

    def test_p06_offhost_requests_refused(self) -> None:
        model = MockGitHub(repos=[TARGET])
        note("ASSERT the mock transport refuses non-GitHub hosts")
        with self.assertRaises(gh_client.NetworkError):
            model.request("GET", "https://evil.example.com/repos/x/y")

    def test_p07_failure_queue_and_crash(self) -> None:
        backend = self.make()
        backend.model.enqueue(503, payload={"message": "unavailable"})
        with self.assertRaises(ServerError):
            backend.get_repo(TARGET)
        backend.model.enqueue_crash_after_create()
        with self.assertRaises(gh_client.CrashInjected):
            backend.create_issue(TARGET, title="t", body="b")
        note("ASSERT queued failures and the post-write crash are one-shot")
        self.assertEqual(len(backend.model.issues(TARGET)), 1)


class ParsingTests(unittest.TestCase):
    def test_q01_lf_only_raw_output(self) -> None:
        raw = "HTTP/2.0 200 OK\nContent-Type: application/json\n\n{\"a\": 1}"
        response = parse_api_raw(raw)
        note("ASSERT gh --include output parses with LF-only line endings (Windows text mode)")
        self.assertEqual(response.status, 200)
        self.assertEqual(classify(response), {"a": 1})

    def test_q02_non_json_body_is_kept_as_text(self) -> None:
        raw = "HTTP/2.0 502 Bad Gateway\n\nupstream unavailable"
        response = parse_api_raw(raw)
        with self.assertRaises(ServerError):
            classify(response)
        note("ASSERT a non-JSON error body still classifies by status")

    def test_q03_make_backend(self) -> None:
        model = MockGitHub(repos=[TARGET])
        self.assertIsInstance(make_backend("mock", mock=model), MockBackend)
        self.assertIsInstance(make_backend("cli"), CliBackend)
        note("ASSERT backends are swappable through the factory")

    def test_q04_cli_backend_read_commands(self) -> None:
        calls: list[list[str]] = []

        def runner(args, stdin=None):
            calls.append(list(args))
            payload = json.dumps(
                [
                    {
                        "number": 1,
                        "title": "t",
                        "body": "b",
                        "state": "open",
                        "html_url": "https://github.com/o/r/issues/1",
                        "labels": [],
                    }
                ]
            )
            return subprocess.CompletedProcess(
                list(args), 0, stdout=f"HTTP/2.0 200 OK\r\n\r\n{payload}", stderr=""
            )

        backend = CliBackend(runner=runner)
        issues = list(backend.iter_issues(TARGET, state="all"))
        note("ASSERT read-only issue listing issues a pinned gh api GET with no shell")
        self.assertEqual(len(issues), 1)
        joined = " ".join(calls[0])
        self.assertIn("gh api", joined)
        self.assertIn("state=all", joined)
        self.assertNotIn(";", joined)


if __name__ == "__main__":
    unittest.main(verbosity=2)
