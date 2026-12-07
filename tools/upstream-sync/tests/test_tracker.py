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
OBSERVED_MAIN = "27203584b9b301e5ee4c9981336f9047206a45d4"
V045 = "68c7032674a0136a173da02316882706366d1916"
V046 = "463c28e99e454202def7080bb4862d9464d1d062"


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
        tags = {entry["tag"]: entry for entry in camdeck["observed_tags"]}
        self.assertEqual(set(tags), {"v0.4.5", "v0.4.6"})
        self.assertEqual(tags["v0.4.5"]["tag_object"], V045)
        self.assertEqual(tags["v0.4.5"]["target_commit"], EVALUATED_MAIN)
        self.assertEqual(tags["v0.4.6"]["tag_object"], V046)
        self.assertEqual(tags["v0.4.6"]["target_commit"], OBSERVED_MAIN)
        for entry in tags.values():
            self.assertTrue(entry["observed_after_baseline"])

    def test_t03_placeholders_are_honest_not_ported(self) -> None:
        items = self.tracker["upstreams"]["camdeck"]["items"]
        note("ASSERT every tracker item is 'pending': no unproven ported claim")
        self.assertEqual(len(items), 4)
        for item in items:
            self.assertEqual(item["status"], "pending", item["id"])
            self.assertIsNone(item["disposition"])
            self.assertIsNone(item["downstream_sha"])
            self.assertIsNone(item["pr"])
        self.assertNotIn("ported", {item["status"] for item in items})
        self.assertNotIn("equivalent", {item["status"] for item in items})

    def test_t04_tracker_is_declared_independent_of_the_scan_cursor(self) -> None:
        note("ASSERT the tracker declares itself independent of the scan cursor")
        self.assertTrue(self.tracker["not_the_scan_cursor"])
        self.assertIn("scan cursor", self.tracker["description"])
        self.assertIn("pending", self.tracker["rules"][1])
        self.assertIn("deferred and blocked are never counted as done", self.tracker["rules"][2])

    def test_t05_markdown_and_json_agree(self) -> None:
        markdown = MARKDOWN.read_text(encoding="utf-8")
        note("ASSERT the human tracker names the baseline, evaluated main and observed tags")
        self.assertIn(BASELINE, markdown)
        self.assertIn(EVALUATED_MAIN, markdown)
        self.assertIn(OBSERVED_MAIN, markdown)
        self.assertIn("v0.4.5", markdown)
        self.assertIn("v0.4.6", markdown)
        for item in self.tracker["upstreams"]["camdeck"]["items"]:
            self.assertIn(item["id"], markdown)


if __name__ == "__main__":
    unittest.main(verbosity=2)
