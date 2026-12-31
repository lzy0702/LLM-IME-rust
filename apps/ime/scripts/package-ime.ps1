[CmdletBinding()]
param(
  [string]$Version = "0.8.0",
  [ValidateSet("x64", "x86", "ARM64")]
  [string]$Architecture = "x64",
  [ValidateSet("Debug", "Release", "RelWithDebInfo", "MinSizeRel")]
  [string]$Configuration = "Release",
  [string]$DllPath = "",
  [string]$OutputDir = "",
  [switch]$Execute
)

$ErrorActionPreference = "Stop"
$env:PSModulePath = 'C:\WINDOWS\system32\WindowsPowerShell\v1.0\Modules;' + $env:PSModulePath
$ProjectRoot = Split-Path $PSScriptRoot -Parent
. (Join-Path $ProjectRoot "scripts/installation.ps1")
$RepoRoot = Split-Path (Split-Path $ProjectRoot -Parent) -Parent
if (-not $DllPath) {
  $BuildDir = if ($Architecture -eq "x64") { "build" } else { "build-$Architecture" }
  $DllPath = Join-Path $ProjectRoot "$BuildDir/$Configuration/LlmIme.dll"
}
if (-not (Test-Path -LiteralPath $DllPath -PathType Leaf)) { throw "DLL not found: $DllPath" }
$DllPath = (Resolve-Path -LiteralPath $DllPath).Path
$expectedVersion = "$Version.0"
$actualVersion = (Get-Item -LiteralPath $DllPath).VersionInfo.FileVersion
if ($actualVersion -ne $expectedVersion) {
  throw "DLL version $actualVersion does not match package version $expectedVersion"
}
if (-not $OutputDir) { $OutputDir = Join-Path $ProjectRoot "dist" }
$PackageName = "llm-ime-$Version-$Architecture"
$Stage = Join-Path $OutputDir $PackageName
$Archive = Join-Path $OutputDir "$PackageName.7z"
$SevenZip = "C:\Program Files\7-Zip-Zstandard\7z.exe"
if (-not (Test-Path -LiteralPath $SevenZip -PathType Leaf)) { throw "7-Zip-Zstandard not found: $SevenZip" }

Write-Host "LLM IME package plan:"
Write-Host "  Version: $Version ($Configuration/$Architecture)"
Write-Host "  DLL: $DllPath"
Write-Host "  Stage: $Stage"
Write-Host "  Archive: $Archive"
Write-Host "  Includes installer/rollback/signature/ACL scripts, icon, manifest, checksums, and docs."
if (-not $Execute) {
  Write-Host "Dry run only. Re-run with -Execute to build the local package."
  exit 0
}

if (Test-Path -LiteralPath $Stage) { Remove-Item -LiteralPath $Stage -Recurse -Force }
if (Test-Path -LiteralPath $Archive) { Remove-Item -LiteralPath $Archive -Force
}
New-Item -ItemType Directory -Path "$Stage/scripts", "$Stage/assets", "$Stage/docs" -Force | Out-Null
Copy-Item -LiteralPath $DllPath -Destination (Join-Path $Stage "LlmIme.dll")
Copy-Item -LiteralPath (Join-Path $ProjectRoot "assets/llm_ime.ico") -Destination (Join-Path $Stage "assets/llm_ime.ico")
$scriptNames = @(
  "installation.ps1", "register.ps1", "unregister.ps1", "verify.ps1",
  "rollback.ps1", "sign-ime.ps1", "pipe-security.ps1", "build.ps1",
  "package-ime.ps1", "verify-package.ps1"
)
foreach ($name in $scriptNames) {
  Copy-Item -LiteralPath (Join-Path $ProjectRoot "scripts/$name") -Destination (Join-Path $Stage "scripts/$name")
}
# Quit-for-update helper is shared with the repository tooling, not part of the frontend tree.
Copy-Item -LiteralPath (Join-Path $RepoRoot "scripts/quit-for-update.ps1") -Destination (Join-Path $Stage "scripts/quit-for-update.ps1")
Copy-Item -LiteralPath (Join-Path $ProjectRoot "README.md") -Destination (Join-Path $Stage "docs/frontend.md")
Copy-Item -LiteralPath (Join-Path $RepoRoot "docs/ime-compatibility.md") -Destination (Join-Path $Stage "docs/compatibility.md")
Copy-Item -LiteralPath (Join-Path $RepoRoot "docs/ime-stability.md") -Destination (Join-Path $Stage "docs/stability.md")
Copy-Item -LiteralPath (Join-Path $RepoRoot "docs/ime-release-notes.md") -Destination (Join-Path $Stage "docs/release-notes.md")
Copy-Item -LiteralPath (Join-Path $RepoRoot "docs/ime-verification.md") -Destination (Join-Path $Stage "docs/verification.md")

$signature = Get-AuthenticodeSignature -LiteralPath (Join-Path $Stage "LlmIme.dll")
$utf8 = [Text.UTF8Encoding]::new($false)
$manifest = [ordered]@{
  format = 1
  name = "LLM IME"
  version = $Version
  fileVersion = $expectedVersion
  architecture = $Architecture
  configuration = $Configuration
  minimumBackendCommit = "63782ce"
  protocols = @("json/1", "LIM1/1")
  sessionIsolation = $true
  signatureStatus = [string]$signature.Status
}
[IO.File]::WriteAllText((Join-Path $Stage "manifest.json"),
  ($manifest | ConvertTo-Json -Depth 4), $utf8)

$lines = @()
Get-ChildItem -LiteralPath $Stage -Recurse -File | ForEach-Object {
  $relative = $_.FullName.Substring($Stage.Length + 1).Replace("\", "/")
  $hash = Get-LlmImeFileHash $_.FullName
  $lines += "$hash *$relative"
}
[IO.File]::WriteAllText((Join-Path $Stage "checksums.txt"),
  (($lines -join "`n") + "`n"), $utf8)

Push-Location $OutputDir
try {
  & $SevenZip a -t7z -m0=zstd -mx=19 $Archive $PackageName | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "7z packaging failed: $LASTEXITCODE" }
  & $SevenZip l $Archive | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "7z archive inspection failed: $LASTEXITCODE" }
} finally {
  Pop-Location
}
Write-Host "Package created: $Archive"
Write-Host "Run scripts/verify-package.ps1 -PackageDir '$Stage' to verify manifest and checksums."
