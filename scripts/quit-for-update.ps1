# Quit the LLM IME frontend and backend so their files can be replaced for an update.
#
# Safety contract:
#   - Only llm-ime backend processes in the CURRENT Windows session are stopped
#     (discovery server.json pid plus any llm_ime_backend.exe image, which also
#     matches packaged installs under Program Files\llm-ime\backend).
#   - The active input method is switched away from LLM IME (TSF session-wide
#     ActivateProfile) so hosts deactivate the text service; user applications are
#     NEVER killed and unsaved content is never touched.
#   - Restart Manager lists processes that still hold LlmIme.dll; by default they are only
#     reported and the user decides whether to close them. -RestartHolders additionally
#     asks Restart Manager to close and relaunch exactly those holders, so they unload the
#     old DLL image and load the file currently on disk (use it after replacing LlmIme.dll).
#
# Usage (pwsh 7, no elevation needed):
#   pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/quit-for-update.ps1            # dry run (default)
#   pwsh ... -File scripts/quit-for-update.ps1 -Execute                                 # stop backend + switch IME
#   pwsh ... -File scripts/quit-for-update.ps1 -Execute -DisableProfile                 # also disable the profile
#   pwsh ... -File scripts/quit-for-update.ps1 -Execute -RestartHolders                 # also relaunch DLL holders
#   pwsh ... -File scripts/quit-for-update.ps1 -Reenable [-StartBackend]                # restore after the update
[CmdletBinding()]
param(
  [switch]$Execute,
  [switch]$DisableProfile,
  [switch]$Reenable,
  [switch]$SkipBackendStop,
  [switch]$StartBackend,
  [switch]$RestartHolders,
  [string]$DataDir = "",
  [string]$DllPath = ""
)

$ErrorActionPreference = "Stop"
chcp.com 65001 | Out-Null

$LlmClsid = "EDF887C0-5E00-44DE-842D-EEC05C523EFF"
$LlmProfileGuid = "98E6B856-F293-4385-B119-276A03F48C07"
$MsPinyinClsid = "81D4E9C9-1D3B-41BC-9E6C-4B40BF79E35E"
$TfForSession = 0x20000000

# installation.ps1 lives next to this script in the package (frontend/scripts),
# and under apps/ime/scripts in the repository.
$installHelpers = Join-Path $PSScriptRoot "installation.ps1"
if (-not (Test-Path -LiteralPath $installHelpers -PathType Leaf)) {
  $repoRoot = Split-Path $PSScriptRoot -Parent
  $installHelpers = Join-Path $repoRoot "apps/ime/scripts/installation.ps1"
}
if (-not (Test-Path -LiteralPath $installHelpers -PathType Leaf)) {
  throw "installation.ps1 helpers not found near $PSScriptRoot"
}
. $installHelpers

if ($DataDir) { $env:LLM_IME_DATA_DIR = [IO.Path]::GetFullPath($DataDir) }
$sessionDataDir = Get-LlmImeDataDir
$legacyDataDir = Join-Path $env:LOCALAPPDATA "llm-ime"
$sessionId = (Get-Process -Id $PID).SessionId

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

