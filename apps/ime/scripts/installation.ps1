$script:LlmImeClsid = "{EDF887C0-5E00-44DE-842D-EEC05C523EFF}"
$script:LlmImeProfileTip = "0804:{EDF887C0-5E00-44DE-842D-EEC05C523EFF}{98E6B856-F293-4385-B119-276A03F48C07}"
if (-not $script:LlmImeComRegistryPath) {
  if ($global:LlmImeComRegistryPath) {
    $script:LlmImeComRegistryPath = $global:LlmImeComRegistryPath
  } else {
    $script:LlmImeComRegistryPath = "Registry::HKEY_CLASSES_ROOT\CLSID\$script:LlmImeClsid"
  }
}

if (-not (Get-Command Assert-LlmImeAdministrator -ErrorAction SilentlyContinue)) {
  function Assert-LlmImeAdministrator([string]$Operation) {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
      throw "$Operation requires an elevated terminal"
    }
  }
}

function Initialize-LlmImeNativeInput {
  if (-not ("LlmImeNativeInput" -as [type])) {
    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class LlmImeNativeInput {
  [DllImport("input.dll", CharSet = CharSet.Unicode)]
  public static extern bool InstallLayoutOrTip(string profile, uint flags);
}
"@
  }
}

if (-not (Get-Command Set-LlmImeProfileEnabled -ErrorAction SilentlyContinue)) {
  function Set-LlmImeProfileEnabled([bool]$Enabled) {
    Initialize-LlmImeNativeInput
    $flags = if ($Enabled) { 0 } else { 1 }
    return [LlmImeNativeInput]::InstallLayoutOrTip($script:LlmImeProfileTip, $flags)
  }
}

if (-not (Get-Command Test-LlmImeProfileEnabled -ErrorAction SilentlyContinue)) {
  function Test-LlmImeProfileEnabled {
    $tips = @(Get-WinUserLanguageList | ForEach-Object { $_.InputMethodTips })
    return $tips -contains $script:LlmImeProfileTip
  }
}

