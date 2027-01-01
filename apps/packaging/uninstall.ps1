[CmdletBinding()]
param(
  [string]$InstallDir = "",
  [ValidateSet("CurrentUser", "AllUsers")][string]$Scope = "",
  [ValidateSet("Prompt", "KillProcesses", "ScheduleAfterReboot", "Abort")][string]$LockedFileAction = "Prompt",
  [switch]$RemoveUserData,
  [switch]$Execute,
  [switch]$DryRun,
  [switch]$NonInteractive
)

$ErrorActionPreference = "Stop"
# The uninstaller ships inside the package and is copied into the install directory, so
# it runs from either location. installation.ps1 is resolved near the target first,
# then next to this script, then from the repository (quit-for-update.ps1 pattern).
$probedScope = $null
if (-not $InstallDir) {
  # Only a real install directory carries install-state.json. An extracted release
  # package has frontend/LlmIme.dll too, so using the DLL as the marker makes an
  # "uninstall" from the extracted folder delete the package itself.
  if (Test-Path -LiteralPath (Join-Path $PSScriptRoot "install-state.json") -PathType Leaf) {
    $InstallDir = $PSScriptRoot
  } else {
    # Not an installed copy: resolve the real install directory from the registry
    # uninstall entry, corroborated by install-state.json in the registered dir.
    # Probe both scopes (AllUsers/HKLM first): on an AllUsers machine the
    # CurrentUser default would otherwise target %LOCALAPPDATA% and disable the
    # wrong keyboard profile. installation.ps1 is not dot-sourced yet, so mirror
    # its defaults here instead of calling Get-LlmImeDefaultInstallDir.
    $probeScopes = if ($Scope) { @($Scope) } else { @("AllUsers", "CurrentUser") }
    foreach ($probe in $probeScopes) {
      $uninstallKey = if ($probe -eq "AllUsers") {
        "Registry::HKEY_LOCAL_MACHINE\Software\Microsoft\Windows\CurrentVersion\Uninstall\llm-ime"
      } else {
        "Registry::HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Uninstall\llm-ime"
      }
      if ($global:LlmImeUninstallRegistryPath) { $uninstallKey = $global:LlmImeUninstallRegistryPath }
      $registered = (Get-ItemProperty -LiteralPath $uninstallKey -Name InstallLocation -ErrorAction SilentlyContinue).InstallLocation
      if ($registered -and (Test-Path -LiteralPath (Join-Path $registered "install-state.json") -PathType Leaf)) {
        $InstallDir = $registered
        $probedScope = $probe
        break
      }
    }
    if (-not $InstallDir) {
      $candidateScope = if ($Scope) { $Scope } else { "CurrentUser" }
      $InstallDir = if ($candidateScope -eq "AllUsers") {
        Join-Path $env:ProgramFiles "llm-ime"
      } else {
        Join-Path $env:LOCALAPPDATA "Programs/llm-ime"
      }
    }
  }
}
$targetRoot = [IO.Path]::GetFullPath($InstallDir)

# ---- installation.ps1 resolution -----------------------------------------------------
$installation = $null
foreach ($candidate in @(
    (Join-Path $targetRoot "frontend/scripts/installation.ps1"),
    (Join-Path $PSScriptRoot "frontend/scripts/installation.ps1")
  )) {
  if (Test-Path -LiteralPath $candidate -PathType Leaf) { $installation = $candidate; break }
}
if (-not $installation) {
  throw "Package installation helpers are missing near $targetRoot and $PSScriptRoot"
}
. $installation
$state = Read-LlmImeInstallState $targetRoot
if (-not $Scope) {
  if ($state -and $state.scope) { $Scope = $state.scope }
  elseif ($probedScope) { $Scope = $probedScope }
  else { $Scope = "CurrentUser" }
}
$allUsers = $Scope -eq "AllUsers"
$frontendTarget = Join-Path $targetRoot "frontend"
$backendTarget = Join-Path $targetRoot "backend"
$dllTarget = Join-Path $frontendTarget "LlmIme.dll"
$exeTarget = Join-Path $backendTarget "llm_ime_backend.exe"
$comPath = $script:LlmImeComRegistryPath
$dataDir = Get-LlmImeDataDir

Write-Host "LLM IME portable removal plan:"
Write-Host "  Scope: $Scope (install dir: $targetRoot)"
Write-Host "  Locked-file action: $LockedFileAction"
Write-Host "  Stop the backend, disable the keyboard profile, unregister TSF/COM."
Write-Host "  Remove the uninstall entry and any scheduled post-reboot cleanup."
Write-Host "  Delete: $targetRoot"
Write-Host "  User data under $dataDir is preserved unless -RemoveUserData is given."
# Execution is the default; -DryRun opts into the plan-only mode. -Execute stays accepted
# as a no-op so the generated uninstall entry keeps working.
if ($DryRun) {
  Write-Host "Dry run only. Re-run without -DryRun to uninstall."
  exit 0
}

