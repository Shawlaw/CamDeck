"""History rewrites: force-push and tag re-point must not silently advance the baseline."""

from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

import support
from support import BareUpstream, build_harness, make_config, make_policy, note

import disposition
import scan

TARGET = support.TARGET_REPO
UPSTREAM = support.UPSTREAM_REPO


class ForcePushTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.tmp = Path(self._tmp.name)
        self.upstream = BareUpstream(self.tmp / "upstream")
        self.base = self.upstream.commit("release baseline")
        self.upstream.push()

    def make(self, *, seed_cursor):
        harness = build_harness(
            self.tmp / "harness", upstream=self.upstream, seed_cursor=seed_cursor
        )
        self.addCleanup(harness.ledger.close)
        return harness

    def test_h01_force_push_creates_history_reset_without_baseline_advance(self) -> None:
        c1 = self.upstream.commit("feat: linear commit")
        self.upstream.push()
        harness = self.make(seed_cursor=self.base)
        first = harness.scanner.scan()
        self.assertEqual(first.state, "READY")
        self.assertEqual(len(harness.issues()), 1)

        # Rewrite history: new commit from the baseline, force-push.
        self.upstream.reset_to(self.base)
        c2 = self.upstream.commit("rewrite: divergent history")
        self.upstream.push(force=True)
        head = self.upstream.resolve("refs/heads/main")
        self.assertEqual(head, c2)

        result = harness.scanner.scan()

        note("ASSERT a non-fast-forward push produces exactly one history-reset issue")
        self.assertEqual(result.state, "READY")
        self.assertEqual(len(harness.issues()), 2)
        envelope = scan.parse_body(harness.issues()[-1].body)
        self.assertEqual(envelope["type"], "upstream.history-reset")
        self.assertEqual(envelope["upstream"]["event_id"], f"history-reset:{c2}")
        self.assertEqual(envelope["upstream"]["from_sha"], c1)
        self.assertEqual(envelope["upstream"]["to_sha"], c2)
        self.assertEqual(envelope["upstream"]["commits"], [c2])
        expected = support.independent_task_id(
            source="upstream-sync",
            target_repo=TARGET,
            upstream_repo=UPSTREAM,
            ref="refs/heads/main",
            from_sha=c1,
            to_sha=c2,
            event_kind="history-reset",
            event_key=c2,
        )
        note(f"ASSERT history-reset task_id == independent {expected}")
        self.assertEqual(envelope["task_id"], expected)

        note("ASSERT the scan cursor advances to the rewritten head")
        self.assertEqual(harness.ledger.cursor("camdeck"), c2)
        note("ASSERT the ported baseline did NOT advance with the scan cursor")
        self.assertEqual(harness.ledger.baseline("camdeck"), self.base)
        records = harness.ledger.dispositions()
        statuses = {record["item"]: record["status"] for record in records}
        self.assertEqual(statuses[c1], "deferred")
        note("ASSERT deferred history does not count as done and cannot advance the baseline")
        self.assertFalse(disposition.is_done(statuses[c1]))
        ok, missing = disposition.can_advance_baseline([c1], records)
        self.assertFalse(ok)
        self.assertEqual(missing, [c1])
        with self.assertRaises(disposition.DispositionError):
            disposition.advance_baseline(
                harness.ledger, upstream_id="camdeck", to_sha=c1, commits=[c1]
            )
        self.assertEqual(harness.ledger.baseline("camdeck"), self.base)

    def test_h02_tracker_baseline_is_independent_of_scan_cursor(self) -> None:
        tracker_path = support.REPO_ROOT / "upstream" / "tracker.json"
        if not tracker_path.is_file():
            self.skipTest("upstream/tracker.json not present yet")
        tracker = json.loads(tracker_path.read_text(encoding="utf-8"))
        recorded = tracker["upstreams"]["camdeck"]["baseline"]["commit"]
        c1 = self.upstream.commit("feat: linear commit")
        self.upstream.push()
        harness = self.make(seed_cursor=self.base)
        harness.scanner.scan()
        note("ASSERT the committed tracker baseline is not touched by a scan")
        self.assertEqual(
            json.loads(tracker_path.read_text(encoding="utf-8"))["upstreams"]["camdeck"]["baseline"]["commit"],
            recorded,
        )
        self.assertNotEqual(harness.ledger.cursor("camdeck"), recorded)


class TagRepointTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.tmp = Path(self._tmp.name)
        self.upstream = BareUpstream(self.tmp / "upstream")

    def test_h03_tag_repoint_is_a_history_reset(self) -> None:
        base = self.upstream.commit("release baseline")
        b = self.upstream.commit("release v1 candidate")
        self.upstream.tag("v1", target=b)
        self.upstream.push()
        self.upstream.push_tags()
        config = make_config(ref="refs/tags/v1", policy=make_policy(refs=("refs/tags/v1",)))
        harness = build_harness(
            self.tmp / "harness",
            upstream=self.upstream,
            config=config,
            policy=config.policy or make_policy(refs=("refs/tags/v1",)),
            seed_cursor=b,
        )
        self.addCleanup(harness.ledger.close)
        noop = harness.scanner.scan()
        self.assertEqual(noop.state, "READY")
        self.assertEqual(harness.issues(), [])

        self.upstream.reset_to(base)
        c = self.upstream.commit("rewrite: tag re-point")
        self.upstream.move_tag("v1", target=c)
        self.upstream.push_tags(force=True)
        note("ASSERT a moved tag is detected as a non-fast-forward (history-reset)")

        result = harness.scanner.scan()
        self.assertEqual(result.state, "READY")
        self.assertEqual(len(harness.issues()), 1)
        envelope = scan.parse_body(harness.issues()[0].body)
        self.assertEqual(envelope["upstream"]["ref"], "refs/tags/v1")
        self.assertEqual(envelope["type"], "upstream.history-reset")
        self.assertEqual(envelope["upstream"]["from_sha"], b)
        self.assertEqual(envelope["upstream"]["to_sha"], c)
        self.assertEqual(harness.ledger.cursor("camdeck"), c)
        note("ASSERT the tag baseline stayed at the previously ported commit")
        self.assertEqual(harness.ledger.baseline("camdeck"), b)
        self.assertFalse(disposition.is_done(harness.ledger.dispositions()[-1]["status"]))


if __name__ == "__main__":
    unittest.main(verbosity=2)
