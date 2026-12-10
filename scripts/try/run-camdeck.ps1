<#
.SYNOPSIS
  Builds and launches the CamDeck Fork local "try" build (no installer, no signing).

.DESCRIPTION
  Produces the release desktop exe, places the pinned engine binary next to it (the
  production engine-locating path looks for `camdeck-engine.exe` in the executable's own
  directory — no environment variable is read by a release build), and launches the app.

  The script then reads the loopback UI origin the app records in
  `%APPDATA%\io.camdeckfork.desktop\ui-origin.txt` and prints the URL. With `-Verify` it
  also checks the frozen CSP, the control API and the same-origin QR route (structural
  checks only; scanning the QR with a real account is the owner's manual smoke test, see
  docs/integration/real-account-smoke.md).

  The engine binary is NOT committed (engine builds are CI/local artifacts). Provide it via
  -EngineBin, or build it with `scripts/engine/build_engine.py` (it requires `--work` and
  `--output`; see its `--help`) and let the script find it in `.agent-local/build`,
  `dist/engine` or `engine/`. The script verifies its SHA-256 against the `sha256` of the
  `windows/amd64` target in `engine/upstream.lock.toml` (see `engine-pin.ps1`).

  From a clean checkout the script also generates the gitignored
  `apps/desktop/src-tauri/icons/icon.ico` with `scripts/ui/make_icon.py` (tauri-build needs
  it on Windows) and installs/builds the web assets. Python 3, Node/npm and the Rust
  toolchain are required.

.PARAMETER EngineBin
  Path to the pinned engine executable (default: search the documented locations).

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
# The repository root is derived from this script's own location, so it works from a normal
# checkout and from the agent worktree layout alike: scripts/try/run-camdeck.ps1 -> root.
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$appDir = Join-Path $root "apps\desktop\src-tauri"
$webDir = Join-Path $root "apps\web"
$outDir = Join-Path $root "dist\try"
$exe = Join-Path $outDir "camdeck-desktop.exe"
$engineDest = Join-Path $outDir "camdeck-engine.exe"

function Fail([string]$Message) {
    Write-Error "run-camdeck: $Message"
    exit 1
}

# --- pinned engine hash (engine/upstream.lock.toml) ------------------------------------
# The authoritative engine pin is the `sha256` key of the `windows/amd64` target table
# in engine/upstream.lock.toml (the engine is a CI/local artifact, never committed). The
# lookup is table-scoped: later sections of the lock record historical `binary_sha256`
# values, which an unanchored "last match" search would resolve to instead (C21-R01).
$engineLockPath = Join-Path $root "engine\upstream.lock.toml"
if (-not (Test-Path -LiteralPath $engineLockPath)) { Fail "engine/upstream.lock.toml is missing" }
# The helper is dot-sourced inside a child scope (`& { … }`), so nothing it defines outside
# its function can overwrite a launcher variable: a script-level `param()` in a dot-sourced
# file runs in the caller's scope and once blanked `$lockPath` (C21-R02).
$expectedEngineSha = & {
    . (Join-Path $PSScriptRoot "engine-pin.ps1")
    Get-EnginePinSha -LockPath $engineLockPath
}
if (-not $expectedEngineSha) { Fail "could not read the pinned engine sha256 from the windows/amd64 target of engine/upstream.lock.toml" }

# --- locate the engine (documented search set; independent of the checkout layout) ------
function Find-PinnedEngine([string]$Path) {
    if (-not $Path -or -not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $null }
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant()
    if ($hash -ne $expectedEngineSha) {
        Write-Host "run-camdeck: ignoring $Path (sha256 $hash does not match the pin)"
        return $null
    }
    return (Resolve-Path -LiteralPath $Path).Path
}

