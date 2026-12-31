# Swap the installed frontend DLL (C:\Program Files\llm-ime\frontend\LlmIme.dll).
# Run elevated. Follows the install-dll convention: .bak-<stamp> keeps a copy of
# the displaced DLL, the mapped image is renamed aside as .old-<stamp> (rename
# succeeds where overwriting a mapped image fails), the source is copied in and
# both hashes are verified. Used in both directions: diagnostic build in,
# original build back out.
[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)][string]$Source,
  [string]$Target = 'C:\Program Files\llm-ime\frontend\LlmIme.dll'
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

function Log([string]$m) {
  Write-Output ("[{0}] {1}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $m)
}

if (-not (Test-Path -LiteralPath $Source -PathType Leaf)) { throw "source missing: $Source" }
if (-not (Test-Path -LiteralPath $Target -PathType Leaf)) { throw "target missing: $Target" }

$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$srcHash = (Get-FileHash -LiteralPath $Source -Algorithm SHA256).Hash
$tgtHash = (Get-FileHash -LiteralPath $Target -Algorithm SHA256).Hash
Log "target=$Target size=$((Get-Item -LiteralPath $Target).Length) sha256=$tgtHash"
Log "source=$Source size=$((Get-Item -LiteralPath $Source).Length) sha256=$srcHash"

$backup = "$Target.bak-$stamp"
Copy-Item -LiteralPath $Target -Destination $backup
Log "backup -> $backup"

$moved = "$Target.old-$stamp"
Move-Item -LiteralPath $Target -Destination $moved
Log "mapped image moved aside -> $moved"

try {
  Copy-Item -LiteralPath $Source -Destination $Target
} catch {
  Move-Item -LiteralPath $moved -Destination $Target
  throw
}

$newHash = (Get-FileHash -LiteralPath $Target -Algorithm SHA256).Hash
Log "installed sha256=$newHash size=$((Get-Item -LiteralPath $Target).Length)"
if ($newHash -ne $srcHash) { throw "hash mismatch after copy" }
Log 'done'