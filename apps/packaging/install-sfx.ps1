[CmdletBinding()]
param(
  [string]$InstallDir = "",
  [ValidateSet("CurrentUser", "AllUsers")][string]$Scope = "",
  [ValidateSet("Prompt", "KillProcesses", "ScheduleAfterReboot", "Abort")][string]$LockedFileAction = "Prompt",
  [switch]$SkipPrecompile,
  [switch]$NoClose
)

# GUI self-extracting wrapper entry point. CurrentUser (the default) needs no UAC: the
# installer runs inline. Only AllUsers re-launches this script elevated via RunAs.
$ErrorActionPreference = "Stop"
$install = Join-Path $PSScriptRoot "install.ps1"
. (Join-Path $PSScriptRoot "frontend/scripts/installation.ps1")
$scope = Resolve-LlmImeInstallScope $Scope (-not [Environment]::UserInteractive) "Install scope:"
$isAdmin = Test-LlmImeAdministrator
$psExe = (Get-Process -Id $PID).Path
if (-not $psExe) { $psExe = Join-Path $PSHOME "pwsh.exe" }

$relaunchArgs = @()
if ($InstallDir) { $relaunchArgs += "-InstallDir `"$InstallDir`"" }
$relaunchArgs += "-Scope `"$scope`""
$relaunchArgs += "-LockedFileAction `"$LockedFileAction`""
if ($SkipPrecompile) { $relaunchArgs += "-SkipPrecompile" }
if ($NoClose) { $relaunchArgs += "-NoClose" }

$exitCode = 0
if ($scope -eq "AllUsers" -and -not $isAdmin) {
  try {
    $arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" " + ($relaunchArgs -join " ")
    $process = Start-Process -FilePath $psExe -Verb RunAs -ArgumentList $arguments -Wait -PassThru
    $exitCode = $process.ExitCode
  } catch {
    Write-Host "Administrator approval is required for AllUsers scope. Run install.ps1 from an elevated PowerShell 7 terminal."
    $exitCode = 1
  }
} else {
  try {
    $installArgs = @{ Scope = $scope; LockedFileAction = $LockedFileAction }
    if ($InstallDir) { $installArgs.InstallDir = $InstallDir }
    if ($SkipPrecompile) { $installArgs.SkipPrecompile = $true }
    & $install @installArgs
    Write-Host "Installation finished. You can close this window."
  } catch {
    $exitCode = 1
    Write-Host "Installation failed: $_"
  }
}
if (-not $NoClose) {
  [void](Read-Host "Press Enter to close")
}
exit $exitCode