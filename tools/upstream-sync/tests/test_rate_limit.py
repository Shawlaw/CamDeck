"""Rate-limit / auth / server-error classification and cooldown behaviour (no busy loop)."""

from __future__ import annotations

import json
import subprocess
import tempfile
import unittest
from datetime import datetime, timedelta, timezone
from email.utils import format_datetime
from pathlib import Path

import support
from support import BareUpstream, FakeClock, build_harness, note

import gh_client
import scan
from gh_client import (
    CliBackend,
    Forbidden,
    NetworkError,
    RateLimited,
    ReadOnlyRefusal,
    ServerError,
    Unauthorized,
    classify,
    parse_api_raw,
    parse_link_next,
    parse_retry_after,
)

TARGET = support.TARGET_REPO


class MockFailureTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.tmp = Path(self._tmp.name)
        self.upstream = BareUpstream(self.tmp / "upstream")
        self.base = self.upstream.commit("baseline")
        self.upstream.push()
        self.clock = FakeClock()
        self.harness = build_harness(
            self.tmp / "harness",
            upstream=self.upstream,
            clock=self.clock,
            seed_cursor=self.base,
        )
        self.addCleanup(self.harness.ledger.close)

    def add_commit(self) -> None:
        self.upstream.commit("feat: new upstream work")
        self.upstream.push()

    def test_r01_403_retry_after_is_quota_wait_with_cooldown(self) -> None:
        self.add_commit()
        self.harness.mock.enqueue(
            403, headers={"Retry-After": "120"}, payload={"message": "API rate limit exceeded"}
        )

        result = self.harness.scanner.scan()

        note("ASSERT 403 + Retry-After -> QUOTA_WAIT, not 'no changes'")
        self.assertEqual(result.state, "QUOTA_WAIT")
        self.assertEqual(result.attempts, 1)
        expected = (self.clock.current + timedelta(seconds=120)).strftime("%Y-%m-%dT%H:%M:%SZ")
        self.assertEqual(result.next_eligible_at, expected)
        self.assertEqual(self.harness.issues(), [])
        self.assertEqual(self.harness.ledger.workflow_state(), "QUOTA_WAIT")
        self.assertEqual(self.harness.ledger.next_eligible_at(), expected)

        requests_before = len(self.harness.mock.requests)
        second = self.harness.scanner.scan()
        note("ASSERT a second scan during cooldown makes zero GitHub requests (no busy loop)")
        self.assertEqual(second.state, "QUOTA_WAIT")
        self.assertEqual(second.attempts, 0)
        self.assertEqual(len(self.harness.mock.requests), requests_before)

        self.clock.advance(121)
        third = self.harness.scanner.scan()
        note("ASSERT the scan resumes after the cooldown and creates the issue")
        self.assertEqual(third.state, "READY")
        self.assertEqual(len(third.created), 1)
        self.assertEqual(len(self.harness.issues()), 1)

    def test_r02_429_is_classified_and_uses_min_cooldown_floor(self) -> None:
        self.add_commit()
        self.harness.mock.enqueue(429, headers={"Retry-After": "5"}, payload={"message": "slow down"})
        result = self.harness.scanner.scan()
        note("ASSERT 429 -> QUOTA_WAIT with Retry-After raised to the 60s policy floor")
        self.assertEqual(result.state, "QUOTA_WAIT")
        expected = (self.clock.current + timedelta(seconds=60)).strftime("%Y-%m-%dT%H:%M:%SZ")
        self.assertEqual(result.next_eligible_at, expected)
        self.assertEqual(self.harness.issues(), [])

    def test_r03_401_is_blocked_not_retried(self) -> None:
        self.add_commit()
        self.harness.mock.enqueue(401, payload={"message": "Bad credentials"})
        result = self.harness.scanner.scan()
        note("ASSERT 401 -> BLOCKED (authentication failure is not transient)")
        self.assertEqual(result.state, "BLOCKED")
        self.assertEqual(result.attempts, 1)
        self.assertIn("401", result.reason)
        self.assertIn("credentials", result.reason.lower())
        self.assertEqual(self.harness.issues(), [])
        self.assertEqual(self.harness.ledger.workflow_state(), "BLOCKED")
        self.assertEqual(len(self.harness.mock.requests), 1)

    def test_r04_5xx_is_upstream_error_with_backoff(self) -> None:
        self.add_commit()
        self.harness.mock.enqueue(500, payload={"message": "boom"})
        result = self.harness.scanner.scan()
        note("ASSERT 5xx -> UPSTREAM_ERROR with backoff (never mistaken for 'no updates')")
        self.assertEqual(result.state, "UPSTREAM_ERROR")
        self.assertEqual(result.attempts, 1)
        expected = (self.clock.current + timedelta(seconds=300)).strftime("%Y-%m-%dT%H:%M:%SZ")
        self.assertEqual(result.next_eligible_at, expected)
        self.assertEqual(self.harness.issues(), [])
        self.assertEqual(self.harness.ledger.cursor("camdeck"), self.base)
        self.clock.advance(301)
        retry = self.harness.scanner.scan()
        self.assertEqual(retry.state, "READY")
        self.assertEqual(len(self.harness.issues()), 1)

    def test_r17_write_path_refuses_real_backend_under_disabled_config(self) -> None:
        self.add_commit()

        def must_not_call(*args, **kwargs):
            raise AssertionError("gh must not be called while execution_owner='disabled'")

        backend = CliBackend(allow_create=True, runner=must_not_call)
        scanner = scan.Scanner(
            self.harness.config,
            policy=self.harness.policy,
            ledger=self.harness.ledger,
            backend=backend,
            mirrors={self.harness.upstream_id: self.upstream.bare},
            now=self.clock,
        )
        result = scanner.scan()
        note("ASSERT the write path itself refuses a real backend while execution_owner=disabled")
        self.assertEqual(result.state, "BLOCKED")
        self.assertIn("execution_owner", result.reason)
        self.assertEqual(self.harness.issues(), [])
        self.assertFalse(any(r["method"] == "POST" for r in self.harness.mock.requests))

    def test_r18_write_path_refuses_backend_owner_mismatch(self) -> None:
        self.add_commit()
        calls: list = []

        def runner(args, stdin=None):
            calls.append(list(args))
            raise AssertionError("the backend runner must not be called on a refused pairing")

        cloud_config = support.make_config(execution_owner="cloud", scan_owner="disabled")
        scanner = scan.Scanner(
            cloud_config,
            policy=self.harness.policy,
            ledger=self.harness.ledger,
            backend=CliBackend(allow_create=True, runner=runner),
            mirrors={self.harness.upstream_id: self.upstream.bare},
            now=self.clock,
        )
        result = scanner.scan()
        note(
            "ASSERT the write path refuses a cli backend under execution_owner='cloud' "
            "without calling the runner"
        )
        self.assertEqual(result.state, "BLOCKED")
        self.assertIn("does not match", result.reason)
        self.assertIn("cloud", result.reason)
        self.assertEqual(calls, [])
        self.assertEqual(self.harness.issues(), [])