if ($allUsers -and -not (Test-LlmImeAdministrator)) {
  # M30: same self-elevation as install.ps1. The effective scope comes from -Scope or
  # install-state.json; the child pins -Scope AllUsers (no re-prompt), carries the
  # resolved install dir and the caller's remaining effective options, keeps its window
  # open until Enter, and this exit code is the child's exit code.
  $childArguments = @("-Scope", "AllUsers", "-InstallDir", $targetRoot, "-LockedFileAction", $LockedFileAction)
  if ($RemoveUserData) { $childArguments += "-RemoveUserData" }
  if ($NonInteractive) { $childArguments += "-NonInteractive" }
  Write-Host "AllUsers removal requires elevation; re-launching uninstall.ps1 elevated (approve the UAC prompt)."
  try {
    $childExit = Start-LlmImeInstallerElevation -ScriptPath $PSCommandPath -ScriptArguments $childArguments
    if ($null -eq $childExit) { $childExit = 1 }
    exit $childExit
  } catch {
    Write-Host "Administrator approval is required for AllUsers scope. Run uninstall.ps1 from an elevated PowerShell 7 terminal."
    exit 1
  }
}

function Get-LlmImeRunRegistryPath {
  if ($global:LlmImeRunRegistryPath) { return $global:LlmImeRunRegistryPath }
  if ($global:LlmImeRunOncePath) {
    return (Join-Path (Split-Path $global:LlmImeRunOncePath -Parent) "Run")
  }
  return "Registry::HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run"
}

