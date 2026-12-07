<#
.SYNOPSIS
    Reproduce the .github/workflows/ci.yml job commands on a local Windows machine.

.DESCRIPTION
    GitHub Actions is disabled on this fork by design, so the local reproduction is the
    evidence that the commands in ci.yml are the commands that actually pass (or fail).
    This script runs exactly those commands, one job at a time, prints each exit code and
    returns non-zero if any step failed. It never modifies the working tree and never
    touches the network except where the job itself does (npm ci, engine clone).

    Prerequisites (see docs/ci/README.md "Local reproduction"):
      * Rust 1.95.0 (rust-toolchain.toml) with clippy + rustfmt
      * Python 3.14 with `pip install --require-hashes -r requirements-ci.txt`
      * Node.js 24 and `npm ci` inside apps/web
      * Go 1.27.4 on PATH (or -GoPath)
      * a writeable scratch directory (-Scratch, default .agent-local/build/local-ci)

.PARAMETER Python
    Python interpreter with the requirements installed. Default: `py -3`.

.PARAMETER SkipEngine
    Skip the (slow) engine build + smoke test jobs.

.PARAMETER EngineClone
    Existing go2rtc clone that contains the pinned base commit; passed to
    build_engine.py as --clone. CI clones fresh from GitHub; use this only when the local
    network cannot reach github.com (build_engine.py still verifies the pinned commit).

.PARAMETER NodePath
    Directory (or node.exe) of the CI-pinned Node.js, prepended to PATH. The tool-pin
    checks compare against tools.lock.toml [ci] exactly, so a dev machine on another Node
    version fails the web job unless this is provided (or -SkipToolPins is used).

.PARAMETER SkipToolPins
    Skip the check_tool_pins.py assertions. Only for a machine that cannot install the
    pinned tool versions; it weakens the reproduction and is reported as skipped.

.EXAMPLE
    pwsh scripts/ci/local_ci.ps1
    pwsh scripts/ci/local_ci.ps1 -SkipEngine -Python .agent-local\venv-ci\Scripts\python.exe
    pwsh scripts/ci/local_ci.ps1 -NodePath .agent-local\toolcache\node\node-v24.23.0-win-x64