if ($EngineBin) {
    $resolved = Find-PinnedEngine $EngineBin
    if (-not $resolved) {
        $actual = if (Test-Path -LiteralPath $EngineBin) {
            (Get-FileHash -Algorithm SHA256 -LiteralPath $EngineBin).Hash.ToLowerInvariant()
        } else { "missing" }
        Fail "engine binary $EngineBin does not match the pinned engine build (actual $actual, expected $expectedEngineSha)"
    }
    $EngineBin = $resolved
} else {
    # Documented search set. The last entry only exists in the agent-worktree layout; the
    # first three are checked out repositories / try-build drop locations.
    $searchRoots = @(
        (Join-Path $root ".agent-local\build"),
        (Join-Path $root "dist\engine"),
        (Join-Path $root "engine"),
        (Join-Path $root "..\..\..\.agent-local\build"),
        (Join-Path $root ".agent-local")
    ) |
        ForEach-Object { try { (Resolve-Path -LiteralPath $_ -ErrorAction Stop).Path } catch { $null } } |
        Where-Object { $_ }
    $candidates = @()
    foreach ($searchRoot in $searchRoots) {
        $candidates += Get-ChildItem -LiteralPath $searchRoot -Recurse -File -Filter "go2rtc*.exe" -ErrorAction SilentlyContinue
    }
    $EngineBin = $null
    foreach ($candidate in ($candidates | Sort-Object LastWriteTime -Descending)) {
        $resolved = Find-PinnedEngine $candidate.FullName
        if ($resolved) { $EngineBin = $resolved; break }
    }
    if (-not $EngineBin) {
        # Single-quoted here-string: backticks stay literal, so every backtick below is
        # PowerShell line continuation for the copy-pasted build command.
        $message = @'
engine binary not found (or no candidate matches the pin).
The try build needs the pinned engine with sha256:
  __EXPECTED_SHA__
Options:
  * pass -EngineBin <absolute path to go2rtc-min.exe>, or
  * build the engine first (pinned Go toolchain required) and re-run this script:
        py -3 scripts/engine/build_engine.py --target windows/amd64 `
            --clone .agent-local/build/c02/src/upstream-clone `
            --work .agent-local/build/c10/build-a `
            --output .agent-local/build/c10/bin/go2rtc-min.exe `
            --provenance .agent-local/build/c10/provenance-a.json
    (omit --clone to let the builder clone the pinned remote; this script searches
    .agent-local/build, dist/engine and engine/ in the repository)
The pin is the `sha256` of the windows/amd64 target in engine/upstream.lock.toml.
'@
        # Write to stderr directly: `Write-Error` collapses a multi-line message into one
        # line in PowerShell's default concise error view, which would put a space after
        # each backtick and make the build command impossible to copy-paste.
        [Console]::Error.WriteLine("run-camdeck: $($message.Replace('__EXPECTED_SHA__', $expectedEngineSha))")
        exit 1
    }
}
$actualEngineSha = (Get-FileHash -Algorithm SHA256 -LiteralPath $EngineBin).Hash.ToLowerInvariant()
Write-Host "run-camdeck: engine $EngineBin (sha256 $actualEngineSha)"

# --- app icon: a gitignored generated asset that `tauri-build` requires on Windows ------
# Clean checkouts do not contain apps/desktop/src-tauri/icons/icon.ico (.gitignore keeps the
# generated binary out of git), so generate it with the repository's own script before the
# release build. This is what makes `run-camdeck.ps1` work from a fresh clone.
$iconPath = Join-Path $appDir "icons\icon.ico"
if (-not (Test-Path -LiteralPath $iconPath)) {
    Write-Host "run-camdeck: generating the app icon (icons/icon.ico is a gitignored build asset)"
    $iconScript = Join-Path $root "scripts\ui\make_icon.py"
    if (-not (Test-Path -LiteralPath $iconScript)) {
        Fail "scripts/ui/make_icon.py is missing; cannot generate apps/desktop/src-tauri/icons/icon.ico"
    }
    # Detection always passes an explicit `-c` probe, never a bare `--version`: some Windows
    # launchers (`py`) otherwise drop into the interactive Python REPL and flood the console.
    function Test-Python3([string]$Exe, [string[]]$Prefix) {
        try {
            & $Exe @Prefix -c "import sys; raise SystemExit(0 if sys.version_info[0] >= 3 else 1)" 2>&1 |
                Out-Null
            return ($LASTEXITCODE -eq 0)
        } catch {
            return $false
        }
    }
    $pythonExe = $null
    $pythonPrefix = @()
    if (Get-Command py -ErrorAction SilentlyContinue) {
        if (Test-Python3 "py" @("-3")) {
            $pythonExe = "py"
            $pythonPrefix = @("-3")
        }
    }
    if (-not $pythonExe -and (Get-Command python3 -ErrorAction SilentlyContinue)) {
        if (Test-Python3 "python3" @()) { $pythonExe = "python3" }
    }
    if (-not $pythonExe -and (Get-Command python -ErrorAction SilentlyContinue)) {
        if (Test-Python3 "python" @()) { $pythonExe = "python" }
    }
    if (-not $pythonExe) {
        Fail "Python 3 is required to generate icons/icon.ico (tauri-build needs it on Windows)"
    }
    Push-Location $root
    try {
        # Splat an explicit array; never index a bare string.
        if ($pythonPrefix.Count -gt 0) {
            & $pythonExe @pythonPrefix $iconScript
        } else {
            & $pythonExe $iconScript
        }
    } finally {
        Pop-Location
    }
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $iconPath)) {
        Fail "app icon generation failed (scripts/ui/make_icon.py)"
    }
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
    $index = Invoke-WebRequest -Uri "$origin/" -UseBasicParsing -DisableKeepAlive -Headers @{ Connection = "close" }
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
            -Body $body -Headers @{ Origin = $origin; Connection = "close" } -UseBasicParsing -DisableKeepAlive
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
        $png = Invoke-WebRequest -Uri "$origin$qrUrl" -UseBasicParsing -DisableKeepAlive -Headers @{ Connection = "close" }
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
