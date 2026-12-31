[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)][string]$DllPath,
  [Parameter(Mandatory = $true)][string]$WorkDir
)

# M25 evidence: what actually works without elevation (medium integrity level).
# 1) regsvr32 /s and /u /s on a real LlmIme.dll copy: exit codes and where the CLSID
#    registration lands (HKCU Software\Classes direct vs VirtualStore vs HKLM).
# 2) InstallLayoutOrTip profile enable/disable without elevation.
# 3) Unelevated removal of a pre-existing HKLM-side CLSID (the 0.9.0 live registration)
#    via regsvr32 /u: succeeds or degrades to ACCESS_DENIED (reported, not hidden).
# Live state is snapshotted and restored (CLSID reg export/import + language-list tips).
# Not part of CTest: it touches the real HKCR and the user's keyboard profile.

$ErrorActionPreference = "Stop"
$TestsDir = $PSScriptRoot
$Repo = Split-Path (Split-Path (Split-Path $TestsDir -Parent) -Parent) -Parent
. (Join-Path $Repo "apps/ime/scripts/installation.ps1")
$Root = [IO.Path]::GetFullPath($WorkDir)
if (-not (Test-Path -LiteralPath $Root)) { New-Item -ItemType Directory -Path $Root -Force | Out-Null }
$clsid = "{EDF887C0-5E00-44DE-842D-EEC05C523EFF}"
$comPath = "Registry::HKEY_CLASSES_ROOT\CLSID\$clsid"
$hkcuClasses = "Registry::HKEY_CURRENT_USER\Software\Classes\CLSID\$clsid"
$virtualStore = "Registry::HKEY_CURRENT_USER\Software\Classes\VirtualStore\Software\Classes\CLSID\$clsid"
$hklmClasses = "Registry::HKEY_LOCAL_MACHINE\Software\Classes\CLSID\$clsid"
$backupReg = Join-Path $Root "clsid-backup.reg"
$testDll = Join-Path $Root "evidence-LlmIme.dll"
Copy-Item -LiteralPath $DllPath -Destination $testDll -Force

$elevated = Test-LlmImeAdministrator
$hadCom = Test-Path -LiteralPath $comPath -PathType Container
$liveServer = $null
if ($hadCom) {
  $liveServer = (Get-ItemProperty -LiteralPath "$comPath\InprocServer32" -ErrorAction SilentlyContinue).'(default)'
  & "$env:SystemRoot/System32/reg.exe" export "HKCR\CLSID\$clsid" $backupReg /y | Out-Null
}
$tipsBefore = @(Get-WinUserLanguageList | ForEach-Object { $_.InputMethodTips })
$tipWasEnabled = $tipsBefore -contains $script:LlmImeProfileTip

# ---- 1) register / unregister the evidence copy ------------------------------------
$reg = Start-Process -FilePath "$env:SystemRoot/System32/regsvr32.exe" `
  -ArgumentList "/s", "`"$testDll`"" -Wait -PassThru
$landedHkcu = Test-Path -LiteralPath $hkcuClasses -PathType Container
$landedVirtual = Test-Path -LiteralPath $virtualStore -PathType Container
$landedHklm = Test-Path -LiteralPath $hklmClasses -PathType Container
$mergedVisible = Test-Path -LiteralPath $comPath -PathType Container
$serverAfterReg = (Get-ItemProperty -LiteralPath "$comPath\InprocServer32" -ErrorAction SilentlyContinue).'(default)'
$unreg = Start-Process -FilePath "$env:SystemRoot/System32/regsvr32.exe" `
  -ArgumentList "/s", "/u", "`"$testDll`"" -Wait -PassThru
$comAfterUnreg = Test-Path -LiteralPath $comPath -PathType Container

# ---- 3) HKLM-side live CLSID removal from a medium-IL shell --------------------------
$hklmRemoval = "n/a"
if ($hadCom -and -not $landedHkcu -and -not $landedVirtual) {
  # The live registration lives in HKLM; try deleting only that side unelevated.
  $del = & "$env:SystemRoot/System32/reg.exe" delete "HKLM\Software\Classes\CLSID\$clsid" /f 2>&1
  $hklmRemoval = "exit=$LASTEXITCODE $($del -join ' ')"
}

# ---- 4) fresh-user phase: no HKLM/HKCU CLSID entry at all -----------------------------
# This is the state a brand-new user account has; it decides whether unelevated regsvr32
# can register per-user at all, and where the entry lands.
$hadHklm = Test-Path -LiteralPath $hklmClasses -PathType Container
$hadHkcuCopy = Test-Path -LiteralPath $hkcuClasses -PathType Container
$hadVirtualCopy = Test-Path -LiteralPath $virtualStore -PathType Container
if ($hadHklm) { & "$env:SystemRoot/System32/reg.exe" delete "HKLM\Software\Classes\CLSID\$clsid" /f | Out-Null }
$freshReg = Start-Process -FilePath "$env:SystemRoot/System32/regsvr32.exe" `
  -ArgumentList "/s", "`"$testDll`"" -Wait -PassThru
