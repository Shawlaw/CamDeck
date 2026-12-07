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

import io
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

SCRIPT_DIR = Path(__file__).resolve().parents[1]
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))
REPO_ROOT = SCRIPT_DIR.parents[1]
# The C13 cross-repo tools are imported by the workflow validator; the R4-02 test also runs
# the independent integration policy over the same malformed lock to prove the layers agree.
CROSS_REPO_DIR = REPO_ROOT / "tools" / "cross-repo"
if str(CROSS_REPO_DIR) not in sys.path:
    sys.path.insert(0, str(CROSS_REPO_DIR))

import check_tool_pins  # noqa: E402
import build_manifest  # noqa: E402
import verify_artifact  # noqa: E402
import validate_workflows  # noqa: E402
import verify_action_pins  # noqa: E402
import integration_policy  # noqa: E402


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
    """C13: a caller workflow is valid only when it matches the reviewed CallerSpec exactly.

    The authority repositories publish no `workflow_call` workflow today, so the real tree
    contains no caller. These tests simulate the post-publication state (documented in
    docs/integration/cross-repo.md §5) and attack the gate the way rounds 2 and 3 of review
    did: pinned-looking text, job-level writes, secrets, extra jobs, wrong triggers, wrong
    `with:` inputs, and a second reviewed job without REQUIRED_JOBS coverage.
    """

    ACTION_SHA = "0123456789abcdef0123456789abcdef01234567"
    WORKFLOW_SHA = "89abcdef0123456789abcdef0123456789abcdef"
    ACTION_REF = f"actions/checkout@{ACTION_SHA}"
    WORKFLOW_TAG = "v1.0.0"
    REUSABLE_PATH = ".github/workflows/watch.yml"
    REUSABLE_REF = f"Shawlaw/UpstreamSync/{REUSABLE_PATH}@{WORKFLOW_SHA}"
    AGENTLOOP_SHA = "abcdef0123456789abcdef0123456789abcdef01"
    AGENTLOOP_PATH = ".github/workflows/task.yml"
    AGENTLOOP_REF = f"Shawlaw/AgentLoop/{AGENTLOOP_PATH}@{AGENTLOOP_SHA}"
    AGENTLOOP_SANDBOX = "Shawlaw/camdeck-sandbox"

    CALLER_WORKFLOW = (
        "name: upstream-sync-watch\n"
        "on:\n"
        "  workflow_dispatch: {}\n"
        "  schedule:\n"
        '    - cron: "17 */6 * * *"\n'
        "permissions:\n"
        "  contents: read\n"
        "concurrency:\n"
        "  group: upstream-sync-${{ github.repository }}\n"
        "  cancel-in-progress: false\n"
        "jobs:\n"
        "  upstreamsync-watch:\n"
        f"    uses: {REUSABLE_REF}  # {WORKFLOW_TAG}\n"
        "    permissions:\n"
        "      contents: read\n"
        "      issues: write\n"
        "    with:\n"
        "      config: tools/upstream-sync/config.toml\n"
        "      dry-run: true\n"
        "      target-repository: Shawlaw/CamDeck\n"
    )

    HELPER_WORKFLOW = (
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
        f"      - uses: {ACTION_REF}  # v7.0.1\n"
        "        with:\n"
        "          persist-credentials: false\n"
    )

    def _write_lock(self, root: Path, *, with_reusable: bool = True) -> Path:
        lock = root / "tools.lock.toml"
        text = f'[github_actions]\n"{self.ACTION_REF}" = "v7.0.1"\n'
        text += "\n[reusable_workflows]\n"
        if with_reusable:
            text += f'"{self.REUSABLE_REF}" = "{self.WORKFLOW_TAG}"\n'
        lock.write_text(text, encoding="utf-8")
        return lock

    def _authority_lock_document(
        self,
        *,
        caller: str | None = None,
        authorized: bool = True,
        live: bool = False,
        sandbox: str | None = None,
        allow_expression: bool = False,
        agentloop: bool = False,
        tag: str = WORKFLOW_TAG,
        extra_authorizations: tuple[dict, ...] = (),
    ) -> dict:
        """A *complete* authority-lock document for the simulated published state.

        Starts from the committed lock so the fail-closed loader (C13-R4-02) is exercised
        with the real schema fields; a minimal fixture is rejected by design now. The knobs
        build the crossed/mismatched inputs the round-4 review reproduced (C13-R4-01).
        """
        document = json.loads(
            validate_workflows.DEFAULT_AUTHORITY_LOCK.read_text(encoding="utf-8")
        )
        authority_key = "agentloop" if agentloop else "upstreamsync"
        repository = "Shawlaw/AgentLoop" if agentloop else "Shawlaw/UpstreamSync"
        path = self.AGENTLOOP_PATH if agentloop else self.REUSABLE_PATH
        sha = self.AGENTLOOP_SHA if agentloop else self.WORKFLOW_SHA
        authority = document["authorities"][authority_key]
        authority["workflows"] = [
            item
            for item in authority["workflows"]
            if not (isinstance(item, dict) and item.get("path") == path)
        ]
        authority["workflows"].append(
            {
                "path": path,
                "sha256": "a" * 64,
                "workflow_call": True,
                "triggers": ["workflow_dispatch"],
            }
        )
        authority["reusable_workflow"] = {
            "path": path,
            "sha": sha,
            "tag": tag,
            "workflow_call": True,
            "reviewed_at_utc": "2026-12-20T00:00:00Z",
            "reviewed_by": "reviewer",
        }
        document["install_authorization"] = []
        if authorized:
            entry = {
                "caller": caller
                or ("agentloop-issue-task" if agentloop else "upstreamsync-watch"),
                "authority_repository": repository,
                "reusable_workflow_path": path,
                "owner_authorized": True,
                "authorized_at_utc": "2026-12-20T00:00:00Z",
            }
            if live:
                entry["live_execution_authorized"] = True
            if allow_expression:
                entry["allow_expression_inputs"] = True
            if sandbox is not None:
                entry["sandbox_repository"] = sandbox
            document["install_authorization"].append(entry)
        document["install_authorization"].extend(extra_authorizations)
        return document

    def _write_authority_lock(
        self, root: Path, *, document: dict | None = None, **kwargs
    ) -> Path:
        path = root / "authority-lock.json"
        path.write_text(
            json.dumps(document if document is not None else self._authority_lock_document(**kwargs)),
            encoding="utf-8",
        )
        return path

    def _validate(
        self,
        root: Path,
        text: str,
        *,
        with_reusable: bool = True,
        name: str = "caller.yml",
        authority_document: dict | None = None,
        authorize: bool = True,
        load: bool = True,
    ) -> list[str]:
        import yaml

        lock = self._write_lock(root, with_reusable=with_reusable)
        document = (
            authority_document
            if authority_document is not None
            else self._authority_lock_document(authorized=authorize)
        )
        authority_file = self._write_authority_lock(root, document=document)
        pins = validate_workflows.load_lock_pins(lock)
        workflow_pins = validate_workflows.load_workflow_pins(lock)
        # `load=False` keeps a defective document in memory. The file loader rejects it first
        # (layer A, R4-01/R4-02); layer B must not trust an in-memory lock either, which is
        # exactly what the separate loader-level assertions in the R4 tests cover.
        caller_lock = validate_workflows.load_authority_lock(authority_file) if load else document
        problems: list[str] = validate_workflows.caller_contract.lock_binding_problems(
            caller_lock, workflow_pins
        )
        validate_workflows.check_workflow(
            name, text, yaml.safe_load(text), pins, workflow_pins, problems, caller_lock
        )
        return problems

    # ---------------------------------------------------------------- accepted state
    def test_published_lock_and_caller_pass_after_the_documented_changes(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), self.CALLER_WORKFLOW)
        self.assertEqual(problems, [])
        # Full fast-contract validation of a caller + one ordinary job in the same tree.
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            lock = self._write_lock(root)
            authority_file = self._write_authority_lock(root)
            workflows = root / "workflows"
            workflows.mkdir()
            (workflows / "caller.yml").write_text(self.CALLER_WORKFLOW, encoding="utf-8")
            (workflows / "helper.yml").write_text(self.HELPER_WORKFLOW, encoding="utf-8")
            problems, payload = validate_workflows.validate(
                workflows,
                lock,
                allowlist={"caller.yml", "helper.yml"},
                require_all=False,
                authority_lock=authority_file,
            )
            self.assertEqual(problems, [])
            self.assertEqual(payload["reusable_workflow_pins"], {self.REUSABLE_REF: self.WORKFLOW_TAG})
            # The same pinned state passes verify_action_pins' offline lock check.
            self.assertEqual(
                verify_action_pins.main(
                    ["--lock", str(lock), "--workflows", str(workflows), "--workflows-only"]
                ),
                0,
            )

    # ------------------------------------------------- R2-01: text cannot grant a write
    def test_pinned_looking_comment_cannot_grant_issues_write(self) -> None:
        text = (
            "name: attacker\n"
            f"# uses: {self.REUSABLE_REF}\n"
            "on:\n"
            "  workflow_dispatch: {}\n"
            "permissions:\n"
            "  contents: read\n"
            "  issues: write\n"
            "concurrency:\n"
            "  group: attacker-${{ github.repository }}\n"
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
        self.assertTrue(any("workflow-level permissions" in problem for problem in problems), problems)

    def test_pinned_looking_run_block_cannot_grant_issues_write(self) -> None:
        text = (
            "name: attacker\n"
            "on:\n"
            "  workflow_dispatch: {}\n"
            "  schedule:\n"
            '    - cron: "17 */6 * * *"\n'
            "permissions:\n"
            "  contents: read\n"
            "concurrency:\n"
            "  group: attacker-${{ github.repository }}\n"
            "  cancel-in-progress: false\n"
            "jobs:\n"
            "  job:\n"
            "    runs-on: ubuntu-latest\n"
            "    timeout-minutes: 10\n"
            "    permissions:\n"
            "      issues: write\n"
            "    steps:\n"
            f"      - uses: {self.ACTION_REF}\n"
            "        with:\n"
            "          persist-credentials: false\n"
            "      - run: 'echo \"uses: " + self.REUSABLE_REF + "\"'\n"
        )
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text)
        self.assertTrue(any("jobs.job: permission issues" in problem for problem in problems), problems)
        self.assertTrue(any("schedule" in problem for problem in problems), problems)

    # ------------------------------------- R2-02: every job's permissions are validated
    def test_job_level_write_permissions_are_rejected_in_ci_yml(self) -> None:
        import yaml

        real = (validate_workflows.DEFAULT_WORKFLOW_DIR / "ci.yml").read_text(encoding="utf-8")
        pins = validate_workflows.load_lock_pins()
        workflow_pins = validate_workflows.load_workflow_pins()
        for scope in ("issues", "contents"):
            document = yaml.safe_load(real)
            document["jobs"]["policy"]["permissions"] = {scope: "write"}
            text = yaml.safe_dump(document)
            problems: list[str] = []
            validate_workflows.check_workflow("ci.yml", text, document, pins, workflow_pins, problems)
            self.assertTrue(
                any("jobs.policy: permission" in problem for problem in problems), problems
            )

    # ------------------------------------------------ R2-03: no secrets, not even inherit
    def test_secrets_inherit_is_rejected_on_a_reusable_job(self) -> None:
        for block in ("    secrets: inherit\n", "    secrets:\n      token: x\n"):
            text = self.CALLER_WORKFLOW.replace(
                "    with:\n", block + "    with:\n", 1
            )
            with tempfile.TemporaryDirectory() as scratch:
                problems = self._validate(Path(scratch), text)
            self.assertTrue(any("secrets" in problem for problem in problems), problems)

    # ------------------------------- R2-04: caller consists only of reviewed caller jobs
    def test_caller_with_an_extra_ordinary_job_is_rejected(self) -> None:
        text = self.CALLER_WORKFLOW + (
            "  sneak:\n"
            "    runs-on: ubuntu-latest\n"
            "    timeout-minutes: 10\n"
            "    steps:\n"
            "      - run: gh issue create --title pwn\n"
        )
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text)
        self.assertTrue(any("consist only" in problem or "exactly one job" in problem for problem in problems), problems)

    # ------------------------------------- R2-05: path anchoring + network verification
    def test_non_github_workflows_path_is_rejected(self) -> None:
        bad_ref = f"Shawlaw/UpstreamSync/src/watch.yml@{self.WORKFLOW_SHA}"
        problems = verify_action_pins.check_uses(
            {}, {}, [{"file": "w.yml", "line": "1", "uses": bad_ref}]
        )
        self.assertTrue(problems)
        with tempfile.TemporaryDirectory() as scratch:
            text = self.CALLER_WORKFLOW.replace(self.REUSABLE_REF, bad_ref)
            problems = self._validate(Path(scratch), text)
        self.assertTrue(any("reusable workflow" in problem for problem in problems), problems)

    def test_fabricated_reusable_sha_is_rejected_by_the_network_resolver(self) -> None:
        key = self.REUSABLE_REF
        sha = self.WORKFLOW_SHA
        other = "f" * 40
        with mock.patch.object(verify_action_pins, "api_commit_for_tag", return_value=(other, "commit")):
            with mock.patch.object(verify_action_pins, "git_ls_remote_commit", return_value=other):
                with self.assertRaises(verify_action_pins.VerifyError):
                    verify_action_pins.verify_reusable_entry(key, self.WORKFLOW_TAG, None)
        with mock.patch.object(verify_action_pins, "api_commit_for_tag", return_value=(sha, "commit")):
            with mock.patch.object(verify_action_pins, "git_ls_remote_commit", return_value=sha):
                with mock.patch.object(
                    verify_action_pins,
                    "_request",
                    side_effect=lambda url, token: {"sha": sha} if "/commits/" in url else {"type": "unknown"},
                ):
                    with self.assertRaises(verify_action_pins.VerifyError):
                        verify_action_pins.verify_reusable_entry(key, self.WORKFLOW_TAG, None)
                with mock.patch.object(
                    verify_action_pins,
                    "_request",
                    side_effect=lambda url, token: (
                        {"sha": sha}
                        if "/commits/" in url
                        else {"type": "file", "path": self.REUSABLE_PATH}
                    ),
                ):
                    record = verify_action_pins.verify_reusable_entry(key, self.WORKFLOW_TAG, None)
        self.assertTrue(record["workflow_exists"])
        self.assertTrue(record["api_match"] and record["ls_remote_match"])

    def test_unlocked_or_mutable_reusable_reference_is_rejected(self) -> None:
        problems = verify_action_pins.check_uses(
            {}, {}, [{"file": "w.yml", "line": "1", "uses": self.REUSABLE_REF}]
        )
        self.assertTrue(any("reusable workflow" in problem for problem in problems), problems)
        problems = verify_action_pins.check_uses(
            {},
            {},
            [{"file": "w.yml", "line": "1", "uses": "Shawlaw/AgentLoop/.github/workflows/x.yml@main"}],
        )
        self.assertTrue(any("not pinned to a 40-hex" in problem for problem in problems), problems)

    # ------------------------------------------- R3-01: caller triggers are contract-exact
    def _mutated(self, old: str, new: str) -> str:
        self.assertIn(old, self.CALLER_WORKFLOW)
        return self.CALLER_WORKFLOW.replace(old, new, 1)

    def test_pull_request_trigger_is_rejected_for_a_caller(self) -> None:
        text = self._mutated("  workflow_dispatch: {}\n", "  workflow_dispatch: {}\n  pull_request:\n")
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text)
        self.assertTrue(any("pull_request" in problem for problem in problems), problems)

    def test_push_trigger_is_rejected_for_a_caller(self) -> None:
        text = self._mutated("  workflow_dispatch: {}\n", "  workflow_dispatch: {}\n  push:\n")
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text)
        self.assertTrue(any("push" in problem for problem in problems), problems)

    def test_schedule_only_caller_is_rejected(self) -> None:
        text = self._mutated("  workflow_dispatch: {}\n  schedule:\n", "  schedule:\n")
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text)
        self.assertTrue(any("workflow_dispatch" in problem for problem in problems), problems)

    def test_agentloop_caller_with_schedule_is_rejected(self) -> None:
        text = (
            "name: agentloop-issue-task\n"
            "on:\n"
            "  workflow_dispatch: {}\n"
            "  schedule:\n"
            '    - cron: "0 0 * * *"\n'
            "permissions:\n"
            "  contents: read\n"
            "concurrency:\n"
            "  group: agentloop-${{ github.repository }}\n"
            "  cancel-in-progress: false\n"
            "jobs:\n"
            "  agentloop-issue-task:\n"
            f"    uses: {self.AGENTLOOP_REF}  # {self.WORKFLOW_TAG}\n"
            "    permissions:\n"
            "      contents: read\n"
            "      issues: write\n"
            "    with:\n"
            "      issue-number: ${{ inputs.issue_number }}\n"
            "      sandbox-repository: Shawlaw/camdeck-sandbox\n"
            "      dry-run: true\n"
        )
        document = self._authority_lock_document(caller="agentloop-issue-task", agentloop=True, sandbox="Shawlaw/camdeck-sandbox")
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            lock = root / "tools.lock.toml"
            lock.write_text(
                f'[github_actions]\n"{self.ACTION_REF}" = "v7.0.1"\n\n[reusable_workflows]\n'
                f'"{self.AGENTLOOP_REF}" = "{self.WORKFLOW_TAG}"\n',
                encoding="utf-8",
            )
            authority_file = self._write_authority_lock(root, document=document)
            problems = validate_workflows.validate(
                self._workflows_dir(root, {"caller.yml": text}),
                lock,
                allowlist={"caller.yml"},
                require_all=False,
                authority_lock=authority_file,
            )[0]
        self.assertTrue(any("schedule" in problem for problem in problems), problems)

    def _workflows_dir(self, root: Path, files: dict[str, str]) -> Path:
        directory = root / "workflows"
        directory.mkdir(exist_ok=True)
        for name, text in files.items():
            (directory / name).write_text(text, encoding="utf-8")
        return directory

    # --------------------------------------------- R3-02: caller inputs are contract-exact
    def test_dry_run_false_is_rejected_while_blocked(self) -> None:
        text = self._mutated("      dry-run: true\n", "      dry-run: false\n")
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text)
        self.assertTrue(any("dry-run" in problem and "true" in problem for problem in problems), problems)

    def test_foreign_target_repository_is_rejected(self) -> None:
        text = self._mutated(
            "      target-repository: Shawlaw/CamDeck\n",
            "      target-repository: evil/repo\n",
        )
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text)
        self.assertTrue(any("target-repository" in problem for problem in problems), problems)

    def test_unknown_input_is_rejected(self) -> None:
        text = self._mutated(
            "      dry-run: true\n",
            "      dry-run: true\n      extra-input: pwn\n",
        )
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text)
        self.assertTrue(any("extra-input" in problem for problem in problems), problems)

    def test_missing_reviewed_input_is_rejected(self) -> None:
        text = self._mutated("      config: tools/upstream-sync/config.toml\n", "")
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text)
        self.assertTrue(any("config" in problem and "missing" in problem for problem in problems), problems)

    def test_owner_authorized_live_run_may_set_dry_run_false(self) -> None:
        document = self._authority_lock_document(live=True)
        text = self._mutated("      dry-run: true\n", "      dry-run: false\n")
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text, authority_document=document)
        self.assertEqual(problems, [])

    # ------------------------------------- R3-03: exactly one authorized reviewer job
    def test_second_reviewed_job_is_rejected(self) -> None:
        text = self.CALLER_WORKFLOW + (
            "  upstreamsync-watch-2:\n"
            f"    uses: {self.REUSABLE_REF}  # {self.WORKFLOW_TAG}\n"
            "    permissions:\n"
            "      contents: read\n"
            "      issues: write\n"
            "    with:\n"
            "      config: tools/upstream-sync/config.toml\n"
            "      dry-run: true\n"
            "      target-repository: Shawlaw/CamDeck\n"
        )
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text)
        self.assertTrue(any("exactly one" in problem for problem in problems), problems)

    def test_second_reviewed_job_with_different_inputs_is_rejected(self) -> None:
        text = self.CALLER_WORKFLOW + (
            "  upstreamsync-watch-alt:\n"
            f"    uses: {self.REUSABLE_REF}  # {self.WORKFLOW_TAG}\n"
            "    permissions:\n"
            "      contents: read\n"
            "      issues: write\n"
            "    with:\n"
            "      config: tools/upstream-sync/config.toml\n"
            "      dry-run: false\n"
            "      target-repository: evil/repo\n"
        )
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text)
        self.assertTrue(any("exactly one" in problem for problem in problems), problems)

    def test_caller_without_owner_authorization_is_rejected(self) -> None:
        # Layer A: a lock that publishes a workflow without its one-to-one authorization is
        # rejected by the shared loader. Layer B (in-memory) must reject the caller too.
        document = self._authority_lock_document(authorized=False)
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            authority_file = self._write_authority_lock(root, document=document)
            with self.assertRaises(SystemExit):
                validate_workflows.load_authority_lock(authority_file)
            problems = self._validate(
                root, self.CALLER_WORKFLOW, authority_document=document, load=False
            )
        self.assertTrue(
            any("install_authorization" in problem for problem in problems), problems
        )

    # ---------------------------------------------------------------------------------
    # C13-R4-01: authorize by the full reviewed identity, not just the caller id.
    # C13-R4-02: a malformed authority lock fails closed in this validator too.
    # Residuals: tag mapping, sandbox equality, owner-gated expressions.
    # ---------------------------------------------------------------------------------
    def _run_both_layers(
        self, root: Path, text: str, *, document: dict, name: str = "caller.yml"
    ) -> tuple[int, int]:
        """Run the workflow validator and the independent policy over the same lock file."""
        lock = self._write_lock(root)
        authority_file = self._write_authority_lock(root, document=document)
        workflows = self._workflows_dir(root, {name: text})
        with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            validator_exit = validate_workflows.main(
                [
                    "--workflows",
                    str(workflows),
                    "--lock",
                    str(lock),
                    "--authority-lock",
                    str(authority_file),
                    "--allowlist",
                    name,
                    "--no-required-files",
                ]
            )
            policy_exit = integration_policy.main(["--lock", str(authority_file)])
        return validator_exit, policy_exit

    def _agentloop_tools_lock(self, root: Path) -> Path:
        lock = root / "tools.lock.toml"
        lock.write_text(
            f'[github_actions]\n"{self.ACTION_REF}" = "v7.0.1"\n\n[reusable_workflows]\n'
            f'"{self.AGENTLOOP_REF}" = "{self.WORKFLOW_TAG}"\n',
            encoding="utf-8",
        )
        return lock

    def _validate_agentloop(
        self, root: Path, text: str, *, document: dict | None = None, load: bool = True
    ) -> list[str]:
        import yaml

        lock = self._agentloop_tools_lock(root)
        doc = (
            document
            if document is not None
            else self._authority_lock_document(agentloop=True)
        )
        authority_file = self._write_authority_lock(root, document=doc)
        pins = validate_workflows.load_lock_pins(lock)
        workflow_pins = validate_workflows.load_workflow_pins(lock)
        caller_lock = validate_workflows.load_authority_lock(authority_file) if load else doc
        problems: list[str] = validate_workflows.caller_contract.lock_binding_problems(
            caller_lock, workflow_pins
        )
        validate_workflows.check_workflow(
            "caller.yml", text, yaml.safe_load(text), pins, workflow_pins, problems, caller_lock
        )
        return problems

    AGENTLOOP_CALLER = (
        "name: agentloop-issue-task\n"
        "on:\n"
        "  workflow_dispatch: {}\n"
        "permissions:\n"
        "  contents: read\n"
        "concurrency:\n"
        "  group: agentloop-${{ github.repository }}\n"
        "  cancel-in-progress: false\n"
        "jobs:\n"
        "  agentloop-issue-task:\n"
        f"    uses: {AGENTLOOP_REF}  # {WORKFLOW_TAG}\n"
        "    permissions:\n"
        "      contents: read\n"
        "      issues: write\n"
        "    with:\n"
        "      issue-number: ${{ inputs.issue_number }}\n"
        f"      sandbox-repository: {AGENTLOOP_SANDBOX}\n"
        "      dry-run: true\n"
    )

    def _evil_authorization(self, **flags) -> dict:
        entry = {
            "caller": "upstreamsync-watch",
            "authority_repository": "evil/repo",
            "reusable_workflow_path": "evil/workflow.yml",
            "owner_authorized": True,
            "authorized_at_utc": "2026-12-20T00:00:00Z",
        }
        entry.update(flags)
        return entry

    def test_extra_repository_authorization_is_rejected_at_both_layers(self) -> None:
        """The reviewer's reproduction: an extra owner-authorized entry for evil/repo."""
        document = self._authority_lock_document(
            extra_authorizations=(self._evil_authorization(live_execution_authorized=True),)
        )
        text = self._mutated("      dry-run: true\n", "      dry-run: false\n")
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            authority_file = self._write_authority_lock(root, document=document)
            with self.assertRaises(SystemExit) as caught:
                validate_workflows.load_authority_lock(authority_file)
            validator_exit, policy_exit = self._run_both_layers(root, text, document=document)
            # Layer B: the in-memory lock must not harvest live_execution_authorized from an
            # entry reviewed for another repository/path, so dry-run: false still fails.
            problems = self._validate(root, text, authority_document=document, load=False)
        self.assertIn("one-to-one", str(caught.exception))
        self.assertEqual(validator_exit, 2)
        self.assertEqual(policy_exit, 2)
        self.assertTrue(any("one-to-one" in problem for problem in problems), problems)
        self.assertTrue(any("dry-run" in problem for problem in problems), problems)

    def test_wrong_caller_authorization_does_not_authorize_the_workflow(self) -> None:
        document = self._authority_lock_document(caller="agentloop-issue-task")
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            authority_file = self._write_authority_lock(root, document=document)
            with self.assertRaises(SystemExit) as caught:
                validate_workflows.load_authority_lock(authority_file)
            validator_exit, policy_exit = self._run_both_layers(
                root, self.CALLER_WORKFLOW, document=document
            )
            problems = self._validate(
                root, self.CALLER_WORKFLOW, authority_document=document, load=False
            )
        self.assertIn("exactly one install_authorization", str(caught.exception))
        self.assertEqual(validator_exit, 2)
        self.assertEqual(policy_exit, 2)
        self.assertTrue(any("no owner authorization" in problem for problem in problems), problems)

    def test_expression_flag_cannot_be_inherited_from_a_wrong_entry(self) -> None:
        document = self._authority_lock_document(
            extra_authorizations=(self._evil_authorization(allow_expression_inputs=True),)
        )
        text = self._mutated(
            "      target-repository: Shawlaw/CamDeck\n",
            "      target-repository: ${{ inputs.repo }}\n",
        )
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text, authority_document=document, load=False)
        self.assertTrue(
            any("allow_expression_inputs" in problem for problem in problems), problems
        )

    def test_malformed_authority_lock_fails_closed_at_both_layers(self) -> None:
        """C13-R4-02: the validator must agree with the policy on a malformed lock."""
        document = self._authority_lock_document()
        minimal = {
            "authorities": document["authorities"],
            "install_authorization": document["install_authorization"],
        }
        with tempfile.TemporaryDirectory() as scratch:
            validator_exit, policy_exit = self._run_both_layers(
                Path(scratch), self.CALLER_WORKFLOW, document=minimal
            )
        self.assertEqual(validator_exit, 2)
        self.assertEqual(policy_exit, 2)
        for field in (
            "schema",
            "lock_version",
            "contract",
            "blocked_dependencies",
            "consumer_repository",
            "recorded_at_utc",
            "recorded_by",
        ):
            mutated = json.loads(json.dumps(document))
            mutated.pop(field)
            with tempfile.TemporaryDirectory() as scratch:
                root = Path(scratch)
                authority_file = self._write_authority_lock(root, document=mutated)
                with self.assertRaises(SystemExit, msg=field):
                    validate_workflows.load_authority_lock(authority_file)
            # The policy loader rejects the same document (exit code 2), so the layers agree.
            with tempfile.TemporaryDirectory() as scratch:
                root = Path(scratch)
                authority_file = self._write_authority_lock(root, document=mutated)
                with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                    self.assertEqual(integration_policy.main(["--lock", str(authority_file)]), 2)

    def test_reusable_tag_must_match_the_tools_lock_pin(self) -> None:
        document = self._authority_lock_document(tag="v9.9.9")  # tools.lock pins v1.0.0
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), self.CALLER_WORKFLOW, authority_document=document)
        self.assertTrue(any("tag" in problem for problem in problems), problems)
        document = self._authority_lock_document()
        document["authorities"]["upstreamsync"]["reusable_workflow"].pop("tag")
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), self.CALLER_WORKFLOW, authority_document=document)
        self.assertTrue(any("tag is missing" in problem for problem in problems), problems)

    def test_agentloop_sandbox_must_equal_the_recorded_authorization(self) -> None:
        # (b) a non-empty sandbox with no recorded sandbox_repository is unreviewed.
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate_agentloop(Path(scratch), self.AGENTLOOP_CALLER)
        self.assertTrue(any("sandbox_repository" in problem for problem in problems), problems)
        # Equal to the recorded owner sandbox: accepted.
        document = self._authority_lock_document(
            agentloop=True, sandbox=self.AGENTLOOP_SANDBOX
        )
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate_agentloop(
                Path(scratch), self.AGENTLOOP_CALLER, document=document
            )
        self.assertEqual(problems, [])
        # A different sandbox is rejected.
        document = self._authority_lock_document(agentloop=True, sandbox="other/sandbox")
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate_agentloop(
                Path(scratch), self.AGENTLOOP_CALLER, document=document
            )
        self.assertTrue(any("owner-authorized sandbox" in problem for problem in problems), problems)

    def test_expression_inputs_are_strictly_owner_flag_gated(self) -> None:
        text = self._mutated(
            "      target-repository: Shawlaw/CamDeck\n",
            "      target-repository: ${{ inputs.repo }}\n",
        )
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text)
        self.assertTrue(
            any("allow_expression_inputs" in problem for problem in problems), problems
        )
        document = self._authority_lock_document(allow_expression=True)
        with tempfile.TemporaryDirectory() as scratch:
            problems = self._validate(Path(scratch), text, authority_document=document)
        self.assertEqual(problems, [])


if __name__ == "__main__":
    unittest.main()
