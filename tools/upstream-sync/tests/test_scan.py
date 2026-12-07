"""End-to-end dry-run scenarios: synthetic local upstream + in-process mock GitHub API.

Every test builds a real local bare git repository as the synthetic upstream and drives
the production scanner through the mock backend.  No test opens a socket.
"""

from __future__ import annotations

import contextlib
import io
import json
import tempfile
import unittest
from pathlib import Path

import support
from support import BareUpstream, build_harness, make_config, make_policy, note

import gh_client
import ledger as ledger_module
import scan

TARGET = support.TARGET_REPO
UPSTREAM = support.UPSTREAM_REPO
REF = "refs/heads/main"


class ScanTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.tmp = Path(self._tmp.name)
        self._harness_count = 0
        self.upstream = BareUpstream(self.tmp / "upstream")
        self.base = self.upstream.commit("baseline: v0.4.4 released")
        self.upstream.push()

    def make(self, *, seed_cursor=None, config=None, policy=None, clock=None) -> support.Harness:
        self._harness_count += 1
        harness = build_harness(
            self.tmp / f"harness-{self._harness_count}",
            upstream=self.upstream,
            config=config,
            policy=policy,
            clock=clock,
            seed_cursor=seed_cursor,
        )
        self.addCleanup(harness.ledger.close)
        return harness

    def new_scanner(self, harness: support.Harness, ledger_dir: Path, seed_cursor: str | None):
        ledger = ledger_module.Ledger.open(ledger_dir, now=harness.clock)
        self.addCleanup(ledger.close)
        if seed_cursor is not None:
            ledger.append("cursor", {"upstream_id": harness.upstream_id, "sha": seed_cursor})
            ledger.append("baseline", {"upstream_id": harness.upstream_id, "sha": seed_cursor})
            ledger.write_snapshot()
        scanner = scan.Scanner(
            harness.config,
            policy=harness.policy,
            ledger=ledger,
            backend=gh_client.MockBackend(harness.mock),
            mirrors={harness.upstream_id: harness.upstream.bare},
            now=harness.clock,
        )
        return ledger, scanner


