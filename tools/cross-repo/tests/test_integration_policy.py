"""Cross-repo integration policy tests (C13).

Every claim in ``docs/integration/cross-repo.md`` has one test here: the lock/vendored
byte-identity, the single pinned authority commit, the reviewed re-vendor rule (including
the tampered-fixture negative), no unpinned action references (the rule itself is tested
with synthetic workflows, not just the current files), the stable version + compatibility
policy, and the honesty of the two `BLOCKED_DEPENDENCY` caller verdicts.
"""

from __future__ import annotations

import hashlib
import io
import json
import re
import tempfile
import tomllib
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

import support

import authority_lock
import integration_policy

USES_RE = re.compile(r"^\s*(?:-\s*)?uses:\s*[\"']?(?P<ref>[^\s\"'#]+)", re.M)
PINNED_ACTION_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+@[0-9a-f]{40}$")
SHA40 = "0123456789abcdef0123456789abcdef01234567"


def tool_lock_pins() -> dict[str, str]:
    with support.TOOLS_LOCK.open("rb") as handle:
        return dict(tomllib.load(handle)["github_actions"])


class AllChecksTests(unittest.TestCase):
    def test_c01_every_policy_check_passes(self) -> None:
        lock = authority_lock.load_lock(support.LOCK_PATH)
        results = integration_policy.run_all(lock)
        support.note("ASSERT all cross-repo policy checks pass: " + ", ".join(r["name"] for r in results))
        for result in results:
            self.assertEqual(result["status"], "PASS", f"{result['name']}: {result['detail']}")

    def test_c02_policy_cli_writes_evidence(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            target = Path(scratch) / "policy.json"
            with redirect_stdout(io.StringIO()):
                exit_code = integration_policy.main(["--json", str(target)])
            self.assertEqual(exit_code, 0)
            report = json.loads(target.read_text(encoding="utf-8"))
        self.assertEqual(report["schema"], integration_policy.SCHEMA)
        self.assertTrue(report["ok"])
        self.assertEqual(len(report["checks"]), len(integration_policy.CHECKS))


class ActionPinTests(unittest.TestCase):
    def test_c10_every_workflow_uses_is_sha_pinned_and_locked(self) -> None:
        pins = tool_lock_pins()
        files = sorted(support.WORKFLOW_DIR.glob("*.yml")) + sorted(support.WORKFLOW_DIR.glob("*.yaml"))
        support.note(f"ASSERT {len(files)} workflows: every uses: is a full-SHA locked action")
        self.assertTrue(files)
        seen = 0
        for path in files:
            text = path.read_text(encoding="utf-8")
            for match in USES_RE.finditer(text):
                ref = match.group("ref")
                seen += 1
                self.assertRegex(ref, PINNED_ACTION_RE.pattern, f"{path.name}: {ref}")
                self.assertIn(ref, pins, f"{path.name}: {ref} is not in tools.lock.toml")
                self.assertNotIn("Shawlaw/UpstreamSync", ref)
                self.assertNotIn("Shawlaw/AgentLoop", ref)
        support.note(f"ASSERT {seen} pinned action references, no authority reference installed")
        self.assertGreater(seen, 0)

    def test_c11_mutable_and_authority_refs_are_rejected_by_the_rule(self) -> None:
        pins = tool_lock_pins()
        bad_workflows = {
            "mutable.yml": "jobs:\n  a:\n    steps:\n      - uses: actions/checkout@v4\n",
            "unlocked.yml": f"jobs:\n  a:\n    steps:\n      - uses: someone/unknown@{SHA40}\n",
            "no-ref.yml": "jobs:\n  a:\n    steps:\n      - uses: actions/checkout\n",
            "authority-workflow.yml": (
                "jobs:\n  a:\n"
                f"    uses: Shawlaw/UpstreamSync/.github/workflows/watch.yml@{SHA40}\n"
            ),
            "authority-action.yml": (
                "jobs:\n  a:\n    steps:\n"
                f"      - uses: Shawlaw/AgentLoop@{SHA40}\n"
            ),
        }
        for name, text in bad_workflows.items():
            scan = integration_policy.scan_uses(pins, has_reusable=False, workflows={name: text})
            support.note(f"ASSERT {name} is rejected: {scan['problems']}")
            self.assertTrue(scan["problems"], name)

    def test_c12_pinned_action_and_published_reusable_workflow_are_accepted(self) -> None:
        pins = tool_lock_pins()
        good_action = f"actions/checkout@{SHA40}"
        accepted = integration_policy.scan_uses(
            {**pins, good_action: "v9.9.9"},
            has_reusable=False,
            workflows={"good.yml": f"jobs:\n  a:\n    steps:\n      - uses: {good_action}\n"},
        )
        support.note("ASSERT a fully pinned, locked action is accepted")
        self.assertEqual(accepted["problems"], [])
        accepted_reusable = integration_policy.scan_uses(
            pins,
            has_reusable=True,
            workflows={
                "caller.yml": (
                    "jobs:\n  a:\n"
                    f"    uses: Shawlaw/AgentLoop/.github/workflows/task.yml@{SHA40}\n"
                )
            },
        )
        support.note("ASSERT an authority reusable workflow is accepted only once one is published")
        self.assertEqual(accepted_reusable["problems"], [])
        foreign = integration_policy.scan_uses(
            pins,
            has_reusable=True,
            workflows={"caller.yml": f"jobs:\n  a:\n    uses: nobody/else/.github/workflows/x.yml@{SHA40}\n"},
        )
        support.note("ASSERT a non-authority reusable workflow is rejected")
        self.assertTrue(foreign["problems"])

    def test_c13_no_caller_workflow_is_installed_while_blocked(self) -> None:
        lock = authority_lock.load_lock(support.LOCK_PATH)
        block = integration_policy.check_caller_blocked(lock)
        installed = {spec.install_workflow_path.rsplit("/", 1)[-1] for spec in integration_policy.callers.CALLERS}
        present = {path.name for path in support.WORKFLOW_DIR.glob("*.yml")}
        support.note(f"ASSERT no planned caller workflow is installed: {sorted(installed & present)}")
        self.assertEqual(installed & present, set())
        self.assertTrue(all(item["status"] == "BLOCKED_DEPENDENCY" for item in block["detail"]["callers"]))


class ReviewedRevendorTests(unittest.TestCase):
    def test_c20_tampered_fixture_fails_the_lock_verification(self) -> None:
        lock = support.load_lock()
        with tempfile.TemporaryDirectory() as scratch:
            copy = support.copy_contract_to(Path(scratch))
            (copy / "REFERENCES.md").write_text("tampered\n", encoding="utf-8")
            support.note("ASSERT a tampered vendored contract fails the lock verifier")
            with self.assertRaises(authority_lock.ContractViolation):
                authority_lock.verify_vendored(lock, copy)

    def test_c21_every_bump_without_a_revendor_is_rejected(self) -> None:
        lock = support.load_lock()
        result = integration_policy.check_reviewed_revendor(lock)
        cases = {item["case"] for item in result["detail"]["rejected"]}
        support.note(f"ASSERT rejected bump cases: {sorted(cases)}")
        self.assertEqual(
            cases,
            {
                "tampered-vendored-byte",
                "unexpected-file",
                "authority-commit-bump-without-revendor",
                "contract-version-bump-without-revendor",
                "manifest-digest-bump-without-revendor",
            },
        )
        for item in result["detail"]["rejected"]:
            if item["case"].endswith("without-revendor"):
                self.assertIn("re-vendor", item["reason"].lower())

    def test_c22_lock_rejects_a_new_contract_version_without_new_bytes(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            path = support.copy_lock_to(
                Path(scratch), lambda document: document["contract"].update({"version": "1.1.0"})
            )
            with self.assertRaises(authority_lock.ContractViolation):
                authority_lock.verify_vendored(authority_lock.load_lock(path))


class VersionCompatibilityTests(unittest.TestCase):
    def test_c30_stable_version_and_policy_are_recorded(self) -> None:
        lock = support.load_lock()
        result = integration_policy.check_version_compatibility(lock)
        support.note(f"ASSERT compatibility policy: {result['detail']['compatibility']['policy']}")
        self.assertEqual(lock["contract"]["version"], support.EXPECTED_CONTRACT_VERSION)
        self.assertTrue(lock["contract"]["compatibility"]["revendor_required_on_any_contract_byte_change"])
        self.assertEqual(lock["contract"]["compatibility"]["min_supported"], lock["contract"]["version"])

    def test_c31_a_pretend_compatible_version_is_rejected(self) -> None:
        lock = json.loads(json.dumps(support.load_lock()))
        lock["contract"]["version"] = "2.0.0"
        with self.assertRaises(integration_policy.CheckFailure):
            integration_policy.check_version_compatibility(lock)
        lock = json.loads(json.dumps(support.load_lock()))
        lock["contract"]["compatibility"]["min_supported"] = "0.9.0"
        with self.assertRaises(integration_policy.CheckFailure):
            integration_policy.check_version_compatibility(lock)

    def test_c32_docs_must_record_the_policy(self) -> None:
        lock = support.load_lock()
        with tempfile.TemporaryDirectory() as scratch:
            empty = Path(scratch) / "cross-repo.md"
            empty.write_text("# nothing here\n", encoding="utf-8")
            with self.assertRaises(integration_policy.CheckFailure):
                integration_policy.check_docs(lock, empty)
        support.note("ASSERT docs/integration/cross-repo.md records both authorities, pins and policy")


class BlockedDependencyTests(unittest.TestCase):
    def test_c40_removing_a_blocked_dependency_breaks_the_policy(self) -> None:
        lock = json.loads(json.dumps(support.load_lock()))
        lock["blocked_dependencies"] = [
            item for item in lock["blocked_dependencies"] if item["id"] != "BD-AGENTLOOP-REUSABLE-WORKFLOW"
        ]
        support.note("ASSERT an unrecorded blocker cannot be silently dropped")
        with self.assertRaises(integration_policy.CheckFailure):
            integration_policy.check_caller_blocked(lock)

    def test_c41_every_blocker_has_a_specific_unblock_condition(self) -> None:
        lock = support.load_lock()
        result = integration_policy.check_caller_blocked(lock)
        ids = {item["id"] for item in lock["blocked_dependencies"]}
        for wanted in (
            "BD-UPSTREAMSYNC-REUSABLE-WORKFLOW",
            "BD-UPSTREAMSYNC-PUBLISHED-CLI",
            "BD-OWNER-ENABLES-ACTIONS",
            "BD-AGENTLOOP-REUSABLE-WORKFLOW",
            "BD-REAL-SANDBOX-LOOP-EVIDENCE",
        ):
            self.assertIn(wanted, ids)
        support.note(f"ASSERT {len(ids)} blocked dependencies with concrete unblock conditions")
        self.assertEqual(len(ids), len(lock["blocked_dependencies"]))
        self.assertTrue(all(len(item["unblock_condition"]) > 40 for item in lock["blocked_dependencies"]))


if __name__ == "__main__":
    unittest.main(verbosity=2)