#>
[CmdletBinding()]
param(
    [string]$Python = 'py -3',
    [string]$GoPath = '',
    [string]$Scratch = '',
    [string]$EngineClone = '',
    [string]$NodePath = '',
    [switch]$SkipRust,
    [switch]$SkipWeb,
    [switch]$SkipEngine,
    [switch]$SkipSbom,
    [switch]$SkipToolPins
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
Set-Location $repo
if (-not $Scratch) { $Scratch = Join-Path $repo '.agent-local\build\local-ci' }
New-Item -ItemType Directory -Force $Scratch | Out-Null
if ($NodePath) {
    $nodeDir = if (Test-Path $NodePath -PathType Container) { $NodePath } else { Split-Path -Parent $NodePath }
    $env:PATH = "$nodeDir;$env:PATH"
}

$pythonArgs = @()
if ($Python -match '\s') {
    $parts = $Python -split '\s+'
    $Python = $parts[0]
    $pythonArgs = $parts[1..($parts.Length - 1)]
}

function PinCheck([string]$job, [string]$tool) {
    if ($SkipToolPins) {
        Write-Host "skipped check_tool_pins.py --tool $tool (-SkipToolPins)" -ForegroundColor Yellow
        return
    }
    Step $job "check_tool_pins.py --tool $tool" {
        & $Python @pythonArgs 'scripts/ci/check_tool_pins.py' '--tool' $tool
        if ($LASTEXITCODE -ne 0) { throw "tool pin check failed: $tool" }
    }
}

$results = [System.Collections.Generic.List[object]]::new()
function Step([string]$job, [string]$name, [scriptblock]$action) {
    Write-Host "`n=== [$job] $name ===" -ForegroundColor Cyan
    $started = Get-Date
    try {
        & $action
        $code = $LASTEXITCODE
        if ($null -eq $code) { $code = 0 }
    }
    catch {
        Write-Host $_.Exception.Message -ForegroundColor Red
        $code = 1
    }
    $elapsed = [math]::Round(((Get-Date) - $started).TotalSeconds, 1)
    $results.Add([pscustomobject]@{ Job = $job; Step = $name; Exit = $code; Seconds = $elapsed })
    if ($code -ne 0) { Write-Host "FAILED ($code)" -ForegroundColor Red } else { Write-Host "ok" -ForegroundColor Green }
}

PinCheck 'policy' 'python'
Step 'policy' 'validate_workflows.py' {
    & $Python @pythonArgs 'scripts/ci/validate_workflows.py'
}
Step 'policy' 'verify_action_pins.py --workflows-only' {
    & $Python @pythonArgs 'scripts/ci/verify_action_pins.py' '--workflows-only'
}
Step 'policy' 'unittest discover -s scripts/ci/tests' {
    & $Python @pythonArgs '-m' 'unittest' 'discover' '-s' 'scripts/ci/tests'
}

if (-not $SkipRust) {
    PinCheck 'rust' 'rust'
    Step 'rust' 'cargo fmt --all --check' { cargo fmt --all --check }
    Step 'rust' 'cargo clippy --workspace --all-targets -- -D warnings' {
        cargo clippy --workspace --all-targets -- -D warnings
    }
    Step 'rust' 'cargo test --workspace' { cargo test --workspace }
}

Step 'docs' 'check_upstream_docs.py' {
    & $Python @pythonArgs 'scripts/analysis/check_upstream_docs.py'
}
Step 'contract' 'verify_vendored.py' {
    & $Python @pythonArgs 'contracts/issue-task/verify_vendored.py'
}
Step 'contract' 'verify_contract.py' {
    & $Python @pythonArgs 'contracts/issue-task/v1/verify_contract.py'
}
Step 'upstream-sync' 'unittest discover -s tools/upstream-sync/tests' {
    & $Python @pythonArgs '-m' 'unittest' 'discover' '-s' 'tools/upstream-sync/tests'
}

if (-not $SkipWeb) {
    PinCheck 'web' 'node'
    Push-Location (Join-Path $repo 'apps/web')
    try {
        Step 'web' 'npm ci' { npm ci --no-audit --no-fund }
        Step 'web' 'npm run typecheck' { npm run typecheck }
        Step 'web' 'npm test' { npm test }
        Step 'web' 'npm run build' { npm run build }
    }
    finally { Pop-Location }
}

if (-not $SkipEngine) {
    $go = $GoPath
    if (-not $go) {
        $go = (Get-Command go -ErrorAction SilentlyContinue | Select-Object -First 1).Source
    }
    if (-not $go) { Write-Host 'go not found on PATH; skipping the engine job (-SkipEngine to silence)' -ForegroundColor Yellow }
    else {
        $work = Join-Path $Scratch 'engine-work'
        $binary = Join-Path $Scratch 'engine\go2rtc.exe'
        $provenance = Join-Path $Scratch 'engine\provenance.json'
        # The pin check resolves `go` through PATH, so expose an explicit -GoPath first.
        $goDir = Split-Path -Parent $go
        if ($goDir -and (($env:PATH -split ';') -notcontains $goDir)) {
            $env:PATH = "$goDir;$env:PATH"
        }
        PinCheck 'go-engine' 'go'
        Step 'go-engine' 'build_engine.py (host target)' {
            $buildArgs = @('scripts/engine/build_engine.py', '--target', 'windows/amd64',
                '--work', $work, '--output', $binary, '--provenance', $provenance, '--go', $go)
            if ($EngineClone) { $buildArgs += @('--clone', $EngineClone) }
            & $Python @pythonArgs @buildArgs
        }
        if (-not (Test-Path $binary)) {
            Write-Host 'engine binary was not produced (see build step); skipping the dependent steps' -ForegroundColor Yellow
        }
        else {
            Step 'go-engine' 'engine_smoke.py' {
                & $Python @pythonArgs 'scripts/ci/engine_smoke.py' '--binary' $binary
            }
            Step 'go-engine' 'build_manifest.py + verify_artifact.py' {
                $artifact = Join-Path $Scratch 'engine-artifact'
                New-Item -ItemType Directory -Force $artifact | Out-Null
                Copy-Item $binary (Join-Path $artifact 'go2rtc.exe') -Force
                Copy-Item $provenance (Join-Path $artifact 'provenance.json') -Force
                & $Python @pythonArgs 'scripts/ci/build_manifest.py' '--root' $artifact
                & $Python @pythonArgs 'scripts/ci/verify_artifact.py' '--root' $artifact
            }
            if (-not $SkipSbom) {
                $goSum = Join-Path $work 'source\go.sum'
                if (-not (Test-Path $goSum)) {
                    Write-Host "no engine go.sum at $goSum; skipping the SBOM step" -ForegroundColor Yellow
                }
                else {
                    Step 'sbom' 'generate_sbom.py + --verify' {
                        $out = Join-Path $Scratch 'sbom\camdeck-fork.cdx.json'
                        $commit = (git rev-parse HEAD).Trim()
                        $epoch = (git log -1 --format=%ct).Trim()
                        & $Python @pythonArgs 'scripts/ci/generate_sbom.py' '--output' $out '--commit' $commit `
                            '--go-sum' $goSum '--source-date-epoch' $epoch
                        & $Python @pythonArgs 'scripts/ci/generate_sbom.py' '--verify' $out
                    }
                }
            }
        }
    }
}

Write-Host "`n================ summary ================" -ForegroundColor Cyan
$results | Format-Table -AutoSize | Out-String | Write-Host
$failed = @($results | Where-Object Exit -ne 0)
Write-Host ("{0} step(s) run, {1} failed" -f $results.Count, $failed.Count)
exit ([int]([bool]$failed.Count))