class IssueCreationTests(ScanTestCase):
    def test_s01_two_commits_create_exactly_one_issue(self) -> None:
        c1 = self.upstream.commit("feat: synthetic one")
        c2 = self.upstream.commit("fix: synthetic two")
        self.upstream.push()
        harness = self.make(seed_cursor=self.base)

        result = harness.scanner.scan()

        note(f"ASSERT scan state READY (got {result.state})")
        self.assertEqual(result.state, "READY")
        self.assertEqual(len(result.created), 1)
        issues = harness.issues()
        note(f"ASSERT exactly one issue exists (got {len(issues)})")
        self.assertEqual(len(issues), 1)
        issue = issues[0]
        envelope = scan.parse_body(issue.body)
        expected = support.independent_task_id(
            source="upstream-sync",
            target_repo=TARGET,
            upstream_repo=UPSTREAM,
            ref=REF,
            from_sha=self.base,
            to_sha=c2,
            event_kind="commit-range",
            event_key="range",
        )
        note(f"ASSERT task_id == independently recomputed {expected}")
        self.assertEqual(envelope["task_id"], expected)
        self.assertEqual(envelope["upstream"]["commits"], [c1, c2])
        self.assertEqual(envelope["upstream"]["from_sha"], self.base)
        self.assertEqual(envelope["upstream"]["to_sha"], c2)
        self.assertEqual(envelope["type"], "upstream.port")
        note("ASSERT ledger cursor advanced to the new head")
        self.assertEqual(harness.ledger.cursor("camdeck"), c2)
        self.assertEqual(harness.ledger.find_issue(expected)["number"], issue.number)
        dispositions = harness.ledger.dispositions()
        note(f"ASSERT one deferred disposition per commit (got {len(dispositions)})")
        self.assertEqual([record["item"] for record in dispositions], [c1, c2])
        self.assertTrue(all(record["status"] == "deferred" for record in dispositions))
        self.assertEqual(harness.mock.requests[-1]["method"], "POST")

    def test_s02_repeat_scan_creates_no_second_issue(self) -> None:
        self.upstream.commit("feat: synthetic one")
        c2 = self.upstream.commit("fix: synthetic two")
        self.upstream.push()
        harness = self.make(seed_cursor=self.base)
        harness.scanner.scan()
        posts_before = len([request for request in harness.mock.requests if request["method"] == "POST"])

        result = harness.scanner.scan()

        note("ASSERT a repeat scan with an unchanged head is a no-op create")
        self.assertEqual(result.state, "READY")
        self.assertEqual(len(result.created), 0)
        self.assertEqual(len(harness.issues()), 1)
        posts_after = len([request for request in harness.mock.requests if request["method"] == "POST"])
        self.assertEqual(posts_after, posts_before)
        self.assertEqual(harness.ledger.cursor("camdeck"), c2)
        plan = harness.scanner.plan()
        self.assertEqual(plan[0].kind, "noop")

    def test_s03_dedupe_includes_closed_issues(self) -> None:
        self.upstream.commit("feat: synthetic one")
        c2 = self.upstream.commit("fix: synthetic two")
        self.upstream.push()
        harness = self.make(seed_cursor=self.base)
        harness.scanner.scan()
        issue = harness.issues()[0]
        harness.mock.close_issue(TARGET, issue.number)
        harness.ledger.close()
        posts_before = len([r for r in harness.mock.requests if r["method"] == "POST"])

        # Simulate "ledger lost / another machine" with a fresh ledger and cursor at base.
        ledger, scanner = self.new_scanner(harness, self.tmp / "ledger-lost", self.base)
        result = scanner.scan()

        note("ASSERT a closed issue with the same task_id is still a dedupe hit")
        self.assertEqual(result.state, "READY")
        self.assertEqual(len(result.adopted), 1)
        self.assertEqual(result.adopted[0]["number"], issue.number)
        self.assertEqual(len(harness.issues()), 1)
        posts_after = len([r for r in harness.mock.requests if r["method"] == "POST"])
        self.assertEqual(posts_after, posts_before)
        self.assertEqual(ledger.cursor("camdeck"), c2)

    def test_s04_crash_after_create_before_ledger_converges(self) -> None:
        self.upstream.commit("feat: synthetic one")
        c2 = self.upstream.commit("fix: synthetic two")
        self.upstream.push()
        harness = self.make(seed_cursor=self.base)
        harness.mock.enqueue_crash_after_create()

        with self.assertRaises(gh_client.CrashInjected):
            harness.scanner.scan()

        note("ASSERT crash happened after the issue write but before the ledger write")
        self.assertEqual(len(harness.issues()), 1)
        snapshot = harness.ledger.snapshot()
        self.assertEqual(snapshot["cursors"].get("camdeck"), self.base)
        self.assertEqual(len(snapshot["pending_intents"]), 1)
        note(f"ASSERT pending intent recorded: {list(snapshot['pending_intents'])}")

        result = harness.scanner.scan()

        note("ASSERT rerun adopts the existing issue instead of creating a second one")
        self.assertEqual(result.state, "READY")
        self.assertEqual(result.created, [])
        self.assertEqual(len(harness.issues()), 1)
        recovered = harness.ledger.snapshot()
        self.assertEqual(len(recovered["issues"]), 1)
        self.assertEqual(recovered["pending_intents"], {})
        self.assertEqual(recovered["cursors"]["camdeck"], c2)
        revisions = [event.revision for event in harness.ledger.events]
        note(f"ASSERT ledger revisions are monotonic: {revisions}")
        self.assertEqual(revisions, list(range(1, len(revisions) + 1)))

    def test_s05_pagination_over_30_issues(self) -> None:
        harness = self.make(seed_cursor=self.base)
        for index in range(35):
            harness.mock.seed_issue(
                TARGET, title=f"unrelated issue {index}", body="no envelope here", state="closed"
            )
        self.upstream.commit("feat: synthetic one")
        c2 = self.upstream.commit("fix: synthetic two")
        self.upstream.push()

        result = harness.scanner.scan()

        note("ASSERT the new issue lands after >30 pre-existing issues")
        self.assertEqual(result.state, "READY")
        self.assertEqual(len(result.created), 1)
        self.assertEqual(len(harness.issues()), 36)
        created_number = result.created[0]["number"]
        self.assertGreater(created_number, 30)
        get_requests = [
            request
            for request in harness.mock.requests
            if request["method"] == "GET" and request["path"].endswith("/issues")
        ]
        note(f"ASSERT pagination followed {len(get_requests)} issue pages")
        self.assertGreaterEqual(len(get_requests), 2)
        harness.ledger.close()

        ledger, scanner = self.new_scanner(harness, self.tmp / "ledger-lost", self.base)
        adopted = scanner.scan()
        note("ASSERT dedupe found the issue on a later page after a fresh scan")
        self.assertEqual(adopted.state, "READY")
        self.assertEqual(len(adopted.adopted), 1)
        self.assertEqual(adopted.adopted[0]["number"], created_number)
        self.assertEqual(len(harness.issues()), 36)

    def test_s06_since_cursor_only_scans_new_commits(self) -> None:
        self.upstream.commit("feat: synthetic one")
        c2 = self.upstream.commit("fix: synthetic two")
        self.upstream.push()
        harness = self.make(seed_cursor=self.base)
        harness.scanner.scan()
        c3 = self.upstream.commit("perf: synthetic three")
        self.upstream.push()

        result = harness.scanner.scan()

        note("ASSERT the second scan covers only the commits since the stored cursor")
        self.assertEqual(result.state, "READY")
        self.assertEqual(len(result.created), 1)
        self.assertEqual(len(harness.issues()), 2)
        second = scan.parse_body(harness.issues()[-1].body)
        self.assertEqual(second["upstream"]["from_sha"], c2)
        self.assertEqual(second["upstream"]["to_sha"], c3)
        self.assertEqual(second["upstream"]["commits"], [c3])
        expected = support.independent_task_id(
            source="upstream-sync",
            target_repo=TARGET,
            upstream_repo=UPSTREAM,
            ref=REF,
            from_sha=c2,
            to_sha=c3,
            event_kind="commit-range",
            event_key="range",
        )
        self.assertEqual(second["task_id"], expected)

    def test_s07_default_ref_resolved_to_full_ref(self) -> None:
        self.upstream.commit("feat: synthetic one")
        c2 = self.upstream.commit("fix: synthetic two")
        self.upstream.push()
        config = make_config(ref="default", policy=make_policy())
        harness = self.make(seed_cursor=self.base, config=config, policy=config.policy or make_policy())

        result = harness.scanner.scan()

        note("ASSERT ref='default' is resolved to the full mirror HEAD ref")
        self.assertEqual(result.state, "READY")
        envelope = scan.parse_body(harness.issues()[0].body)
        self.assertEqual(envelope["upstream"]["ref"], REF)
        expected = support.independent_task_id(
            source="upstream-sync",
            target_repo=TARGET,
            upstream_repo=UPSTREAM,
            ref=REF,
            from_sha=self.base,
            to_sha=c2,
            event_kind="commit-range",
            event_key="range",
        )
        self.assertEqual(envelope["task_id"], expected)

    def test_s08_invalid_envelope_never_reaches_creation(self) -> None:
        self.upstream.commit("feat: synthetic one")
        self.upstream.commit("fix: synthetic two")
        self.upstream.push()
        harness = self.make(seed_cursor=self.base)

        class BrokenScanner(scan.Scanner):
            def build_action_envelope(self, upstream_id, action):
                envelope = super().build_action_envelope(upstream_id, action)
                envelope["allow_merge"] = True
                return envelope

        broken = BrokenScanner(
            harness.config,
            policy=harness.policy,
            ledger=harness.ledger,
            backend=harness.backend,
            mirrors={harness.upstream_id: self.upstream.bare},
            now=harness.clock,
        )
        with self.assertRaises(scan.ContractError):
            broken.scan()
        note("ASSERT schema validation happened before any issue creation")
        self.assertEqual(harness.issues(), [])
        posts = [request for request in harness.mock.requests if request["method"] == "POST"]
        self.assertEqual(posts, [])

    def test_s09_baseline_policies(self) -> None:
        head = self.upstream.resolve("refs/heads/main")
        explicit = self.make(seed_cursor=None)
        blocked = explicit.scanner.scan()
        note("ASSERT baseline=explicit with no ledger cursor is BLOCKED, not auto-baselined")
        self.assertEqual(blocked.state, "BLOCKED")
        self.assertEqual(explicit.issues(), [])

        config = make_config(baseline="head", policy=make_policy())
        harness = self.make(config=config, policy=config.policy or make_policy())
        result = harness.scanner.scan()
        note("ASSERT baseline=head records the cursor without creating an issue")
        self.assertEqual(result.state, "READY")
        self.assertEqual(harness.issues(), [])
        self.assertEqual(harness.ledger.cursor("camdeck"), head)

    def test_s10_allowlist_is_enforced(self) -> None:
        harness = self.make(seed_cursor=self.base)
        hostile_policy = make_policy(repositories=("Other/Allowed",))
        note("ASSERT a config upstream outside the trusted allowlist is refused")
        with self.assertRaises(Exception) as caught:
            scan.Scanner(
                harness.config,
                policy=hostile_policy,
                ledger=harness.ledger,
                backend=harness.backend,
                mirrors={harness.upstream_id: self.upstream.bare},
                now=harness.clock,
            )
        self.assertIn("allowlist", str(caught.exception))


    def test_s13_default_ref_outside_allowlist_is_refused(self) -> None:
        feature = BareUpstream(self.tmp / "upstream-feature", branch="feature")
        base = feature.commit("baseline on a non-allowlisted branch")
        feature.push()
        policy = make_policy(refs=("refs/heads/main",))
        config = make_config(ref="default", policy=policy)
        harness = build_harness(
            self.tmp / "harness-feature",
            upstream=feature,
            config=config,
            policy=policy,
            seed_cursor=base,
        )
        self.addCleanup(harness.ledger.close)
        plan = harness.scanner.plan()
        note("ASSERT a resolved 'default' ref outside the allowlist is refused at plan time")
        self.assertEqual(plan[0].kind, "error")
        self.assertIn("allowlist", plan[0].reason)
        self.assertIn("refs/heads/feature", plan[0].reason)
        result = harness.scanner.scan()
        self.assertEqual(result.state, "BLOCKED")
        self.assertEqual(harness.issues(), [])
        self.assertEqual(harness.mock.requests, [])
        self.assertEqual(harness.ledger.workflow_state(), "BLOCKED")
        note("ASSERT the explicit-ref path is still refused (defence in depth)")
        explicit = make_config(ref="refs/heads/feature", policy=policy)
        with self.assertRaises(Exception) as caught:
            scan.Scanner(
                explicit,
                policy=policy,
                ledger=harness.ledger,
                backend=harness.backend,
                mirrors={explicit.upstreams[0].id: feature.bare},
                now=harness.clock,
            )
        self.assertIn("allowlist", str(caught.exception))

    def test_s14_edited_body_with_display_text_still_dedupes(self) -> None:
        self.upstream.commit("feat: synthetic one")
        c2 = self.upstream.commit("fix: synthetic two")
        self.upstream.push()
        harness = self.make(seed_cursor=self.base)
        harness.scanner.scan()
        issue = harness.issues()[0]
        edited = (
            "# Context\n\nAdded by a maintainer (display only).\n\n"
            + issue.body
            + "\n## Notes\n\n- display-only note\n"
        )
        harness.mock.set_issue_body(TARGET, issue.number, edited)
        harness.ledger.close()
        posts_before = len([r for r in harness.mock.requests if r["method"] == "POST"])
        ledger, scanner = self.new_scanner(harness, self.tmp / "ledger-edited", self.base)
        result = scanner.scan()
        note("ASSERT an edited body with display text still dedupes by task_id (no duplicate)")
        self.assertEqual(result.state, "READY")
        self.assertEqual(len(result.adopted), 1)
        self.assertEqual(len(harness.issues()), 1)
        self.assertEqual(
            len([r for r in harness.mock.requests if r["method"] == "POST"]), posts_before
        )
        self.assertEqual(ledger.cursor("camdeck"), c2)


