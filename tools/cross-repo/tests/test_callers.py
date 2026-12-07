"""Caller-contract policy tests (C13).

The two authority repositories publish no `workflow_call` reusable workflow, so the caller
side CamDeck controls is the *contract*: required inputs/outputs/permissions, failure
semantics, versioning, the SHA-pin rule, and the install plan.  These tests prove the
readiness evaluation is honest (BLOCKED while the artifact is missing), that a currently
impossible install cannot be rendered unpinned, and that the ready path is not hard-coded.
"""

from __future__ import annotations

import io
import json
import re
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

import support

import authority_lock
import callers

FAKE_SHA = "0123456789abcdef0123456789abcdef01234567"
HEX40 = re.compile(r"^[0-9a-f]{40}$")


class CallerContractTests(unittest.TestCase):
    def test_c01_caller_ids_are_unique_and_consume_the_frozen_contract(self) -> None:
        ids = [spec.caller_id for spec in callers.CALLERS]
        support.note(f"ASSERT caller ids unique: {ids}")
        self.assertEqual(len(ids), len(set(ids)))
        lock = support.load_lock()
        for spec in callers.CALLERS:
            self.assertEqual(spec.consumes_contract, f"issue-task/v1@{lock['contract']['version']}")

    def test_c02_both_callers_are_blocked_with_evidence(self) -> None:
        lock = support.load_lock()
        reports = [callers.evaluate(spec, lock) for spec in callers.CALLERS]
        for report in reports:
            support.note(f"ASSERT {report['caller_id']} is {report['status']}")
            self.assertEqual(report["status"], "BLOCKED_DEPENDENCY")
            self.assertTrue(report["missing"])
            self.assertTrue(any("workflow_call" in item for item in report["missing"]))
            self.assertTrue(report["blocked_dependencies"])
            self.assertRegex(report["authority_observed_head"], r"^[0-9a-f]{40}$")
            for workflow in report["evidence"]["observed_workflows"]:
                self.assertIs(workflow["workflow_call"], False)
            self.assertEqual(report["evidence"]["tags"], [])
            self.assertEqual(report["evidence"]["releases"], [])

    def test_c03_agentloop_missing_repository_licence_is_an_explicit_blocker(self) -> None:
        lock = support.load_lock()
        spec = next(spec for spec in callers.CALLERS if spec.caller_id == "agentloop-issue-task")
        report = callers.evaluate(spec, lock)
        support.note(f"ASSERT AgentLoop blocker list includes the repository-level licence: {report['missing']}")
        self.assertTrue(any("repository-level licence" in item for item in report["missing"]))
        self.assertFalse(any(item == "explicit license for the authority repository" for item in report["missing"]))
        ids = {item["id"] for item in report["blocked_dependencies"]}
        self.assertIn("BD-AGENTLOOP-REUSABLE-WORKFLOW", ids)

    def test_c04_install_plan_is_actionable_and_owner_gated(self) -> None:
        lock = support.load_lock()
        for spec in callers.CALLERS:
            plan = callers.install_plan(spec, lock)
            support.note(f"ASSERT {spec.caller_id} install plan records the SHA rule/permissions/owner gate")
            self.assertIn("<FULL_40_HEX_COMMIT_SHA>", plan["uses_template"])
            self.assertEqual(plan["permissions"], {"contents": "read", "issues": "write"})
            self.assertNotIn("write", plan["permissions"].get("contents", ""))
            self.assertIn("contents: write", plan["forbidden_permissions"])
            self.assertIn("pull-requests: write", plan["forbidden_permissions"])
            self.assertIsNone(plan["sha_pin"]["current"])
            self.assertTrue(any("main" == item for item in plan["sha_pin"]["forbidden"]))
            self.assertTrue(plan["owner_authorization"])
            self.assertTrue(plan["preconditions"])
            self.assertTrue(any("verify_action_pins.py" in item for item in plan["preconditions"]))
            self.assertIn("tools.lock.toml", plan["sha_pin"]["recorded_in"])

    def test_c05_render_refuses_unpinned_revisions(self) -> None:
        spec = callers.CALLERS[0]
        for bad in ("main", "latest", "v1.0.0", "0123456", FAKE_SHA[:-1] + "g", ""):
            support.note(f"ASSERT render refuses {bad!r}")
            with self.assertRaises(ValueError):
                callers.render_caller_yaml(spec, bad)

    def test_c06_render_of_a_pinned_caller_is_valid_and_minimal(self) -> None:
        spec = callers.CALLERS[0]
        text = callers.render_caller_yaml(spec, FAKE_SHA)
        support.note("ASSERT rendered caller uses the authority workflow at the pinned SHA")
        self.assertIn(f"uses: Shawlaw/UpstreamSync/.github/workflows/watch.yml@{FAKE_SHA}", text)
        self.assertNotIn("@main", text)
        self.assertNotIn("secrets.", text)
        self.assertIn("contents: read", text)
        self.assertIn("issues: write", text)
        self.assertIn("cancel-in-progress: false", text)
        self.assertNotIn("runs-on", text, "a reusable-workflow job may not override the runner")
        try:
            import yaml  # noqa: F401
        except ModuleNotFoundError:  # pragma: no cover - PyYAML is hash-locked in CI
            self.skipTest("PyYAML not installed; structural assertions above still ran")
        workflow = yaml.safe_load(text)
        self.assertIn("jobs", workflow)
        job = workflow["jobs"][spec.caller_id]
        self.assertIn("uses", job)
        self.assertEqual(set(job), {"uses", "permissions", "with"})

    def test_c07_agentloop_render_waits_for_a_published_path(self) -> None:
        spec = next(spec for spec in callers.CALLERS if spec.caller_id == "agentloop-issue-task")
        support.note("ASSERT no AgentLoop caller can be rendered before a workflow path exists")
        with self.assertRaises(ValueError):
            callers.render_caller_yaml(spec, FAKE_SHA)

    def test_c07b_agentloop_render_works_once_the_path_is_published(self) -> None:
        spec = next(spec for spec in callers.CALLERS if spec.caller_id == "agentloop-issue-task")
        text = callers.render_caller_yaml(spec, FAKE_SHA, ".github/workflows/task.yml")
        support.note("ASSERT a published AgentLoop workflow path renders a pinned caller")
        self.assertIn(f"uses: Shawlaw/AgentLoop/.github/workflows/task.yml@{FAKE_SHA}", text)
        self.assertIn("issues: write", text)
        with self.assertRaises(ValueError):
            callers.render_caller_yaml(spec, FAKE_SHA, ".github/workflows/task.yaml.bak")

    def test_c08_ready_path_is_not_hard_coded(self) -> None:
        lock = json.loads(json.dumps(support.load_lock()))
        lock["authorities"]["upstreamsync"]["workflows"][0]["workflow_call"] = True
        lock["authorities"]["upstreamsync"]["reusable_workflow"] = {
            "path": ".github/workflows/watch.yml",
            "sha": FAKE_SHA,
        }
        spec = callers.CALLERS[0]
        report = callers.evaluate(spec, lock)
        support.note(f"ASSERT a published workflow_call would evaluate to {report['status']}")
        self.assertEqual(report["status"], "READY_FOR_OWNER_AUTHORIZATION")
        # ...but such a lock cannot simply be committed: the loader requires the reviewed
        # install change (it rejects a non-null reusable_workflow).
        with tempfile.TemporaryDirectory() as scratch:
            path = support.copy_lock_to(
                Path(scratch),
                lambda document: document["authorities"]["upstreamsync"].update(
                    {"reusable_workflow": {"path": ".github/workflows/watch.yml", "sha": FAKE_SHA}}
                ),
            )
            with self.assertRaises(authority_lock.LockError):
                authority_lock.load_lock(path)

    def test_c09_caller_cli_reports_blocked_and_writes_json(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            target = Path(scratch) / "callers.json"
            with redirect_stdout(io.StringIO()):
                exit_code = callers.main(["--json", str(target)])
            self.assertEqual(exit_code, 0)
            report = json.loads(target.read_text(encoding="utf-8"))
        support.note("ASSERT the caller CLI records both BLOCKED_DEPENDENCY verdicts")
        self.assertEqual(len(report["callers"]), 2)
        self.assertTrue(all(item["status"] == "BLOCKED_DEPENDENCY" for item in report["callers"]))
        self.assertIn("BD-UPSTREAMSYNC-REUSABLE-WORKFLOW", report["blocked"])
        self.assertIn("BD-AGENTLOOP-REUSABLE-WORKFLOW", report["blocked"])

    def test_c10_caller_cli_refuses_to_render_without_a_sha(self) -> None:
        with redirect_stderr(io.StringIO()), redirect_stdout(io.StringIO()):
            exit_code = callers.main(["--render", "upstreamsync-watch"])
        support.note(f"ASSERT --render without --sha exits {exit_code}, no unpinned caller")
        self.assertEqual(exit_code, 1)


if __name__ == "__main__":
    unittest.main(verbosity=2)
