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
        text = callers.render_caller_yaml(spec, FAKE_SHA, workflow_tag="v9.9.9")
        support.note("ASSERT rendered caller uses the authority workflow at the pinned SHA + tag comment")
        self.assertIn(f"uses: Shawlaw/UpstreamSync/.github/workflows/watch.yml@{FAKE_SHA}  # v9.9.9", text)
        self.assertNotIn("@main", text)
        self.assertNotIn("secrets.", text)
        self.assertIn("issues: write", text)
        self.assertIn("cancel-in-progress: false", text)
        self.assertNotIn("runs-on", text, "a reusable-workflow job may not override the runner")
        try:
            import yaml  # noqa: F401
        except ModuleNotFoundError:  # pragma: no cover - PyYAML is hash-locked in CI
            self.skipTest("PyYAML not installed; structural assertions above still ran")
        workflow = yaml.safe_load(text)
        # Workflow-level permissions are exactly read-only; the write scope is job-scoped.
        self.assertEqual(workflow["permissions"], {"contents": "read"})
        self.assertIn("jobs", workflow)
        job = workflow["jobs"][spec.caller_id]
        self.assertIn("uses", job)
        self.assertEqual(set(job), {"uses", "permissions", "with"})
        self.assertEqual(job["permissions"], {"contents": "read", "issues": "write"})
        self.assertEqual(
            job["with"],
            {
                "config": "tools/upstream-sync/config.toml",
                "dry-run": True,
                "target-repository": "Shawlaw/CamDeck",
            },
        )

    def test_c06b_render_requires_the_locked_tag_comment(self) -> None:
        spec = callers.CALLERS[0]
        support.note("ASSERT the renderer refuses to omit the locked tag comment")
        with self.assertRaises(ValueError):
            callers.render_caller_yaml(spec, FAKE_SHA)

    def test_c07_agentloop_render_waits_for_a_published_path(self) -> None:
        spec = next(spec for spec in callers.CALLERS if spec.caller_id == "agentloop-issue-task")
        support.note("ASSERT no AgentLoop caller can be rendered before a workflow path exists")
        with self.assertRaises(ValueError):
            callers.render_caller_yaml(spec, FAKE_SHA)

    def test_c07b_agentloop_render_works_once_the_path_is_published(self) -> None:
        spec = next(spec for spec in callers.CALLERS if spec.caller_id == "agentloop-issue-task")
        sandbox = "Shawlaw/camdeck-sandbox"
        text = callers.render_caller_yaml(
            spec,
            FAKE_SHA,
            ".github/workflows/task.yml",
            "v0.1.0",
            {"sandbox-repository": sandbox},
        )
        support.note("ASSERT a published AgentLoop workflow path renders a pinned caller")
        self.assertIn(f"uses: Shawlaw/AgentLoop/.github/workflows/task.yml@{FAKE_SHA}  # v0.1.0", text)
        self.assertIn("issues: write", text)
        self.assertIn(sandbox, text)
        with self.assertRaises(ValueError):
            callers.render_caller_yaml(spec, FAKE_SHA, ".github/workflows/task.yml", "v0.1.0")
        with self.assertRaises(ValueError):
            callers.render_caller_yaml(spec, FAKE_SHA, "src/task.yml", "v0.1.0", {"sandbox-repository": sandbox})
        with self.assertRaises(ValueError):
            callers.render_caller_yaml(spec, FAKE_SHA, ".github/workflows/task.yaml.bak", "v0.1.0", {"sandbox-repository": sandbox})

    def test_c07c_renderer_output_validates_against_the_pinned_lock(self) -> None:
        """R2-06 end-to-end: the rendered caller must pass the real workflow validator."""
        import sys
        import tempfile

        ci_dir = support.REPO_ROOT / "scripts" / "ci"
        if str(ci_dir) not in sys.path:
            sys.path.insert(0, str(ci_dir))
        import validate_workflows  # noqa: PLC0415

        spec = callers.CALLERS[0]
        sha = "89abcdef0123456789abcdef0123456789abcdef"
        ref = f"Shawlaw/UpstreamSync/{spec.planned_authority_workflows[0]}@{sha}"
        rendered = callers.render_caller_yaml(spec, sha, workflow_tag="v1.0.0")
        helper = (
            "name: helper\n"
            "on:\n"
            "  workflow_dispatch: {}\n"
            "permissions:\n"
            "  contents: read\n"
            "concurrency:\n"
            "  group: helper-${{ github.repository }}\n"
            "  cancel-in-progress: false\n"
            "jobs:\n"
            "  check:\n"
            "    runs-on: ubuntu-latest\n"
            "    timeout-minutes: 10\n"
            "    steps:\n"
            "      - uses: actions/checkout@0123456789abcdef0123456789abcdef01234567  # v7.0.1\n"
            "        with:\n"
            "          persist-credentials: false\n"
        )
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            workflows = root / "workflows"
            workflows.mkdir()
            (workflows / "upstream-sync.yml").write_text(rendered, encoding="utf-8")
            (workflows / "helper.yml").write_text(helper, encoding="utf-8")
            lock = root / "tools.lock.toml"
            lock.write_text(
                "[github_actions]\n"
                '"actions/checkout@0123456789abcdef0123456789abcdef01234567" = "v7.0.1"\n'
                "\n[reusable_workflows]\n"
                f'"{ref}" = "v1.0.0"\n',
                encoding="utf-8",
            )
            authority_lock_file = root / "authority-lock.json"
            authority_lock_file.write_text(
                json.dumps(
                    {
                        "authorities": {
                            "upstreamsync": {
                                "repository": "Shawlaw/UpstreamSync",
                                "reusable_workflow": {
                                    "path": spec.planned_authority_workflows[0],
                                    "sha": sha,
                                    "tag": "v1.0.0",
                                    "workflow_call": True,
                                    "reviewed_at_utc": "2026-12-20T00:00:00Z",
                                    "reviewed_by": "reviewer",
                                },
                            }
                        },
                        "install_authorization": [
                            {
                                "caller": spec.caller_id,
                                "authority_repository": "Shawlaw/UpstreamSync",
                                "reusable_workflow_path": spec.planned_authority_workflows[0],
                                "owner_authorized": True,
                                "authorized_at_utc": "2026-12-20T00:00:00Z",
                            }
                        ],
                    }
                ),
                encoding="utf-8",
            )
            with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                exit_code = validate_workflows.main(
                    [
                        "--workflows",
                        str(workflows),
                        "--lock",
                        str(lock),
                        "--authority-lock",
                        str(authority_lock_file),
                        "--allowlist",
                        "upstream-sync.yml,helper.yml",
                        "--no-required-files",
                    ]
                )
        support.note(f"ASSERT renderer output passes validate_workflows.py (exit {exit_code})")
        self.assertEqual(exit_code, 0)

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
