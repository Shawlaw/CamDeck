"""Disposition records: honest statuses, deferred-never-done, baseline advance rules."""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

import support
from support import note

import disposition
from ledger import Ledger

UPSTREAM_ID = "camdeck"
SHA_A = "a" * 40
SHA_B = "b" * 40
SHA_C = "c" * 40


class DispositionTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.ledger = Ledger.open(Path(self._tmp.name) / "ledger")
        self.addCleanup(self.ledger.close)

    def test_d01_status_validation(self) -> None:
        note("ASSERT unknown status, missing evidence and missing notes are refused")
        with self.assertRaises(disposition.DispositionError):
            disposition.record_disposition(
                self.ledger, status="done", upstream_id=UPSTREAM_ID, item=SHA_A,
                evidence=["x"], note="n",
            )
        with self.assertRaises(disposition.DispositionError):
            disposition.record_disposition(
                self.ledger, status="deferred", upstream_id=UPSTREAM_ID, item=SHA_A,
                evidence=[], note="n",
            )
        with self.assertRaises(disposition.DispositionError):
            disposition.record_disposition(
                self.ledger, status="deferred", upstream_id=UPSTREAM_ID, item=SHA_A,
                evidence=["x"], note="",
            )
        with self.assertRaises(disposition.DispositionError):
            disposition.record_disposition(
                self.ledger, status="ported", upstream_id=UPSTREAM_ID, item=SHA_A,
                evidence=["tests pass"], note="ported without downstream sha",
            )

    def test_d02_ported_requires_downstream_evidence(self) -> None:
        record = disposition.record_disposition(
            self.ledger,
            status="ported",
            upstream_id=UPSTREAM_ID,
            item=SHA_A,
            evidence=["cargo test -p camdeck-core -> exit 0"],
            note="ported behavior",
            downstream_sha=SHA_B,
            pr="#42",
        )
        note("ASSERT a ported disposition carries downstream sha, PR and evidence")
        self.assertEqual(record.downstream_sha, SHA_B)
        self.assertEqual(len(self.ledger.dispositions()), 1)

    def test_d03_deferred_is_never_done_and_blocks_baseline(self) -> None:
        disposition.record_disposition(
            self.ledger, status="deferred", upstream_id=UPSTREAM_ID, item=SHA_A,
            evidence=["scan: task-x"], note="observed but not evaluated",
        )
        note("ASSERT deferred is not done and cannot be counted as complete")
        self.assertFalse(disposition.is_done("deferred"))
        summary = disposition.summary(self.ledger.dispositions())
        self.assertEqual(summary["done"], 0)
        self.assertEqual(summary["by_status"]["deferred"], 1)
        self.assertFalse(summary["deferred_counted_done"])
        ok, missing = disposition.can_advance_baseline([SHA_A], self.ledger.dispositions())
        self.assertFalse(ok)
        self.assertEqual(missing, [SHA_A])
        with self.assertRaises(disposition.DispositionError):
            disposition.advance_baseline(
                self.ledger, upstream_id=UPSTREAM_ID, to_sha=SHA_A, commits=[SHA_A]
            )
        self.assertIsNone(self.ledger.baseline(UPSTREAM_ID))

    def test_d04_baseline_advances_only_when_all_commits_are_done(self) -> None:
        for sha in (SHA_A, SHA_B):
            disposition.record_disposition(
                self.ledger,
                status="ported",
                upstream_id=UPSTREAM_ID,
                item=sha,
                evidence=["test: synthetic -> exit 0"],
                note="ported",
                downstream_sha=SHA_C,
                pr="#7",
            )
        ok, missing = disposition.can_advance_baseline([SHA_A, SHA_B], self.ledger.dispositions())
        note("ASSERT the baseline advances once every covered commit has a done disposition")
        self.assertTrue(ok)
        self.assertEqual(missing, [])
        disposition.advance_baseline(
            self.ledger, upstream_id=UPSTREAM_ID, to_sha=SHA_B, commits=[SHA_A, SHA_B]
        )
        self.assertEqual(self.ledger.baseline(UPSTREAM_ID), SHA_B)
        self.assertIsNone(self.ledger.cursor(UPSTREAM_ID))
        summary = disposition.summary(self.ledger.dispositions())
        self.assertEqual(summary["done"], 2)

    def test_d05_placeholders_are_idempotent(self) -> None:
        first = disposition.record_scan_placeholders(
            self.ledger, upstream_id=UPSTREAM_ID, commits=[SHA_A, SHA_B], task_id="task-x"
        )
        second = disposition.record_scan_placeholders(
            self.ledger, upstream_id=UPSTREAM_ID, commits=[SHA_A, SHA_B], task_id="task-x"
        )
        note("ASSERT repeated scans do not duplicate disposition placeholders")
        self.assertEqual(len(first), 2)
        self.assertEqual(second, [])
        self.assertEqual(len(self.ledger.dispositions()), 2)
        self.assertTrue(all(r["status"] == "deferred" for r in self.ledger.dispositions()))


if __name__ == "__main__":
    unittest.main(verbosity=2)
