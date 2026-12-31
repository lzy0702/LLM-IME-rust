[CmdletBinding()]
param(
  [string]$InstallDir = (Join-Path $env:ProgramFiles "llm-ime"),
  [string]$DllPath = "",
  [switch]$Execute
)

$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "installation.ps1")
$TargetDir = [IO.Path]::GetFullPath($InstallDir)
$Target = Join-Path $TargetDir "LlmIme.dll"
$Backup = Join-Path $TargetDir ".backup"

Write-Host "LLM IME removal plan:"
Write-Host "  Remove current-user keyboard profile: InstallLayoutOrTip($script:LlmImeProfileTip, 1)"
Write-Host "  Unregister COM + TSF categories + zh-CN profile: regsvr32 /s /u"
Write-Host "  Verify that the profile and COM CLSID are gone."
Write-Host "  Delete only LLM IME files and rollback data under: $TargetDir"
Write-Host "  Remove only installer-owned backend launch config; keep other user data, active IME selection, and Preload unchanged."

if (-not $Execute) {
  Write-Host "Dry run only. Re-run from an elevated terminal with -Execute to uninstall."
  exit 0
}

Assert-LlmImeAdministrator "Unregistration"
$profileWasEnabled = Test-LlmImeProfileEnabled
if (-not (Test-Path -LiteralPath $Target -PathType Leaf)) {
  $comExists = Test-Path -LiteralPath $script:LlmImeComRegistryPath -PathType Container
  if (-not $profileWasEnabled -and -not $comExists) {
    if (Test-Path -LiteralPath $Backup -PathType Container) {
      Remove-Item -LiteralPath $Backup -Recurse -Force
    }
    if ((Test-Path -LiteralPath $TargetDir -PathType Container) -and
        (Get-ChildItem -LiteralPath $TargetDir -Force | Measure-Object).Count -eq 0) {
      Remove-Item -LiteralPath $TargetDir -Force
    }
    Remove-LlmImeBackendLaunchConfig
    Write-Host "LLM IME is already uninstalled; no registration or installer files remain."
    exit 0
  }
  if (-not $DllPath -or -not (Test-Path -LiteralPath $DllPath -PathType Leaf)) {
    throw "Installed DLL not found. Supply -DllPath with a built LlmIme.dll so TSF/COM cleanup can run: $Target"
  }
  New-Item -ItemType Directory -Path $TargetDir -Force | Out-Null
  Copy-Item -LiteralPath $DllPath -Destination $Target -Force
}

$profileTouched = $false
try {
  $profileTouched = $true
  $removed = Set-LlmImeProfileEnabled $false
  if (-not $removed -and (Test-LlmImeProfileEnabled)) {
    throw "InstallLayoutOrTip could not remove the enabled keyboard profile"
  }
  Invoke-LlmImeComRegistration $Target $false
  if (Test-LlmImeProfileEnabled) { throw "Keyboard profile is still enabled" }
  if (Test-Path -LiteralPath $script:LlmImeComRegistryPath -PathType Container) {
    throw "COM CLSID registration still exists"
  }
} catch {
  $removeError = $_
  if ($profileTouched -and $profileWasEnabled) {
    if (-not (Set-LlmImeProfileEnabled $true)) {
      Write-Warning "The previous keyboard profile also could not be restored"
    }
  }
  throw $removeError
}

Remove-Item -LiteralPath $Target -Force
if (Test-Path -LiteralPath $Backup -PathType Container) {
  Remove-Item -LiteralPath $Backup -Recurse -Force
}
if ((Test-Path -LiteralPath $TargetDir -PathType Container) -and
    (Get-ChildItem -LiteralPath $TargetDir -Force | Measure-Object).Count -eq 0) {
  Remove-Item -LiteralPath $TargetDir -Force
}
Remove-LlmImeBackendLaunchConfig
Write-Host "LLM IME removal completed for the current user; no installer files remain."
