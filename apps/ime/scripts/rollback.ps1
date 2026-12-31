[CmdletBinding()]
param(
  [string]$InstallDir = (Join-Path $env:ProgramFiles "llm-ime"),
  [switch]$Execute
)

$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "installation.ps1")
$TargetDir = [IO.Path]::GetFullPath($InstallDir)
$Target = Join-Path $TargetDir "LlmIme.dll"
$Backup = Join-Path $TargetDir ".backup"
$ManifestPath = Join-Path $Backup "manifest.json"
if (-not (Test-Path -LiteralPath $ManifestPath -PathType Leaf)) {
  throw "No rollback manifest was found: $ManifestPath"
}
$manifest = Get-Content -LiteralPath $ManifestPath -Raw | ConvertFrom-Json
Write-Host "LLM IME rollback plan:"
Write-Host "  Current DLL: $Target"
Write-Host "  Previous version: $($manifest.previousVersion)"
Write-Host "  Backup created: $($manifest.createdAtUtc)"
Write-Host "  Restore previous DLL/COM/profile state without touching other input methods or the active IME."
if (-not $Execute) {
  Write-Host "Dry run only. Re-run from an elevated terminal with -Execute to roll back."
  exit 0
}

Assert-LlmImeAdministrator "Rollback"
Restore-LlmImeInstallation $Target $Backup $true
if ($manifest.previousDll -or $manifest.previousCom -or $manifest.profileWasEnabled) {
  Test-LlmImeRegistration $Target
} elseif (Test-Path -LiteralPath $script:LlmImeComRegistryPath -PathType Container) {
  throw "Rollback did not remove the new COM registration"
}
Remove-Item -LiteralPath $Backup -Recurse -Force
if ((Get-ChildItem -LiteralPath $TargetDir -Force | Measure-Object).Count -eq 0) {
  Remove-Item -LiteralPath $TargetDir -Force
}
Write-Host "Rollback completed."
