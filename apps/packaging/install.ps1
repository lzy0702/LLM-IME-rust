[CmdletBinding()]
param(
  [string]$InstallDir = "",
  [ValidateSet("CurrentUser", "AllUsers")][string]$Scope = "",
  [ValidateSet("Prompt", "KillProcesses", "ScheduleAfterReboot", "Abort")][string]$LockedFileAction = "Prompt",
  [switch]$Execute,
  [switch]$DryRun,
  [switch]$NonInteractive,
  [switch]$SkipPrecompile
)

$ErrorActionPreference = "Stop"
$sourceRoot = $PSScriptRoot
$required = @(
  "frontend/LlmIme.dll",
  "backend/llm_ime_backend.exe",
  "backend/assets/dict/ms_dict.tsv",
  "backend/model-default.txt",
  "frontend/scripts/installation.ps1",
  "start-backend-hidden.vbs",
  "uninstall.ps1",
  "checksums.txt"
)
foreach ($relative in $required) {
  $path = Join-Path $sourceRoot $relative
  if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
    throw "Required package file is missing: $path"
  }
}
# backend/model-default.txt names the packaged default model (file name under backend/model);
# the launcher and this installer both resolve it, so mnn/cpm5/dual packages share this script.
$defaultModelName = (Get-Content -LiteralPath (Join-Path $sourceRoot "backend/model-default.txt") -Raw).Trim()
if (-not $defaultModelName) { throw "backend/model-default.txt is empty" }
$defaultModelSource = Join-Path $sourceRoot "backend/model/$defaultModelName"
if (-not (Test-Path -LiteralPath $defaultModelSource -PathType Leaf)) {
  throw "Default model file is missing: $defaultModelSource"
}
. (Join-Path $sourceRoot "frontend/scripts/installation.ps1")
# CurrentUser is the default scope: %LOCALAPPDATA%\Programs\llm-ime, no elevation.
# AllUsers keeps the Program Files default; a non-elevated terminal self-elevates (M30).
$scope = Resolve-LlmImeInstallScope $Scope $NonInteractive "Install scope:"
$targetRoot = if ($InstallDir) {
  [IO.Path]::GetFullPath($InstallDir)
} else {
  Get-LlmImeDefaultInstallDir $scope
}
$allUsers = $scope -eq "AllUsers"
Write-Host "LLM IME portable install plan:"
Write-Host "  Source: $sourceRoot"
Write-Host "  Scope: $scope (target: $targetRoot)"
Write-Host "  Locked-file action: $LockedFileAction"
Write-Host "  Register TSF for the current user, but do not select the default IME."
Write-Host "  Start the packaged C++ backend with the packaged model."
Write-Host "  Default model: $defaultModelName (backend\model-default.txt)."
# Execution is the default; -DryRun opts into the plan-only mode. -Execute stays accepted
# as a no-op so older callers (install-sfx.ps1, generated uninstall entries) keep working.
if ($DryRun) {
  Write-Host "Dry run only. Re-run without -DryRun to install."
  exit 0
}

$elevated = Test-LlmImeAdministrator
if ($allUsers -and -not $elevated) {
  # M30: AllUsers without elevation re-launches this script through UAC instead of
  # demanding an elevated terminal. The child pins -Scope AllUsers (no re-prompt),
  # carries the resolved install dir and the caller's remaining effective options,
  # keeps its window open until Enter, and this exit code is the child's exit code.
  $childArguments = @("-Scope", "AllUsers", "-InstallDir", $targetRoot, "-LockedFileAction", $LockedFileAction)
  if ($SkipPrecompile) { $childArguments += "-SkipPrecompile" }
  if ($NonInteractive) { $childArguments += "-NonInteractive" }
  Write-Host "AllUsers scope requires elevation; re-launching install.ps1 elevated (approve the UAC prompt)."
  try {
    $childExit = Start-LlmImeInstallerElevation -ScriptPath $PSCommandPath -ScriptArguments $childArguments
    if ($null -eq $childExit) { $childExit = 1 }
    exit $childExit
  } catch {
    Write-Host "Administrator approval is required for AllUsers scope. Run install.ps1 from an elevated PowerShell 7 terminal."
    exit 1
  }
}