class DryRunCliTests(ScanTestCase):
    def test_s11_dry_run_writes_nothing(self) -> None:
        self.upstream.commit("feat: synthetic one")
        self.upstream.commit("fix: synthetic two")
        self.upstream.push()
        config_path = support.write_config(self.tmp / "config.toml")
        policy_path = support.write_policy(self.tmp / "policy.toml")
        ledger_dir = self.tmp / "ledger"
        seed = ledger_module.Ledger.open(ledger_dir)
        seed.append("cursor", {"upstream_id": "camdeck", "sha": self.base})
        seed.write_snapshot()
        seed.close()
        before = (ledger_dir / "ledger.jsonl").read_bytes()

        buffer = io.StringIO()
        with contextlib.redirect_stdout(buffer):
            exit_code = scan.main(
                [
                    "--config",
                    str(config_path),
                    "--policy",
                    str(policy_path),
                    "--ledger-dir",
                    str(ledger_dir),
                    "--mirror",
                    f"camdeck={self.upstream.bare}",
                    "--dry-run",
                    "--json",
                ]
            )

        note(f"ASSERT dry-run exit code 0 (got {exit_code})")
        self.assertEqual(exit_code, 0)
        output = json.loads(buffer.getvalue())
        self.assertEqual(output["mode"], "dry-run")
        self.assertEqual(len(output["actions"]), 1)
        self.assertEqual(output["actions"][0]["kind"], "create-issue")
        note("ASSERT dry-run made no ledger writes and left the log unchanged")
        self.assertEqual((ledger_dir / "ledger.jsonl").read_bytes(), before)
        reopened = ledger_module.Ledger.open(ledger_dir)
        reopened.close()

    def test_s12_dry_run_without_mirror_fails_closed(self) -> None:
        config_path = support.write_config(self.tmp / "config.toml")
        policy_path = support.write_policy(self.tmp / "policy.toml")
        with contextlib.redirect_stderr(io.StringIO()):
            exit_code = scan.main(
                [
                    "--config",
                    str(config_path),
                    "--policy",
                    str(policy_path),
                    "--ledger-dir",
                    str(self.tmp / "ledger"),
                    "--dry-run",
                ]
            )
        note(f"ASSERT dry-run without --mirror exits 2 (got {exit_code})")
        self.assertEqual(exit_code, 2)

    def test_s15_dry_run_refuses_unallowlisted_resolved_default_ref(self) -> None:
        feature = BareUpstream(self.tmp / "upstream-feature-cli", branch="feature")
        feature.commit("baseline on a non-allowlisted branch")
        feature.push()
        config_path = support.write_config(self.tmp / "config-default.toml", ref="default")
        policy_path = support.write_policy(self.tmp / "policy-main.toml")
        ledger_dir = self.tmp / "ledger-cli"
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr), contextlib.redirect_stdout(io.StringIO()):
            exit_code = scan.main(
                [
                    "--config",
                    str(config_path),
                    "--policy",
                    str(policy_path),
                    "--ledger-dir",
                    str(ledger_dir),
                    "--mirror",
                    f"camdeck={feature.bare}",
                    "--dry-run",
                ]
            )
        note(f"ASSERT dry-run refuses an unallowlisted resolved default ref (exit {exit_code})")
        self.assertEqual(exit_code, 7)
        self.assertIn("allowlist", stderr.getvalue())
        self.assertFalse(ledger_dir.exists(), "a refused dry run must not create the ledger")


if __name__ == "__main__":
    unittest.main(verbosity=2)
