"""Contract-group consumer policy tests (C13).

Pins the claim "the vendored issue-task/v1 tree is exactly what the reviewed authority pin
describes": independent hash recomputation, `SHA256SUMS`, the declared protocol version, the
optional pinned-checkout and authority-CLI checks, and the negative cases (tampered byte,
extra file, missing file, tampered manifest).  No network: the authority state is the
committed lock fixture.
"""

from __future__ import annotations

import io
import json
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

import support

import authority_lock
import contract_consumer


class LockFixtureTests(unittest.TestCase):
    def test_c01_lock_is_well_formed_and_pins_the_reviewed_commit(self) -> None:
        lock = authority_lock.load_lock(support.LOCK_PATH)
        support.note(f"ASSERT lock authority commit == {support.EXPECTED_AUTHORITY_COMMIT}")
        self.assertEqual(lock["contract"]["authority_commit"], support.EXPECTED_AUTHORITY_COMMIT)
        self.assertEqual(lock["contract"]["sha256sums_sha256"], support.EXPECTED_SUMS_SHA256)
        self.assertEqual(lock["contract"]["version"], support.EXPECTED_CONTRACT_VERSION)
        self.assertEqual(lock["contract"]["file_count"], 13)
        self.assertEqual(len(lock["contract"]["files"]), 12)
        for name in ("upstreamsync", "agentloop"):
            self.assertRegex(lock["authorities"][name]["observed_head"], r"^[0-9a-f]{40}$")
        support.note("ASSERT both observed authority heads are full 40-hex commits")

    def test_c02_every_vendored_byte_matches_the_lock_independently(self) -> None:
        lock = support.load_lock()
        sums = support.read_sums()
        files = support.manifest_files()
        support.note(f"ASSERT {len(files)} vendored files; every SHA-256 recomputed from bytes")
        self.assertEqual(len(files), 13)
        self.assertEqual(sorted(sums), sorted(lock["contract"]["files"]))
        for name, expected in lock["contract"]["files"].items():
            self.assertEqual(support.sha256(support.CONTRACT_DIR / name), expected, name)
            self.assertEqual(sums[name], expected, f"SHA256SUMS disagrees for {name}")

    def test_c03_manifest_digest_and_declared_version(self) -> None:
        sums_digest = support.sha256(support.CONTRACT_DIR / "SHA256SUMS")
        support.note(f"ASSERT SHA256SUMS digest == {support.EXPECTED_SUMS_SHA256}")
        self.assertEqual(sums_digest, support.EXPECTED_SUMS_SHA256)
        self.assertEqual(sums_digest, support.load_lock()["contract"]["sha256sums_sha256"])
        first_line = (support.CONTRACT_DIR / "PROTOCOL.md").read_text(encoding="utf-8").splitlines()[0]
        support.note(f"ASSERT PROTOCOL.md declares the frozen version: {first_line}")
        self.assertIn(support.EXPECTED_CONTRACT_VERSION, first_line)

    def test_c05_agentloop_licence_scope_is_recorded_correctly(self) -> None:
        lock = support.load_lock()
        agentloop = lock["authorities"]["agentloop"]
        support.note(
            "ASSERT AgentLoop ships an MIT licence only for the vendored contract, "
            "not for its own source/workflow"
        )
        self.assertTrue(agentloop["license_file_present"])
        self.assertFalse(agentloop["repository_level_license_file_present"])
        self.assertEqual(agentloop["license_scope"], "vendored-contract-only")
        self.assertEqual(agentloop["license_spdx"], "MIT")
        paths = {item["path"]: item for item in agentloop["license_files"]}
        self.assertIn("contracts/issue-task/LICENSE", paths)
        self.assertEqual(
            paths["contracts/issue-task/LICENSE"]["sha256"],
            "d33ae3fcc8017c88b83e43a043eb4bb75808dcd9b3d9a7e6cfeb2ccc217a7a96",
        )
        self.assertTrue(paths["contracts/issue-task/LICENSE"]["byte_identical_to_upstreamsync_license_at_pin"])
        self.assertIsNone(agentloop["repository_level_license_spdx"])

    def test_c06_planned_caller_workflow_source_cites_the_readme(self) -> None:
        lock = support.load_lock()
        source = lock["authorities"]["upstreamsync"]["planned_reusable_workflow"]["source"]
        support.note(f"ASSERT planned reusable workflow source: {source}")
        self.assertIn("README.md", source)
        self.assertNotIn("architecture.md milestone table", source)

    def test_c07_only_unpublished_reusable_workflows_are_locked_null(self) -> None:
        lock = support.load_lock()
        for name in ("upstreamsync", "agentloop"):
            authority = lock["authorities"][name]
            self.assertIsNone(authority["reusable_workflow"])
            self.assertTrue(all(entry["workflow_call"] is False for entry in authority["workflows"]))
            self.assertEqual(authority["tags"], [])
            self.assertEqual(authority["releases"], [])


