[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)][string]$DllPath,
  [Parameter(Mandatory = $true)][string]$WorkDir
)

# M25 isolated installer/uninstall regression: CurrentUser default, AllUsers parsing,
# locked-file detection (real Restart Manager) with Kill/Schedule/Abort branches,
# overwrite install, uninstall (data preserved, -RemoveUserData, idempotent),
# install-sfx inline path, the non-interactive scope default, M29 default
# execution (no -Execute) with -DryRun plan-only opt-in, and M30 AllUsers self-elevation
# (shadowed seam: the decision and child arguments are recorded, UAC never fires).
# Isolation seams: LLM_IME_DATA_DIR + LOCALAPPDATA overrides, $global:LlmImeComRegistryPath,
# $global:LlmImeRunOncePath, $global:LlmImeUninstallRegistryPath, global function mocks
# (profile/COM/elevation), fake package root, ping.exe-copy fake backend, pwsh child
# file holders.

$ErrorActionPreference = "Stop"
$TestsDir = $PSScriptRoot
$Repo = Split-Path (Split-Path (Split-Path $TestsDir -Parent) -Parent) -Parent
$Packaging = Join-Path $Repo "apps/packaging"
$ImeScripts = Join-Path $Repo "apps/ime/scripts"
$Root = [IO.Path]::GetFullPath($WorkDir)
$LocalAppData = Join-Path $Root "localappdata"
$DataDir = Join-Path $Root "data"
$RegTestRoot = "Registry::HKEY_CURRENT_USER\Software\llm-ime-is-$PID"
$Clsid = "{EDF887C0-5E00-44DE-842D-EEC05C523EFF}"
$DefaultUserDir = Join-Path $LocalAppData "Programs/llm-ime"
$psExe = (Get-Process -Id $PID).Path
$global:ComCalls = @()
$global:ProfileEnabled = $false

function Assert-True([bool]$Condition, [string]$Message) {
  if (-not $Condition) { throw "ASSERT: $Message" }
}
function Assert-Hash([string]$Path, [string]$Expected, [string]$Message) {
  $actual = (Get-LlmImeFileHash $Path)
  Assert-True ($actual -eq $Expected) "$Message (hash $actual)"
}