class ResponseClassifierTests(unittest.TestCase):
    @staticmethod
    def raw(status_line: str, header: str, body: str) -> str:
        return f"{status_line}\r\n{header}\r\n\r\n{body}"

    def test_r05_403_with_retry_after(self) -> None:
        response = parse_api_raw(
            self.raw(
                "HTTP/2.0 403 Forbidden",
                "Retry-After: 120",
                json.dumps({"message": "API rate limit exceeded"}),
            )
        )
        note("ASSERT gh raw 403 + Retry-After parses as RateLimited(120)")
        with self.assertRaises(RateLimited) as caught:
            classify(response)
        self.assertEqual(caught.exception.retry_after, 120)

    def test_r06_plain_403_is_forbidden(self) -> None:
        response = parse_api_raw(
            self.raw("HTTP/2.0 403 Forbidden", "X-Foo: bar", json.dumps({"message": "forbidden"}))
        )
        with self.assertRaises(Forbidden):
            classify(response)

    def test_r07_401_500_429_and_200(self) -> None:
        with self.assertRaises(Unauthorized):
            classify(
                parse_api_raw(self.raw("HTTP/2.0 401 Unauthorized", "X: y", '{"message":"bad"}'))
            )
        with self.assertRaises(ServerError):
            classify(parse_api_raw(self.raw("HTTP/2.0 502 Bad Gateway", "X: y", "boom")))
        with self.assertRaises(RateLimited):
            classify(parse_api_raw(self.raw("HTTP/2.0 429 Too Many Requests", "Retry-After: 9", "{}")))
        payload = classify(
            parse_api_raw(self.raw("HTTP/2.0 200 OK", "Content-Type: application/json", '{"ok":1}'))
        )
        note("ASSERT 200 payload passes through unchanged")
        self.assertEqual(payload, {"ok": 1})

    def test_r08_retry_after_http_date(self) -> None:
        future = datetime.now(timezone.utc) + timedelta(seconds=90)
        header = format_datetime(future, usegmt=True)
        seconds = parse_retry_after(header)
        note(f"ASSERT HTTP-date Retry-After parses to ~90s (got {seconds})")
        self.assertIsNotNone(seconds)
        assert seconds is not None
        self.assertGreaterEqual(seconds, 80)
        self.assertLessEqual(seconds, 95)

    def test_r09_offhost_pagination_link_refused(self) -> None:
        note("ASSERT an off-host Link rel=next is refused (no arbitrary URL following)")
        with self.assertRaises(NetworkError):
            parse_link_next('<https://evil.example.com/repos/x/issues?page=2>; rel="next"')
        with self.assertRaises(NetworkError):
            parse_link_next('<http://api.github.com/repos/x/issues?page=2>; rel="next"')
        allowed = parse_link_next(
            '<https://api.github.com/repos/x/issues?page=2>; rel="next"'
        )
        self.assertEqual(allowed, "https://api.github.com/repos/x/issues?page=2")