# Launch the backend with the user's medium-integrity token when the installer itself is
# elevated. A temporary scheduled task (current user, RunLevel=Limited) runs the same
# hidden VBS as the normal launch path, so the backend, its pipe and its future restarts
# stay unelevated. The task is deleted right after it starts; a failure falls back to the
# direct elevated launch (the pipe DACL still lets the user's frontend connect).
# Unelevated CurrentUser installs launch the VBS directly: the shell is already medium IL.
function Start-LlmImeBackend([string]$Vbs, [string]$WorkingDirectory, [string]$Executable) {
  $started = $false
  $launchedAt = (Get-Date).AddSeconds(-2)
  $taskName = "llm-ime-backend-launch-$([Guid]::NewGuid().ToString('N'))"
  try {
    $scheduler = New-Object -ComObject "Schedule.Service"
    $scheduler.Connect()
    $folder = $scheduler.GetFolder("\")
    $definition = $scheduler.NewTask(0)
    $definition.RegistrationInfo.Description = "Start the llm-ime backend with user privileges"
    $definition.Settings.Hidden = $true
    $definition.Settings.DisallowStartIfOnBatteries = $false
    $definition.Settings.StopIfGoingOnBatteries = $false
    $definition.Settings.ExecutionTimeLimit = "PT5M"
    $definition.Principal.UserId = [Security.Principal.WindowsIdentity]::GetCurrent().Name
    $definition.Principal.LogonType = 3  # TASK_LOGON_INTERACTIVE_TOKEN
    $definition.Principal.RunLevel = 0   # TASK_RUNLEVEL_LUA (least privilege)
    $action = $definition.Actions.Create(0)
    $action.Path = "$env:SystemRoot\System32\wscript.exe"
    $action.Arguments = "//B //Nologo `"$Vbs`""
    $action.WorkingDirectory = $WorkingDirectory
    $task = $folder.RegisterTaskDefinition($taskName, $definition, 6, $null, $null, 3)
    try {
      $task.Run($null) | Out-Null
      # The launcher (packaged VBS starts the exe directly; the repo VBS goes through
      # cmd -> pwsh -> start.ps1) creates the exe within a few seconds; wait for it so a
      # silent launch failure still reaches the fallback below.
      $deadline = (Get-Date).AddSeconds(15)
      while (-not $started -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 500
        $created = Get-CimInstance Win32_Process -Filter "Name='llm_ime_backend.exe'" -ErrorAction SilentlyContinue |
          Where-Object { $_.ExecutablePath -eq $Executable -and $_.CreationDate -ge $launchedAt }
        if ($created) { $started = $true }
      }
    } finally {
      try { $folder.DeleteTask($taskName, 0) } catch { }
    }
    if (-not $started) { Write-Warning "The de-elevated scheduled task did not start $Executable" }
  } catch {
    Write-Warning "De-elevated backend launch failed: $_"
  }
  if (-not $started) {
    Write-Warning "Falling back to the elevated direct launch"
    Start-Process -FilePath "$env:SystemRoot\System32\wscript.exe" `
      -ArgumentList "//B //Nologo `"$Vbs`"" -WindowStyle Hidden
  }
}

function Get-LlmImeRunRegistryPath {
  if ($global:LlmImeRunRegistryPath) { return $global:LlmImeRunRegistryPath }
  if ($global:LlmImeRunOncePath) {
    return (Join-Path (Split-Path $global:LlmImeRunOncePath -Parent) "Run")
  }
  return "Registry::HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run"
}

$frontendTarget = Join-Path $targetRoot "frontend"
$backendTarget = Join-Path $targetRoot "backend"
$dllTarget = Join-Path $frontendTarget "LlmIme.dll"
$exeTarget = Join-Path $backendTarget "llm_ime_backend.exe"

# Locked files (loaded LlmIme.dll / backend images / running backend) are resolved once
# and shared by fresh, overwrite and uninstall flows.
$locked = Resolve-LlmImeLockedFiles @($dllTarget, $exeTarget) "Install" $LockedFileAction $NonInteractive

$backup = New-LlmImeBackup $frontendTarget $dllTarget
New-Item -ItemType Directory -Path $targetRoot -Force | Out-Null
# Rename locked old files aside first, then copy: the original paths always end up with
# the new bytes, never a half-new/half-old mix.
$stale = @(Move-LlmImeLockedAside (Join-Path $sourceRoot "frontend") $frontendTarget)
$stale += @(Move-LlmImeLockedAside (Join-Path $sourceRoot "backend") $backendTarget)
$oldTreeFiles = @()
if (Test-Path -LiteralPath $targetRoot -PathType Container) {
  $oldTreeFiles = @(Get-ChildItem -LiteralPath $targetRoot -Recurse -File -ErrorAction SilentlyContinue |
    ForEach-Object { $_.FullName.Substring($targetRoot.Length + 1) })
}
foreach ($name in @("frontend", "backend")) {
  Copy-Item -LiteralPath (Join-Path $sourceRoot $name) -Destination $targetRoot -Recurse -Force
}
if (-not $allUsers) {
  # Grant AppContainer read/execute on frontend/ only; never touch %LOCALAPPDATA%\llm-ime.
  & icacls $frontendTarget /grant "*S-1-15-2-1:(OI)(CI)(RX)"
  if ($LASTEXITCODE -ne 0) {
    throw "icacls failed for AppContainer RX ACL on $frontendTarget (exit $LASTEXITCODE)"
  }
}
foreach ($name in @("install.ps1", "install-sfx.ps1", "uninstall.ps1", "start-backend-hidden.vbs", "README.md", "checksums.txt")) {
  Copy-Item -LiteralPath (Join-Path $sourceRoot $name) -Destination (Join-Path $targetRoot $name) -Force
}
# Cross-package overwrite: remove known leftovers of the OLD package (model gguf files the
# new set does not carry, NPU runtime DLLs, TBB debug DLLs, and pre-split root DLL/backup
# files). User data is never touched.
# The copy merges into the target, so "path exists after copy" cannot mean "the new package
# carries it"; membership in the new package tree is the only reliable discriminator.
$newTreeFiles = @{}
$srcRootFull = [IO.Path]::GetFullPath($sourceRoot)
Get-ChildItem -LiteralPath $srcRootFull -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object {
  $newTreeFiles[$_.FullName.Substring($srcRootFull.Length + 1)] = $true
}
$residue = @()
foreach ($rel in $oldTreeFiles) {
  if ($newTreeFiles.ContainsKey($rel)) { continue }
  if ($rel -match "^backend[\\/]model[\\/].+\.gguf$" -or $rel -match "openvino_intel_npu_[^\\]*\.dll$" -or
      $rel -match "_debug\.dll$" -or
      $rel -match "^LlmIme\.dll$" -or
      $rel -match "^LlmIme\.old(\.[0-9]+)?\.dll$" -or
      $rel -match "^LlmIme\.dll\.old-[0-9]+$" -or
      $rel -match "^\.backup[\\/]LlmIme\.previous\.dll$" -or
      $rel -match "^\.backup[\\/](manifest\.json|com\.previous\.reg)$") {
    $residue += $rel
  }
}
$legacyTimestamp = Get-Date -Format "yyyyMMddHHmmss"
$legacyStale = @()
foreach ($rel in $residue) {
  $full = Join-Path $targetRoot $rel
  if (-not (Test-Path -LiteralPath $full -PathType Leaf)) { continue }
  try {
    Remove-Item -LiteralPath $full -Force -ErrorAction Stop
    Write-Host "Removed cross-package residue: $rel"
  } catch {
    try {
      $moved = "$full.old-$legacyTimestamp"
      Move-Item -LiteralPath $full -Destination $moved -Force -ErrorAction Stop
      $stale += $moved
      $legacyStale += $moved
      Write-Warning "Legacy residue was locked; moved aside for post-reboot cleanup: $rel"
    } catch {
      Write-Warning "Could not remove legacy residue ($rel): $_"
    }
  }
}
$legacyBackupDir = Join-Path $targetRoot ".backup"
if ((Test-Path -LiteralPath $legacyBackupDir -PathType Container) -and
    -not @(Get-ChildItem -LiteralPath $legacyBackupDir -Force -ErrorAction SilentlyContinue).Count) {
  Remove-Item -LiteralPath $legacyBackupDir -Force -ErrorAction SilentlyContinue
  Write-Host "Removed empty legacy backup directory: .backup"
}
$profileTouched = $false
$runEntryTouched = $false
$previousRunValue = $null
try {
  Invoke-LlmImeComRegistration $dllTarget $true
  $profileTouched = $true
  if (-not (Set-LlmImeProfileEnabled $true)) {
    throw "InstallLayoutOrTip failed"
  }

  $sessionId = (Get-Process -Id $PID).SessionId
  $dataDir = [IO.Path]::GetFullPath((Get-LlmImeDataDir))
  $configPath = Get-LlmImeBackendLaunchConfigPath
  New-Item -ItemType Directory -Path (Split-Path $configPath -Parent) -Force | Out-Null
  if ($env:LOCALAPPDATA) {
    $legacySettings = [IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA "llm-ime\settings.json"))
    $sessionSettings = [IO.Path]::GetFullPath((Join-Path $dataDir "settings.json"))
    if (-not [StringComparer]::OrdinalIgnoreCase.Equals($legacySettings, $sessionSettings) -and
        (Test-Path -LiteralPath $legacySettings -PathType Leaf)) {
      New-Item -ItemType Directory -Path $dataDir -Force | Out-Null
      if (-not (Test-Path -LiteralPath $sessionSettings -PathType Leaf)) {
        Copy-Item -LiteralPath $legacySettings -Destination $sessionSettings -Force
        Write-Host "Migrated legacy settings.json into session directory: $sessionSettings"
      }
      $migratedBackup = "$legacySettings.migrated"
      try {
        if (-not (Test-Path -LiteralPath $migratedBackup -PathType Leaf)) {
          Move-Item -LiteralPath $legacySettings -Destination $migratedBackup -Force
          Write-Host "Archived legacy root settings.json to $migratedBackup (active settings: $sessionSettings)"
        } else {
          Remove-Item -LiteralPath $legacySettings -Force
          Write-Host "Removed superseded legacy root settings.json (active settings: $sessionSettings; backup: $migratedBackup)"
        }
      } catch {
        Write-Warning "Legacy root settings.json still exists at $legacySettings (active settings: $sessionSettings): $_"
      }
    }
  }
  $vbs = Join-Path $targetRoot "start-backend-hidden.vbs"
  $pipe = "\\.\pipe\llm_ime_s$sessionId"
  $launchLines = @($vbs, $backendTarget, "# llm-ime-installer", $dataDir, $pipe)
  $launchLines | Set-Content -LiteralPath $configPath -Encoding UTF8
  $launchLines | Set-Content -LiteralPath (Join-Path $targetRoot "backend-launch.txt") -Encoding UTF8
  @("LLM_IME_DEVICE=cpu", "PORT=40001") |
    Set-Content -LiteralPath (Join-Path $backendTarget "backend-launch.env") -Encoding ASCII
  Test-LlmImeRegistration $dllTarget
  Write-LlmImeInstallState $targetRoot @{
    scope           = $scope
    installDir      = $targetRoot
    dataDir         = $dataDir
    packageDir      = $sourceRoot
    lockedFileAction = $LockedFileAction
  }
  Set-LlmImeUninstallEntry $targetRoot $scope
  $runKey = Get-LlmImeRunRegistryPath
  $existingRun = Get-ItemProperty -LiteralPath $runKey -Name "llm-ime-backend" -ErrorAction SilentlyContinue
  if ($existingRun) {
    $previousRunValue = $existingRun."llm-ime-backend"
  }
  $runCommand = "wscript.exe //B //Nologo `"$vbs`""
  New-Item -Path $runKey -Force | Out-Null
  New-ItemProperty -Path $runKey -Name "llm-ime-backend" -Value $runCommand -PropertyType String -Force | Out-Null
  $runEntryTouched = $true
  if ($previousRunValue -and $previousRunValue -ne $runCommand) {
    Write-Host "Updated HKCU Run startup entry 'llm-ime-backend': $previousRunValue -> $runCommand"
  } elseif (-not $previousRunValue) {
    Write-Host "Registered HKCU Run startup entry 'llm-ime-backend': $runCommand"
  }
  if (-not $SkipPrecompile) {
    $ovRuntime = Join-Path $backendTarget "openvino"
    if (-not (Test-Path -LiteralPath $ovRuntime -PathType Container)) {
      Write-Host "Skipping OpenVINO iGPU precompile: no openvino runtime directory packaged."
    } else {
    # Precompile the OpenVINO prefill/decode graphs once (iGPU; the package ships no NPU
    # runtime, so npu is not precompiled), so the first real launch imports them from the
    # persistent cache instead of compiling. Probe device availability first: without an
    # Intel GPU OpenVINO silently falls back to a CPU graph compile that can burn the
    # full 300s timeout on machines with no iGPU at all.
    function Test-LlmImeIGpuAvailable {
      try {
        # OpenVINO GPU.0 requires an Intel display adapter. WMI is a bounded,
        # driver-independent precheck; a missing adapter means GPU.0 cannot exist.
        $adapters = @(Get-CimInstance -ClassName Win32_VideoController -ErrorAction Stop |
          Where-Object { $_.Name -match 'Intel' -or $_.AdapterCompatibility -match 'Intel' })
        if ($adapters.Count) { return $true }
      } catch {
        Write-Warning "Intel iGPU probe failed: $_"
      }
      return $false
    }
    $igpuAvailable = Test-LlmImeIGpuAvailable
    $probeLog = Join-Path $dataDir "precompile-probe.log"
    # Best effort: by now install-state.json and the uninstall entry are already
    # written, so a log failure must not abort an otherwise completed install.
    try {
      New-Item -ItemType Directory -Path (Split-Path $probeLog -Parent) -Force | Out-Null
      ("{0} Intel GPU.0 available: {1}" -f [DateTime]::UtcNow.ToString("o"), $igpuAvailable) |
        Out-File -LiteralPath $probeLog -Append -Encoding UTF8
    } catch {
      Write-Warning "Could not write the precompile probe log (${probeLog}): $_"
    }
    if (-not $igpuAvailable) {
      Write-Host "Skipping OpenVINO iGPU precompile: no Intel GPU.0 device detected (see $probeLog)."
    } else {
      $backendExe = $exeTarget
      $ovRuntime = Join-Path $backendTarget "openvino"
      $env:PATH = "$ovRuntime;$backendTarget;$env:PATH"
      $env:LLM_IME_MODEL = Join-Path $backendTarget "model/$defaultModelName"
      $env:LLM_IME_ASSETS = Join-Path $backendTarget "assets"
      $env:LLM_IME_WEB_DIST = Join-Path $backendTarget "web"
      $env:LLM_IME_DATA_DIR = $dataDir
      $env:LLM_IME_OV_CACHE = Join-Path $dataDir "ov-cache"
      $env:GGML_OPENVINO_CACHE_DIR = $env:LLM_IME_OV_CACHE
      $env:GGML_OPENVINO_COMPILED_MODEL_CACHE_DIR = Join-Path $env:LLM_IME_OV_CACHE "models"
      $env:LLM_IME_PRECOMPILE = "1"
      foreach ($device in @("igpu")) {
        $env:LLM_IME_DEVICE = $device
        $log = Join-Path $dataDir "precompile-$device.log"
        try {
          $process = Start-Process -FilePath $backendExe -PassThru -WindowStyle Hidden `
            -RedirectStandardOutput $log -RedirectStandardError "$log.err"
          if (-not $process.WaitForExit(300000)) {
            Stop-Process -Id $process.Id -Force
            Write-Warning "OpenVINO precompile ($device) timed out"
          }
        } catch {
          Write-Warning "OpenVINO precompile ($device) failed: $_"
        }
      }
      Remove-Item Env:LLM_IME_PRECOMPILE -ErrorAction SilentlyContinue
    }
    }
  }
  if ($elevated) {
    Start-LlmImeBackend $vbs $targetRoot $exeTarget
  } else {
    Start-Process -FilePath "$env:SystemRoot\System32\wscript.exe" `
      -ArgumentList "//B //Nologo `"$vbs`"" -WindowStyle Hidden
  }
  if ($locked.Kill) {
    Restart-LlmImeDllHolders $dllTarget
    # .old-* files that survived the kill (protected holder) still need cleanup.
    $remainingOld = @(Get-ChildItem -LiteralPath $targetRoot -Recurse -Filter "*.old-*" -ErrorAction SilentlyContinue)
    if ($remainingOld.Count) {
      $cleanup = New-LlmImeCleanupScript @($remainingOld | ForEach-Object { $_.FullName })
      Set-LlmImeRunOnceCleanup $cleanup $allUsers
      Write-Host "Locked .old-* leftovers scheduled for deletion after sign-out/reboot: $cleanup"
    }
  }
  if ($locked.Schedule) {
    $cleanup = New-LlmImeCleanupScript $stale
    Set-LlmImeRunOnceCleanup $cleanup $allUsers
    Write-Host "Locked leftovers scheduled for deletion after sign-out/reboot: $cleanup"
  } elseif ($legacyStale.Count -gt 0 -and -not $locked.Kill) {
    $cleanup = New-LlmImeCleanupScript $legacyStale
    Set-LlmImeRunOnceCleanup $cleanup $allUsers
    Write-Host "Locked legacy leftovers scheduled for deletion after sign-out/reboot: $cleanup"
  }
} catch {
  Remove-LlmImeBackendLaunchConfig
  if ($runEntryTouched) {
    try {
      $runKey = Get-LlmImeRunRegistryPath
      if ($null -ne $previousRunValue) {
        New-ItemProperty -Path $runKey -Name "llm-ime-backend" -Value $previousRunValue -PropertyType String -Force | Out-Null
      } else {
        Remove-ItemProperty -Path $runKey -Name "llm-ime-backend" -ErrorAction SilentlyContinue
      }
    } catch { }
  }
  try {
    Restore-LlmImeInstallation $dllTarget $backup $profileTouched
  } finally {
    # A kept Restart Manager session or a shut-down Explorer must not leak when
    # the install fails before the normal post-copy restart.
    if ($script:LlmImePendingRmSession -ne 0u) {
      Restart-LlmImeDllHolders $dllTarget
    } elseif ($script:LlmImeRestartExplorer -and
              -not (Get-Process -Name explorer -ErrorAction SilentlyContinue)) {
      Write-Host "Restarting Windows Explorer after the failed installation."
      Start-Process -FilePath (Join-Path $env:SystemRoot "explorer.exe")
      $script:LlmImeRestartExplorer = $false
    }
  }
  throw
}
Write-Host "LLM IME portable installation completed ($scope scope: $targetRoot)."