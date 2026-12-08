<#
.SYNOPSIS
  Builds and launches the CamDeck Fork local "try" build (no installer, no signing).

.DESCRIPTION
  Produces the release desktop exe, places the pinned C10c engine binary next to it (the
  production engine-locating path looks for `camdeck-engine.exe` in the executable's own
  directory — no environment variable is read by a release build), and launches the app.

  The script then reads the loopback UI origin the app records in
  `%APPDATA%\io.camdeckfork.desktop\ui-origin.txt` and prints the URL. With `-Verify` it
  also checks the frozen CSP, the control API and the same-origin QR route (structural
  checks only; scanning the QR with a real account is the owner's manual smoke test, see
  docs/integration/real-account-smoke.md).

  The engine binary is NOT committed (engine builds are CI/local artifacts). Provide it via
  -EngineBin or place it at `.agent-local/build/c08d/bin/go2rtc-min.exe`. The script
  verifies its SHA-256 against the pin in `tools.lock.toml`.

.PARAMETER EngineBin
  Path to the pinned engine executable (default: the C10c build in .agent-local/build).

.PARAMETER SkipBuild
  Reuse an existing `dist/try` build.

.PARAMETER NoLaunch
  Build and stage only; do not start the app.

.PARAMETER Verify
  After launch, verify CSP/control/QR route and exit with a non-zero code on failure.

.EXAMPLE
  pwsh -File scripts/try/run-camdeck.ps1
  pwsh -File scripts/try/run-camdeck.ps1 -Verify
#>
[CmdletBinding()]
param(
    [string]$EngineBin = "",
    [switch]$SkipBuild,
    [switch]$NoLaunch,
    [switch]$Verify
)

$ErrorActionPreference = "Stop"
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$projectRoot = (Resolve-Path (Join-Path $root "..\..\..")).Path
$appDir = Join-Path $root "apps\desktop\src-tauri"
$webDir = Join-Path $root "apps\web"
$outDir = Join-Path $root "dist\try"
$exe = Join-Path $outDir "camdeck-desktop.exe"
$engineDest = Join-Path $outDir "camdeck-engine.exe"

function Fail([string]$Message) {
    Write-Error "run-camdeck: $Message"
    exit 1
}

# --- pinned engine hash (tools.lock.toml [build.minimal.targets."windows/amd64"]) --------
# The authoritative engine pin lives in engine/upstream.lock.toml (`binary_sha256` of the
# latest C10c repair). The last pin in the file is the shipped one.
$lockPath = Join-Path $root "engine\upstream.lock.toml"
if (-not (Test-Path $lockPath)) { Fail "engine/upstream.lock.toml is missing" }
$lock = Get-Content -Raw $lockPath
$matches = [regex]::Matches($lock, 'binary_sha256\s*=\s*"([0-9a-fA-F]{64})"')
if ($matches.Count -eq 0) { Fail "could not read the pinned engine sha256" }
$expectedEngineSha = $matches[$matches.Count - 1].Groups[1].Value.ToLowerInvariant()

if (-not $EngineBin) {
    $candidates = @(
        (Join-Path $projectRoot ".agent-local\build\c08d\bin\go2rtc-min.exe"),
        (Join-Path $projectRoot ".agent-local\build\c08e\bin\go2rtc-min.exe"),
        (Join-Path $projectRoot ".agent-local\build\c10c\bin\go2rtc-min.exe"),
        (Join-Path $projectRoot ".agent-local\build\c10b\bin\go2rtc-min-final.exe"),
        (Join-Path $projectRoot ".agent-local\build\c08\bin\go2rtc-min.exe")
    )
    $EngineBin = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $EngineBin -or -not (Test-Path $EngineBin)) {
    Fail @"
engine binary not found. Pass -EngineBin <path> or place the pinned C10c build at
  .agent-local/build/c08d/bin/go2rtc-min.exe
Build it with: py -3 scripts/engine/build_engine.py
"@
}
$actualEngineSha = (Get-FileHash -Algorithm SHA256 $EngineBin).Hash.ToLowerInvariant()
if ($actualEngineSha -ne $expectedEngineSha) {
    Fail "engine sha256 $actualEngineSha does not match the pin $expectedEngineSha"
}

# --- build ------------------------------------------------------------------------------
if (-not $SkipBuild) {
    Push-Location $webDir
    try {
        if (-not (Test-Path (Join-Path $webDir "node_modules"))) {
            Write-Host "run-camdeck: installing web dependencies"
            npm ci --no-audit --no-fund
            if ($LASTEXITCODE -ne 0) { Fail "npm ci failed ($LASTEXITCODE)" }
        }
        Write-Host "run-camdeck: building web assets"
        npm run build
        if ($LASTEXITCODE -ne 0) { Fail "web build failed ($LASTEXITCODE)" }
    } finally {
        Pop-Location
    }

    Write-Host "run-camdeck: building release desktop exe (this takes a few minutes)"
    cargo build --release --manifest-path (Join-Path $appDir "Cargo.toml")
    if ($LASTEXITCODE -ne 0) { Fail "cargo build --release failed ($LASTEXITCODE)" }
}

$built = Join-Path $appDir "target\release\camdeck-desktop.exe"
if (-not (Test-Path $built)) { Fail "release exe not found at $built (run without -SkipBuild)" }

