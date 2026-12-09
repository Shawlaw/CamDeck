#!/usr/bin/env pwsh
# C16g release gate: the release-compiled core discovers H.265 from the real pinned engine.
#
# Runs the #[ignore]d Rust test that spawns the pinned go2rtc binary in RTSP-listener mode,
# publishes a synthetic libx265 (hvc1) source over loopback RTSP, starts the engine under test
# through the real `SupervisorEngine`, and asserts `stream_open` reports the engine's own HEVC
# sample entry (family=h265, probed=true) — no camera, account, token or network egress.
#
# Usage: scripts/ui/c16g_release_engine_gate.ps1 [-EvidenceDir <dir>]
param(
  [string]$EvidenceDir = "D:\LocalAgentWorkspace\CamDeck\.agent-local\evidence\C16g",
  [string]$Engine = "D:\LocalAgentWorkspace\CamDeck\dist\engine\go2rtc-c10c-pinned.exe",
  [string]$Ffmpeg = "C:\ProgramData\chocolatey\bin\ffmpeg.exe"
)
$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
New-Item -ItemType Directory -Force $EvidenceDir | Out-Null

foreach ($path in @($Engine, $Ffmpeg)) {
  if (-not (Test-Path -LiteralPath $path)) { throw "required binary not found: $path" }
}

$engineHash = (Get-FileHash -LiteralPath $Engine -Algorithm SHA256).Hash.ToLowerInvariant()
Write-Host "engine: $Engine"
Write-Host "engine sha256: $engineHash"

$env:CAMDECK_TEST_ENGINE_BIN = (Resolve-Path -LiteralPath $Engine).Path
$env:CAMDECK_TEST_FFMPEG_BIN = (Resolve-Path -LiteralPath $Ffmpeg).Path

Push-Location $repo
try {
  cargo test --release --manifest-path apps/desktop/src-tauri/Cargo.toml --lib `
    release_build_discovers_h265 -- --ignored --nocapture 2>&1 |
    Tee-Object -FilePath (Join-Path $EvidenceDir "31_release_real_engine_h265.log")
  $code = $LASTEXITCODE
} finally {
  Pop-Location
}
Write-Host "exit=$code"
exit $code
