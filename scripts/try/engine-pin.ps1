<#
.SYNOPSIS
  Prints the SHA-256 of the pinned Windows engine from engine/upstream.lock.toml.

.DESCRIPTION
  The authoritative engine pin is the `sha256` key of the `windows/amd64` target table in
  `[build.minimal.targets]`. This lookup is table-scoped on purpose: the lock also records
  historical `binary_sha256` keys in later sections, and an unanchored "last match" search
  once resolved to one of those instead of the shipped pin (C21-R01).

  Dot-source this file to get `Get-EnginePinSha`, or run it with -LockPath to print the hash.
  Exit codes: 0 = hash printed, 1 = the target table or its sha256 key was not found.
#>
[CmdletBinding()]
param(
    [string]$LockPath = ""
)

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

if ($LockPath) {
    $pin = Get-EnginePinSha -LockPath $LockPath
    if (-not $pin) {
        [Console]::Error.WriteLine("engine-pin: no sha256 in [build.minimal.targets.`"windows/amd64`"] of $LockPath")
        exit 1
    }
    $pin
    exit 0
}