class ConsumerTests(unittest.TestCase):
    def test_c10_offline_consumer_passes(self) -> None:
        report = contract_consumer.consume()
        support.note(f"ASSERT consumer ok={report['ok']} checks={[c['name'] for c in report['checks']]}")
        self.assertTrue(report["ok"], report)
        self.assertEqual(report["vendored"]["file_count"], 13)
        self.assertEqual(report["vendored"]["sha256sums_sha256"], support.EXPECTED_SUMS_SHA256)
        self.assertEqual(report["pin_consistency"]["authority_commit"], support.EXPECTED_AUTHORITY_COMMIT)

    def test_c11_authority_cli_status_is_honest(self) -> None:
        report = contract_consumer.consume()
        status = report["authority_cli"]["status"]
        support.note(f"ASSERT authority CLI status is honest: {status}")
        if status == "PASS":
            # A source install at the pinned commit was available locally (no published release).
            self.assertEqual(report["authority_cli"].get("verify_exit"), 0)
            self.assertIn("contract OK", report["authority_cli"]["commands"][-1]["stdout"])
        else:
            self.assertEqual(status, "BLOCKED_DEPENDENCY")
            blocked = report["blocked_dependencies"][0]
            self.assertEqual(blocked["dependency"], "BD-UPSTREAMSYNC-PUBLISHED-CLI")
            self.assertIn("no ", blocked["reason"])
            self.assertIn("unblock_condition", blocked)

    def test_c12_missing_cli_is_blocked_not_a_pass(self) -> None:
        with mock.patch.object(contract_consumer, "find_authority_cli", return_value=None):
            report = contract_consumer.consume()
        support.note("ASSERT a missing authority CLI is BLOCKED_DEPENDENCY, not silence")
        self.assertTrue(report["ok"])  # offline verification still passes...
        self.assertEqual(report["blocked_dependencies"][0]["status"], "BLOCKED_DEPENDENCY")
        with mock.patch.object(contract_consumer, "find_authority_cli", return_value=None):
            with redirect_stderr(io.StringIO()), redirect_stdout(io.StringIO()):
                exit_code = contract_consumer.main(["--require-cli"])
        support.note(f"ASSERT --require-cli turns the missing artifact into exit {exit_code}")
        self.assertEqual(exit_code, 3)

    def test_c13_failing_cli_is_a_hard_failure(self) -> None:
        failing = {"path": "fake", "status": "FAIL", "reason": "contract verify exited 3", "commands": []}
        with mock.patch.object(contract_consumer, "find_authority_cli", return_value=Path("fake")):
            with mock.patch.object(contract_consumer, "run_authority_cli", return_value=failing):
                report = contract_consumer.consume()
        support.note("ASSERT a present-but-failing authority CLI fails the consumer")
        self.assertFalse(report["ok"])
        self.assertIn("authority CLI check failed", report["error"])

    def test_c14_explicit_missing_cli_path_is_a_usage_error(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            missing = Path(scratch) / "upstream-sync.exe"
            with redirect_stderr(io.StringIO()), redirect_stdout(io.StringIO()):
                exit_code = contract_consumer.main(["--cli", str(missing)])
        support.note(f"ASSERT explicit missing --cli exits {exit_code}")
        self.assertEqual(exit_code, 2)

    def test_c15_json_report_is_written(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            target = Path(scratch) / "evidence" / "consumer.json"
            with redirect_stdout(io.StringIO()):
                exit_code = contract_consumer.main(["--json", str(target)])
            self.assertEqual(exit_code, 0)
            report = json.loads(target.read_text(encoding="utf-8"))
        self.assertEqual(report["schema"], contract_consumer.SCHEMA)
        self.assertTrue(report["ok"])


class TamperedFixtureTests(unittest.TestCase):
    def _consume(self, contract_dir: Path) -> dict:
        return contract_consumer.consume(contract_dir=contract_dir)

    def test_c20_tampered_byte_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            copy = support.copy_contract_to(Path(scratch))
            target = copy / "PROTOCOL.md"
            target.write_bytes(target.read_bytes() + b"\n<!-- hand edit -->\n")
            support.note("ASSERT a hand-edited vendored byte is rejected by hashes")
            with self.assertRaises(authority_lock.ContractViolation):
                self._consume(copy)
            with redirect_stderr(io.StringIO()), redirect_stdout(io.StringIO()):
                self.assertEqual(contract_consumer.main(["--contract-dir", str(copy)]), 1)

    def test_c21_unexpected_file_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            copy = support.copy_contract_to(Path(scratch))
            (copy / "NOTES.md").write_text("stray\n", encoding="utf-8")
            support.note("ASSERT a stray file (e.g. __pycache__) is rejected")
            with self.assertRaises(authority_lock.ContractViolation):
                self._consume(copy)

    def test_c22_missing_file_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            copy = support.copy_contract_to(Path(scratch))
            (copy / "verdict.schema.json").unlink()
            support.note("ASSERT a missing hash-pinned file is rejected")
            with self.assertRaises(authority_lock.ContractViolation):
                self._consume(copy)

    def test_c23_tampered_manifest_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            copy = support.copy_contract_to(Path(scratch))
            sums = copy / "SHA256SUMS"
            lines = sums.read_text(encoding="utf-8").splitlines()
            lines[0] = "0" * 64 + lines[0][64:]
            sums.write_text("\n".join(lines) + "\n", encoding="utf-8")
            support.note("ASSERT an edited SHA256SUMS (digest and per-file hashes) is rejected")
            with self.assertRaises(authority_lock.ContractViolation):
                self._consume(copy)

    def test_c24_tampering_is_caught_by_both_independent_verifiers(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            copy = support.copy_contract_to(Path(scratch))
            (copy / "task.schema.json").write_text("{}\n", encoding="utf-8")
            support.note("ASSERT C12 verify_vendored.py rejects the same tampered tree")
            completed = subprocess.run(
                [
                    sys.executable,
                    str(support.REPO_ROOT / "contracts" / "issue-task" / "verify_vendored.py"),
                    "--contract-dir",
                    str(copy),
                    "--json",
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
            )
            self.assertEqual(completed.returncode, 1, completed.stderr)
            report = json.loads(completed.stdout)
            self.assertFalse(report["ok"])
            self.assertTrue(report["error"])


class AuthorityCheckoutTests(unittest.TestCase):
    def test_c30_existing_verifier_still_passes(self) -> None:
        completed = subprocess.run(
            [sys.executable, str(support.REPO_ROOT / "contracts" / "issue-task" / "verify_vendored.py"), "--json"],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        support.note(f"ASSERT verify_vendored.py exit={completed.returncode}")
        self.assertEqual(completed.returncode, 0, completed.stderr)
        report = json.loads(completed.stdout)
        self.assertTrue(report["ok"])
        self.assertEqual(report["vendored"]["sha256sums_sha256"], support.EXPECTED_SUMS_SHA256)

    def test_c31_pinned_authority_checkout_is_byte_identical(self) -> None:
        clone = support.authority_clone()
        if clone is None:
            self.skipTest("shared .agent-local C12 authority checkout is not present (offline CI)")
        lock = support.load_lock()
        report = authority_lock.verify_authority_checkout(lock, clone)
        support.note(f"ASSERT pinned clone HEAD={report['head']} is byte-identical ({report['file_count']} files)")
        self.assertEqual(report["head"], support.EXPECTED_AUTHORITY_COMMIT)
        self.assertTrue(report["identical"])

    def test_c32_checkout_at_the_wrong_commit_is_refused(self) -> None:
        import subprocess as sp

        with tempfile.TemporaryDirectory() as scratch:
            fake = Path(scratch)
            sp.run(["git", "init", "-q", str(fake)], check=True)
            for key, value in (("user.name", "Synthetic"), ("user.email", "synthetic@example.invalid")):
                sp.run(["git", "-C", str(fake), "config", key, value], check=True)
            (fake / "README.md").write_text("wrong history\n", encoding="utf-8")
            sp.run(["git", "-C", str(fake), "add", "README.md"], check=True)
            sp.run(["git", "-C", str(fake), "commit", "-q", "-m", "not the authority"], check=True)
            head = sp.run(
                ["git", "-C", str(fake), "rev-parse", "HEAD"],
                capture_output=True,
                text=True,
                encoding="utf-8",
            ).stdout.strip()
            self.assertNotEqual(head, support.EXPECTED_AUTHORITY_COMMIT)
            support.note(f"ASSERT a real repository at the wrong HEAD ({head[:8]}) is refused")
            with self.assertRaises(authority_lock.ContractViolation):
                authority_lock.verify_authority_checkout(support.load_lock(), fake)

    def test_c33_a_plain_directory_cannot_prove_the_pinned_commit(self) -> None:
        import shutil

        with tempfile.TemporaryDirectory() as scratch:
            plain = Path(scratch) / "authority-without-git"
            destination = plain / "contracts" / "issue-task" / "v1"
            destination.parent.mkdir(parents=True)
            shutil.copytree(support.CONTRACT_DIR, destination)
            support.note("ASSERT byte-identical contract bytes without a git checkout are refused")
            with self.assertRaises(authority_lock.ContractViolation):
                authority_lock.verify_authority_checkout(support.load_lock(), plain)


if __name__ == "__main__":
    unittest.main(verbosity=2)
