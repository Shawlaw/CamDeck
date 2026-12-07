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
from unittest import mock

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
            allowed_workflow_refs={f"Shawlaw/AgentLoop/.github/workflows/task.yml@{SHA40}"},
        )
        support.note("ASSERT an authority reusable workflow is accepted only once it is the locked one")
        self.assertEqual(accepted_reusable["problems"], [])
        unlocked_reusable = integration_policy.scan_uses(
            pins,
            has_reusable=True,
            workflows={
                "caller.yml": (
                    "jobs:\n  a:\n"
                    f"    uses: Shawlaw/AgentLoop/.github/workflows/task.yml@{SHA40}\n"
                )
            },
            allowed_workflow_refs=set(),
        )
        support.note("ASSERT a reusable workflow that is not the reviewed lock entry is rejected")
        self.assertTrue(unlocked_reusable["problems"])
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


class PolicyFailureReportingTests(unittest.TestCase):
    def test_c50_tampered_contract_fails_with_a_report_not_a_traceback(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            copy = support.copy_contract_to(root)
            (copy / "PROTOCOL.md").write_text("tampered protocol\n", encoding="utf-8")
            target = root / "policy.json"
            with redirect_stderr(io.StringIO()), redirect_stdout(io.StringIO()):
                exit_code = integration_policy.main(
                    ["--contract-dir", str(copy), "--json", str(target)]
                )
            support.note(f"ASSERT tampered contract -> CLI exit {exit_code}, JSON report written")
            self.assertEqual(exit_code, 1)
            report = json.loads(target.read_text(encoding="utf-8"))
        self.assertFalse(report["ok"])
        names = {item["name"]: item for item in report["checks"]}
        self.assertEqual(names["vendored-contract"]["status"], "FAIL")
        self.assertIn("PROTOCOL.md", names["vendored-contract"]["detail"])
        self.assertEqual(len(report["checks"]), len(integration_policy.CHECKS))

    def test_c51_observed_state_rejects_a_wrong_planned_workflow_source(self) -> None:
        lock = json.loads(json.dumps(support.load_lock()))
        lock["authorities"]["upstreamsync"]["planned_reusable_workflow"]["source"] = (
            "docs/architecture.md milestone table (U07)"
        )
        with self.assertRaises(integration_policy.CheckFailure):
            integration_policy.check_observed_state(lock)
        lock = json.loads(json.dumps(support.load_lock()))
        lock["authorities"]["agentloop"]["repository_level_license_file_present"] = True
        with self.assertRaises(integration_policy.CheckFailure):
            integration_policy.check_observed_state(lock)


class InstallPlanTests(unittest.TestCase):
    """C13-R04: the simulated post-publication state must be representable and pass policy."""

    WORKFLOW_SHA = "89abcdef0123456789abcdef0123456789abcdef"
    WORKFLOW_PATH = ".github/workflows/watch.yml"
    AUTHORIZED_AT = "2026-12-20T00:00:00Z"

    def _published_lock(self, **kwargs) -> dict:
        return support.published_authority_lock(
            "upstreamsync", self.WORKFLOW_PATH, self.WORKFLOW_SHA, **kwargs
        )

    def test_c60_published_workflow_needs_a_recorded_owner_authorization(self) -> None:
        lock = self._published_lock()
        with tempfile.TemporaryDirectory() as scratch:
            path = Path(scratch) / "lock.json"
            path.write_text(json.dumps(lock), encoding="utf-8")
            authority_lock.load_lock(path)  # accepted once the authorization is recorded
            lock_without_authorization = json.loads(json.dumps(lock))
            lock_without_authorization["install_authorization"] = []
            path.write_text(json.dumps(lock_without_authorization), encoding="utf-8")
            support.note("ASSERT a published reusable workflow cannot be recorded without owner authorization")
            with self.assertRaises(authority_lock.LockError):
                authority_lock.load_lock(path)

    def test_c61_published_lock_and_installed_caller_pass_policy(self) -> None:
        lock = self._published_lock()
        spec = next(spec for spec in integration_policy.callers.CALLERS if spec.caller_id == "upstreamsync-watch")
        rendered = integration_policy.callers.render_caller_yaml(
            spec, self.WORKFLOW_SHA, self.WORKFLOW_PATH, "v1.0.0"
        )
        self.assertIn(self.WORKFLOW_SHA, rendered)
        with tempfile.TemporaryDirectory() as scratch:
            workflows = Path(scratch)
            (workflows / spec.install_workflow_path.rsplit("/", 1)[-1]).write_text(rendered, encoding="utf-8")
            results = integration_policy.run_all(lock, workflow_dir=workflows)
        support.note(
            "ASSERT published lock + installed caller => "
            + ", ".join(f"{item['name']}={item['status']}" for item in results)
        )
        for item in results:
            self.assertEqual(item["status"], "PASS", f"{item['name']}: {item['detail']}")
        callers_result = next(item for item in results if item["name"] == "caller-blocked")
        statuses = {item["caller_id"]: item["status"] for item in callers_result["detail"]["callers"]}
        self.assertEqual(statuses["upstreamsync-watch"], "READY_FOR_OWNER_AUTHORIZATION")

    # ------------------------------------ R3: policy-level caller contract enforcement
    def _policy_with_caller(
        self,
        caller_text: str,
        lock: dict | None = None,
        workflow_name: str | None = None,
    ) -> dict[str, dict]:
        active_lock = lock if lock is not None else self._published_lock()
        spec = next(spec for spec in integration_policy.callers.CALLERS if spec.caller_id == "upstreamsync-watch")
        name = workflow_name or spec.install_workflow_path.rsplit("/", 1)[-1]
        with tempfile.TemporaryDirectory() as scratch:
            workflows = Path(scratch)
            (workflows / name).write_text(caller_text, encoding="utf-8")
            results = integration_policy.run_all(active_lock, workflow_dir=workflows)
        return {item["name"]: item for item in results}

    def _rendered_caller(self) -> str:
        spec = next(spec for spec in integration_policy.callers.CALLERS if spec.caller_id == "upstreamsync-watch")
        return integration_policy.callers.render_caller_yaml(
            spec, self.WORKFLOW_SHA, self.WORKFLOW_PATH, "v1.0.0"
        )

    def test_c62_policy_rejects_pull_request_trigger_on_a_caller(self) -> None:
        rendered = self._rendered_caller().replace(
            "on:\n  workflow_dispatch: {}\n", "on:\n  workflow_dispatch: {}\n  pull_request:\n"
        )
        results = self._policy_with_caller(rendered)
        support.note("ASSERT permission-scope independently rejects a pull_request caller trigger")
        self.assertEqual(results["permission-scope"]["status"], "FAIL")
        self.assertIn("pull_request", results["permission-scope"]["detail"])

    def test_c63_policy_rejects_dry_run_false(self) -> None:
        rendered = self._rendered_caller().replace("dry-run: true", "dry-run: false")
        results = self._policy_with_caller(rendered)
        support.note("ASSERT permission-scope independently rejects dry-run: false while blocked")
        self.assertEqual(results["permission-scope"]["status"], "FAIL")
        self.assertIn("dry-run", results["permission-scope"]["detail"])

    def test_c64_policy_rejects_a_second_reviewed_job(self) -> None:
        rendered = self._rendered_caller()
        rendered += (
            "  upstreamsync-watch-2:\n"
            f"    uses: Shawlaw/UpstreamSync/{self.WORKFLOW_PATH}@{self.WORKFLOW_SHA}  # v1.0.0\n"
            "    permissions:\n"
            "      contents: read\n"
        )
        results = self._policy_with_caller(rendered)
        support.note("ASSERT permission-scope independently rejects a second reviewed caller job")
        self.assertEqual(results["permission-scope"]["status"], "FAIL")
        self.assertIn("exactly one", results["permission-scope"]["detail"])

    # ------------------------- R4: authorization identity binding at the policy layer
    def _evil_authorization(self, **flags) -> dict:
        entry = {
            "caller": "upstreamsync-watch",
            "authority_repository": "evil/repo",
            "reusable_workflow_path": "evil/workflow.yml",
            "owner_authorized": True,
            "authorized_at_utc": self.AUTHORIZED_AT,
        }
        entry.update(flags)
        return entry

    def _file_lock_problems(self, lock: dict) -> Exception | None:
        with tempfile.TemporaryDirectory() as scratch:
            path = support.write_lock_document(Path(scratch), lock)
            try:
                authority_lock.load_lock(path)
            except authority_lock.LockError as exc:
                return exc
        return None

    def test_c65_policy_rejects_an_extra_crossed_authorization(self) -> None:
        lock = self._published_lock(
            extra_authorizations=(self._evil_authorization(live_execution_authorized=True),)
        )
        rendered = self._rendered_caller().replace("dry-run: true", "dry-run: false")
        results = self._policy_with_caller(rendered, lock)
        support.note("ASSERT permission-scope independently rejects an extra evil-repo authorization")
        detail = results["permission-scope"]["detail"]
        self.assertEqual(results["permission-scope"]["status"], "FAIL")
        self.assertIn("one-to-one", detail)
        self.assertIn("dry-run", detail)
        # The policy's own loader rejects the same lock file (fail closed, exit 2).
        self.assertIsInstance(self._file_lock_problems(lock), authority_lock.LockError)

    def test_c66_policy_rejects_a_wrong_caller_authorization(self) -> None:
        lock = self._published_lock(caller="agentloop-issue-task")
        results = self._policy_with_caller(self._rendered_caller(), lock)
        support.note("ASSERT a wrong-caller matching entry does not authorize the watch caller")
        detail = results["permission-scope"]["detail"]
        self.assertEqual(results["permission-scope"]["status"], "FAIL")
        self.assertIn("no owner authorization", detail)
        self.assertIsInstance(self._file_lock_problems(lock), authority_lock.LockError)

    def test_c67_policy_does_not_inherit_the_live_flag_from_a_wrong_entry(self) -> None:
        lock = self._published_lock(
            extra_authorizations=(self._evil_authorization(live_execution_authorized=True),)
        )
        rendered = self._rendered_caller().replace("dry-run: true", "dry-run: false")
        results = self._policy_with_caller(rendered, lock)
        support.note("ASSERT live_execution_authorized is only read from the bound entry")
        self.assertEqual(results["permission-scope"]["status"], "FAIL")
        self.assertIn("dry-run", results["permission-scope"]["detail"])

    def test_c68_policy_requires_the_reusable_tag_to_match_tools_lock(self) -> None:
        ref = f"Shawlaw/UpstreamSync/{self.WORKFLOW_PATH}@{self.WORKFLOW_SHA}"
        lock = self._published_lock(tag="v9.9.9")  # tools.lock.toml pins v1.0.0
        with mock.patch.object(
            integration_policy, "load_reusable_workflow_pins", return_value={ref: "v1.0.0"}
        ):
            results = self._policy_with_caller(self._rendered_caller(), lock)
        support.note("ASSERT a reusable-workflow tag that differs from tools.lock is rejected")
        self.assertEqual(results["permission-scope"]["status"], "FAIL")
        self.assertIn("tag", results["permission-scope"]["detail"])

    def test_c69_policy_keeps_expression_inputs_owner_flag_gated(self) -> None:
        expression = '${{ inputs.repo }}'
        rendered = self._rendered_caller().replace('"Shawlaw/CamDeck"', json.dumps(expression))
        results = self._policy_with_caller(rendered)
        support.note("ASSERT permission-scope rejects an expression without the owner flag")
        self.assertEqual(results["permission-scope"]["status"], "FAIL")
        self.assertIn("allow_expression_inputs", results["permission-scope"]["detail"])
        results = self._policy_with_caller(
            rendered, self._published_lock(allow_expression=True)
        )
        self.assertEqual(results["permission-scope"]["status"], "PASS")

    def test_c70_policy_requires_the_agentloop_sandbox_to_be_recorded(self) -> None:
        spec = next(
            spec
            for spec in integration_policy.callers.CALLERS
            if spec.caller_id == "agentloop-issue-task"
        )
        path = ".github/workflows/task.yml"
        sha = "fedcba9876543210fedcba9876543210fedcba98"
        sandbox = "Shawlaw/camdeck-sandbox"
        rendered = integration_policy.callers.render_caller_yaml(
            spec, sha, path, "v1.0.0", {"sandbox-repository": sandbox}
        )
        unrecorded = support.published_authority_lock("agentloop", path, sha)
        results = self._policy_with_caller(rendered, unrecorded, workflow_name="agentloop.yml")
        support.note("ASSERT permission-scope rejects a sandbox the owner never recorded")
        self.assertEqual(results["permission-scope"]["status"], "FAIL")
        self.assertIn("sandbox", results["permission-scope"]["detail"])
        recorded = support.published_authority_lock("agentloop", path, sha, sandbox=sandbox)
        results = self._policy_with_caller(rendered, recorded, workflow_name="agentloop.yml")
        self.assertEqual(results["permission-scope"]["status"], "PASS")


if __name__ == "__main__":
    unittest.main(verbosity=2)