if (-not (Get-Command Invoke-LlmImeComRegistration -ErrorAction SilentlyContinue)) {
  function Invoke-LlmImeComRegistration([string]$Dll, [bool]$Register) {
    $arguments = "/s"
    if (-not $Register) { $arguments += " /u" }
    $arguments += " `"$Dll`""
    $process = Start-Process -FilePath "$env:SystemRoot\System32\regsvr32.exe" -ArgumentList $arguments -Wait -PassThru
    $exitCode = $process.ExitCode
    if ($exitCode -ne 0) {
      $operation = if ($Register) { "regsvr32" } else { "regsvr32 /u" }
      # Defense for older DLLs: DllRegisterServer now falls back to HKCU\Software\Classes
      # itself and completes the full TSF registration, so a current DLL returns 0 here.
      # If an older DLL still reports exit 5 on an existing HKLM-side CLSID, write the
      # per-user shadow so COM resolves; any other nonzero exit fails loudly.
      if ($exitCode -eq 5 -and -not (Test-LlmImeAdministrator)) {
        $shadow = "Registry::HKEY_CURRENT_USER\Software\Classes\CLSID\$script:LlmImeClsid"
        if ($Register) {
          New-Item -Path (Join-Path $shadow "InprocServer32") -Force | Out-Null
          New-ItemProperty -Path $shadow -Name "(default)" -Value "LLM IME Text Service" -PropertyType String -Force | Out-Null
          New-ItemProperty -Path (Join-Path $shadow "InprocServer32") -Name "(default)" -Value $Dll -PropertyType String -Force | Out-Null
          New-ItemProperty -Path (Join-Path $shadow "InprocServer32") -Name "ThreadingModel" -Value "Apartment" -PropertyType String -Force | Out-Null
        } elseif (Test-Path -LiteralPath $shadow -PathType Container) {
          Remove-Item -LiteralPath $shadow -Recurse -Force
        }
        Write-Warning "$operation failed: $exitCode (HKLM-side CLSID); wrote the per-user CLSID shadow instead."
        return
      }
      throw "$operation failed: $exitCode"
    }
  }
}

function ConvertTo-RegExePath([string]$Path) {
  if ($Path.StartsWith("Registry::HKEY_CLASSES_ROOT\")) {
    return $Path -replace '^Registry::HKEY_CLASSES_ROOT\\', 'HKCR\'
  }
  if ($Path.StartsWith("Registry::HKEY_CURRENT_USER\")) {
    return $Path -replace '^Registry::HKEY_CURRENT_USER\\', 'HKCU\'
  }
  if ($Path.StartsWith("Registry::HKEY_LOCAL_MACHINE\")) {
    return $Path -replace '^Registry::HKEY_LOCAL_MACHINE\\', 'HKLM\'
  }
  throw "Unsupported registry path: $Path"
}

function Get-LlmImeFileHash([string]$Path) {
  if (Get-Command Get-FileHash -ErrorAction SilentlyContinue) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
  }
  $stream = [IO.File]::OpenRead($Path)
  try {
    $sha = [Security.Cryptography.SHA256]::Create()
    $bytes = $sha.ComputeHash($stream)
    return ([BitConverter]::ToString($bytes)).Replace("-", "").ToLowerInvariant()
  } finally {
    $stream.Dispose()
  }
}

function New-LlmImeBackup([string]$TargetDir, [string]$Target) {
  $backup = Join-Path $TargetDir ".backup"
  $manifestPath = Join-Path $backup "manifest.json"
  $previousDll = Join-Path $backup "LlmIme.previous.dll"
  $previousCom = Join-Path $backup "com.previous.reg"

  New-Item -ItemType Directory -Path $backup -Force | Out-Null
  $dllExists = Test-Path -LiteralPath $Target -PathType Leaf
  $comExists = Test-Path -LiteralPath $script:LlmImeComRegistryPath -PathType Container
  if ($dllExists) {
    $description = (Get-Item -LiteralPath $Target).VersionInfo.FileDescription
    if ($description -ne "LLM IME TSF Text Service") {
      throw "Refusing to overwrite an unrecognized file: $Target"
    }
    Copy-Item -LiteralPath $Target -Destination $previousDll -Force
  } elseif (Test-Path -LiteralPath $previousDll -PathType Leaf) {
    Remove-Item -LiteralPath $previousDll -Force
  }
  if ($comExists) {
    $description = (Get-ItemProperty -LiteralPath $script:LlmImeComRegistryPath)."(default)"
    if ($description -ne "LLM IME Text Service") {
      throw "Refusing to replace an unrecognized COM registration: $script:LlmImeClsid"
    }
    & "$env:SystemRoot/System32/reg.exe" export (ConvertTo-RegExePath $script:LlmImeComRegistryPath) $previousCom /y | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "COM registry backup failed: $LASTEXITCODE" }
  } elseif (Test-Path -LiteralPath $previousCom -PathType Leaf) {
    Remove-Item -LiteralPath $previousCom -Force
  }

  $previousVersion = if ($dllExists) {
    (Get-Item -LiteralPath $Target).VersionInfo.FileVersion
  } else { "" }
  $manifest = [ordered]@{
    version = 1
    previousDll = $dllExists
    previousCom = $comExists
    previousVersion = $previousVersion
    createdAtUtc = [DateTime]::UtcNow.ToString("o")
    profileWasEnabled = [bool](Test-LlmImeProfileEnabled)
  }
  $manifest | ConvertTo-Json | Set-Content -LiteralPath $manifestPath -Encoding ASCII
  return $backup
}

function Restore-LlmImeInstallation([string]$Target, [string]$Backup, [bool]$ProfileTouched) {
  $manifest = Get-Content -LiteralPath (Join-Path $Backup "manifest.json") -Raw | ConvertFrom-Json
  if ($ProfileTouched -and -not $manifest.profileWasEnabled) {
    [void](Set-LlmImeProfileEnabled $false)
  }
  if (Test-Path -LiteralPath $Target -PathType Leaf) {
    try { Invoke-LlmImeComRegistration $Target $false } catch { Write-Warning $_ }
  }

  if ($manifest.previousCom) {
    & "$env:SystemRoot/System32/reg.exe" import (Join-Path $Backup "com.previous.reg") | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "COM registry restore failed: $LASTEXITCODE" }
  } elseif (Test-Path -LiteralPath $script:LlmImeComRegistryPath -PathType Container) {
    throw "New COM registration could not be removed during rollback"
  }
  if ($manifest.previousDll) {
    Copy-Item -LiteralPath (Join-Path $Backup "LlmIme.previous.dll") -Destination $Target -Force
  } elseif (Test-Path -LiteralPath $Target -PathType Leaf) {
    Remove-Item -LiteralPath $Target -Force
  }
  if ($manifest.profileWasEnabled) {
    if (-not (Set-LlmImeProfileEnabled $true)) { throw "Previous keyboard profile could not be restored" }
  }
}

if (-not (Get-Command Test-LlmImeRegistration -ErrorAction SilentlyContinue)) {
  function Test-LlmImeRegistration([string]$Target) {
    if (-not (Test-Path -LiteralPath $script:LlmImeComRegistryPath -PathType Container)) {
      throw "COM CLSID registration is missing"
    }
    $serverPath = Join-Path $script:LlmImeComRegistryPath "InprocServer32"
    $server = Get-ItemProperty -LiteralPath $serverPath
    if ($server."(default)" -ne $Target -or $server.ThreadingModel -ne "Apartment") {
      throw "COM InprocServer32 values are incorrect"
    }
    if (-not (Test-LlmImeProfileEnabled)) {
      throw "The zh-CN keyboard profile is not enabled for the current user"
    }
  }
}

function Initialize-LlmImeRestartManager {
  if (-not ("LlmImeRestartManager" -as [type])) {
    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;

[StructLayout(LayoutKind.Sequential)]
public struct LlmImeRmUniqueProcess {
  public int dwProcessId;
  public System.Runtime.InteropServices.ComTypes.FILETIME ProcessStartTime;
}

[StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
public struct LlmImeRmProcessInfo {
  public LlmImeRmUniqueProcess Process;
  [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string strAppName;
  [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 64)] public string strServiceShortName;
  public int ApplicationType;
  public uint AppStatus;
  public uint TSSessionId;
  [MarshalAs(UnmanagedType.Bool)] public bool bRestartable;
}

public static class LlmImeRestartManager {
  [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)]
  public static extern int RmStartSession(out uint pSessionHandle, int dwSessionFlags, string strSessionKey);
  [DllImport("rstrtmgr.dll")]
  public static extern int RmEndSession(uint pSessionHandle);
  [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)]
  public static extern int RmRegisterResources(uint pSessionHandle, uint nFiles, string[] rgsFilenames, uint nApplications, LlmImeRmUniqueProcess[] rgApplications, uint nServices, string[] rgsServiceNames);
  [DllImport("rstrtmgr.dll")]
  public static extern int RmGetList(uint dwSessionHandle, out uint pnProcInfoNeeded, ref uint pnProcInfo, [In, Out] LlmImeRmProcessInfo[] rgAffectedApps, ref uint lpdwRebootReasons);
  [DllImport("rstrtmgr.dll")]
  public static extern int RmShutdown(uint dwSessionHandle, uint lActionFlags, IntPtr fnStatus);
  [DllImport("rstrtmgr.dll")]
  public static extern int RmRestart(uint dwSessionHandle, uint dwRestartFlags, IntPtr fnStatus);
}
"@
  }
}

function Restart-LlmImeDllHolders([string]$Dll) {
  # Preferred path: the holders were gracefully shut down before the file copy and
  # this is the matching post-copy restart on the SAME Restart Manager session.
  if ($script:LlmImePendingRmSession -ne 0u) {
    Initialize-LlmImeRestartManager
    $session = $script:LlmImePendingRmSession
    $script:LlmImePendingRmSession = 0u
    try {
      $restart = [LlmImeRestartManager]::RmRestart($session, 0, [IntPtr]::Zero)
      if ($restart -ne 0) {
        Write-Warning ("Restart Manager restart failed: {0}" -f $restart)
      } else {
        Write-Host "Restart Manager restarted the holders; they now load the DLL on disk."
      }
    } finally {
      [LlmImeRestartManager]::RmEndSession($session) | Out-Null
    }
    if ($script:LlmImeRestartExplorer -and -not (Get-Process -Name explorer -ErrorAction SilentlyContinue)) {
      Write-Host "Restarting Windows Explorer so it loads the new LlmIme.dll."
      Start-Process -FilePath (Join-Path $env:SystemRoot "explorer.exe")
      $script:LlmImeRestartExplorer = $false
    }
    return
  }
  # Fallback for external callers (register.ps1 -RestartHolders): close exactly the
  # processes that map LlmIme.dll and relaunch them in one fresh RM session. Unrelated
  # applications are never touched because only this DLL is registered.
  if (-not $Dll -or -not (Test-Path -LiteralPath $Dll -PathType Leaf)) {
    Write-Host "DLL holder restart skipped (LlmIme.dll not found)."
    return
  }
  Initialize-LlmImeRestartManager
  $session = 0u
  $hr = [LlmImeRestartManager]::RmStartSession([ref]$session, 0, [Guid]::NewGuid().ToString("N"))
  if ($hr -ne 0) { Write-Warning "Restart Manager session failed: $hr"; return }
  try {
    $hr = [LlmImeRestartManager]::RmRegisterResources($session, 1, @($Dll), 0, $null, 0, $null)
    if ($hr -ne 0) { Write-Warning "Restart Manager register failed: $hr"; return }
    $needed = 0u; $count = 0u; $reasons = 0u
    $hr = [LlmImeRestartManager]::RmGetList($session, [ref]$needed, [ref]$count, $null, [ref]$reasons)
    if ($hr -ne 234 -or $needed -eq 0) {
      if ($hr -eq 0) { Write-Host "No process is holding $Dll right now." }
      else { Write-Warning "Restart Manager list failed: $hr" }
      return
    }
    $arr = New-Object LlmImeRmProcessInfo[] ([int]$needed)
    $count = $needed
    $hr = [LlmImeRestartManager]::RmGetList($session, [ref]$needed, [ref]$count, $arr, [ref]$reasons)
    if ($hr -ne 0) { Write-Warning "Restart Manager list failed: $hr"; return }
    $names = @()
    for ($i = 0; $i -lt $count; $i++) {
      $name = ""
      try { $name = (Get-Process -Id $arr[$i].Process.dwProcessId -ErrorAction Stop).ProcessName } catch { }
      $names += ("pid={0} {1}" -f $arr[$i].Process.dwProcessId, $name)
    }
    Write-Host ("Restarting {0} process(es) holding {1}: {2}" -f $count, $Dll, ($names -join ", "))
    $shutdown = [LlmImeRestartManager]::RmShutdown($session, 0, [IntPtr]::Zero)
    $restart = [LlmImeRestartManager]::RmRestart($session, 0, [IntPtr]::Zero)
    if ($shutdown -ne 0) {
      Write-Warning ("Restart Manager shutdown failed: {0}" -f $shutdown)
      $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
      if (-not $isAdmin) {
        Write-Warning "Rerun from an elevated terminal if a holder runs elevated."
      }
    }
    if ($restart -ne 0) {
      Write-Warning ("Restart Manager restart failed: {0}" -f $restart)
    } elseif ($shutdown -eq 0) {
      Write-Host "Holder processes restarted; they now load the DLL on disk."
    }
  } finally {
    [LlmImeRestartManager]::RmEndSession($session) | Out-Null
  }
}


function Get-LlmImeDataDir {
  if ($env:LLM_IME_DATA_DIR) { return [IO.Path]::GetFullPath($env:LLM_IME_DATA_DIR) }
  $sessionId = (Get-Process -Id $PID).SessionId
  return Join-Path $env:LOCALAPPDATA "llm-ime/sessions/$sessionId"
}

function Get-LlmImeBackendLaunchConfigPath {
  return Join-Path (Get-LlmImeDataDir) "runtime/backend-launch.txt"
}

function Write-LlmImeBackendLaunchConfig([string]$RepoRoot) {
  $script = Join-Path $RepoRoot "scripts/start-backend-hidden.vbs"
  if (-not (Test-Path -LiteralPath $script -PathType Leaf)) {
    throw "Backend launcher script not found: $script"
  }
  $path = Get-LlmImeBackendLaunchConfigPath
  if (Test-Path -LiteralPath $path -PathType Leaf) {
    $lines = @(Get-Content -LiteralPath $path -TotalCount 3)
    if ($lines.Count -lt 3 -or $lines[2] -ne "# llm-ime-installer") {
      Write-Host "Keeping existing backend launch config: $path"
      return
    }
  }
  $runtime = Split-Path $path -Parent
  New-Item -ItemType Directory -Path $runtime -Force | Out-Null
  $dataDir = Get-LlmImeDataDir
  New-Item -ItemType Directory -Path $dataDir -Force | Out-Null
  $sessionId = (Get-Process -Id $PID).SessionId
  $legacySettings = Join-Path $env:LOCALAPPDATA "llm-ime/settings.json"
  $sessionSettings = Join-Path $dataDir "settings.json"
  if ((-not (Test-Path -LiteralPath $sessionSettings -PathType Leaf)) -and
      (Test-Path -LiteralPath $legacySettings -PathType Leaf)) {
    Copy-Item -LiteralPath $legacySettings -Destination $sessionSettings
  }
  @($script, $RepoRoot, "# llm-ime-installer", $dataDir, "\\.\pipe\llm_ime_s$sessionId") |
    Set-Content -LiteralPath $path -Encoding UTF8
}

function Remove-LlmImeBackendLaunchConfig {
  $path = Get-LlmImeBackendLaunchConfigPath
  if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return }
  $lines = @(Get-Content -LiteralPath $path -TotalCount 3)
  if ($lines.Count -ge 3 -and $lines[2] -eq "# llm-ime-installer") {
    Remove-Item -LiteralPath $path -Force
  } else {
    Write-Host "Keeping user-owned backend launch config: $path"
  }
}

# ---- M25: installer user scope, locked files, post-reboot cleanup -------------------

# PowerShell port of the C++ GetServerDiscoveryPath (apps/ime/src/runtime_paths.cpp):
# the backend publishes <data dir>/runtime/server.json (url/host/port/pid/instanceId).
function Get-LlmImeServerDiscoveryPath {
  return (Join-Path (Get-LlmImeDataDir) "runtime/server.json")
}

function Get-LlmImeDefaultInstallDir([string]$Scope) {
  if ($Scope -eq "AllUsers") { return (Join-Path $env:ProgramFiles "llm-ime") }
  return (Join-Path $env:LOCALAPPDATA "Programs/llm-ime")
}

function Test-LlmImeAdministrator {
  $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
  $principal = [Security.Principal.WindowsPrincipal]::new($identity)
  return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

# Explicit -Scope wins; interactive shells get the me/all-users choice; everything
# else (redirected stdin, -NonInteractive) defaults to CurrentUser without prompting.
function Resolve-LlmImeInstallScope([string]$Scope, [switch]$NonInteractive, [string]$Purpose) {
  if ($Scope) { return $Scope }
  if ($NonInteractive -or -not [Environment]::UserInteractive -or [Console]::IsInputRedirected) {
    return "CurrentUser"
  }
  if ($Purpose) { Write-Host $Purpose }
  Write-Host ("  [1] Current user (default, no admin): {0}" -f (Get-LlmImeDefaultInstallDir "CurrentUser"))
  Write-Host ("  [2] All users (admin required):      {0}" -f (Get-LlmImeDefaultInstallDir "AllUsers"))
  $answer = Read-Host "Install for [1] current user / [2] all users (default 1)"
  if ([string]::IsNullOrWhiteSpace($answer)) { return "CurrentUser" }
  if ($answer.Trim() -eq "2" -or $answer.Trim().ToLowerInvariant() -eq "all") { return "AllUsers" }
  return "CurrentUser"
}

# M30: an AllUsers install/uninstall from a non-elevated terminal re-launches the caller
# elevated (UAC). The child runs the same script with the caller's effective arguments,
# its window stays open until Enter so the result remains visible, and the caller exits
# with the child's exit code. Guarded so regression tests can shadow it and assert the
# elevation decision and argument building without triggering UAC or a live install.
if (-not (Get-Command Start-LlmImeInstallerElevation -ErrorAction SilentlyContinue)) {
  function Start-LlmImeInstallerElevation {
    param(
      [Parameter(Mandatory)][string]$ScriptPath,
      [Parameter(Mandatory)][string[]]$ScriptArguments
    )
    $psExe = Get-LlmImePowerShellPath
    # Parameter names/switches (-Scope, -NonInteractive) and plain values must stay bare:
    # a quoted '-Scope' is a string constant, not a parameter token, so the child would
    # bind it positionally and fail. Only arguments containing whitespace, quotes or
    # other PowerShell metacharacters are single-quoted (inner ' doubled); -EncodedCommand
    # still carries the whole script as UTF-16LE base64 so CreateProcess cannot expand $
    # or backticks in the command line.
    $quotedArgs = (@($ScriptArguments | ForEach-Object {
          $arg = "$_"
          # \z, not $: .NET's $ also matches before a trailing \n, which would let a
          # newline-bearing value through bare and truncate the child command line.
          if ($arg -eq "" -or $arg -notmatch '^[A-Za-z0-9_.:/\\+-]+\z') {
            "'" + ($arg -replace "'", "''") + "'"
          } else {
            $arg
          }
        }) -join " ")
    $quotedPath = "'" + ($ScriptPath -replace "'", "''") + "'"
    # -NonInteractive children must never wait at Read-Host.
    $pause = if ($ScriptArguments -contains "-NonInteractive") { "" } else { "Read-Host 'Press Enter to close'; " }
    $command = '$code = 1; try { & ' + $quotedPath + ' ' + $quotedArgs +
      '; $code = $LASTEXITCODE; if ($null -eq $code) { $code = 0 } } catch { Write-Host $_ }; ' +
      $pause + 'exit $code'
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($command))
    $arguments = "-NoProfile -ExecutionPolicy Bypass -EncodedCommand $encoded"
    $process = Start-Process -FilePath $psExe -Verb RunAs -ArgumentList $arguments -Wait -PassThru
    return $process.ExitCode
  }
}

function Get-LlmImeInstallStatePath([string]$InstallDir) {
  return (Join-Path $InstallDir "install-state.json")
}

function Read-LlmImeInstallState([string]$InstallDir) {
  $path = Get-LlmImeInstallStatePath $InstallDir
  if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return $null }
  try { return (Get-Content -LiteralPath $path -Raw | ConvertFrom-Json) } catch { return $null }
}

function Write-LlmImeInstallState([string]$InstallDir, [hashtable]$State) {
  $ordered = [ordered]@{ version = 1 }
  foreach ($key in $State.Keys) { $ordered[$key] = $State[$key] }
  $ordered.installedAtUtc = [DateTime]::UtcNow.ToString("o")
  $ordered | ConvertTo-Json | Set-Content -LiteralPath (Get-LlmImeInstallStatePath $InstallDir) -Encoding ASCII
}

function Get-LlmImeUninstallRegistryPath([bool]$AllUsers) {
  if ($global:LlmImeUninstallRegistryPath) { return $global:LlmImeUninstallRegistryPath }
  if ($AllUsers) {
    return "Registry::HKEY_LOCAL_MACHINE\Software\Microsoft\Windows\CurrentVersion\Uninstall\llm-ime"
  }
  return "Registry::HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Uninstall\llm-ime"
}

function Set-LlmImeUninstallEntry([string]$InstallDir, [string]$Scope) {
  $path = Get-LlmImeUninstallRegistryPath ($Scope -eq "AllUsers")
  $dll = Join-Path $InstallDir "frontend/LlmIme.dll"
  $version = ""
  if (Test-Path -LiteralPath $dll -PathType Leaf) {
    $version = (Get-Item -LiteralPath $dll).VersionInfo.FileVersion
  }
  $uninstall = '"{0}" -NoProfile -ExecutionPolicy Bypass -File "{1}\uninstall.ps1" -Execute -InstallDir "{1}"' -f (Get-LlmImePowerShellPath), $InstallDir
  if ($Scope -eq "AllUsers") { $uninstall += " -Scope AllUsers" }
  New-Item -Path $path -Force | Out-Null
  New-ItemProperty -Path $path -Name "(default)" -Value "LLM IME" -PropertyType String -Force | Out-Null
  New-ItemProperty -Path $path -Name "DisplayName" -Value "LLM IME" -PropertyType String -Force | Out-Null
  if ($version) {
    New-ItemProperty -Path $path -Name "DisplayVersion" -Value $version -PropertyType String -Force | Out-Null
  }
  New-ItemProperty -Path $path -Name "InstallLocation" -Value $InstallDir -PropertyType String -Force | Out-Null
  New-ItemProperty -Path $path -Name "UninstallString" -Value $uninstall -PropertyType String -Force | Out-Null
}

function Remove-LlmImeUninstallEntry([bool]$AllUsers) {
  $path = Get-LlmImeUninstallRegistryPath $AllUsers
  if (Test-Path -LiteralPath $path -PathType Container) {
    Remove-Item -LiteralPath $path -Recurse -Force
  }
}

function Get-LlmImePowerShellPath {
  $exe = (Get-Process -Id $PID).Path
  if (-not $exe) { $exe = Join-Path $PSHOME "pwsh.exe" }
  return $exe
}

function Get-LlmImeRunOnceRegistryPath([bool]$AllUsers) {
  if ($global:LlmImeRunOncePath) { return $global:LlmImeRunOncePath }
  if ($AllUsers) {
    return "Registry::HKEY_LOCAL_MACHINE\Software\Microsoft\Windows\CurrentVersion\RunOnce"
  }
  return "Registry::HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\RunOnce"
}

# RunOnce values are removed by Windows after a successful run; the cleanup script
# deletes the scheduled leftovers (and optionally the tree / user data) at sign-out
# or reboot, which is how locked images finally disappear without killing holders.
function Set-LlmImeRunOnceCleanup([string]$ScriptPath, [bool]$AllUsers) {
  $path = Get-LlmImeRunOnceRegistryPath $AllUsers
  New-Item -Path $path -Force | Out-Null
  $command = '"{0}" -NoProfile -ExecutionPolicy Bypass -File "{1}"' -f (Get-LlmImePowerShellPath), $ScriptPath
  New-ItemProperty -Path $path -Name "LLM IME post-reboot cleanup" -Value $command -PropertyType String -Force | Out-Null
}

function Get-LlmImeRunOnceCleanup([bool]$AllUsers) {
  $path = Get-LlmImeRunOnceRegistryPath $AllUsers
  if (-not (Test-Path -LiteralPath $path -PathType Container)) { return $null }
  $item = Get-ItemProperty -LiteralPath $path -Name "LLM IME post-reboot cleanup" -ErrorAction SilentlyContinue
  if ($item) { return $item."LLM IME post-reboot cleanup" }
  return $null
}

function Remove-LlmImeRunOnceCleanup([bool]$AllUsers) {
  $path = Get-LlmImeRunOnceRegistryPath $AllUsers
  if (-not (Test-Path -LiteralPath $path -PathType Container)) { return }
  Remove-ItemProperty -Path $path -Name "LLM IME post-reboot cleanup" -ErrorAction SilentlyContinue
}

function New-LlmImeCleanupScript([string[]]$LeftoverPaths, [string]$TreePath, [string]$DataPath) {
  $runtime = Join-Path (Get-LlmImeDataDir) "runtime"
  New-Item -ItemType Directory -Path $runtime -Force | Out-Null
  $script = Join-Path $runtime "llm-ime-cleanup.ps1"
  # Single-quoted string literals with doubled inner quotes: a path containing $ or
  # backticks is never expanded when the generated cleanup script runs.
  $esc = { param($s) "'" + ($s -replace "'", "''") + "'" }
  $quoted = @($LeftoverPaths | Where-Object { $_ } | ForEach-Object { & $esc $_ })
  $lines = @(
    '$ErrorActionPreference = "SilentlyContinue"',
    '$leftovers = @(' + ($quoted -join ",") + ')',
    'foreach ($p in $leftovers) { if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Recurse -Force } }'
  )
  if ($TreePath) {
    $lines += '$tree = ' + (& $esc $TreePath)
    $lines += 'if (Test-Path -LiteralPath $tree) { Remove-Item -LiteralPath $tree -Recurse -Force }'
  }
  if ($DataPath) {
    $lines += '$data = ' + (& $esc $DataPath)
    $lines += 'if (Test-Path -LiteralPath $data) { Remove-Item -LiteralPath $data -Recurse -Force }'
  }
  $lines += 'Remove-Item -LiteralPath $PSCommandPath -Force'
  # UTF-8 (not ASCII): profiles whose %LOCALAPPDATA% contains non-ASCII (CJK usernames)
  # must keep their paths intact; pwsh 7 reads BOM-less UTF-8 correctly.
  $lines | Set-Content -LiteralPath $script -Encoding UTF8
  return $script
}

# Restart Manager holders of the given files (real detection: open handles and loaded
# images). Returns @{ Pid; Name; AppName } objects; empty when nobody holds them.
function Get-LlmImeFileHolders([string[]]$Paths) {
  $existing = @($Paths | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) })
  if (-not $existing.Count) { return @() }
  Initialize-LlmImeRestartManager
  $session = 0u
  $hr = [LlmImeRestartManager]::RmStartSession([ref]$session, 0, [Guid]::NewGuid().ToString("N"))
  if ($hr -ne 0) { Write-Warning "Restart Manager session failed: $hr"; return @() }
  try {
    $hr = [LlmImeRestartManager]::RmRegisterResources($session, [uint32]$existing.Count, $existing, 0, $null, 0, $null)
    if ($hr -ne 0) { Write-Warning "Restart Manager register failed: $hr"; return @() }
    $needed = 0u; $count = 0u; $reasons = 0u
    $hr = [LlmImeRestartManager]::RmGetList($session, [ref]$needed, [ref]$count, $null, [ref]$reasons)
    if ($hr -eq 0 -or $needed -eq 0) { return @() }
    if ($hr -ne 234) { Write-Warning "Restart Manager list failed: $hr"; return @() }
    $arr = New-Object LlmImeRmProcessInfo[] ([int]$needed)
    $count = $needed
    $hr = [LlmImeRestartManager]::RmGetList($session, [ref]$needed, [ref]$count, $arr, [ref]$reasons)
    if ($hr -ne 0) { Write-Warning "Restart Manager list failed: $hr"; return @() }
    $result = @()
    for ($i = 0; $i -lt $count; $i++) {
      $name = ""
      try { $name = (Get-Process -Id $arr[$i].Process.dwProcessId -ErrorAction Stop).ProcessName } catch { }
      $result += [pscustomobject]@{
        Pid     = [int]$arr[$i].Process.dwProcessId
        Name    = $name
        AppName = [string]$arr[$i].strAppName
      }
    }
    return $result
  } finally {
    [LlmImeRestartManager]::RmEndSession($session) | Out-Null
  }
}

# Backend identity from the discovery file: pid + url, validated against a live
# llm_ime_backend image. $null when no backend of this install is running.
function Get-LlmImeBackendProcess {
  $discovery = Get-LlmImeServerDiscoveryPath
  if (-not (Test-Path -LiteralPath $discovery -PathType Leaf)) { return $null }
  $info = $null
  try { $info = Get-Content -LiteralPath $discovery -Raw | ConvertFrom-Json } catch { return $null }
  if (-not $info -or -not $info.pid) { return $null }
  $proc = Get-Process -Id ([int]$info.pid) -ErrorAction SilentlyContinue
  if (-not $proc -or $proc.ProcessName -ne "llm_ime_backend") { return $null }
  return [pscustomobject]@{
    Pid       = [int]$info.pid
    Url       = [string]$info.url
    Discovery = $discovery
  }
}

function Stop-LlmImeBackendProcess($Backend) {
  if (-not $Backend) { return }
  $graceful = $false
  if ($Backend.Url) {
    try {
      Invoke-RestMethod -Method Post -Uri "$($Backend.Url)/api/quit-for-update?spawn=0" -TimeoutSec 3 | Out-Null
      $graceful = $true
    } catch { }
  }
  if ($graceful) {
    $waited = 0
    while ($waited -lt 8000 -and (Get-Process -Id $Backend.Pid -ErrorAction SilentlyContinue)) {
      Start-Sleep -Milliseconds 250; $waited += 250
    }
  }
  if (Get-Process -Id $Backend.Pid -ErrorAction SilentlyContinue) {
    Stop-Process -Id $Backend.Pid -Force -ErrorAction SilentlyContinue
    Wait-Process -Id $Backend.Pid -Timeout 10 -ErrorAction SilentlyContinue
  }
  if (Test-Path -LiteralPath $Backend.Discovery) {
    try {
      $info = Get-Content -LiteralPath $Backend.Discovery -Raw | ConvertFrom-Json
      if ([int]$info.pid -eq $Backend.Pid) { Remove-Item -LiteralPath $Backend.Discovery -Force }
    } catch { }
  }
}

# System-critical holders and the desktop/TSF shell are never force-killed. Losing
# explorer/ctfmon/TextInputHost would close unsaved user work and break the input
# stack; their locked images are deferred to the post-reboot cleanup instead.
$script:LlmImeProtectedProcesses = @(
  "system", "registry", "smss", "csrss", "wininit", "services", "lsass", "winlogon", "svchost",
  "explorer", "dwm", "ctfmon", "textinputhost"
)
# A Restart Manager session is kept open between the pre-copy shutdown and the
# post-copy restart so RmRestart can relaunch apps that registered for restart.
$script:LlmImePendingRmSession = 0u
$script:LlmImeRestartExplorer = $false

function Test-LlmImeProtectedProcess([string]$Name) {
  return $script:LlmImeProtectedProcesses -contains ([string]$Name).ToLowerInvariant()
}

# Rename existing destination files that cannot be opened for writing (loaded images,
# open handles) out of the way before the package copy, so the install never leaves a
# half-new/half-old tree. Returns the stale paths (post-reboot cleanup deletes them).
function Move-LlmImeLockedAside([string]$SrcRoot, [string]$DstRoot) {
  $stale = @()
  if (-not (Test-Path -LiteralPath $SrcRoot -PathType Container)) { return $stale }
  $timestamp = Get-Date -Format "yyyyMMddHHmmss"
  foreach ($file in @(Get-ChildItem -LiteralPath $SrcRoot -Recurse -File)) {
    $relative = $file.FullName.Substring($SrcRoot.Length + 1)
    $destination = Join-Path $DstRoot $relative
    if (-not (Test-Path -LiteralPath $destination -PathType Leaf)) { continue }
    $locked = $true
    try {
      $handle = [IO.File]::Open($destination, [IO.FileMode]::Open, [IO.FileAccess]::Write, [IO.FileShare]::None)
      $handle.Dispose()
      $locked = $false
    } catch { }
    if ($locked) {
      $stale += "$destination.old-$timestamp"
      Move-Item -LiteralPath $destination -Destination "$destination.old-$timestamp" -Force
    }
  }
  return $stale
}

# Gracefully close the processes holding the files that are about to be replaced.
# Restart Manager is preferred over Stop-Process -Force: registered applications get
# the chance to save state and are relaunched by RmRestart after the copy. The RM
# session is kept alive for the install flow so Restart-LlmImeDllHolders can restart
# them; for uninstall there is nothing to restart and the session is ended here.
function Stop-LlmImeLockedHoldersForReplacement([string[]]$Files, [string]$Purpose, [switch]$KeepSessionForRestart) {
  $existing = @($Files | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) })
  $script:LlmImeRestartExplorer = $false
  if (-not $existing.Count) { return @{ Succeeded = $true; Holders = @() } }
  Initialize-LlmImeRestartManager
  $session = 0u
  $hr = [LlmImeRestartManager]::RmStartSession([ref]$session, 0, [Guid]::NewGuid().ToString("N"))
  if ($hr -ne 0) {
    Write-Warning "Restart Manager session failed: $hr"
    return @{ Succeeded = $false; Holders = @() }
  }
  try {
    $hr = [LlmImeRestartManager]::RmRegisterResources($session, [uint32]$existing.Count, $existing, 0, $null, 0, $null)
    if ($hr -ne 0) { Write-Warning "Restart Manager register failed: $hr"; return @{ Succeeded = $false; Holders = @() } }
    $needed = 0u; $count = 0u; $reasons = 0u
    $hr = [LlmImeRestartManager]::RmGetList($session, [ref]$needed, [ref]$count, $null, [ref]$reasons)
    if ($hr -eq 0 -or $needed -eq 0) { return @{ Succeeded = $true; Holders = @() } }
    if ($hr -ne 234) { Write-Warning "Restart Manager list failed: $hr"; return @{ Succeeded = $false; Holders = @() } }
    $arr = New-Object LlmImeRmProcessInfo[] ([int]$needed)
    $count = $needed
    $hr = [LlmImeRestartManager]::RmGetList($session, [ref]$needed, [ref]$count, $arr, [ref]$reasons)
    if ($hr -ne 0) { Write-Warning "Restart Manager list failed: $hr"; return @{ Succeeded = $false; Holders = @() } }
    $holders = @()
    for ($i = 0; $i -lt $count; $i++) {
      $name = ""
      try { $name = (Get-Process -Id $arr[$i].Process.dwProcessId -ErrorAction Stop).ProcessName } catch { }
      if ($name -eq "explorer") {
        # Explorer is protected from force-kill but must come back so the new DLL is
        # loaded; Restart-LlmImeDllHolders starts it explicitly if RM does not.
        $script:LlmImeRestartExplorer = $true
        Write-Host ("Explorer (pid={0}) will be brought back after the file replacement." -f $arr[$i].Process.dwProcessId)
      } elseif (Test-LlmImeProtectedProcess $name) {
        Write-Host ("Protected holder pid={0} ({1}) is never force-killed; its locked image is scheduled for deletion after sign-out/reboot." -f $arr[$i].Process.dwProcessId, $name)
      }
      $holders += [pscustomobject]@{ Pid = [int]$arr[$i].Process.dwProcessId; Name = $name }
    }
    if (-not $holders.Count) { return @{ Succeeded = $true; Holders = @() } }
    $shutdown = [LlmImeRestartManager]::RmShutdown($session, 0, [IntPtr]::Zero)
    if ($shutdown -ne 0) {
      Write-Warning ("Restart Manager shutdown failed ({0}) during {1}; non-protected holders fall back to an explicit force close." -f $shutdown, $Purpose)
      return @{ Succeeded = $false; Holders = $holders }
    }
    Write-Host ("Restart Manager gracefully closed {0} holder(s) during {1}." -f $holders.Count, $Purpose)
    if ($KeepSessionForRestart) {
      # Transfer session ownership to the post-copy restart; the finally block must not end it.
      $script:LlmImePendingRmSession = $session
      $session = 0u
    }
    return @{ Succeeded = $true; Holders = $holders }
  } finally {
    if ($session -ne 0u) { [LlmImeRestartManager]::RmEndSession($session) | Out-Null }
    # Install keeps the RM session for Restart-LlmImeDllHolders, which consumes the
    # explorer flag. Uninstall ends the session here, so an explorer closed by
    # RmShutdown must be restarted now instead of staying dead for the rest of the
    # user's session.
    if (-not $KeepSessionForRestart -and $script:LlmImeRestartExplorer -and
        -not (Get-Process -Name explorer -ErrorAction SilentlyContinue)) {
      Write-Host "Restarting Windows Explorer after the locked-file resolution."
      Start-Process -FilePath (Join-Path $env:SystemRoot "explorer.exe")
      $script:LlmImeRestartExplorer = $false
    }
  }
}

# Shared locked-file resolution for install / overwrite / uninstall. Detects the running
# backend (discovery pid) plus Restart Manager holders of the given files, lists them,
# and applies -LockedFileAction: Prompt asks (non-interactive shells resolve to Abort),
# KillProcesses stops the backend and gracefully closes holders via Restart Manager
# (force-closing only non-protected survivors), ScheduleAfterReboot leaves everything
# running and defers deletion to the RunOnce cleanup script, and Abort throws before any
# change. Returns @{ Kill; Schedule; Backend; Holders }.
function Resolve-LlmImeLockedFiles([string[]]$Files, [string]$Purpose, [string]$Action, [switch]$NonInteractive) {
  $backendProc = Get-LlmImeBackendProcess
  $holders = @(Get-LlmImeFileHolders $Files)
  $result = [pscustomobject]@{ Kill = $false; Schedule = $false; Backend = $backendProc; Holders = $holders }
  if (-not $backendProc -and -not $holders.Count) { return $result }
  Write-Host "Processes holding llm-ime files ($Purpose):"
  if ($backendProc) {
    Write-Host ("  backend pid={0} url={1}" -f $backendProc.Pid, $backendProc.Url)
  }
  foreach ($holder in $holders) {
    $protect = if (Test-LlmImeProtectedProcess $holder.Name) { " (system-critical, never killed)" } else { "" }
    Write-Host ("  pid={0} name={1} app={2}{3}" -f $holder.Pid, $holder.Name, $holder.AppName, $protect)
  }
  if ($Action -eq "Prompt") {
    if ($NonInteractive -or -not [Environment]::UserInteractive -or [Console]::IsInputRedirected) {
      Write-Host "Non-interactive shell: Prompt resolves to Abort."
      $Action = "Abort"
    } else {
      $answer = Read-Host "Locked files: [K]ill them / [S]chedule after reboot / [A]bort (default A)"
      $answer = $answer.Trim().ToLowerInvariant()
      if ($answer -eq "k" -or $answer -eq "kill") { $Action = "KillProcesses" }
      elseif ($answer -eq "s" -or $answer -eq "schedule") { $Action = "ScheduleAfterReboot" }
      else { $Action = "Abort" }
    }
  }
  switch ($Action) {
    "Abort" {
      $holderPids = @($holders | ForEach-Object { $_.Pid })
      throw ("Locked-file action Abort ($Purpose): backend pid={0}, holder pid(s)={1}" -f `
        $(if ($backendProc) { $backendProc.Pid } else { "-" }), ($holderPids -join ","))
    }
    "KillProcesses" {
      if ($backendProc) { Stop-LlmImeBackendProcess $backendProc }
      # RM shutdown is the user's explicit choice but graceful; a holder that is still
      # alive afterwards (RM unavailable, failed, or not registered for restart) is the
      # documented force-close fallback. Protected shell processes are never killed.
      $null = Stop-LlmImeLockedHoldersForReplacement $Files $Purpose -KeepSessionForRestart:($Purpose -eq "Install")
      foreach ($holder in $holders) {
        if (Test-LlmImeProtectedProcess $holder.Name) {
          Write-Warning "Protected process pid=$($holder.Pid) ($($holder.Name)) is never force-killed; its locked image is scheduled for deletion after sign-out/reboot."
          if ($holder.Name -ne "explorer") { $result.Schedule = $true }
          continue
        }
        if (Get-Process -Id $holder.Pid -ErrorAction SilentlyContinue) {
          Write-Warning ("Force-closing non-protected holder pid={0} ({1}) after Restart Manager." -f $holder.Pid, $holder.Name)
          Stop-Process -Id $holder.Pid -Force -ErrorAction SilentlyContinue
        }
      }
      $result.Kill = $true
    }
    "ScheduleAfterReboot" {
      $result.Schedule = $true
    }
  }
  return $result
}
