"""The committed tracker is honest and independent of the consumer's scan cursor."""

from __future__ import annotations

import json
import tomllib
import unittest

import support
from support import note

TRACKER = support.REPO_ROOT / "upstream" / "tracker.json"
MARKDOWN = support.REPO_ROOT / "docs" / "upstream" / "tracker.md"
LOCKFILE = support.REPO_ROOT / "tools.lock.toml"

BASELINE = "8c5312809f805c6e5caa08323ac07c88eaab0b14"
EVALUATED_MAIN = "be68b26d6b93ec5e33c216408e757112561f0b0d"
OBSERVED_MAIN = "f6f7a46c9599a2804925a4e6960b22aed081ddfb"
PREVIOUS_MAIN = "27203584b9b301e5ee4c9981336f9047206a45d4"
V045 = "68c7032674a0136a173da02316882706366d1916"
V046 = "87fd10baed26eae7e9c4147c0cdad46ad6e15e85"
V046_PREVIOUS = "463c28e99e454202def7080bb4862d9464d1d062"
REPOINT_AT = "2026-12-07T07:05:28Z"


class TrackerTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.tracker = json.loads(TRACKER.read_text(encoding="utf-8"))

    def test_t01_baseline_matches_tooling_pin(self) -> None:
        locks = tomllib.loads(LOCKFILE.read_text(encoding="utf-8"))
        camdeck = self.tracker["upstreams"]["camdeck"]
        note("ASSERT tracker baseline equals tools.lock.toml camdeck_baseline_commit")
        self.assertEqual(locks["upstreams"]["camdeck_baseline_commit"], BASELINE)
        self.assertEqual(camdeck["baseline"]["commit"], BASELINE)
        self.assertEqual(camdeck["baseline"]["tag"], "v0.4.4")
        note("ASSERT tracker engine baseline equals the engine pin")
        self.assertEqual(
            locks["upstreams"]["engine_base_commit"],
            self.tracker["upstreams"]["go2rtc"]["baseline"]["commit"],
        )

    def test_t02_observed_values_are_the_recorded_ones(self) -> None:
        camdeck = self.tracker["upstreams"]["camdeck"]
        note("ASSERT evaluated and observed upstream SHAs are the ones recorded in the brief")
        self.assertEqual(camdeck["evaluated_main"]["commit"], EVALUATED_MAIN)
        self.assertEqual(camdeck["observed"]["main_commit"], OBSERVED_MAIN)
        self.assertEqual(camdeck["observed"]["as_of"], "2026-12-07T08:05:00Z")
        tags = {entry["tag"]: entry for entry in camdeck["observed_tags"]}
        self.assertEqual(set(tags), {"v0.4.5", "v0.4.6"})
        self.assertEqual(tags["v0.4.5"]["tag_object"], V045)
        self.assertEqual(tags["v0.4.5"]["target_commit"], EVALUATED_MAIN)
        self.assertEqual(tags["v0.4.6"]["tag_object"], V046)
        self.assertEqual(tags["v0.4.6"]["target_commit"], OBSERVED_MAIN)
        self.assertEqual(tags["v0.4.6"]["repointed_at"], REPOINT_AT)
        note("ASSERT the v0.4.6 re-point keeps the previous tag object/target")
        self.assertEqual(tags["v0.4.6"]["previous"]["tag_object"], V046_PREVIOUS)
        self.assertEqual(tags["v0.4.6"]["previous"]["target_commit"], PREVIOUS_MAIN)
        for entry in tags.values():
            self.assertTrue(entry["observed_after_baseline"])

    def test_t03_tag_repoint_is_recorded_as_a_history_reset(self) -> None:
        resets = self.tracker["upstreams"]["camdeck"]["history_resets"]
        note("ASSERT the real v0.4.6 tag re-point is recorded as a pending history-reset event")
        self.assertEqual(len(resets), 1)
        event = resets[0]
        self.assertEqual(event["kind"], "tag-repoint")
        self.assertEqual(event["ref"], "refs/tags/v0.4.6")
        self.assertEqual(event["from"]["tag_object"], V046_PREVIOUS)
        self.assertEqual(event["from"]["target_commit"], PREVIOUS_MAIN)
        self.assertEqual(event["to"]["tag_object"], V046)
        self.assertEqual(event["to"]["target_commit"], OBSERVED_MAIN)
        self.assertEqual(event["repointed_at"], REPOINT_AT)
        self.assertEqual(event["observed_at"], "2026-12-07T08:05:00Z")
        self.assertEqual(event["status"], "pending")
        self.assertIn("history-reset", event["consumer_expectation"])

    def test_t04_placeholders_are_honest_not_ported(self) -> None:
        items = self.tracker["upstreams"]["camdeck"]["items"]
        note("ASSERT every tracker item is 'pending': no unproven ported claim")
        self.assertEqual(len(items), 6)
        kinds = {item["kind"] for item in items}
        self.assertIn("history-reset", kinds)
        for item in items:
            self.assertEqual(item["status"], "pending", item["id"])
            self.assertIsNone(item["disposition"])
            self.assertIsNone(item["downstream_sha"])
            self.assertIsNone(item["pr"])
        self.assertNotIn("ported", {item["status"] for item in items})
        self.assertNotIn("equivalent", {item["status"] for item in items})
        ids = {item["id"] for item in items}
        self.assertIn(OBSERVED_MAIN, ids)
        self.assertIn(PREVIOUS_MAIN, ids)

    def test_t05_tracker_is_declared_independent_of_the_scan_cursor(self) -> None:
        note("ASSERT the tracker declares itself independent of the scan cursor")
        self.assertTrue(self.tracker["not_the_scan_cursor"])
        self.assertIn("scan cursor", self.tracker["description"])
        self.assertIn("pending", self.tracker["rules"][1])
        self.assertIn("deferred and blocked are never counted as done", self.tracker["rules"][2])
        self.assertIn("tag re-points", self.tracker["rules"][4])

    def test_t06_markdown_and_json_agree(self) -> None:
        markdown = MARKDOWN.read_text(encoding="utf-8")
        note("ASSERT the human tracker names the baseline, evaluated main and observed tags")
        self.assertIn(BASELINE, markdown)
        self.assertIn(EVALUATED_MAIN, markdown)
        self.assertIn(OBSERVED_MAIN, markdown)
        self.assertIn(PREVIOUS_MAIN, markdown)
        self.assertIn(V046, markdown)
        self.assertIn(V046_PREVIOUS, markdown)
        self.assertIn("History-reset events observed", markdown)
        for item in self.tracker["upstreams"]["camdeck"]["items"]:
            if item["kind"] == "history-reset":
                # the human table uses readable notation; the pieces must all be present
                self.assertIn("refs/tags/v0.4.6", markdown)
                self.assertIn(V046_PREVIOUS[:8], markdown)
                self.assertIn(V046[:8], markdown)
            else:
                self.assertIn(item["id"], markdown)
        for reset in self.tracker["upstreams"]["camdeck"]["history_resets"]:
            self.assertIn(reset["ref"], markdown)


if __name__ == "__main__":
    unittest.main(verbosity=2)
