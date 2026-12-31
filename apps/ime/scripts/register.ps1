[CmdletBinding()]
param(
  [string]$DllPath = "",
  [string]$InstallDir = (Join-Path $env:ProgramFiles "llm-ime"),
  [switch]$Execute,
  # After registration, close and relaunch the processes that still map LlmIme.dll
  # (Restart Manager) so they load the new build. Off by default: hosts are left alone.
  [switch]$RestartHolders
)

$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "installation.ps1")
$ProjectRoot = Split-Path $PSScriptRoot -Parent
if (-not $DllPath) {
  $DllPath = Join-Path $ProjectRoot "build/Release/LlmIme.dll"
}
if (-not (Test-Path -LiteralPath $DllPath -PathType Leaf)) {
  throw "Build LlmIme.dll first: $DllPath"
}
$Source = (Resolve-Path -LiteralPath $DllPath).Path
$TargetDir = [IO.Path]::GetFullPath($InstallDir)
$Target = Join-Path $TargetDir "LlmIme.dll"

Write-Host "LLM IME registration plan:"
Write-Host "  Copy: $Source"
Write-Host "    To: $Target"
Write-Host "  Back up any previous LLM IME DLL/COM registration under: $TargetDir/.backup"
Write-Host "  Register COM + TSF categories + zh-CN profile: regsvr32 /s"
Write-Host "  Add current-user keyboard profile: InstallLayoutOrTip($script:LlmImeProfileTip, 0)"
Write-Host "  Verify COM values and current-user profile without changing the active IME."
Write-Host "  Preserve or create backend launch config: $(Get-LlmImeBackendLaunchConfigPath)"
Write-Host "  No default-IME switch, Preload edit, IMM32 registration, or other input-method change."
if ($RestartHolders) {
  Write-Host "  Restart processes still holding LlmIme.dll so they load the new DLL (Restart Manager)."
}

if (-not $Execute) {
  Write-Host "Dry run only. Re-run from an elevated terminal with -Execute to install."
  exit 0
}

Assert-LlmImeAdministrator "Registration"
if ([StringComparer]::OrdinalIgnoreCase.Equals($Source, $Target)) {
  throw "Source and destination must differ; use the build output as the source"
}

New-Item -ItemType Directory -Path $TargetDir -Force | Out-Null
$backup = New-LlmImeBackup $TargetDir $Target
$profileTouched = $false
try {
  Copy-Item -LiteralPath $Source -Destination "$Target.new" -Force
  Move-Item -LiteralPath "$Target.new" -Destination $Target -Force
  Invoke-LlmImeComRegistration $Target $true
  $profileTouched = $true
  if (-not (Set-LlmImeProfileEnabled $true)) {
    throw "InstallLayoutOrTip failed"
  }
  $RepoRoot = Split-Path (Split-Path $ProjectRoot -Parent) -Parent
  Write-LlmImeBackendLaunchConfig $RepoRoot
  Test-LlmImeRegistration $Target
  if ($RestartHolders) { Restart-LlmImeDllHolders $Target }
} catch {
  $installError = $_
  Write-Warning "Installation failed; restoring the previous LLM IME state: $installError"
  Remove-LlmImeBackendLaunchConfig
  Restore-LlmImeInstallation $Target $backup $profileTouched
  Remove-Item -LiteralPath $backup -Recurse -Force
  if ((Get-ChildItem -LiteralPath $TargetDir -Force | Measure-Object).Count -eq 0) {
    Remove-Item -LiteralPath $TargetDir -Force
  }
  throw $installError
}
Write-Host "LLM IME is registered for the current user. It was not made the default IME."
Write-Host "Backup retained for rollback until uninstall: $backup"
