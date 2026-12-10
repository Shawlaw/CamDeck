<#
.SYNOPSIS
  Resolves the SHA-256 of the pinned Windows engine from engine/upstream.lock.toml.

.DESCRIPTION
  The authoritative engine pin is the `sha256` key of the `windows/amd64` target table in
  `[build.minimal.targets]`. This lookup is table-scoped on purpose: the lock also records
  historical `binary_sha256` keys in later sections, and an unanchored "last match" search
  once resolved to one of those instead of the shipped pin (C21-R01).

  This file defines `Get-EnginePinSha` and is safe to dot-source: it has no script-level
  `param()` block (dot-sourcing runs such a block in the CALLER's scope, and a `$LockPath`
  parameter once blanked the launcher's own `$lockPath`, C21-R02) and assigns nothing
  outside the function.

  Run as a script with the lock path as the only argument to print the hash:
      pwsh -NoProfile -File scripts/try/engine-pin.ps1 engine/upstream.lock.toml
  Exit codes: 0 = hash printed, 1 = no argument, or the target table or its sha256 is missing.
#>
function Get-EnginePinSha {
    param([Parameter(Mandatory = $true)][string]$LockPath)
    $inTarget = $false
    $sha = $null
    foreach ($line in (Get-Content -LiteralPath $LockPath)) {
        if ($line -match '^\s*\[(.+)\]\s*$') {
            # A table header starts the next table; only the Windows amd64 target is the pin.
            $inTarget = $Matches[1] -eq 'build.minimal.targets."windows/amd64"'
            continue
        }
        if ($inTarget -and $line -match '^\s*sha256\s*=\s*"([0-9a-fA-F]{64})"\s*(#.*)?$') {
            $sha = $Matches[1].ToLowerInvariant()
        }
    }
    return $sha
}

# Command-line use only: `$MyInvocation.InvocationName` is "." when this file is dot-sourced.
if ($MyInvocation.InvocationName -ne '.') {
    if ($args.Count -lt 1 -or -not $args[0]) {
        [Console]::Error.WriteLine("usage: engine-pin.ps1 <path to engine/upstream.lock.toml>")
        exit 1
    }
    $enginePinOutput = Get-EnginePinSha -LockPath ([string]$args[0])
    if (-not $enginePinOutput) {
        [Console]::Error.WriteLine("engine-pin: no sha256 in [build.minimal.targets.`"windows/amd64`"] of $($args[0])")
        exit 1
    }
    $enginePinOutput
    exit 0
}