function Remove-LlmImeBackendStartupEntry([string]$InstallDir) {
  $runKey = Get-LlmImeRunRegistryPath
  if (-not (Test-Path -LiteralPath $runKey -PathType Container)) { return }
  $item = Get-ItemProperty -LiteralPath $runKey -Name "llm-ime-backend" -ErrorAction SilentlyContinue
  if (-not $item) { return }
  $runValue = [string]$item."llm-ime-backend"
  if (-not $runValue) { return }
  $normValue = $runValue.Replace("/", "\")
  $normTarget = ([IO.Path]::GetFullPath($InstallDir)).Replace("/", "\").TrimEnd("\")
  if ($normValue.IndexOf($normTarget, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
    Remove-ItemProperty -Path $runKey -Name "llm-ime-backend" -ErrorAction SilentlyContinue
    Write-Host "Removed HKCU Run startup entry 'llm-ime-backend'."
  } else {
    Write-Warning "Keeping HKCU Run startup entry 'llm-ime-backend' because it points elsewhere: $runValue"
  }
}

# Idempotent: everything already gone (and nothing to clean) means success, not an error.
$runOnceValue = Get-LlmImeRunOnceCleanup $allUsers
$uninstallEntryPath = Get-LlmImeUninstallRegistryPath $allUsers
$already = (-not (Test-Path -LiteralPath $targetRoot -PathType Container)) -and
  (-not (Test-Path -LiteralPath $comPath -PathType Container)) -and
  (-not (Test-LlmImeProfileEnabled)) -and
  (-not $runOnceValue) -and
  (-not (Test-Path -LiteralPath $uninstallEntryPath -PathType Container))
if ($already) {
  Remove-LlmImeBackendStartupEntry $targetRoot
  if ($RemoveUserData -and (Test-Path -LiteralPath $dataDir -PathType Container)) {
    Remove-Item -LiteralPath $dataDir -Recurse -Force
    Write-Host "LLM IME was already removed; user data was removed as requested."
  } else {
    Write-Host "LLM IME is already removed for $Scope scope; no registration or files remain."
  }
  exit 0
}

# Locked files (loaded LlmIme.dll / backend images / running backend): detect first so
# uninstall completes while the old IME is still loaded by other processes.
$locked = Resolve-LlmImeLockedFiles @($dllTarget, $exeTarget) "Uninstall" $LockedFileAction $NonInteractive

$remainders = @()
if (-not (Set-LlmImeProfileEnabled $false) -and (Test-LlmImeProfileEnabled)) {
  $remainders += "keyboard profile still enabled"
}
if (Test-Path -LiteralPath $dllTarget -PathType Leaf) {
  Invoke-LlmImeComRegistration $dllTarget $false
} else {
  Write-Warning "Installed DLL not found; COM unregister skipped: $dllTarget"
}
Remove-LlmImeRunOnceCleanup $allUsers
# Remove the HKCU entry only when it points at this install; another install's entry stays.
if (Test-Path -LiteralPath $uninstallEntryPath -PathType Container) {
  $entryLocation = (Get-ItemProperty -LiteralPath $uninstallEntryPath -ErrorAction SilentlyContinue).InstallLocation
  if ($entryLocation) {
    try { $entryLocation = [IO.Path]::GetFullPath($entryLocation) } catch { }
    if ([StringComparer]::OrdinalIgnoreCase.Equals($entryLocation, $targetRoot)) {
      Remove-LlmImeUninstallEntry $allUsers
    }
  }
}
Remove-LlmImeBackendLaunchConfig
Remove-LlmImeBackendStartupEntry $targetRoot
# Marker guard: a wrong -InstallDir must not recursively delete an arbitrary directory.
$marker = (Test-Path -LiteralPath (Get-LlmImeInstallStatePath $targetRoot) -PathType Leaf) -or
  ((Test-Path -LiteralPath $dllTarget -PathType Leaf) -and (Test-Path -LiteralPath $exeTarget -PathType Leaf))
if (Test-Path -LiteralPath $targetRoot -PathType Container) {
  if (-not $marker) {
    $remainders += "install dir without install marker (refusing to delete): $targetRoot"
  } else {
    $attempt = 0
    while ($true) {
      try {
        Remove-Item -LiteralPath $targetRoot -Recurse -Force -ErrorAction Stop
        break
      } catch {
        $attempt++
        if ($attempt -ge 3) { $remainders += "install dir (locked): $targetRoot"; break }
        Start-Sleep -Seconds 2
      }
    }
  }
}
if ($RemoveUserData -and (Test-Path -LiteralPath $dataDir -PathType Container)) {
  try {
    Remove-Item -LiteralPath $dataDir -Recurse -Force
  } catch {
    $remainders += "user data (locked): $dataDir"
  }
}
# COM residue (HKLM-side registration coexisting) is a remainder, not a short-circuit:
# every other cleanup step runs first and the itemized list is thrown once at the end.
if (Test-Path -LiteralPath $comPath -PathType Container) {
  $remainders += "COM CLSID (HKLM-side registration coexists): $comPath"
}
if ($remainders.Count) {
  if ($locked.Schedule) {
    # Only remainder paths the cleanup script will actually delete count as file
    # remainders; a refused foreign tree must be listed with the manual items and,
    # crucially, never handed to the cleanup script (RunOnce would delete it).
    $treeScheduled = @($remainders | Where-Object { $_ -eq "install dir (locked): $targetRoot" }).Count -gt 0
    $cleanup = New-LlmImeCleanupScript @() `
      $(if ($treeScheduled -and (Test-Path -LiteralPath $targetRoot -PathType Container)) { $targetRoot } else { $null }) `
      $(if ($RemoveUserData) { $dataDir } else { $null })
    Set-LlmImeRunOnceCleanup $cleanup $allUsers
    # A RunOnce cleanup script can only delete files. Registration remainders
    # (COM CLSID, keyboard profile, uninstall entry, RunOnce value) and a refused
    # directory cannot be deferred that way: log and list them explicitly instead
    # of swallowing them.
    $fileRemainders = @($remainders | Where-Object {
        $_ -eq "install dir (locked): $targetRoot" -or $_ -match '^user data \(locked\)'
      })
    $uncleanRemainders = @($remainders | Where-Object { $fileRemainders -notcontains $_ })
    # TEMP, not the data dir: -RemoveUserData (and the RunOnce cleanup itself) deletes
    # the data dir, which would take the log with it.
    $remainderLog = Join-Path $env:TEMP "llm-ime-uninstall-remainders.log"
    New-Item -ItemType Directory -Path (Split-Path $remainderLog -Parent) -Force | Out-Null
    $stamp = [DateTime]::UtcNow.ToString("o")
    foreach ($entry in $remainders) {
      ("{0} {1}" -f $stamp, $entry) | Out-File -LiteralPath $remainderLog -Append -Encoding UTF8
    }
    Write-Host ("Scheduled post-reboot cleanup of file remainders (cleanup: {0}); full list logged to {1}" -f $cleanup, $remainderLog)
    if ($uncleanRemainders.Count) {
      Write-Warning ("Remainders NOT removed by the cleanup script need manual attention: {0}" -f ($uncleanRemainders -join "; "))
    }
  } else {
    throw ("Uninstall remainders: {0}" -f ($remainders -join "; "))
  }
}
$left = @()
if (Test-Path -LiteralPath $targetRoot -PathType Container) { $left += "install dir: $targetRoot" }
if (Test-Path -LiteralPath $comPath -PathType Container) { $left += "COM CLSID: $comPath" }
if (Test-LlmImeProfileEnabled) { $left += "keyboard profile still enabled" }
if (Get-LlmImeRunOnceCleanup $allUsers) { $left += "RunOnce cleanup value" }
if (Test-Path -LiteralPath $uninstallEntryPath -PathType Container) { $left += "uninstall entry: $uninstallEntryPath" }
if ($left.Count -and -not $locked.Schedule) { throw ("Uninstall remainders: {0}" -f ($left -join "; ")) }
if ($RemoveUserData) {
  Write-Host "LLM IME removal completed for $Scope scope; user data was removed."
} else {
  Write-Host "LLM IME removal completed for $Scope scope. User data was preserved."
}