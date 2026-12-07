#!/usr/bin/env python3
"""Regression tests for the CI helper scripts (no network, no real toolchain swap).

Run by the `policy` job and by `scripts/ci/local_ci.*`, so the helpers' own logic is
checked by the pipeline they gate:

    python -m unittest discover -s scripts/ci/tests -v

The pin-checker tests exist because a major-only pin (e.g. ``node = "24"``) can never
equal ``node --version`` (``24.23.0``) under the exact comparison the tool uses, which
makes the web job red by construction (review finding C11-R01).
"""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parents[1]
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import check_tool_pins  # noqa: E402
import build_manifest  # noqa: E402
import verify_artifact  # noqa: E402
import validate_workflows  # noqa: E402
import verify_action_pins  # noqa: E402


class PinCheckerTests(unittest.TestCase):
    def setUp(self) -> None:
        self._run = check_tool_pins.run
        self._which = check_tool_pins.shutil.which
        # The tests fake the tool output; never look for a real binary on PATH.
        check_tool_pins.shutil.which = lambda name: f"/fake/bin/{name}"  # type: ignore[assignment]

    def tearDown(self) -> None:
        check_tool_pins.run = self._run
        check_tool_pins.shutil.which = self._which  # type: ignore[assignment]

    def fake_version(self, output: str) -> None:
        check_tool_pins.run = lambda *args, **kwargs: output  # type: ignore[assignment]

    def test_pin_shapes(self) -> None:
        pins = check_tool_pins.load_ci_pins()
        self.assertEqual(set(pins), {"python", "node", "go", "rust"})
        for tool in ("node", "go", "rust"):
            self.assertRegex(pins[tool], r"^\d+\.\d+\.\d+$", f"{tool} must be an exact x.y.z pin")
        self.assertRegex(pins["python"], r"^\d+\.\d+$", "python is a minor-line prefix pin")

    def test_exact_node_pin_passes_for_the_pinned_version(self) -> None:
        expected = check_tool_pins.load_ci_pins()["node"]
        self.fake_version(f"v{expected}")
        record = check_tool_pins.check("node", expected)
        self.assertTrue(record["match"], record)
        self.assertEqual(record["actual"], expected)

    def test_major_only_node_pin_can_never_match(self) -> None:
        # C11-R01 regression: a "24" pin must not silently pass against 24.23.0.
        self.fake_version("v24.23.0")
        self.assertFalse(check_tool_pins.check("node", "24")["match"])

    def test_other_node_major_is_rejected(self) -> None:
        expected = check_tool_pins.load_ci_pins()["node"]
        self.fake_version("v25.8.1")
        self.assertFalse(check_tool_pins.check("node", expected)["match"])

    def test_go_and_rust_are_exact(self) -> None:
        pins = check_tool_pins.load_ci_pins()
        self.fake_version(f"go version go{pins['go']} windows/amd64")
        self.assertTrue(check_tool_pins.check("go", pins["go"])["match"])
        self.fake_version(f"rustc {pins['rust']} (59807616e 2026-04-14)")
        self.assertTrue(check_tool_pins.check("rust", pins["rust"])["match"])
        self.fake_version("go version go1.27.5 windows/amd64")
        self.assertFalse(check_tool_pins.check("go", pins["go"])["match"])

    def test_python_minor_prefix(self) -> None:
        pins = check_tool_pins.load_ci_pins()
        if sys.version_info[:2] != (3, 14):
            self.skipTest(f"this interpreter is {sys.version_info[:2]}, CI pins {pins['python']}")
        self.assertTrue(check_tool_pins.check("python", pins["python"])["match"])


