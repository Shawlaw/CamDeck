"""The try-build launcher must resolve the engine pin from the Windows amd64 target table.

C21-R01: `scripts/try/run-camdeck.ps1` used to search `engine/upstream.lock.toml` for the
*last* `binary_sha256 = "…"` match. A historical key named `superseded_binary_sha256` added
below the real pin therefore became "the pin", and the launcher would have rejected the
shipped engine. The lookup now lives in `scripts/try/engine-pin.ps1` and is scoped to the
target table.

C21-R02: the first fix dot-sourced a helper that had a script-level `param($LockPath)`;
dot-sourcing runs that in the caller's scope and blanked the launcher's own `$lockPath`,
so every launcher invocation died before the engine check. The helper is now side-effect
free and the launcher dot-sources it in a child scope. These tests run the REAL lookup
code: the helper as a script, the helper exactly as the launcher dot-sources it, and the
launcher itself up to its engine hash check (which is as far as it can get with a
non-engine file: nothing is built, staged or launched).
"""

from __future__ import annotations

import shutil
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
LOCK = ROOT / "engine" / "upstream.lock.toml"
PIN_SCRIPT = ROOT / "scripts" / "try" / "engine-pin.ps1"
LAUNCHER = ROOT / "scripts" / "try" / "run-camdeck.ps1"


def _pwsh() -> str:
    pwsh = shutil.which("pwsh")
    if pwsh is None:
        raise unittest.SkipTest("pwsh is not installed")
    return pwsh


def _run_powershell(*argv: str) -> subprocess.CompletedProcess[str]:
    # The launcher's output is UTF-8 (PowerShell 7 redirected output, localized error text);
    # never decode it with the host locale, and never let a stray byte fail the test.
    return subprocess.run(
        [_pwsh(), "-NoProfile", "-NonInteractive", *argv],
        capture_output=True,
        encoding="utf-8",
        errors="replace",
        timeout=120,
    )


def _windows_amd64_sha() -> str:
    document = tomllib.loads(LOCK.read_text(encoding="utf-8"))
    targets = document["build"]["minimal"]["targets"]
    matches = [
        target
        for target in targets.values()
        if target.get("goos") == "windows" and target.get("goarch") == "amd64"
    ]
    if len(matches) != 1:
        raise AssertionError(f"expected exactly one windows/amd64 target, got {len(matches)}")
    return matches[0]["sha256"]


def _pin_script_sha(lock: Path) -> str:
    proc = _run_powershell("-File", str(PIN_SCRIPT), str(lock))
    if proc.returncode != 0:
        raise AssertionError(f"engine-pin.ps1 exit {proc.returncode}: {proc.stderr.strip()}")
    return proc.stdout.strip()


class TryEnginePinTest(unittest.TestCase):
    def setUp(self) -> None:
        self.expected = _windows_amd64_sha()
        self.assertRegex(self.expected, r"^[0-9a-f]{64}$")

    def test_helper_prints_the_windows_amd64_target_sha256(self) -> None:
        self.assertEqual(_pin_script_sha(LOCK), self.expected)

    def test_historical_binary_sha256_keys_below_the_pin_cannot_shadow_it(self) -> None:
        # The exact C21-R01 shape: a decoy 64-hex key whose name merely *ends* with
        # `binary_sha256`, appended after the real pin.
        decoy = "0" * 63 + "1"
        with tempfile.TemporaryDirectory() as tmp:
            poisoned = Path(tmp) / "upstream.lock.toml"
            poisoned.write_text(
                LOCK.read_text(encoding="utf-8")
                + "\n[decoy]\n"
                + f'superseded_binary_sha256 = "{decoy}"\n'
                + f'binary_sha256 = "{decoy}"\n',
                encoding="utf-8",
            )
            self.assertEqual(_pin_script_sha(poisoned), self.expected)

    def test_a_missing_target_table_is_an_error_not_a_guess(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            without_target = Path(tmp) / "upstream.lock.toml"
            without_target.write_text(
                '[build.minimal.targets."linux/amd64"]\ngoos = "linux"\nsha256 = "' + "a" * 64 + '"\n',
                encoding="utf-8",
            )
            proc = _run_powershell("-File", str(PIN_SCRIPT), str(without_target))
            self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
            self.assertEqual(proc.stdout.strip(), "")

    def test_dot_sourcing_the_helper_cannot_clobber_the_caller(self) -> None:
        # C21-R02: the caller keeps its own `$LockPath`-named variable (PowerShell names are
        # case-insensitive) and still receives the pin through the same call shape the
        # launcher uses.
        with tempfile.TemporaryDirectory() as tmp:
            caller = Path(tmp) / "caller.ps1"
            caller.write_text(
                "$ErrorActionPreference = 'Stop'\n"
                "$lockPath = 'sentinel'\n"
                "$pin = & {\n"
                f"    . '{PIN_SCRIPT}'\n"
                "    Get-EnginePinSha -LockPath $args[0]\n"
                f"}} '{LOCK}'\n"
                "if ($lockPath -ne 'sentinel') { Write-Output 'clobbered'; exit 2 }\n"
                "Write-Output $pin\n",
                encoding="utf-8",
            )
            proc = _run_powershell("-File", str(caller))
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertEqual(proc.stdout.strip(), self.expected)

    def test_real_launcher_resolves_the_pin_up_to_the_engine_hash_check(self) -> None:
        # The launcher with a non-engine file stops at the hash check with the resolved pin in
        # its message; icon generation, npm/cargo and Start-Process all come after that check.
        with tempfile.TemporaryDirectory() as tmp:
            not_an_engine = Path(tmp) / "go2rtc-not-an-engine.exe"
            not_an_engine.write_text("not a PE image", encoding="utf-8")
            proc = _run_powershell("-File", str(LAUNCHER), "-EngineBin", str(not_an_engine))
        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
        # PowerShell's console formatter wraps the message and inserts a `|` gutter, so only
        # assert on whole tokens: the resolved pin itself and the check that was reached.
        output = proc.stdout + proc.stderr
        self.assertIn(self.expected, output)
        self.assertIn("does not match", output)
        self.assertIn("the pinned engine build", output)
        for binding_failure in ("LockPath", "empty string", "无法将自变量绑定"):
            self.assertNotIn(binding_failure, output)

    def test_launcher_uses_the_shared_lookup_in_a_child_scope(self) -> None:
        text = LAUNCHER.read_text(encoding="utf-8")
        self.assertIn('. (Join-Path $PSScriptRoot "engine-pin.ps1")', text)
        self.assertIn("Get-EnginePinSha -LockPath $engineLockPath", text)
        self.assertNotIn("[regex]::Matches($lock", text)
        helper = PIN_SCRIPT.read_text(encoding="utf-8")
        self.assertNotIn("\nparam(", helper, "a script-level param() runs in the caller's scope when dot-sourced")


if __name__ == "__main__":  # pragma: no cover
    unittest.main()