class CliBackendGuardTests(unittest.TestCase):
    def setUp(self) -> None:
        self.calls: list[tuple[list[str], str | None]] = []

    def runner(self, args, stdin=None):
        self.calls.append((list(args), stdin))
        payload = json.dumps(
            {
                "number": 5,
                "title": "t",
                "body": "b",
                "state": "open",
                "html_url": "https://github.com/o/r/issues/5",
                "labels": [],
            }
        )
        return subprocess.CompletedProcess(
            list(args), 0, stdout=f"HTTP/2.0 201 Created\r\nContent-Type: application/json\r\n\r\n{payload}", stderr=""
        )

    def test_r10_read_only_backend_refuses_create_without_optin(self) -> None:
        backend = CliBackend(allow_create=False, runner=self.runner)
        note("ASSERT create_issue is refused by default on the cli backend")
        with self.assertRaises(ReadOnlyRefusal):
            backend.create_issue(TARGET, title="t", body="b")
        self.assertEqual(self.calls, [])

    def test_r11_allowed_create_uses_argv_stdin_and_no_token(self) -> None:
        backend = CliBackend(allow_create=True, runner=self.runner)
        issue = backend.create_issue(TARGET, title="t", body="b", labels=("upstream-sync",))
        args, stdin = self.calls[0]
        note(f"ASSERT create argv pins gh api POST via --input -: {args}")
        self.assertIn("POST", args)
        self.assertIn("--input", args)
        self.assertNotIn("shell", " ".join(args).lower())
        self.assertIn("repos/Shawlaw/CamDeck/issues", args)
        self.assertIsInstance(stdin, str)
        self.assertIn('"title": "t"', stdin)
        self.assertNotIn("ghp_", stdin)
        self.assertNotIn("github_pat_", stdin)
        self.assertEqual(issue.number, 5)

    def test_r12_unknown_backend_rejected(self) -> None:
        with self.assertRaises(gh_client.GitHubError):
            gh_client.make_backend("curl")


class CliApplyGuardTests(unittest.TestCase):
    def test_r14_apply_without_allow_create_exits_2(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        import contextlib
        import io

        config_path = support.write_config(root / "config.toml")
        policy_path = support.write_policy(root / "policy.toml")
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            code = scan.main(
                [
                    "--config",
                    str(config_path),
                    "--policy",
                    str(policy_path),
                    "--ledger-dir",
                    str(root / "ledger"),
                    "--mirror",
                    "camdeck=/nonexistent",
                    "--apply",
                ]
            )
        note(f"ASSERT --apply without --allow-create exits 2 (got {code})")
        self.assertEqual(code, 2)
        self.assertIn("allow-create", stderr.getvalue())

    def test_r15_apply_refused_when_execution_owner_disabled(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        import contextlib
        import io

        config_path = support.write_config(
            root / "config.toml", execution_owner="disabled", scan_owner="local"
        )
        policy_path = support.write_policy(root / "policy.toml")
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            code = scan.main(
                [
                    "--config",
                    str(config_path),
                    "--policy",
                    str(policy_path),
                    "--ledger-dir",
                    str(root / "ledger"),
                    "--mirror",
                    "camdeck=/nonexistent",
                    "--apply",
                    "--allow-create",
                    "--backend",
                    "cli",
                ]
            )
        note(f"ASSERT --apply refuses execution_owner='disabled' (exit {code})")
        self.assertEqual(code, 2)
        self.assertIn("execution_owner", stderr.getvalue())
        self.assertIn("disabled", stderr.getvalue())

    def test_r16_apply_refused_when_execution_owner_mismatches_backend(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        import contextlib
        import io

        config_path = support.write_config(
            root / "config.toml", execution_owner="cloud", scan_owner="disabled"
        )
        policy_path = support.write_policy(root / "policy.toml")
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            code = scan.main(
                [
                    "--config",
                    str(config_path),
                    "--policy",
                    str(policy_path),
                    "--ledger-dir",
                    str(root / "ledger"),
                    "--mirror",
                    "camdeck=/nonexistent",
                    "--apply",
                    "--allow-create",
                    "--backend",
                    "cli",
                ]
            )
        note(f"ASSERT --apply refuses an executor/backend mismatch (exit {code})")
        self.assertEqual(code, 2)
        self.assertIn("does not match", stderr.getvalue())


if __name__ == "__main__":
    unittest.main(verbosity=2)