$freshLandedHkcu = Test-Path -LiteralPath $hkcuClasses -PathType Container
$freshLandedVirtual = Test-Path -LiteralPath $virtualStore -PathType Container
$freshLandedHklm = Test-Path -LiteralPath $hklmClasses -PathType Container
$freshMerged = (Get-ItemProperty -LiteralPath "$comPath\InprocServer32" -ErrorAction SilentlyContinue).'(default)'
$freshUnreg = Start-Process -FilePath "$env:SystemRoot/System32/regsvr32.exe" `
  -ArgumentList "/s", "/u", "`"$testDll`"" -Wait -PassThru
$freshGoneAfterUnreg = -not (Test-Path -LiteralPath $comPath -PathType Container)

# ---- 5) fresh CLSID placement: create an unseen CLSID under HKCR from medium IL -------
$dummy = "{11111111-2222-3333-4444-555555555555}"
$dummyCreate = "created"
try {
  New-Item -Path "Registry::HKEY_CLASSES_ROOT\CLSID\$dummy" -Force | Out-Null
} catch {
  $dummyCreate = "denied: $($_.Exception.Message)"
}
$dummyHkcu = Test-Path -LiteralPath "Registry::HKEY_CURRENT_USER\Software\Classes\CLSID\$dummy" -PathType Container
$dummyVirtual = Test-Path -LiteralPath "Registry::HKEY_CURRENT_USER\Software\Classes\VirtualStore\Software\Classes\CLSID\$dummy" -PathType Container
$dummyHklm = Test-Path -LiteralPath "Registry::HKEY_LOCAL_MACHINE\Software\Classes\CLSID\$dummy" -PathType Container
foreach ($p in @("Registry::HKEY_CURRENT_USER\Software\Classes\CLSID\$dummy",
    "Registry::HKEY_CURRENT_USER\Software\Classes\VirtualStore\Software\Classes\CLSID\$dummy",
    "Registry::HKEY_LOCAL_MACHINE\Software\Classes\CLSID\$dummy")) {
  if (Test-Path -LiteralPath $p -PathType Container) { Remove-Item -LiteralPath $p -Recurse -Force }
}

# ---- restore live registration + profile state ---------------------------------------
if ($liveServer -and (Test-Path -LiteralPath $liveServer -PathType Leaf)) {
  $restore = Start-Process -FilePath "$env:SystemRoot/System32/regsvr32.exe" `
    -ArgumentList "/s", "`"$liveServer`"" -Wait -PassThru
}
if ($hadCom -and (Test-Path -LiteralPath $backupReg -PathType Leaf)) {
  & "$env:SystemRoot/System32/reg.exe" import $backupReg | Out-Null
}
$profileEnable = Set-LlmImeProfileEnabled $true
$profileEnabledNow = Test-LlmImeProfileEnabled
$profileDisable = Set-LlmImeProfileEnabled $false
$profileDisabledNow = Test-LlmImeProfileEnabled
if ($tipWasEnabled) { [void](Set-LlmImeProfileEnabled $true) }

$result = [ordered]@{
  elevated               = $elevated
  hadComBefore           = $hadCom
  liveServer             = $liveServer
  regsvr32RegisterExit   = $reg.ExitCode
  landedHkcuClasses      = $landedHkcu
  landedVirtualStore     = $landedVirtual
  landedHklmClasses      = $landedHklm
  mergedHkcrVisible      = $mergedVisible
  serverAfterReg         = $serverAfterReg
  regsvr32UnregisterExit = $unreg.ExitCode
  comVisibleAfterUnreg   = $comAfterUnreg
  hklmSideRemoval        = $hklmRemoval
  freshRegsvr32Exit      = $freshReg.ExitCode
  freshLandedHkcuClasses = $freshLandedHkcu
  freshLandedVirtualStore = $freshLandedVirtual
  freshLandedHklmClasses = $freshLandedHklm
  freshMergedServer      = $freshMerged
  freshUnregisterExit    = $freshUnreg.ExitCode
  freshGoneAfterUnreg    = $freshGoneAfterUnreg
  dummyClsidHkcu         = $dummyHkcu
  dummyClsidVirtualStore = $dummyVirtual
  dummyClsidHklm         = $dummyHklm
  dummyClsidCreate       = $dummyCreate
  profileEnableResult    = $profileEnable
  profileEnabledNow      = $profileEnabledNow
  profileDisableResult   = $profileDisable
  profileDisabledNow     = $profileDisabledNow
  tipWasEnabled          = $tipWasEnabled
}
$result | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $Root "user-scope-evidence.json") -Encoding UTF8
$result | ConvertTo-Json | Write-Host