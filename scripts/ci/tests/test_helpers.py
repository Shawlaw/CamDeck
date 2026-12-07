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


if __name__ == "__main__":
    unittest.main()