New-Item -ItemType Directory -Force -Path $outDir | Out-Null
Copy-Item -Force $built $exe
Copy-Item -Force $EngineBin $engineDest
$ffmpegCandidate = Join-Path $root "dist\try\ffmpeg.exe"
if (Test-Path $ffmpegCandidate) {
    Write-Host "run-camdeck: using bundled ffmpeg.exe for snapshots"
}
Write-Host "run-camdeck: staged $exe"
Write-Host "run-camdeck: staged $engineDest (sha256 $actualEngineSha)"
if ($NoLaunch) { exit 0 }

# --- launch -----------------------------------------------------------------------------
$configDir = Join-Path $env:APPDATA "io.camdeckfork.desktop"
$originFile = Join-Path $configDir "ui-origin.txt"
Remove-Item -Force $originFile -ErrorAction SilentlyContinue

Write-Host "run-camdeck: starting the app"
$process = Start-Process -FilePath $exe -WorkingDirectory $outDir -PassThru
$deadline = (Get-Date).AddSeconds(45)
$origin = $null
while ((Get-Date) -lt $deadline) {
    if ($process.HasExited) { Fail "the app exited early (exit code $($process.ExitCode))" }
    if (Test-Path $originFile) {
        $candidate = (Get-Content -Raw $originFile).Trim()
        if ($candidate -match '^http://127\.0\.0\.1:\d+$') { $origin = $candidate; break }
    }
    Start-Sleep -Milliseconds 250
}
if (-not $origin) { Fail "the app did not report a loopback UI origin within 45 s" }
Write-Host ""
Write-Host "CamDeck Fork is running."
Write-Host "  UI URL : $origin"
Write-Host "  process: $($process.Id)"
Write-Host "  engine : $engineDest"
Write-Host ""

if ($Verify) {
    $failures = @()
    function Assert([bool]$Condition, [string]$Message) {
        if ($Condition) { Write-Host "  ok   $Message" }
        else { Write-Host "  FAIL $Message"; $script:failures += $Message }
    }

    # 1. Frozen CSP: exact source list, no data:, no wildcard, no Tauri IPC origin.
    $index = Invoke-WebRequest -Uri "$origin/" -UseBasicParsing
    $csp = [string]$index.Headers["Content-Security-Policy"]
    Assert ($csp -like "*default-src 'self'*") "CSP default-src 'self'"
    Assert ($csp -like "*img-src 'self';*") "CSP img-src 'self' (no data:)"
    Assert (-not ($csp -like "*data:*")) "CSP has no data: source"
    # Only the two exact runtime origins are allowed; a `127.0.0.1:*` wildcard is not.
    Assert (-not ($csp -match "127\.0\.0\.1:\*")) "CSP has no wildcard loopback source"
    Assert (-not ($csp -like "*ipc.localhost*")) "CSP has no Tauri IPC origin"
    Assert ($index.Content -like "*<div id=`"app`"></div>*") "bundled UI document served"

    # 2. Control API answers real commands.
    function Invoke-Control([string]$Command, [hashtable]$Payload = @{}) {
        $body = @{ command = $Command; payload = $Payload } | ConvertTo-Json -Compress -Depth 8
        $response = Invoke-WebRequest -Uri "$origin/api/ipc" -Method POST -ContentType "application/json" `
            -Body $body -Headers @{ Origin = $origin } -UseBasicParsing
        return ($response.Content | ConvertFrom-Json)
    }
    $status = Invoke-Control "account_session_status"
    Assert ($status.ok -eq $true) "POST /api/ipc account_session_status answers"
    $about = Invoke-Control "about_info"
    Assert ($about.ok -eq $true -and $about.data.dataSource -eq "live") "device data source is live"

    # 3. Same-origin QR route (structural): create a session, fetch the PNG, assert no-store.
    $qr = Invoke-Control "account_qr_start"
    if (-not $qr.ok) {
        # A signed-in build may still create a session; report precisely, do not fake it.
        Assert $false "account_qr_start failed: $($qr.error | ConvertTo-Json -Compress)"
    } else {
        $qrUrl = [string]$qr.data.qrPngUrl
        Assert ($qrUrl -like "/api/qr/*.png") "QR URL is same-origin relative"
        $png = Invoke-WebRequest -Uri "$origin$qrUrl" -UseBasicParsing
        $bytes = $png.Content
        Assert ($png.StatusCode -eq 200) "GET $qrUrl returns 200"
        Assert ([string]$png.Headers["Content-Type"] -like "image/png*") "QR route serves image/png"
        Assert ([string]$png.Headers["Cache-Control"] -eq "no-store") "QR route is never cached"
        $isPng = $false
        if ($bytes -is [byte[]] -and $bytes.Length -ge 8) {
            $isPng = ($bytes[0] -eq 0x89) -and ($bytes[1] -eq 0x50) -and ($bytes[2] -eq 0x4E) -and
                ($bytes[3] -eq 0x47) -and ($bytes[4] -eq 0x0D) -and ($bytes[5] -eq 0x0A) -and
                ($bytes[6] -eq 0x1A) -and ($bytes[7] -eq 0x0A)
        }
        Assert $isPng "QR body has a PNG signature"
    }

    Write-Host ""
    if ($failures.Count -gt 0) {
        Write-Host "run-camdeck: VERIFY FAILED ($($failures.Count) checks)"
        Write-Host "The app is still running (pid $($process.Id)) for inspection."
        exit 1
    }
    Write-Host "run-camdeck: VERIFY PASSED"
    Write-Host "The app is still running (pid $($process.Id)). Scan the QR with your Xiaomi account,"
    Write-Host "then follow docs/integration/real-account-smoke.md."
}