# ---- isolation environment -------------------------------------------------------
$PreviousLocalAppData = $env:LOCALAPPDATA
$PreviousProgramFiles = $env:ProgramFiles
$PreviousDataDir = $env:LLM_IME_DATA_DIR
$Children = @()
try {
  if (Test-Path -LiteralPath $Root) { Remove-Item -LiteralPath $Root -Recurse -Force }
  New-Item -ItemType Directory -Path $LocalAppData, $DataDir -Force | Out-Null
  $env:LOCALAPPDATA = $LocalAppData
  # A live AllUsers install under the real Program Files must not leak into the
  # "AllUsers unelevated failure created nothing" assertions.
  $ProgramFiles = Join-Path $Root "programfiles"
  New-Item -ItemType Directory -Path $ProgramFiles -Force | Out-Null
  $env:ProgramFiles = $ProgramFiles
  $env:LLM_IME_DATA_DIR = $DataDir
  $global:LlmImeComRegistryPath = "$RegTestRoot\CLSID\$Clsid"
  $global:LlmImeRunOncePath = "$RegTestRoot\RunOnce"
  $global:LlmImeUninstallRegistryPath = "$RegTestRoot\Uninstall\llm-ime"

  function global:Set-LlmImeProfileEnabled([bool]$Enabled) {
    $global:ProfileEnabled = $Enabled
    return $true
  }
  function global:Test-LlmImeProfileEnabled { return [bool]$global:ProfileEnabled }
  # M30 seam: shadow the AllUsers elevation relaunch so no test run triggers UAC or
  # installs live; recorded calls assert the decision and the child arguments, and the
  # returned 42 proves the child exit code is propagated by the caller.
  $global:ElevationCalls = @()
  $global:ElevationDecline = $false
  function global:Start-LlmImeInstallerElevation {
    param([string]$ScriptPath, [string[]]$ScriptArguments)
    $global:ElevationCalls += [pscustomobject]@{ ScriptPath = $ScriptPath; ScriptArguments = $ScriptArguments }
    if ($global:ElevationDecline) { throw "The operation was canceled by the user" }
    return 42
  }
  function global:Invoke-LlmImeComRegistration([string]$Dll, [bool]$Register) {
    $global:ComCalls += [pscustomobject]@{ Dll = $Dll; Register = $Register }
    if ($Register) {
      $server = Join-Path $global:LlmImeComRegistryPath "InprocServer32"
      New-Item -Path $server -Force | Out-Null
      New-ItemProperty -Path $global:LlmImeComRegistryPath -Name "(default)" `
        -Value "LLM IME Text Service" -PropertyType String -Force | Out-Null
      New-ItemProperty -Path $server -Name "(default)" -Value $Dll -PropertyType String -Force | Out-Null
      New-ItemProperty -Path $server -Name "ThreadingModel" -Value "Apartment" -PropertyType String -Force | Out-Null
    } elseif (Test-Path -LiteralPath $global:LlmImeComRegistryPath) {
      Remove-Item -LiteralPath $global:LlmImeComRegistryPath -Recurse -Force
    }
  }

  # ---- fake package + helpers -------------------------------------------------------
  $InstallationHelper = Join-Path $Repo "apps/ime/scripts/installation.ps1"
  function New-FakePackage([string]$Name) {
    $pkg = Join-Path $Root ("pkg-" + $Name)
    New-Item -ItemType Directory -Path "$pkg/frontend/scripts", "$pkg/backend/model", `
      "$pkg/backend/assets/dict" -Force | Out-Null
    Get-ChildItem -LiteralPath $ImeScripts -Filter "*.ps1" | ForEach-Object {
      Copy-Item -LiteralPath $_.FullName -Destination "$pkg/frontend/scripts" -Force
    }
    foreach ($name in @("install.ps1", "install-sfx.ps1", "uninstall.ps1",
        "start-backend-hidden.vbs", "README.md")) {
      Copy-Item -LiteralPath (Join-Path $Packaging $name) -Destination $pkg -Force
    }
    Copy-Item -LiteralPath $DllPath -Destination "$pkg/frontend/LlmIme.dll" -Force
    # Fake backend: a ping.exe copy keeps a matching image path and can run long.
    Copy-Item -LiteralPath "$env:SystemRoot\System32\ping.exe" -Destination "$pkg/backend/llm_ime_backend.exe" -Force
    "TestModel.gguf" | Set-Content -LiteralPath "$pkg/backend/model-default.txt" -Encoding ASCII
    "dummy-model" | Set-Content -LiteralPath "$pkg/backend/model/TestModel.gguf" -Encoding ASCII
    "dummy-dict" | Set-Content -LiteralPath "$pkg/backend/assets/dict/ms_dict.tsv" -Encoding ASCII
    "dummy-checksum" | Set-Content -LiteralPath "$pkg/checksums.txt" -Encoding ASCII
    return $pkg
  }
  function Start-FakeBackend([string]$Exe) {
    $proc = Start-Process -FilePath $Exe -ArgumentList @("-n", "600", "127.0.0.1") `
      -PassThru -WindowStyle Hidden
    $Children += $proc
    return $proc
  }
  function Write-FakeDiscovery([int]$BackendPid) {
    $runtime = Join-Path $env:LLM_IME_DATA_DIR "runtime"
    New-Item -ItemType Directory -Path $runtime -Force | Out-Null
    @{ url = "http://127.0.0.1:43999"; host = "127.0.0.1"; port = 43999;
       pid = $BackendPid; instanceId = [Guid]::NewGuid().ToString("N");
       startedAt = 0 } | ConvertTo-Json |
      Set-Content -LiteralPath (Join-Path $runtime "server.json") -Encoding ASCII
  }
  function Remove-FakeDiscovery {
    $file = Join-Path $env:LLM_IME_DATA_DIR "runtime/server.json"
    if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file -Force }
  }
  $HolderScript = Join-Path $Root "holder.ps1"
  @'
param([string]$Path)
$ErrorActionPreference = "Stop"
$handle = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, ([IO.FileShare]::Read -bor [IO.FileShare]::Delete))
Start-Sleep 600
'@ | Set-Content -LiteralPath $HolderScript -Encoding ASCII
  function Start-FileHolder([string]$Path, [string]$InstallationPs1) {
    $proc = Start-Process -FilePath "pwsh.exe" -ArgumentList @(
      "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$HolderScript`"", "-Path", "`"$Path`"") `
      -PassThru -WindowStyle Hidden
    $Children += $proc
    $deadline = (Get-Date).AddSeconds(20)
    while ((Get-Date) -lt $deadline) {
      Start-Sleep -Milliseconds 500
      . $InstallationPs1
      $holders = @(Get-LlmImeFileHolders @($Path))
      if ($holders | Where-Object { $_.Pid -eq $proc.Id }) { return $proc }
    }
    throw "file holder pid=$($proc.Id) was not reported by Restart Manager for $Path"
  }
  function Read-State([string]$InstallDir) {
    $statePath = Join-Path $InstallDir "install-state.json"
    if (-not (Test-Path -LiteralPath $statePath -PathType Leaf)) { return $null }
    return (Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json)
  }

  . (Join-Path $ImeScripts "installation.ps1")
  $pkg = New-FakePackage "main"

  Write-Host "==CASE "
  # ---- case 1: CurrentUser is the default, unelevated install works; -DryRun is plan-only
  Assert-True ([bool](Get-Command Get-LlmImeServerDiscoveryPath -ErrorAction SilentlyContinue)) `
    "case0 PS-side discovery helper must exist (old uninstall.ps1 called the C++ name)"
  Assert-True (-not ((Get-Content -LiteralPath (Join-Path $Packaging "uninstall.ps1") -Raw) -match "GetServerDiscoveryPath")) `
    "case0 uninstall.ps1 must not call the C++-only GetServerDiscoveryPath"
  Assert-True (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).
    IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) `
    "this regression expects a medium-IL (non-elevated) shell"
  & (Join-Path $pkg "install.ps1") -DryRun -NonInteractive -SkipPrecompile
  Assert-True ($LASTEXITCODE -eq 0) "case1 install -DryRun exit $LASTEXITCODE"
  Assert-True (-not (Test-Path -LiteralPath $DefaultUserDir)) "case1 install -DryRun created the install dir"
  & (Join-Path $pkg "install.ps1") -NonInteractive -SkipPrecompile
  Assert-True (Test-Path -LiteralPath $DefaultUserDir -PathType Container) "default CurrentUser install dir missing (default run must execute)"
  $targetDll = Join-Path $DefaultUserDir "frontend/LlmIme.dll"
  Assert-Hash $targetDll (Get-LlmImeFileHash $DllPath) "case1 installed DLL differs from source"
  $state = Read-State $DefaultUserDir
  Assert-True ($state -and $state.scope -eq "CurrentUser") "case1 install-state.json scope"
  Assert-True ($state.installDir -eq $DefaultUserDir) "case1 install-state.json installDir"
  Assert-True ($global:ComCalls[-1].Register) "case1 COM registration not invoked"
  Assert-True ($global:ComCalls[-1].Dll -eq $targetDll) "case1 COM registered wrong DLL"
  Assert-True $global:ProfileEnabled "case1 keyboard profile not enabled"
  Assert-True (Test-Path -LiteralPath $global:LlmImeUninstallRegistryPath) "case1 uninstall entry missing"
  $uninstallEntry = Get-ItemProperty -LiteralPath $global:LlmImeUninstallRegistryPath
  Assert-True ($uninstallEntry.UninstallString -match "uninstall\.ps1") "case1 UninstallString"
  Assert-True ([bool]$uninstallEntry.DisplayVersion) "case1 DisplayVersion"
  Assert-True (Test-Path -LiteralPath (Join-Path $DefaultUserDir "backend-launch.txt")) "case1 backend-launch.txt"
  Assert-True (Test-Path -LiteralPath (Join-Path $DataDir "runtime/backend-launch.txt")) "case1 runtime launch config"
  Assert-True ($global:ElevationCalls.Count -eq 0) "case1 CurrentUser install must not self-elevate"

  Write-Host "==CASE "
  # ---- case 2: AllUsers self-elevation through the shadowed seam (no UAC in tests) ----
  Assert-True (-not ((Get-Content -LiteralPath (Join-Path $Packaging "install.ps1") -Raw) -match "RunAs")) `
    "case2 install.ps1 must not call RunAs directly (only the guarded elevation helper)"
  Assert-True (-not ((Get-Content -LiteralPath (Join-Path $Packaging "uninstall.ps1") -Raw) -match "RunAs")) `
    "case2 uninstall.ps1 must not call RunAs directly (only the guarded elevation helper)"
  $allUsersDir = Join-Path $env:ProgramFiles "llm-ime"
  & (Join-Path $pkg "install.ps1") -Execute -NonInteractive -SkipPrecompile -Scope AllUsers
  Assert-True ($LASTEXITCODE -eq 42) "case2 AllUsers must exit with the child exit code ($LASTEXITCODE)"
  Assert-True ($global:ElevationCalls.Count -eq 1) "case2 elevation must be invoked exactly once"
  $call2 = $global:ElevationCalls[0]
  Assert-True ($call2.ScriptPath -like "*install.ps1") "case2 elevation must re-launch install.ps1: $($call2.ScriptPath)"
  $childArgs2 = $call2.ScriptArguments -join " "
  Assert-True ($childArgs2 -match "-Scope AllUsers") "case2 child must pin -Scope AllUsers: $childArgs2"
  Assert-True ($childArgs2 -match [regex]::Escape($allUsersDir)) "case2 child must carry the resolved install dir: $childArgs2"
  Assert-True ($childArgs2 -match "-LockedFileAction Prompt") "case2 child must carry -LockedFileAction: $childArgs2"
  Assert-True ($childArgs2 -match "-SkipPrecompile") "case2 child must carry -SkipPrecompile: $childArgs2"
  Assert-True ($childArgs2 -match "-NonInteractive") "case2 child must carry -NonInteractive: $childArgs2"
  Assert-True (-not (Test-Path -LiteralPath $allUsersDir)) "case2 AllUsers must not install while elevating"
  $customAll = Join-Path $Root "allusers-custom"
  & (Join-Path $pkg "install.ps1") -Execute -NonInteractive -SkipPrecompile -Scope AllUsers -InstallDir $customAll
  Assert-True ($LASTEXITCODE -eq 42) "case2b AllUsers custom dir must exit with the child exit code ($LASTEXITCODE)"
  Assert-True ($global:ElevationCalls.Count -eq 2) "case2b elevation must be invoked again"
  Assert-True (($global:ElevationCalls[1].ScriptArguments -join " ") -match [regex]::Escape($customAll)) "case2b child must carry the custom dir"
  Assert-True (-not (Test-Path -LiteralPath $customAll)) "case2b AllUsers custom target created while elevating"
  # Declined UAC prompt: the seam throws exactly like Start-Process -Verb RunAs does.
  $global:ElevationDecline = $true
  $declineOut = & (Join-Path $pkg "install.ps1") -Execute -NonInteractive -SkipPrecompile -Scope AllUsers 6>&1
  Assert-True ($LASTEXITCODE -eq 1) "case2c declined UAC must exit non-zero ($LASTEXITCODE)"
  Assert-True ((($declineOut | Out-String)) -match "Administrator approval") "case2c declined UAC must print a clear message"
  $global:ElevationDecline = $false

  Write-Host "==CASE "
  # ---- case 3: overwrite install with backend running + DLL held, KillProcesses ------
  $oldDll = Join-Path $DefaultUserDir "frontend/LlmIme.dll"
  $v1Hash = Get-LlmImeFileHash $oldDll
  $v2Path = Join-Path $Root "LlmIme-v2.dll"
  Copy-Item -LiteralPath $DllPath -Destination $v2Path
  [IO.File]::AppendAllText($v2Path, "M25-v2")
  $v2Hash = Get-LlmImeFileHash $v2Path
  # The overwrite source package must carry the new bytes.
  Copy-Item -LiteralPath $v2Path -Destination (Join-Path $pkg "frontend/LlmIme.dll") -Force
  $backendExe = Join-Path $DefaultUserDir "backend/llm_ime_backend.exe"
  $fakeBackend = Start-FakeBackend $backendExe
  Write-FakeDiscovery $fakeBackend.Id
  $holder = Start-FileHolder $oldDll $InstallationHelper
  & (Join-Path $pkg "install.ps1") -Execute -NonInteractive -SkipPrecompile -LockedFileAction KillProcesses `
    -InstallDir $DefaultUserDir
  Assert-True (-not [bool](Get-Process -Id $holder.Id -ErrorAction SilentlyContinue)) "case3 holder was not killed"
  Assert-True (-not [bool](Get-Process -Id $fakeBackend.Id -ErrorAction SilentlyContinue)) "case3 backend was not stopped"
  Assert-Hash $oldDll $v2Hash "case3 overwrite did not install the new DLL"
  Assert-Hash (Join-Path $DefaultUserDir "frontend/.backup/LlmIme.previous.dll") $v1Hash "case3 previous DLL not backed up"
  $state = Read-State $DefaultUserDir
  Assert-True ($state -and $state.scope -eq "CurrentUser") "case3 state scope after overwrite"
  Assert-True ($global:ComCalls[-1].Register -and $global:ComCalls[-1].Dll -eq $oldDll) "case3 COM re-registered"
  Assert-True $global:ProfileEnabled "case3 profile enabled after overwrite"

  Write-Host "==CASE "
  # ---- case 4: protected-process classification -------------------------------------
  Assert-True (Test-LlmImeProtectedProcess "svchost") "case4 svchost must be protected"
  Assert-True (Test-LlmImeProtectedProcess "System") "case4 System must be protected"
  Assert-True (-not (Test-LlmImeProtectedProcess "pwsh")) "case4 pwsh must be killable"
  foreach ($shell in @("explorer", "dwm", "ctfmon", "TextInputHost")) {
    Assert-True (Test-LlmImeProtectedProcess $shell) "case4 $shell must be protected"
  }

  Write-Host "==CASE "
  # ---- case 5: ScheduleAfterReboot leaves holders alive and cleans up via RunOnce ----
  $pkgSched = New-FakePackage "sched"
  $schedDir = Join-Path $Root "sched-install"
  $schedDll = Join-Path $schedDir "frontend/LlmIme.dll"
  New-Item -ItemType Directory -Path (Join-Path $schedDir "frontend") -Force | Out-Null
  Copy-Item -LiteralPath $DllPath -Destination $schedDll
  Copy-Item -LiteralPath $v2Path -Destination (Join-Path $pkgSched "frontend/LlmIme.dll") -Force
  $holderSched = Start-FileHolder $schedDll $InstallationHelper
  & (Join-Path $pkgSched "install.ps1") -Execute -NonInteractive -SkipPrecompile `
    -LockedFileAction ScheduleAfterReboot -InstallDir $schedDir
  Assert-True ([bool](Get-Process -Id $holderSched.Id -ErrorAction SilentlyContinue)) "case5 holder must survive ScheduleAfterReboot"
  Assert-Hash $schedDll $v2Hash "case5 new DLL must be in place (rename-aside)"
  $runOnce = Get-ItemProperty -LiteralPath $global:LlmImeRunOncePath -ErrorAction SilentlyContinue
  Assert-True ($runOnce -and @($runOnce.PSObject.Properties | Where-Object { $_.Name -notmatch "^PS" }).Count -ge 1) `
    "case5 RunOnce cleanup value missing"
  $cleanupValue = @($runOnce.PSObject.Properties | Where-Object { $_.Name -notmatch "^PS" })[0].Value
  Assert-True ($cleanupValue -match "llm-ime-cleanup\.ps1") "case5 RunOnce must run the cleanup script"
  $cleanupScript = [regex]::Match($cleanupValue, '"([^"]+)"\s*$').Groups[1].Value
  Assert-True (Test-Path -LiteralPath $cleanupScript -PathType Leaf) "case5 cleanup script not written"
  $staleOld = @(Get-ChildItem -LiteralPath (Join-Path $schedDir "frontend") -Filter "*.old-*")
  Assert-True ($staleOld.Count -ge 1) "case5 rename-aside leftover expected before cleanup"
  & $psExe -NoProfile -ExecutionPolicy Bypass -File $cleanupScript
  $staleAfter = @(Get-ChildItem -LiteralPath (Join-Path $schedDir "frontend") -Filter "*.old-*")
  Assert-True (-not $staleAfter.Count) "case5 cleanup script did not remove rename-aside leftovers"
  Assert-Hash $schedDll $v2Hash "case5 cleanup must not touch the new DLL"
  Stop-Process -Id $holderSched.Id -Force -ErrorAction SilentlyContinue

  Write-Host "==CASE "
  # ---- case 6: Abort branch changes nothing ------------------------------------------
  $pkgAbort = New-FakePackage "abort"
  $abortDir = Join-Path $Root "abort-install"
  $abortDll = Join-Path $abortDir "frontend/LlmIme.dll"
  New-Item -ItemType Directory -Path (Join-Path $abortDir "frontend") -Force | Out-Null
  Copy-Item -LiteralPath $DllPath -Destination $abortDll
  $abortHashBefore = Get-LlmImeFileHash $abortDll
  $holderAbort = Start-FileHolder $abortDll $InstallationHelper
  $err6 = $null
  try {
    & (Join-Path $pkgAbort "install.ps1") -Execute -NonInteractive -SkipPrecompile `
      -LockedFileAction Abort -InstallDir $abortDir
  } catch { $err6 = $_ }
  Assert-True ($err6 -and $err6.Exception.Message -match "Abort") "case6 Abort must fail with the Abort branch"
  Assert-Hash $abortDll $abortHashBefore "case6 Abort must not modify the held DLL"
  Assert-True (-not (Test-Path -LiteralPath (Join-Path $abortDir "install-state.json"))) "case6 Abort must not write state"
  Stop-Process -Id $holderAbort.Id -Force -ErrorAction SilentlyContinue

  Write-Host "==CASE "
  # ---- case 7: uninstall (backend running, DLL held, KillProcesses) -------------------
  $settingsFile = Join-Path $DataDir "settings.json"
  '{"keep":true}' | Set-Content -LiteralPath $settingsFile -Encoding UTF8
  $settingsHash = Get-LlmImeFileHash $settingsFile
  $fakeBackend2 = Start-FakeBackend $backendExe
  Write-FakeDiscovery $fakeBackend2.Id
  $holder7 = Start-FileHolder $oldDll $InstallationHelper
  $runOnce7 = "$RegTestRoot\RunOnce"
  New-Item -Path $runOnce7 -Force | Out-Null
  New-ItemProperty -Path $runOnce7 -Name "LLM IME post-reboot cleanup" -Value "stale" -PropertyType String -Force | Out-Null
  # Case 5's install re-pointed the shared HKCU entry at the sched dir; case 7 uninstalls
  # DefaultUserDir, so entry ownership must point back here before the removal runs.
  Set-LlmImeUninstallEntry $DefaultUserDir "CurrentUser"
  & (Join-Path $pkg "uninstall.ps1") -Execute -NonInteractive -LockedFileAction KillProcesses `
    -InstallDir $DefaultUserDir
  Assert-True (-not [bool](Get-Process -Id $holder7.Id -ErrorAction SilentlyContinue)) "case7 holder was not killed"
  Assert-True (-not [bool](Get-Process -Id $fakeBackend2.Id -ErrorAction SilentlyContinue)) "case7 backend was not stopped"
  Assert-True (-not (Test-Path -LiteralPath $DefaultUserDir)) "case7 install dir not removed"
  Assert-True (-not (Test-Path -LiteralPath $global:LlmImeComRegistryPath)) "case7 COM registration remains"
  Assert-True (-not $global:ProfileEnabled) "case7 profile not disabled"
  Assert-True (-not (Get-ItemProperty -LiteralPath $global:LlmImeRunOncePath -Name "LLM IME post-reboot cleanup" -ErrorAction SilentlyContinue)) `
    "case7 RunOnce cleanup value remains"
  Assert-True (-not (Test-Path -LiteralPath $global:LlmImeUninstallRegistryPath)) "case7 uninstall entry remains"
  Assert-True ((Test-Path -LiteralPath $settingsFile) -and ((Get-LlmImeFileHash $settingsFile) -eq $settingsHash)) `
    "case7 user data must be preserved by default"
  $comUnregister = @($global:ComCalls | Where-Object { -not $_.Register })
  Assert-True ($comUnregister.Count -ge 1 -and $comUnregister[-1].Dll -eq $oldDll) "case7 COM unregister not invoked"

  Write-Host "==CASE "
  # ---- case 8: idempotent re-uninstall -------------------------------------------------
  & (Join-Path $pkg "uninstall.ps1") -Execute -NonInteractive -LockedFileAction KillProcesses -InstallDir $DefaultUserDir
  Write-Host "case8 idempotent uninstall ok"

  Write-Host "==CASE "
  # ---- case 9: -RemoveUserData ---------------------------------------------------------
  '{"keep":false}' | Set-Content -LiteralPath $settingsFile -Encoding UTF8
  & (Join-Path $pkgSched "install.ps1") -Execute -NonInteractive -SkipPrecompile -InstallDir $schedDir
  Start-Sleep -Seconds 6
  & (Join-Path $pkgSched "uninstall.ps1") -Execute -NonInteractive -InstallDir $schedDir -RemoveUserData
  Assert-True (-not (Test-Path -LiteralPath (Join-Path $DataDir "settings.json"))) "case9 -RemoveUserData kept user data"

  Write-Host "==CASE "
  # ---- case 10: uninstall locked + Abort -> nonzero with remainders ---------------------
  $pkgAb2 = New-FakePackage "abort2"
  $abort2Dir = Join-Path $Root "abort2-install"
  $abort2Dll = Join-Path $abort2Dir "frontend/LlmIme.dll"
  New-Item -ItemType Directory -Path (Join-Path $abort2Dir "frontend") -Force | Out-Null
  Copy-Item -LiteralPath $DllPath -Destination $abort2Dll
  $holder10 = Start-FileHolder $abort2Dll $InstallationHelper
  $err10 = $null
  try {
    & (Join-Path $pkgAb2 "uninstall.ps1") -Execute -NonInteractive -LockedFileAction Abort -InstallDir $abort2Dir
  } catch { $err10 = $_ }
  Assert-True ($err10 -and $err10.Exception.Message -match "Abort") "case10 uninstall Abort must fail"
  Assert-True (Test-Path -LiteralPath $abort2Dll) "case10 Abort must keep the tree"
  Stop-Process -Id $holder10.Id -Force -ErrorAction SilentlyContinue

  Write-Host "==CASE "
  # ---- case 11: install-sfx inline CurrentUser path with -NoClose ------------------------
  $sfxDir = Join-Path $Root "sfx-install"
  & (Join-Path $pkg "install-sfx.ps1") -NoClose -Scope CurrentUser -InstallDir $sfxDir -SkipPrecompile
  Assert-Hash (Join-Path $sfxDir "frontend/LlmIme.dll") $v2Hash "case11 install-sfx inline install failed"
  Assert-True ((Read-State $sfxDir).scope -eq "CurrentUser") "case11 sfx state scope"
  & (Join-Path $pkg "uninstall.ps1") -Execute -NonInteractive -LockedFileAction KillProcesses -InstallDir $sfxDir

  Write-Host "==CASE "
  # ---- case 12: non-interactive child defaults to CurrentUser (stdin redirected) -------
  $pkgChild = New-FakePackage "child"
  $childOut = Join-Path $Root "child-out.txt"
  $childErr = Join-Path $Root "child-err.txt"
  $childIn = Join-Path $Root "child-in.txt"
  "" | Set-Content -LiteralPath $childIn -Encoding ASCII
  $childProc = Start-Process -FilePath "pwsh.exe" -ArgumentList @(
    "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$(Join-Path $pkgChild 'install.ps1')`"", "-DryRun") `
    -RedirectStandardOutput $childOut -RedirectStandardError $childErr -RedirectStandardInput $childIn `
    -Wait -PassThru -NoNewWindow
  $Children += $childProc
  $childText = (Get-Content -LiteralPath $childOut -Raw)
  Assert-True ($childProc.ExitCode -eq 0) "case12 child -DryRun exit $($childProc.ExitCode): $(Get-Content -LiteralPath $childErr -Raw)"
  Assert-True ($childText -match "Dry run only") "case12 child -DryRun must print the dry-run line: $childText"
  Assert-True ($childText -match "Scope:\s*CurrentUser") "case12 non-interactive default scope: $childText"
  Assert-True ($childText -match [regex]::Escape($LocalAppData)) "case12 child must print the CurrentUser default dir"

  # ---- case 13: CJK path survives cleanup-script encoding + resolved pwsh path --------
  $cjkInstall = Join-Path $Root "用户\llm-ime"
  New-Item -ItemType Directory -Path (Join-Path $cjkInstall "frontend") -Force | Out-Null
  Copy-Item -LiteralPath $DllPath -Destination (Join-Path $cjkInstall "frontend/LlmIme.dll")
  Copy-Item -LiteralPath $v2Path -Destination (Join-Path $pkgSched "frontend/LlmIme.dll") -Force
  $holderCjk = Start-FileHolder (Join-Path $cjkInstall "frontend/LlmIme.dll") $InstallationHelper
  & (Join-Path $pkgSched "install.ps1") -Execute -NonInteractive -SkipPrecompile `
    -LockedFileAction ScheduleAfterReboot -InstallDir $cjkInstall
  $cjkRunOnce = Get-LlmImeRunOnceCleanup $false
  Assert-True ($cjkRunOnce -match "llm-ime-cleanup\.ps1") "case13 RunOnce cleanup value"
  Assert-True ($cjkRunOnce -match [regex]::Escape($psExe)) "case13 RunOnce must use the resolved PowerShell path"
  $cjkScript = [regex]::Match($cjkRunOnce, '"([^"]+)"\s*$').Groups[1].Value
  $cjkText = Get-Content -LiteralPath $cjkScript -Raw
  Assert-True ($cjkText -match "用户") "case13 cleanup script must keep non-ASCII paths"
  & $psExe -NoProfile -ExecutionPolicy Bypass -File $cjkScript
  $cjkOld = @(Get-ChildItem -LiteralPath (Join-Path $cjkInstall "frontend") -Filter "*.old-*")
  Assert-True (-not $cjkOld.Count) "case13 cleanup must delete CJK-path leftovers"
  Stop-Process -Id $holderCjk.Id -Force -ErrorAction SilentlyContinue

  # ---- case 14: Prompt + non-interactive real lock resolves to Abort ------------------
  $pkgPrompt = New-FakePackage "prompt"
  $promptDir = Join-Path $Root "prompt-install"
  New-Item -ItemType Directory -Path (Join-Path $promptDir "frontend") -Force | Out-Null
  $promptDll = Join-Path $promptDir "frontend/LlmIme.dll"
  Copy-Item -LiteralPath $DllPath -Destination $promptDll
  $holderPrompt = Start-FileHolder $promptDll $InstallationHelper
  $err14 = $null
  try {
    & (Join-Path $pkgPrompt "install.ps1") -Execute -NonInteractive -SkipPrecompile `
      -LockedFileAction Prompt -InstallDir $promptDir
  } catch { $err14 = $_ }
  Assert-True ($err14 -and $err14.Exception.Message -match "Abort") "case14 Prompt+non-interactive must Abort on real lock"
  Stop-Process -Id $holderPrompt.Id -Force -ErrorAction SilentlyContinue

  # ---- case 15: wrong -InstallDir must not delete an arbitrary directory --------------
  $foreignDir = Join-Path $Root "foreign-dir"
  New-Item -ItemType Directory -Path $foreignDir -Force | Out-Null
  "keep" | Set-Content -LiteralPath (Join-Path $foreignDir "unrelated.txt") -Encoding ASCII
  $err15 = $null
  try {
    & (Join-Path $pkg "uninstall.ps1") -Execute -NonInteractive -InstallDir $foreignDir
  } catch { $err15 = $_ }
  Assert-True ($err15 -and $err15.Exception.Message -match "marker") "case15 marker guard must refuse foreign dir"
  Assert-True (Test-Path -LiteralPath (Join-Path $foreignDir "unrelated.txt")) "case15 foreign dir must survive"

  # ---- case 16: HKLM-side CLSID coexistence: cleanup completes, COM listed, idempotent
  $coDir = Join-Path $Root "coexist-install"
  & (Join-Path $pkg "install.ps1") -Execute -NonInteractive -SkipPrecompile -InstallDir $coDir
  function global:Invoke-LlmImeComRegistrationCoexist([string]$Dll, [bool]$Register) {
    $global:ComCalls += [pscustomobject]@{ Dll = $Dll; Register = $Register }
    if ($Register) {
      $server = Join-Path $global:LlmImeComRegistryPath "InprocServer32"
      New-Item -Path $server -Force | Out-Null
      New-ItemProperty -Path $global:LlmImeComRegistryPath -Name "(default)" `
        -Value "LLM IME Text Service" -PropertyType String -Force | Out-Null
      New-ItemProperty -Path $server -Name "(default)" -Value $Dll -PropertyType String -Force | Out-Null
      New-ItemProperty -Path $server -Name "ThreadingModel" -Value "Apartment" -PropertyType String -Force | Out-Null
    }
  }
  function global:Invoke-LlmImeComRegistration([string]$Dll, [bool]$Register) {
    & (Get-Item -Path function:Invoke-LlmImeComRegistrationCoexist) $Dll $Register
  }
  $err16 = $null
  try {
    & (Join-Path $pkg "uninstall.ps1") -Execute -NonInteractive -LockedFileAction KillProcesses -InstallDir $coDir
  } catch { $err16 = $_ }
  Assert-True ($err16 -and $err16.Exception.Message -match "COM CLSID") "case16 COM remainder must be listed; err=$(if ($err16) { $err16.Exception.Message } else { '<null>' })"
  Assert-True (-not (Test-Path -LiteralPath $coDir)) "case16 tree must be deleted despite COM remainder"
  Assert-True (-not (Test-Path -LiteralPath $global:LlmImeUninstallRegistryPath)) "case16 entry must be removed"
  $err16b = $null
  try {
    & (Join-Path $pkg "uninstall.ps1") -Execute -NonInteractive -LockedFileAction KillProcesses -InstallDir $coDir
  } catch { $err16b = $_ }
  Assert-True ($err16b -and $err16b.Exception.Message -match "COM CLSID") "case16 re-run must repeat identically; err=$(if ($err16b) { $err16b.Exception.Message } else { '<null>' })"
  function global:Invoke-LlmImeComRegistration([string]$Dll, [bool]$Register) {
    $global:ComCalls += [pscustomobject]@{ Dll = $Dll; Register = $Register }
    if ($Register) {
      $server = Join-Path $global:LlmImeComRegistryPath "InprocServer32"
      New-Item -Path $server -Force | Out-Null
      New-ItemProperty -Path $global:LlmImeComRegistryPath -Name "(default)" `
        -Value "LLM IME Text Service" -PropertyType String -Force | Out-Null
      New-ItemProperty -Path $server -Name "(default)" -Value $Dll -PropertyType String -Force | Out-Null
      New-ItemProperty -Path $server -Name "ThreadingModel" -Value "Apartment" -PropertyType String -Force | Out-Null
    } elseif (Test-Path -LiteralPath $global:LlmImeComRegistryPath) {
      Remove-Item -LiteralPath $global:LlmImeComRegistryPath -Recurse -Force
    }
  }

  # ---- case 17: cross-package overwrite removes known old-package residue ------------
  $resDir = Join-Path $Root "residue-install"
  New-Item -ItemType Directory -Path "$resDir/backend/model", "$resDir/backend/openvino", "$resDir/frontend" -Force | Out-Null
  Copy-Item -LiteralPath $DllPath -Destination "$resDir/frontend/LlmIme.dll"
  "old-model" | Set-Content -LiteralPath "$resDir/backend/model/OldOnly.gguf" -Encoding ASCII
  "npu" | Set-Content -LiteralPath "$resDir/backend/openvino/openvino_intel_npu_plugin.dll" -Encoding ASCII
  "dbg" | Set-Content -LiteralPath "$resDir/backend/openvino/tbb_debug.dll" -Encoding ASCII
  & (Join-Path $pkg "install.ps1") -Execute -NonInteractive -SkipPrecompile -LockedFileAction KillProcesses -InstallDir $resDir
  Assert-True (-not (Test-Path -LiteralPath "$resDir/backend/model/OldOnly.gguf")) "case17 old model must be removed"
  Assert-True (-not (Test-Path -LiteralPath "$resDir/backend/openvino/openvino_intel_npu_plugin.dll")) "case17 NPU dll must be removed"
  Assert-True (-not (Test-Path -LiteralPath "$resDir/backend/openvino/tbb_debug.dll")) "case17 TBB debug dll must be removed"
  Assert-True (Test-Path -LiteralPath "$resDir/backend/model/TestModel.gguf") "case17 new model set must be present"
  Assert-Hash "$resDir/frontend/LlmIme.dll" $v2Hash "case17 new DLL in place"

  Write-Host "==CASE "
  # ---- case 18: install and uninstall execute by default (no -Execute) ---------------
  $pkgDflt = New-FakePackage "default"
  $dfltDir = Join-Path $Root "default-install"
  & (Join-Path $pkgDflt "install.ps1") -DryRun -NonInteractive -SkipPrecompile -InstallDir $dfltDir
  Assert-True ($LASTEXITCODE -eq 0) "case18 install -DryRun exit $LASTEXITCODE"
  Assert-True (-not (Test-Path -LiteralPath $dfltDir)) "case18 install -DryRun must not create the install dir"
  & (Join-Path $pkgDflt "install.ps1") -NonInteractive -SkipPrecompile -InstallDir $dfltDir
  Assert-True (Test-Path -LiteralPath (Join-Path $dfltDir "install-state.json")) "case18 default install must execute without -Execute"
  Assert-True ((Read-State $dfltDir).scope -eq "CurrentUser") "case18 default install scope"
  & (Join-Path $pkgDflt "uninstall.ps1") -DryRun -NonInteractive -InstallDir $dfltDir
  Assert-True ($LASTEXITCODE -eq 0) "case18 uninstall -DryRun exit $LASTEXITCODE"
  Assert-True (Test-Path -LiteralPath $dfltDir) "case18 uninstall -DryRun must keep the install dir"
  & (Join-Path $pkgDflt "uninstall.ps1") -NonInteractive -LockedFileAction KillProcesses -InstallDir $dfltDir
  Assert-True (-not (Test-Path -LiteralPath $dfltDir)) "case18 default uninstall must execute without -Execute"

  Write-Host "==CASE "
  # ---- case 19: AllUsers uninstall self-elevation (scope from install-state.json) -----
  $auDir = Join-Path $Root "au-state-install"
  New-Item -ItemType Directory -Path $auDir -Force | Out-Null
  @{ version = 1; scope = "AllUsers"; installDir = $auDir } | ConvertTo-Json |
    Set-Content -LiteralPath (Join-Path $auDir "install-state.json") -Encoding ASCII
  $global:ElevationCalls = @()
  & (Join-Path $pkg "uninstall.ps1") -Execute -NonInteractive -InstallDir $auDir
  Assert-True ($LASTEXITCODE -eq 42) "case19 uninstall must exit with the child exit code ($LASTEXITCODE)"
  Assert-True ($global:ElevationCalls.Count -eq 1) "case19 elevation must be invoked exactly once"
  $call19 = $global:ElevationCalls[0]
  Assert-True ($call19.ScriptPath -like "*uninstall.ps1") "case19 elevation must re-launch uninstall.ps1: $($call19.ScriptPath)"
  $childArgs19 = $call19.ScriptArguments -join " "
  Assert-True ($childArgs19 -match "-Scope AllUsers") "case19 child must pin -Scope AllUsers: $childArgs19"
  Assert-True ($childArgs19 -match [regex]::Escape($auDir)) "case19 child must carry the install dir: $childArgs19"
  Assert-True ($childArgs19 -match "-NonInteractive") "case19 child must carry -NonInteractive: $childArgs19"
  Assert-True (Test-Path -LiteralPath (Join-Path $auDir "install-state.json")) `
    "case19 the state dir must survive the elevation decision"
  & (Join-Path $pkg "uninstall.ps1") -Execute -NonInteractive -InstallDir $auDir -Scope AllUsers -RemoveUserData
  Assert-True ($LASTEXITCODE -eq 42) "case19b exit $LASTEXITCODE"
  $childArgs19b = $global:ElevationCalls[-1].ScriptArguments -join " "
  Assert-True ($childArgs19b -match "-Scope AllUsers") "case19b explicit -Scope AllUsers must be pinned: $childArgs19b"
  Assert-True ($childArgs19b -match "-RemoveUserData") "case19b child must carry -RemoveUserData: $childArgs19b"

  Write-Host "LLM IME installer user-scope / locked-file regression passed"
} finally {
  foreach ($child in $Children) {
    try { Stop-Process -Id $child.Id -Force -ErrorAction SilentlyContinue } catch { }
  }
  $env:LOCALAPPDATA = $PreviousLocalAppData
  $env:ProgramFiles = $PreviousProgramFiles
  $env:LLM_IME_DATA_DIR = $PreviousDataDir
  if (Test-Path -LiteralPath $RegTestRoot) { Remove-Item -LiteralPath $RegTestRoot -Recurse -Force }
  if (Test-Path -LiteralPath $Root) { Remove-Item -LiteralPath $Root -Recurse -Force -ErrorAction SilentlyContinue }
}
