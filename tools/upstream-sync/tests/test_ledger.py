"""Ledger invariants: append-only, monotonic revisions, crash repair, OS lock, replay."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import support

import ledger as ledger_module
from ledger import Ledger, LedgerCorrupt, LedgerError, LedgerLocked
from support import note


class LedgerTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.tmp = Path(self._tmp.name)
        self.dir = self.tmp / "ledger"

    def test_l01_monotonic_append_and_replay(self) -> None:
        with Ledger.open(self.dir) as ledger:
            for index in range(5):
                ledger.append("cursor", {"upstream_id": "camdeck", "sha": f"{index:040x}"})
            revisions = [event.revision for event in ledger.events]
            note(f"ASSERT revisions are 1..5 monotonic (got {revisions})")
            self.assertEqual(revisions, [1, 2, 3, 4, 5])
            self.assertEqual(ledger.revision, 5)
            snapshot = ledger.snapshot()
            self.assertEqual(snapshot["cursors"]["camdeck"], "0000000000000000000000000000000000000004")
        # Reopening replays the same state.
        with Ledger.open(self.dir) as reopened:
            self.assertEqual(reopened.revision, 5)
            self.assertEqual(reopened.snapshot()["cursors"]["camdeck"], snapshot["cursors"]["camdeck"])

    def test_l02_snapshot_is_derived_atomic_and_equals_replay(self) -> None:
        with Ledger.open(self.dir) as ledger:
            ledger.append("intent", {"task_id": "task-" + "a" * 64, "upstream_id": "camdeck"})
            ledger.append(
                "issue_created",
                {"task_id": "task-" + "a" * 64, "number": 7, "upstream_id": "camdeck"},
            )
            ledger.append("disposition", {"status": "deferred", "item": "b" * 40})
            ledger.append("state", {"state": "QUOTA_WAIT", "next_eligible_at": "2026-12-07T01:00:00Z"})
            path = ledger.write_snapshot()
            written = json.loads(path.read_text(encoding="utf-8"))
            note("ASSERT state.json equals the replayed snapshot and no .tmp file remains")
            self.assertEqual(written, json.loads(json.dumps(ledger.snapshot())))
            self.assertEqual(list(self.dir.glob("*.tmp")), [])
            self.assertNotIn("task-" + "a" * 64, written["pending_intents"])
            self.assertEqual(written["issues"]["task-" + "a" * 64]["number"], 7)
            self.assertEqual(written["workflow_state"], "QUOTA_WAIT")

    def test_l03_torn_tail_is_repaired_after_crash(self) -> None:
        with Ledger.open(self.dir) as ledger:
            ledger.append("cursor", {"upstream_id": "camdeck", "sha": "a" * 40})
        log = self.dir / "ledger.jsonl"
        complete = log.read_bytes()
        log.write_bytes(complete + b'{"revision":2,"recorded_at":"2026-12-07T00:00:00Z","event":"cur')
        note("ASSERT a torn final line is truncated on open (crash mid-append)")
        with Ledger.open(self.dir) as repaired:
            self.assertEqual(repaired.revision, 1)
            event = repaired.append("cursor", {"upstream_id": "camdeck", "sha": "b" * 40})
            self.assertEqual(event.revision, 2)
        with Ledger.open(self.dir) as reopened:
            self.assertEqual(reopened.revision, 2)

    def test_l04_mid_file_corruption_is_refused(self) -> None:
        self.dir.mkdir(parents=True)
        records = [
            {"revision": 1, "recorded_at": "2026-12-07T00:00:00Z", "event": "run", "payload": {}},
            {"revision": 5, "recorded_at": "2026-12-07T00:00:00Z", "event": "run", "payload": {}},
        ]
        log = self.dir / "ledger.jsonl"
        log.write_text("\n".join(json.dumps(record) for record in records) + "\n", encoding="utf-8")
        note("ASSERT a non-monotonic revision in the middle is LedgerCorrupt, not silently accepted")
        with self.assertRaises(LedgerCorrupt):
            Ledger.open(self.dir)

    def test_l05_readonly_open_creates_nothing(self) -> None:
        readonly = Ledger.open_readonly(self.dir)
        note("ASSERT read-only open (dry-run) does not create the directory or lock")
        self.assertFalse(self.dir.exists())
        with self.assertRaises(LedgerError):
            readonly.append("cursor", {"upstream_id": "camdeck", "sha": "a" * 40})

    def test_l06_second_instance_is_refused_by_os_lock(self) -> None:
        tool_dir = str(support.TOOL_DIR)
        code = (
            "import sys;"
            f"sys.path.insert(0, r'{tool_dir}');"
            "import ledger;"
            f"l = ledger.Ledger.open(r'{self.dir}');"
            "print('READY', flush=True);"
            "sys.stdin.readline();"
            "l.close()"
        )
        child = subprocess.Popen(
            [sys.executable, "-c", code],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        try:
            ready = child.stdout.readline().strip()
            self.assertEqual(ready, "READY")
            note("ASSERT a second process holding the OS lock makes Ledger.open raise LedgerLocked")
            with self.assertRaises(LedgerLocked):
                Ledger.open(self.dir)
        finally:
            child.stdin.close()
            child.wait(timeout=30)
            child.stdout.close()
            child.stderr.close()
        with Ledger.open(self.dir) as ledger:
            note("ASSERT the lock is released when the first instance exits")
            self.assertEqual(ledger.revision, 0)

    def test_l07_cursor_and_baseline_are_independent(self) -> None:
        with Ledger.open(self.dir) as ledger:
            ledger.append("cursor", {"upstream_id": "camdeck", "sha": "c" * 40})
            ledger.append("baseline", {"upstream_id": "camdeck", "sha": "8" * 40})
            note("ASSERT scan cursor and ported baseline are stored separately")
            self.assertEqual(ledger.cursor("camdeck"), "c" * 40)
            self.assertEqual(ledger.baseline("camdeck"), "8" * 40)
            ledger.append("cursor", {"upstream_id": "camdeck", "sha": "d" * 40})
            self.assertEqual(ledger.cursor("camdeck"), "d" * 40)
            self.assertEqual(ledger.baseline("camdeck"), "8" * 40)


if __name__ == "__main__":
    unittest.main(verbosity=2)
