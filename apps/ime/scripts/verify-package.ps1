[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)][string]$PackageDir,
  [switch]$RequireSigned
)

$ErrorActionPreference = "Stop"
$env:PSModulePath = 'C:\WINDOWS\system32\WindowsPowerShell\v1.0\Modules;' + $env:PSModulePath
. (Join-Path (Split-Path $PSScriptRoot -Parent) "scripts/installation.ps1")
if (-not (Test-Path -LiteralPath $PackageDir -PathType Container)) {
  throw "Package directory not found: $PackageDir"
}
$PackageDir = (Resolve-Path -LiteralPath $PackageDir).Path
$manifestPath = Join-Path $PackageDir "manifest.json"
$checksumPath = Join-Path $PackageDir "checksums.txt"
$dllPath = Join-Path $PackageDir "LlmIme.dll"
$manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
if ($manifest.format -ne 1 -or -not $manifest.version -or -not $manifest.fileVersion) {
  throw "Package manifest is incomplete"
}
if ((Get-Item -LiteralPath $dllPath).VersionInfo.FileVersion -ne $manifest.fileVersion) {
  throw "DLL version does not match manifest"
}
if ($manifest.protocols -notcontains "json/1" -or $manifest.protocols -notcontains "LIM1/1") {
  throw "Protocol compatibility metadata is incomplete"
}
$expected = @{}
Get-Content -LiteralPath $checksumPath | ForEach-Object {
  if ($_ -notmatch '^([0-9a-f]{64}) \*(.+)$') { throw "Invalid checksum line: $_" }
  $expected[$Matches[2]] = $Matches[1]
}
foreach ($entry in $expected.GetEnumerator()) {
  $path = Join-Path $PackageDir $entry.Key
  if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Packaged file missing: $($entry.Key)" }
  $actual = Get-LlmImeFileHash $path
  if ($actual -ne $entry.Value) { throw "Checksum mismatch: $($entry.Key)" }
}
$actualCount = @(Get-ChildItem -LiteralPath $PackageDir -Recurse -File |
  Where-Object { $_.Name -ne "checksums.txt" }).Count
if ($actualCount -ne $expected.Count) { throw "Package file count differs from checksums" }
$signature = Get-AuthenticodeSignature -LiteralPath $dllPath
if ($RequireSigned -and $signature.Status -ne "Valid") {
  throw "Authenticode signature is not valid: $($signature.Status)"
}
Write-Host "Package verified: $($manifest.version) ($($manifest.architecture)), $($expected.Count) files"
Write-Host "Authenticode status: $($signature.Status)"
