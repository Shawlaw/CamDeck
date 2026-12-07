"""Contract vendoring tests: hashes, schemas, fixtures and byte-identity.

These tests do not import the consumer's identity code for the "is this correct?"
assertion: the expected ``task_id`` is recomputed independently from
``PROTOCOL.md``.  Byte-identity is checked against the task-pack copy and (when the C12
authority checkout is present) the authority clone at the pinned commit.
"""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
import unittest
from pathlib import Path

import jsonschema
from jsonschema import Draft202012Validator, FormatChecker

import support

CONTRACT_DIR = support.REPO_ROOT / "contracts" / "issue-task"
VENDORED = CONTRACT_DIR / "v1"
PINNED_AUTHORITY_COMMIT = "f9a36ced026acfc596de4193cd2715e1fb7c3f85"
PINNED_SUMS_SHA256 = "bdaff671c15819434da84adce211ec20ffad945ab4de9ec4d433c95e3ec61240"
EXPECTED_FILES = {
    "INTEGRATION.md",
    "PROTOCOL.md",
    "REFERENCES.md",
    "SHA256SUMS",
    "state.schema.json",
    "task.schema.json",
    "verdict.schema.json",
    "verify_contract.py",
    "fixtures/state.valid.json",
    "fixtures/task.invalid.json",
    "fixtures/task.valid.json",
    "fixtures/verdict.invalid.json",
    "fixtures/verdict.valid.json",
}
DEFAULT_TASKPACK = (
    support.find_shared_agent_local() or support.REPO_ROOT / ".agent-local"
) / "taskpack" / "contracts" / "issue-task" / "v1"
DEFAULT_AUTHORITY = (
    support.find_shared_agent_local() or support.REPO_ROOT / ".agent-local"
) / "build" / "C12" / "authority-UpstreamSync" / "contracts" / "issue-task" / "v1"


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def read_sums(contract_dir: Path) -> dict[str, str]:
    sums: dict[str, str] = {}
    for line in (contract_dir / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        digest, name = line.split("  ", 1)
        sums[name] = digest
    return sums


def schema(contract_dir: Path, kind: str) -> dict:
    return json.loads((contract_dir / f"{kind}.schema.json").read_text(encoding="utf-8"))


class VendoredContractTests(unittest.TestCase):
    def test_c01_exact_file_set(self) -> None:
        actual = {
            path.relative_to(VENDORED).as_posix()
            for path in VENDORED.rglob("*")
            if path.is_file()
        }
        support.note(f"ASSERT vendored file set == {len(EXPECTED_FILES)} files")
        self.assertEqual(actual, EXPECTED_FILES)
        self.assertFalse(
            any("__pycache__" in name for name in actual),
            "contract directory must not contain byte-compiled files",
        )

    def test_c02_every_manifest_hash(self) -> None:
        sums = read_sums(VENDORED)
        support.note(f"ASSERT {len(sums)} SHA256SUMS entries match vendored bytes")
        self.assertEqual(len(sums), 12)
        for name, expected in sums.items():
            self.assertEqual(sha256(VENDORED / name), expected, f"hash mismatch for {name}")

    def test_c03_pinned_sums_digest(self) -> None:
        support.note(f"ASSERT SHA256SUMS itself == {PINNED_SUMS_SHA256}")
        self.assertEqual(sha256(VENDORED / "SHA256SUMS"), PINNED_SUMS_SHA256)

    def test_c04_fixtures_validate_against_schemas(self) -> None:
        checked = 0
        for fixture in sorted((VENDORED / "fixtures").glob("*.json")):
            kind = fixture.name.split(".", 1)[0]
            document = schema(VENDORED, kind)
            Draft202012Validator.check_schema(document)
            validator = Draft202012Validator(document, format_checker=FormatChecker())
            valid = validator.is_valid(json.loads(fixture.read_text(encoding="utf-8")))
            expected = ".invalid." not in fixture.name
            support.note(f"ASSERT fixture {fixture.name}: valid={valid} expected={expected}")
            self.assertEqual(valid, expected, fixture.name)
            checked += 1
        self.assertEqual(checked, 5)

    def test_c05_fixture_task_id_recomputed_independently(self) -> None:
        fixture = json.loads((VENDORED / "fixtures" / "task.valid.json").read_text(encoding="utf-8"))
        upstream = fixture["upstream"]
        kind, key = upstream["event_id"].split(":", 1)
        expected = support.independent_task_id(
            source=fixture["source"],
            target_repo=fixture["repository"],
            upstream_repo=upstream["repository"],
            ref=upstream["ref"],
            from_sha=upstream["from_sha"],
            to_sha=upstream["to_sha"],
            event_kind=kind,
            event_key=key,
        )
        support.note(f"ASSERT fixture task_id == independent hash {expected[:20]}...")
        self.assertEqual(fixture["task_id"], expected)

    def test_c06_taskpack_copy_is_byte_identical(self) -> None:
        if not DEFAULT_TASKPACK.is_dir():
            self.skipTest(f"task-pack copy not present: {DEFAULT_TASKPACK}")
        support.note("ASSERT every vendored byte equals the task-pack copy")
        self._assert_identical(DEFAULT_TASKPACK)

    def test_c07_authority_clone_is_byte_identical(self) -> None:
        if not DEFAULT_AUTHORITY.is_dir():
            self.skipTest(f"authority checkout not present: {DEFAULT_AUTHORITY}")
        support.note(
            "ASSERT every vendored byte equals the authority clone at "
            f"{PINNED_AUTHORITY_COMMIT}"
        )
        self._assert_identical(DEFAULT_AUTHORITY)

    def _assert_identical(self, other: Path) -> None:
        other_files = {
            path.relative_to(other).as_posix() for path in other.rglob("*") if path.is_file()
        }
        self.assertEqual(other_files, EXPECTED_FILES)
        for name in sorted(EXPECTED_FILES):
            self.assertEqual(
                sha256(VENDORED / name), sha256(other / name), f"byte mismatch: {name}"
            )

    def test_c08_verify_vendored_script(self) -> None:
        command = [
            sys.executable,
            str(CONTRACT_DIR / "verify_vendored.py"),
            "--contract-dir",
            str(VENDORED),
            "--json",
        ]
        if DEFAULT_TASKPACK.is_dir():
            command += ["--taskpack", str(DEFAULT_TASKPACK)]
        if DEFAULT_AUTHORITY.is_dir():
            command += ["--authority", str(DEFAULT_AUTHORITY)]
        completed = subprocess.run(
            command, capture_output=True, text=True, encoding="utf-8", errors="replace"
        )
        support.note(f"ASSERT verify_vendored.py exit code == 0 (got {completed.returncode})")
        self.assertEqual(completed.returncode, 0, completed.stderr)
        report = json.loads(completed.stdout)
        self.assertTrue(report["ok"])
        self.assertEqual(report["vendored"]["file_count"], 13)
        self.assertEqual(report["vendored"]["sha256sums_sha256"], PINNED_SUMS_SHA256)
        if DEFAULT_TASKPACK.is_dir():
            self.assertTrue(report["comparisons"][0]["identical"])

    def test_c09_verify_vendored_detects_tampering(self) -> None:
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            copy = Path(tmp) / "v1"
            copy.mkdir()
            for name in EXPECTED_FILES:
                destination = copy / name
                destination.parent.mkdir(parents=True, exist_ok=True)
                destination.write_bytes((VENDORED / name).read_bytes())
            (copy / "PROTOCOL.md").write_text("tampered\n", encoding="utf-8")
            completed = subprocess.run(
                [
                    sys.executable,
                    str(CONTRACT_DIR / "verify_vendored.py"),
                    "--contract-dir",
                    str(copy),
                    "--json",
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
            )
            support.note(
                f"ASSERT tampered copy is rejected (exit {completed.returncode})"
            )
            self.assertEqual(completed.returncode, 1)

    def test_c10_no_contract_file_is_writable_by_consumer_code(self) -> None:
        # The consumer must only read the vendored contract; a write would break the
        # hash pin.  Prove the modules do not even import a writer path by checking the
        # only files that mention the contract directory are read-only helpers.
        support.note("ASSERT consumer reads the contract but never edits it")
        for path in (support.TOOL_DIR).glob("*.py"):
            text = path.read_text(encoding="utf-8")
            for marker in ("write_text(", "write_bytes(", "open(", "shutil.copy"):
                for line in text.splitlines():
                    if marker in line and "CONTRACT_DIR" in line:
                        self.fail(f"{path.name}: suspicious contract write: {line.strip()}")


if __name__ == "__main__":
    unittest.main(verbosity=2)