[ComImport, Guid("71c6e74c-0f28-11d8-a82a-00065b84435c"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface ITfInputProcessorProfileMgr {
  [PreserveSig] int ActivateProfile(uint dwProfileType, ushort langid, ref Guid clsid, ref Guid guidProfile, IntPtr hkl, uint dwFlags);
  [PreserveSig] int DeactivateProfile(uint dwProfileType, ushort langid, ref Guid clsid, ref Guid guidProfile, IntPtr hkl, uint dwFlags);
  [PreserveSig] int GetProfile(uint dwProfileType, ushort langid, ref Guid clsid, ref Guid guidProfile, IntPtr hkl, out IntPtr pProfile);
  [PreserveSig] int EnumProfiles(ushort langid, out IntPtr ppEnum);
  [PreserveSig] int ReleaseInputProcessor(ref Guid rclsid, uint dwFlags);
  [PreserveSig] int RegisterProfile(IntPtr a, ushort b, IntPtr c, IntPtr d, uint e, IntPtr f, uint g, uint h, IntPtr i, uint j, int k, uint l);
  [PreserveSig] int UnregisterProfile(ref Guid rclsid, ushort langid, ref Guid guidProfile, uint dwFlags);
  [PreserveSig] int GetActiveProfile(ref Guid catid, out IntPtr pProfile);
}

public static class TsfQuit {
  [DllImport("ole32.dll")]
  static extern int CoCreateInstance(ref Guid rclsid, IntPtr pUnkOuter, uint dwClsContext, ref Guid riid, out IntPtr ppv);

  // msctf's coclass is apartment-threaded; run every call on a dedicated STA thread
  // so no cross-apartment marshaling of the custom interface is needed.
  public static string Activate(string clsidStr, string profileStr, ushort langid, uint flags) {
    string result = "unset";
    var t = new Thread(() => {
      try {
        Guid clsidTf = new Guid("33C53A50-F456-4884-B049-85FD643ECFED");
        Guid iid = new Guid("71c6e74c-0f28-11d8-a82a-00065b84435c");
        IntPtr p;
        int hr = CoCreateInstance(ref clsidTf, IntPtr.Zero, 1, ref iid, out p);
        if (hr != 0) { result = "cocreate:0x" + hr.ToString("X8"); return; }
        var mgr = (ITfInputProcessorProfileMgr)Marshal.GetObjectForIUnknown(p);
        Guid clsid = new Guid(clsidStr);
        Guid profile = new Guid(profileStr);
        hr = mgr.ActivateProfile(1, langid, ref clsid, ref profile, IntPtr.Zero, flags);
        result = "activate:0x" + hr.ToString("X8");
        Marshal.ReleaseComObject(mgr);
        Marshal.Release(p);
      } catch (Exception e) { result = "err:" + e.Message; }
    });
    t.SetApartmentState(ApartmentState.STA);
    t.Start();
    if (!t.Join(15000)) result = "timeout";
    return result;
  }

  public static string Release(string clsidStr) {
    string result = "unset";
    var t = new Thread(() => {
      try {
        Guid clsidTf = new Guid("33C53A50-F456-4884-B049-85FD643ECFED");
        Guid iid = new Guid("71c6e74c-0f28-11d8-a82a-00065b84435c");
        IntPtr p;
        int hr = CoCreateInstance(ref clsidTf, IntPtr.Zero, 1, ref iid, out p);
        if (hr != 0) { result = "cocreate:0x" + hr.ToString("X8"); return; }
        var mgr = (ITfInputProcessorProfileMgr)Marshal.GetObjectForIUnknown(p);
        Guid clsid = new Guid(clsidStr);
        hr = mgr.ReleaseInputProcessor(ref clsid, 0);
        result = "release:0x" + hr.ToString("X8");
        Marshal.ReleaseComObject(mgr);
        Marshal.Release(p);
      } catch (Exception e) { result = "err:" + e.Message; }
    });
    t.SetApartmentState(ApartmentState.STA);
    t.Start();
    if (!t.Join(15000)) result = "timeout";
    return result;
  }
}

[StructLayout(LayoutKind.Sequential)]
public struct RM_UNIQUE_PROCESS {
  public int dwProcessId;
  public System.Runtime.InteropServices.ComTypes.FILETIME ProcessStartTime;
}

[StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
public struct RM_PROCESS_INFO {
  public RM_UNIQUE_PROCESS Process;
  [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string strAppName;
  [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 64)] public string strServiceShortName;
  public int ApplicationType;
  public uint AppStatus;
  public uint TSSessionId;
  [MarshalAs(UnmanagedType.Bool)] public bool bRestartable;
}

public static class RmQuit {
  [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)]
  public static extern int RmStartSession(out uint pSessionHandle, int dwSessionFlags, string strSessionKey);
  [DllImport("rstrtmgr.dll")]
  public static extern int RmEndSession(uint pSessionHandle);
  [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)]
  public static extern int RmRegisterResources(uint pSessionHandle, uint nFiles, string[] rgsFilenames, uint nApplications, RM_UNIQUE_PROCESS[] rgApplications, uint nServices, string[] rgsServiceNames);
  [DllImport("rstrtmgr.dll")]
  public static extern int RmGetList(uint dwSessionHandle, out uint pnProcInfoNeeded, ref uint pnProcInfo, [In, Out] RM_PROCESS_INFO[] rgAffectedApps, ref uint lpdwRebootReasons);
  [DllImport("rstrtmgr.dll")]
  public static extern int RmShutdown(uint dwSessionHandle, uint lActionFlags, IntPtr fnStatus);
  [DllImport("rstrtmgr.dll")]
  public static extern int RmRestart(uint dwSessionHandle, uint dwRestartFlags, IntPtr fnStatus);
}
"@

function Resolve-LlmDllPath {
  if ($DllPath) {
    if (-not (Test-Path -LiteralPath $DllPath -PathType Leaf)) { throw "DllPath not found: $DllPath" }
    return (Resolve-Path -LiteralPath $DllPath).Path
  }
  $registered = $null
  try {
    $registered = (Get-ItemProperty "Registry::HKEY_CLASSES_ROOT\CLSID\{$LlmClsid}\InprocServer32" -ErrorAction Stop).'(default)'
  } catch { }
  if ($registered -and (Test-Path -LiteralPath $registered -PathType Leaf)) { return $registered }
  $candidates = @(
    (Join-Path $env:ProgramFiles "llm-ime/LlmIme.dll"),
    (Join-Path (Split-Path $PSScriptRoot -Parent) "apps/ime/build/Release/LlmIme.dll")
  )
  foreach ($candidate in $candidates) {
    if (Test-Path -LiteralPath $candidate -PathType Leaf) { return $candidate }
  }
  return $null
}

function Get-BackendCandidates {
  # Discovery files (session + legacy top-level) give pid + url; the command-line
  # scan catches backends without discovery. Everything is filtered to this session.
  $byPid = @{}
  $discoveryByPid = @{}
  foreach ($dir in @($sessionDataDir, $legacyDataDir)) {
    $file = Join-Path $dir "runtime/server.json"
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { continue }
    try {
      $info = Get-Content -LiteralPath $file -Raw | ConvertFrom-Json
      if ($info.pid -and $info.url) {
        $discoveryByPid[[int]$info.pid] = @{ Url = $info.url; File = $file }
      }
    } catch { }
  }
  $procs = Get-CimInstance Win32_Process -Filter "SessionId=$sessionId" |
    Where-Object { $_.Name -eq "llm_ime_backend.exe" }
  foreach ($proc in $procs) {
    # Any llm_ime_backend.exe in this session is an llm-ime backend. The path is not
    # checked: packaged installs live under Program Files\llm-ime\backend, not
    # apps\backend-cpp, and the image name plus the session filter is the identity.
    $isBackend = $true
    if (-not $isBackend) { continue }
    $pid2 = [int]$proc.ProcessId
    $entry = @{ Pid = $pid2; Name = $proc.Name; CommandLine = $proc.CommandLine; Url = $null; DiscoveryFile = $null }
    if ($discoveryByPid.ContainsKey($pid2)) {
      $entry.Url = $discoveryByPid[$pid2].Url
      $entry.DiscoveryFile = $discoveryByPid[$pid2].File
    }
    $byPid[$pid2] = $entry
  }
  # A discovery pid that no longer matches a backend command line is stale; drop it.
  return @($byPid.Values)
}

function Stop-LlmBackends([array]$candidates) {
  foreach ($entry in $candidates) {
    $proc = Get-Process -Id $entry.Pid -ErrorAction SilentlyContinue
    if (-not $proc) {
      Write-Host "  backend pid=$($entry.Pid) already exited"
    } else {
      $graceful = $false
      if ($entry.Url) {
        try {
          Invoke-RestMethod -Method Post -Uri "$($entry.Url)/api/quit-for-update?spawn=0" -TimeoutSec 3 | Out-Null
          $graceful = $true
        } catch {
          Write-Host "  graceful quit API unavailable for pid=$($entry.Pid); falling back to Stop-Process"
        }
      }
      if ($graceful) {
        $waited = 0
        while ($waited -lt 6000 -and (Get-Process -Id $entry.Pid -ErrorAction SilentlyContinue)) {
          Start-Sleep -Milliseconds 250; $waited += 250
        }
      }
      if (Get-Process -Id $entry.Pid -ErrorAction SilentlyContinue) {
        try {
          Stop-Process -Id $entry.Pid -Force -ErrorAction Stop
          Write-Host "  stopped backend pid=$($entry.Pid) ($($entry.Name))"
        } catch {
          # An elevated backend rejects a medium-integrity Stop-Process. Retry the same
          # pid from an elevated pwsh (single UAC prompt) and wait for it to exit.
          Write-Host "  access denied for pid=$($entry.Pid); retrying with an elevated stop"
          $shell = (Get-Process -Id $PID).Path
          if (-not $shell) { $shell = "pwsh.exe" }
          try {
            Start-Process -FilePath $shell -Verb RunAs -Wait -WindowStyle Hidden `
              -ArgumentList "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", `
                "Stop-Process -Id $($entry.Pid) -Force -ErrorAction SilentlyContinue"
          } catch {
            Write-Warning "  elevated stop failed for pid=$($entry.Pid): $_"
          }
          $waited = 0
          while ($waited -lt 6000 -and (Get-Process -Id $entry.Pid -ErrorAction SilentlyContinue)) {
            Start-Sleep -Milliseconds 250; $waited += 250
          }
          if (Get-Process -Id $entry.Pid -ErrorAction SilentlyContinue) {
            Write-Warning "  backend pid=$($entry.Pid) is still running; stop it manually or rerun elevated"
          } else {
            Write-Host "  stopped backend pid=$($entry.Pid) ($($entry.Name))"
          }
        }
      } else {
        Write-Host "  backend pid=$($entry.Pid) exited gracefully"
      }
    }
    if ($entry.DiscoveryFile -and (Test-Path -LiteralPath $entry.DiscoveryFile)) {
      try {
        $info = Get-Content -LiteralPath $entry.DiscoveryFile -Raw | ConvertFrom-Json
        if ([int]$info.pid -eq $entry.Pid) {
          Remove-Item -LiteralPath $entry.DiscoveryFile -Force
          Write-Host "  removed stale discovery: $($entry.DiscoveryFile)"
        }
      } catch { }
    }
  }
}

function Get-OtherImeTarget {
  # Prefer Microsoft Pinyin; otherwise the first enabled TIP that is not LLM IME.
  $fallback = $null
  foreach ($lang in Get-WinUserLanguageList) {
    foreach ($tip in $lang.InputMethodTips) {
      if ($tip -notmatch '^([0-9A-Fa-f]{4}):\{([0-9A-Fa-f-]+)\}\{([0-9A-Fa-f-]+)\}$') { continue }
      $langid = [Convert]::ToUInt16($Matches[1], 16)
      $clsid = $Matches[2]
      $profile = $Matches[3]
      if ($clsid -ieq $LlmClsid) { continue }
      $target = @{ LangId = $langid; Clsid = $clsid; Profile = $profile; Tip = $tip }
      if ($clsid -ieq $MsPinyinClsid) { return $target }
      if (-not $fallback) { $fallback = $target }
    }
  }
  return $fallback
}

function Show-RmHolders([string]$dll) {
  if (-not $dll -or -not (Test-Path -LiteralPath $dll -PathType Leaf)) {
    Write-Host "DLL holder check skipped (LlmIme.dll not found)."
    return
  }
  $session = 0u
  $hr = [RmQuit]::RmStartSession([ref]$session, 0, [Guid]::NewGuid().ToString("N"))
  if ($hr -ne 0) { Write-Warning "Restart Manager session failed: $hr"; return }
  try {
    $hr = [RmQuit]::RmRegisterResources($session, 1, @($dll), 0, $null, 0, $null)
    if ($hr -ne 0) { Write-Warning "Restart Manager register failed: $hr"; return }
    $needed = 0u; $count = 0u; $reasons = 0u
    $hr = [RmQuit]::RmGetList($session, [ref]$needed, [ref]$count, $null, [ref]$reasons)
    if ($hr -eq 234 -and $needed -gt 0) {
      $arr = New-Object RM_PROCESS_INFO[] ([int]$needed)
      $count = $needed
      $hr = [RmQuit]::RmGetList($session, [ref]$needed, [ref]$count, $arr, [ref]$reasons)
      if ($hr -ne 0) { Write-Warning "Restart Manager list failed: $hr"; return }
      Write-Host "Processes still holding $dll ($count):"
      for ($i = 0; $i -lt $count; $i++) {
        $pid2 = $arr[$i].Process.dwProcessId
        $title = ""
        try { $title = (Get-Process -Id $pid2 -ErrorAction Stop).MainWindowTitle } catch { }
        $name = ""
        try { $name = (Get-Process -Id $pid2 -ErrorAction Stop).ProcessName } catch { }
        Write-Host ("  pid={0} name={1} app={2} title={3}" -f $pid2, $name, $arr[$i].strAppName, $title)
      }
      Write-Host "Close these applications yourself before replacing the DLL. This script never ends them."
    } elseif ($hr -eq 0) {
      Write-Host "No process is holding $dll right now."
    } else {
      Write-Warning "Restart Manager list failed: $hr"
    }
  } finally {
    [RmQuit]::RmEndSession($session) | Out-Null
  }
}

function Restart-RmHolders([string]$dll) {
  # Opt-in (-RestartHolders): ask Restart Manager to close exactly the processes that hold
  # LlmIme.dll and relaunch them. A relaunched host maps the DLL currently on disk, which
  # is what makes a replaced frontend DLL take effect without rebooting. RmShutdown only
  # touches the registered holders; unrelated applications are never closed.
  if (-not $dll -or -not (Test-Path -LiteralPath $dll -PathType Leaf)) {
    Write-Host "DLL holder restart skipped (LlmIme.dll not found)."
    return
  }
  $session = 0u
  $hr = [RmQuit]::RmStartSession([ref]$session, 0, [Guid]::NewGuid().ToString("N"))
  if ($hr -ne 0) { Write-Warning "Restart Manager session failed: $hr"; return }
  try {
    $hr = [RmQuit]::RmRegisterResources($session, 1, @($dll), 0, $null, 0, $null)
    if ($hr -ne 0) { Write-Warning "Restart Manager register failed: $hr"; return }
    $needed = 0u; $count = 0u; $reasons = 0u
    $hr = [RmQuit]::RmGetList($session, [ref]$needed, [ref]$count, $null, [ref]$reasons)
    if ($hr -ne 234 -or $needed -eq 0) {
      if ($hr -eq 0) { Write-Host "No process is holding $dll right now." }
      else { Write-Warning "Restart Manager list failed: $hr" }
      return
    }
    $arr = New-Object RM_PROCESS_INFO[] ([int]$needed)
    $count = $needed
    $hr = [RmQuit]::RmGetList($session, [ref]$needed, [ref]$count, $arr, [ref]$reasons)
    if ($hr -ne 0) { Write-Warning "Restart Manager list failed: $hr"; return }
    $names = @()
    for ($i = 0; $i -lt $count; $i++) {
      $name = ""
      try { $name = (Get-Process -Id $arr[$i].Process.dwProcessId -ErrorAction Stop).ProcessName } catch { }
      $names += ("pid={0} {1}" -f $arr[$i].Process.dwProcessId, $name)
    }
    Write-Host ("Restarting {0} process(es) holding {1}: {2}" -f $count, $dll, ($names -join ", "))
    $shutdown = [RmQuit]::RmShutdown($session, 0, [IntPtr]::Zero)
    $restart = [RmQuit]::RmRestart($session, 0, [IntPtr]::Zero)
    if ($shutdown -ne 0) {
      Write-Warning ("Restart Manager shutdown failed: {0}" -f $shutdown)
      $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
      if (-not $isAdmin) {
        Write-Warning "Rerun this script from an elevated terminal if a holder runs elevated."
      }
    }
    if ($restart -ne 0) {
      Write-Warning ("Restart Manager restart failed: {0}" -f $restart)
    } elseif ($shutdown -eq 0) {
      Write-Host "Holder processes restarted; they now load the DLL on disk."
    }
  } finally {
    [RmQuit]::RmEndSession($session) | Out-Null
  }
}

function Write-QuitState([bool]$disabled) {
  $statePath = Join-Path $sessionDataDir "quit-for-update-state.json"
  New-Item -ItemType Directory -Path $sessionDataDir -Force | Out-Null
  @{ disabledProfile = $disabled; sessionId = $sessionId; updatedAt = [DateTime]::UtcNow.ToString("o") } |
    ConvertTo-Json | Set-Content -LiteralPath $statePath -Encoding ASCII
}

$dll = Resolve-LlmDllPath
$profileEnabled = Test-LlmImeProfileEnabled
$candidates = @(Get-BackendCandidates)

Write-Host "LLM IME quit-for-update (session $sessionId)"
Write-Host "  data dir:        $sessionDataDir"
Write-Host "  DLL:             $(if ($dll) { $dll } else { '<not found>' })"
Write-Host "  profile enabled: $profileEnabled"
Write-Host "  backend candidates: $($candidates.Count)"
foreach ($entry in $candidates) {
  Write-Host "    pid=$($entry.Pid) name=$($entry.Name) url=$($entry.Url)"
}

if ($Reenable) {
  if (-not $Execute) {
    Write-Host ""
    Write-Host "Dry run only. Would re-enable the LLM IME profile and reactivate it session-wide."
    Write-Host "Re-run with -Execute to apply (add -StartBackend to launch the backend immediately)."
    exit 0
  }
  if (-not $profileEnabled) {
    if (-not (Set-LlmImeProfileEnabled $true)) { throw "InstallLayoutOrTip could not re-enable the profile" }
    Write-Host "LLM IME profile re-enabled."
  } else {
    Write-Host "LLM IME profile already enabled."
  }
  $result = [TsfQuit]::Activate($LlmClsid, $LlmProfileGuid, 0x0804, $TfForSession)
  Write-Host "Reactivate LLM IME: $result"
  if ($result -notmatch ':0x00000000$') { throw "Could not reactivate LLM IME ($result)" }
  $statePath = Join-Path $sessionDataDir "quit-for-update-state.json"
  if (Test-Path -LiteralPath $statePath) { Remove-Item -LiteralPath $statePath -Force }
  if ($StartBackend) {
    $configPath = Join-Path $sessionDataDir "runtime/backend-launch.txt"
    if (-not (Test-Path -LiteralPath $configPath -PathType Leaf)) {
      Write-Warning "No backend launch config ($configPath); the backend will start on next keystroke."
    } else {
      $lines = Get-Content -LiteralPath $configPath
      $vbs = $lines[0]
      $env:LLM_IME_DATA_DIR = $sessionDataDir
      if ($lines.Count -ge 5 -and $lines[4]) { $env:LLM_IME_PIPE = $lines[4] }
      Start-Process -FilePath "$env:SystemRoot\System32\wscript.exe" -ArgumentList "//B", "//Nologo", "`"$vbs`"" -WindowStyle Hidden
      Write-Host "Backend launch requested via $vbs"
    }
  } else {
    Write-Host "The backend starts automatically on the next keystroke (or pass -StartBackend)."
  }
  Write-Host "LLM IME restored. You can switch back to it with Win+Space if needed."
  exit 0
}

if (-not $Execute) {
  Write-Host ""
  Write-Host "Dry run only. Would:"
  if ($SkipBackendStop) {
    Write-Host "  - skip backend stop (the quitting backend exits itself)"
  } else {
    Write-Host "  - stop the llm-ime backend processes listed above (this session only)"
  }
  Write-Host "  - switch the active input method to another IME (session-wide) and release LLM IME"
  if ($DisableProfile) { Write-Host "  - disable the LLM IME keyboard profile (restore later with -Reenable)" }
  if ($RestartHolders) {
    Write-Host "  - close and relaunch processes holding LlmIme.dll so they load the DLL on disk"
  } else {
    Write-Host "  - report processes still holding LlmIme.dll (never close them)"
  }
  Show-RmHolders $dll
  Write-Host "Re-run with -Execute to apply."
  exit 0
}

if ($SkipBackendStop) {
  Write-Host "Skipping backend stop (backend exits itself)."
} elseif ($candidates.Count -eq 0) {
  Write-Host "No running llm-ime backend found in this session."
} else {
  Write-Host "Stopping llm-ime backend processes:"
  Stop-LlmBackends $candidates
}

$target = Get-OtherImeTarget
if ($target) {
  $result = [TsfQuit]::Activate($target.Clsid, $target.Profile, $target.LangId, $TfForSession)
  Write-Host "Switch active IME to $($target.Tip): $result"
  if ($result -notmatch ':0x00000000$') {
    Write-Warning "Session-wide IME switch failed ($result). Switch the input method manually (Win+Space)."
  }
} else {
  Write-Warning "No other IME found in the user language list. Switch the input method manually (Win+Space)."
}
$release = [TsfQuit]::Release($LlmClsid)
Write-Host "Release LLM IME input processor: $release"

if ($DisableProfile) {
  if ($profileEnabled) {
    if (-not (Set-LlmImeProfileEnabled $false)) { throw "InstallLayoutOrTip could not disable the profile" }
    Write-QuitState $true
    Write-Host "LLM IME profile disabled (restore after the update with -Reenable)."
  } else {
    Write-Host "LLM IME profile already disabled."
  }
}

Start-Sleep -Seconds 2
if ($RestartHolders) {
  Restart-RmHolders $dll
} else {
  Show-RmHolders $dll
}
Write-Host ""
Write-Host "Quit complete. Replace the files now, then restore with:"
Write-Host "  pwsh -NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -Reenable"
exit 0