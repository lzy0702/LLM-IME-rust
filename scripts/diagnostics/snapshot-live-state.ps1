# Snapshot the live frontend/backend/IME state (DLL hashes, backend process,
# discovery file, settings/user-words, diagnostics logs, keyboard/IME registry
# and the session-wide active TSF profile) as JSON for the diagnosis report.
[CmdletBinding()]
param(
  [string]$OutFile = '<verify-root>\gui-latency\snapshot-live.json'
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$repoRoot = Split-Path (Split-Path $PSScriptRoot -Parent)
. (Join-Path $repoRoot 'apps/ime/scripts/installation.ps1')

if (-not ('LlmImeStateTsf' -as [type])) {
  Add-Type -TypeDefinition @"
using System;
using System.Threading;
using System.Runtime.InteropServices;
[ComImport, Guid("71c6e74c-0f28-11d8-a82a-00065b84435c"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface ITfInputProcessorProfileMgrState {
  [PreserveSig] int ActivateProfile(uint dwProfileType, ushort langid, ref Guid clsid, ref Guid guidProfile, IntPtr hkl, uint dwFlags);
  [PreserveSig] int DeactivateProfile(uint dwProfileType, ushort langid, ref Guid clsid, ref Guid guidProfile, IntPtr hkl, uint dwFlags);
  [PreserveSig] int GetProfile(uint dwProfileType, ushort langid, ref Guid clsid, ref Guid guidProfile, IntPtr hkl, out IntPtr pProfile);
  [PreserveSig] int EnumProfiles(ushort langid, out IntPtr ppEnum);
  [PreserveSig] int ReleaseInputProcessor(ref Guid rclsid, uint dwFlags);
  [PreserveSig] int RegisterProfile(IntPtr a, ushort b, IntPtr c, IntPtr d, uint e, IntPtr f, IntPtr g, uint h, IntPtr i, uint j, int k, uint l);
  [PreserveSig] int UnregisterProfile(ref Guid rclsid, ushort langid, ref Guid guidProfile, uint dwFlags);
  [PreserveSig] int GetActiveProfile(out Guid catid, out Guid profile);
}
public static class LlmImeStateTsf {
  [DllImport("ole32.dll")]
  static extern int CoCreateInstance(ref Guid rclsid, IntPtr pUnkOuter, uint dwClsContext, ref Guid riid, out IntPtr ppv);
  public static string GetActive() {
    string result = "unset";
    var t = new Thread(() => {
      try {
        Guid clsidTf = new Guid("33C53A50-F456-4884-B049-85FD643ECFED");
        Guid iid = new Guid("71c6e74c-0f28-11d8-a82a-00065b84435c");
        IntPtr p;
        int hr = CoCreateInstance(ref clsidTf, IntPtr.Zero, 1, ref iid, out p);
        if (hr != 0) { result = "cocreate:0x" + hr.ToString("X8"); return; }
        var mgr = (ITfInputProcessorProfileMgrState)Marshal.GetObjectForIUnknown(p);
        Guid cat, prof;
        hr = mgr.GetActiveProfile(out cat, out prof);
        result = hr == 0 ? cat.ToString() + "|" + prof.ToString() : "0x" + hr.ToString("X8");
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
"@
}

$sessionId = (Get-Process -Id $PID).SessionId
$dataDir = Join-Path $env:LOCALAPPDATA "llm-ime\sessions\$sessionId"
$dllPath = 'C:\Program Files\llm-ime\frontend\LlmIme.dll'

function Get-FileState([string]$Path) {
  if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $null }
  $item = Get-Item -LiteralPath $Path
  [pscustomobject]@{
    path   = $Path
    size   = $item.Length
    sha256 = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash
  }
}

$backendProcs = @(Get-CimInstance Win32_Process -Filter "SessionId=$sessionId" |
  Where-Object { $_.Name -eq 'llm_ime_backend.exe' } |
  ForEach-Object {
    [pscustomobject]@{
      pid       = [int]$_.ProcessId
      startTime = ([DateTime]$_.CreationDate).ToString('yyyy-MM-dd HH:mm:ss')
      path      = $_.ExecutablePath
    }
  })

$discovery = $null
$discoveryPath = Join-Path $dataDir 'runtime/server.json'
if (Test-Path -LiteralPath $discoveryPath -PathType Leaf) {
  $discovery = Get-Content -LiteralPath $discoveryPath -Raw | ConvertFrom-Json
}

$preload = (Get-ItemProperty 'HKCU:\Keyboard Layout\Preload' -ErrorAction SilentlyContinue).PSObject.Properties |
  Where-Object { $_.Name -notmatch '^PS' } |
  ForEach-Object { $_.Name + '=' + $_.Value }

$languages = @(Get-WinUserLanguageList | ForEach-Object {
    [pscustomobject]@{ LanguageTag = $_.LanguageTag; InputMethodTips = @($_.InputMethodTips) }
  })

$state = [ordered]@{
  capturedAt      = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss zzz')
  sessionId       = $sessionId
  dataDir         = $dataDir
  frontendDll     = Get-FileState $dllPath
  backend         = $backendProcs
  discovery       = $discovery
  settingsJson    = if (Test-Path -LiteralPath (Join-Path $dataDir 'settings.json')) { Get-Content -LiteralPath (Join-Path $dataDir 'settings.json') -Raw } else { $null }
  userWordsJson   = if (Test-Path -LiteralPath (Join-Path $dataDir 'user-words.json')) { Get-Content -LiteralPath (Join-Path $dataDir 'user-words.json') -Raw } else { $null }
  frontendLog     = Get-FileState (Join-Path $dataDir 'diagnostics/frontend.log')
  frontendLogPrev = Get-FileState (Join-Path $dataDir 'diagnostics/frontend.log.1')
  quitStatePath   = (Join-Path $dataDir 'quit-for-update-state.json')
  ime = [ordered]@{
    preload           = @($preload)
    languages         = $languages
    profileEnabled    = (Test-LlmImeProfileEnabled)
    activeProfileCatId = ($script:LlmImeComRegistryPath -replace '.*\{([0-9A-Fa-f-]+)\}', '$1')
    activeProfile     = [LlmImeStateTsf]::GetActive()
    llmProfileTip     = $script:LlmImeProfileTip
  }
}

$json = $state | ConvertTo-Json -Depth 6
if ($OutFile) {
  $dir = Split-Path -Parent $OutFile
  if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
  [IO.File]::WriteAllText($OutFile, $json, [Text.UTF8Encoding]::new($false))
  Write-Output ("[{0}] snapshot -> {1}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $OutFile)
}
Write-Output $json