class ArtifactVerifierTests(unittest.TestCase):
    def test_manifest_roundtrip_and_negative_cases(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            (root / "a.bin").write_bytes(b"aaa")
            (root / "b.txt").write_bytes(b"bbb")
            self.assertEqual(
                build_manifest.main(["--root", str(root), "--name", "SHA256SUMS"]), 0
            )
            self.assertEqual(
                verify_artifact.main(["--root", str(root), "--manifest", "SHA256SUMS"]), 0
            )
            (root / "extra.bin").write_bytes(b"extra")
            self.assertEqual(
                verify_artifact.main(["--root", str(root), "--manifest", "SHA256SUMS"]), 1
            )
            (root / "extra.bin").unlink()
            (root / "a.bin").write_bytes(b"tampered")
            self.assertEqual(
                verify_artifact.main(["--root", str(root), "--manifest", "SHA256SUMS"]), 1
            )


class ReusableWorkflowPolicyTests(unittest.TestCase):
    """C13: the validator/verifier must accept a *reviewed, pinned* reusable-workflow caller.

    The authority repositories publish no `workflow_call` workflow today, so the real tree
    contains no caller. These tests simulate the post-publication state (documented in
    docs/integration/cross-repo.md §5) and prove the policy accepts exactly that state and
    nothing looser.
    """

    ACTION_SHA = "0123456789abcdef0123456789abcdef01234567"
    WORKFLOW_SHA = "89abcdef0123456789abcdef0123456789abcdef"
    ACTION_REF = f"actions/checkout@{ACTION_SHA}"
    REUSABLE_REF = (
        f"Shawlaw/UpstreamSync/.github/workflows/watch.yml@{WORKFLOW_SHA}"
    )

    CALLER_WORKFLOW = (
        "name: upstream-sync-watch\n"
        "on:\n"
        "  workflow_dispatch: {}\n"
        "  schedule:\n"
        '    - cron: "17 */6 * * *"\n'
        "permissions:\n"
        "  contents: read\n"
        "  issues: write\n"
        "concurrency:\n"
        "  group: upstream-sync-${{ github.repository }}\n"
        "  cancel-in-progress: false\n"
        "jobs:\n"
        "  watch:\n"
        f"    uses: {REUSABLE_REF}\n"
        "    permissions:\n"
        "      contents: read\n"
        "      issues: write\n"
        "    with:\n"
        "      config: tools/upstream-sync/config.toml\n"
        "  checkout:\n"
        "    runs-on: ubuntu-latest\n"
        "    timeout-minutes: 10\n"
        "    steps:\n"
        f"      - uses: {ACTION_REF}\n"
        "        with:\n"
        "          persist-credentials: false\n"
    )

    def _write_lock(self, root: Path, *, with_reusable: bool = True) -> Path:
        lock = root / "tools.lock.toml"
        text = f'[github_actions]\n"{self.ACTION_REF}" = "v7.0.1"\n'
        if with_reusable:
            text += f'\n[reusable_workflows]\n"{self.REUSABLE_REF}" = "v1.0.0"\n'
        else:
            text += "\n[reusable_workflows]\n"
        lock.write_text(text, encoding="utf-8")
        return lock

    def _validate(self, root: Path, text: str, *, with_reusable: bool = True) -> list[str]:
        import yaml

        lock = self._write_lock(root, with_reusable=with_reusable)
        pins = validate_workflows.load_lock_pins(lock)
        workflow_pins = validate_workflows.load_workflow_pins(lock)
        problems: list[str] = []
        validate_workflows.check_workflow(
            "caller.yml", text, yaml.safe_load(text), pins, workflow_pins, problems
        )
        return problems

    def test_published_lock_and_caller_pass_after_the_documented_changes(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            problems = self._validate(root, self.CALLER_WORKFLOW)
        self.assertEqual(problems, [])
        # The same pinned state passes verify_action_pins' offline lock check.
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            lock = self._write_lock(root)
            workflows = root / "workflows"
            workflows.mkdir()
            (workflows / "caller.yml").write_text(self.CALLER_WORKFLOW, encoding="utf-8")
            self.assertEqual(
                verify_action_pins.main(
                    ["--lock", str(lock), "--workflows", str(workflows), "--workflows-only"]
                ),
                0,
            )

    def test_issues_write_is_rejected_without_a_pinned_reusable_workflow(self) -> None:
        text = (
            "name: bad\n"
            "on:\n"
            "  workflow_dispatch: {}\n"
            "permissions:\n"
            "  contents: read\n"
            "  issues: write\n"
            "concurrency:\n"
            "  group: bad-${{ github.repository }}\n"
            "  cancel-in-progress: false\n"
            "jobs:\n"
            "  job:\n"
            "    runs-on: ubuntu-latest\n"
            "    timeout-minutes: 10\n"
            "    steps:\n"
            f"      - uses: {self.ACTION_REF}\n"
            "        with:\n"
            "          persist-credentials: false\n"
        )
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text)
        self.assertTrue(problems)
        self.assertTrue(any("permission issues" in problem for problem in problems), problems)

    def test_unlocked_reusable_reference_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), self.CALLER_WORKFLOW, with_reusable=False)
        self.assertTrue(any("[reusable_workflows]" in problem for problem in problems), problems)

    def test_reusable_job_may_not_set_runs_on_steps_or_timeout(self) -> None:
        text = self.CALLER_WORKFLOW.replace(
            f"    uses: {self.REUSABLE_REF}\n",
            f"    uses: {self.REUSABLE_REF}\n    runs-on: ubuntu-latest\n    timeout-minutes: 20\n",
        ).replace(
            "    with:\n      config: tools/upstream-sync/config.toml\n",
            "    with:\n      config: tools/upstream-sync/config.toml\n    steps:\n      - run: echo no\n",
        )
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text)
        self.assertTrue(any("may not set" in problem for problem in problems), problems)

    def test_unpinned_or_unknown_reusable_workflow_is_rejected(self) -> None:
        problems = verify_action_pins.check_uses(
            {},
            {},
            [{"file": "w.yml", "line": "1", "uses": self.REUSABLE_REF}],
        )
        self.assertTrue(any("reusable workflow" in problem for problem in problems), problems)
        problems = verify_action_pins.check_uses(
            {},
            {},
            [{"file": "w.yml", "line": "1", "uses": "Shawlaw/AgentLoop/.github/workflows/x.yml@main"}],
        )
        self.assertTrue(any("not pinned to a 40-hex" in problem for problem in problems), problems)


if __name__ == "__main__":
    unittest.main()
