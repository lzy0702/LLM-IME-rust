# GUI latency live-diagnosis scenario driver (M20).
# Per scenario: fresh isolated Notepad (LLM_IME_LATENCY_DUMP=both,
# LLM_IME_DATA_DIR=<VerifyDir>/data), foreground + caret click, paced
# SendInput injection, explicit DumpNow. Raw frontend.log accumulates in the
# isolated data dir; the timeline (inject/dump Beijing-time marks) goes to
# <VerifyDir>/timeline.log for dump-id <-> scenario mapping.
#
# Usage: pwsh -NoProfile -ExecutionPolicy Bypass -File run-scenarios.ps1 [-VerifyDir <dir>]
[CmdletBinding()]
param(
  [string]$VerifyDir = '<verify-root>\gui-latency'
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$wt = Split-Path (Split-Path $PSScriptRoot -Parent)
$dataDir = Join-Path $VerifyDir 'data'
$logPath = Join-Path $dataDir 'diagnostics/frontend.log'
$timeline = Join-Path $VerifyDir 'timeline.log'

if (-not ('ScenarioHost' -as [type])) {
  Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class ScenarioHost {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern int GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int l; public int t; public int rr; public int b; }
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
  [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
  [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool attach);
  [StructLayout(LayoutKind.Sequential)] public struct MI { public int dx; public int dy; public uint md; public uint flags; public uint time; public UIntPtr extra; }
  [StructLayout(LayoutKind.Sequential)] public struct KI { public ushort vk; public ushort scan; public uint flags; public uint time; public UIntPtr extra; }
  [StructLayout(LayoutKind.Sequential)] public struct IU { public MI mi; public KI ki; }
  [StructLayout(LayoutKind.Sequential)] public struct INPUT { public uint type; public IU u; }
  [DllImport("user32.dll", SetLastError = true)] public static extern uint SendInput(uint n, INPUT[] i, int size);
  [DllImport("user32.dll")] public static extern int GetSystemMetrics(int index);
  [DllImport("user32.dll")] public static extern int MapVirtualKeyW(uint vk, uint t);
  public static IntPtr Find(uint pid) {
    IntPtr found = IntPtr.Zero;
    EnumWindows(delegate(IntPtr h, IntPtr l) {
      uint wp; GetWindowThreadProcessId(h, out wp);
      if (wp != pid || !IsWindowVisible(h)) return true;
      RECT r; GetWindowRect(h, out r);
      if ((r.rr - r.l) > 200 && (r.b - r.t) > 100) { found = h; return false; }
      return true;
    }, IntPtr.Zero);
    return found;
  }
  // Win+Space as one held combo (session/context IME cycle).
  public static void WinSpace() {
    INPUT d1 = new INPUT(); d1.type = 1; d1.u.ki.vk = 0x5B; d1.u.ki.scan = (ushort)MapVirtualKeyW(0x5B, 0); d1.u.ki.flags = 0;
    INPUT d2 = new INPUT(); d2.type = 1; d2.u.ki.vk = 0x20; d2.u.ki.scan = (ushort)MapVirtualKeyW(0x20, 0); d2.u.ki.flags = 0;
    INPUT u2 = new INPUT(); u2.type = 1; u2.u.ki.vk = 0x20; u2.u.ki.scan = (ushort)MapVirtualKeyW(0x20, 0); u2.u.ki.flags = 2;
    INPUT u1 = new INPUT(); u1.type = 1; u1.u.ki.vk = 0x5B; u1.u.ki.scan = (ushort)MapVirtualKeyW(0x5B, 0); u1.u.ki.flags = 2;
    SendInput(4, new[] { d1, d2, u2, u1 }, 40);
  }
  // Center click (MOUSEEVENTF_ABSOLUTE uses 0..65535 normalized coordinates).
  public static void ClickCenter(IntPtr h) {
    RECT r; GetWindowRect(h, out r);
    int cx = ((r.l + r.rr) / 2) * 65535 / GetSystemMetrics(0);
    int cy = ((r.t + r.b) / 2) * 65535 / GetSystemMetrics(1);
    INPUT d = new INPUT(); d.type = 0; d.u.mi.dx = cx; d.u.mi.dy = cy; d.u.mi.flags = 0x8001;
    INPUT u = new INPUT(); u.type = 0; u.u.mi.dx = cx; u.u.mi.dy = cy; u.u.mi.flags = 0x8002;
    SendInput(1, new[] { d }, 40); SendInput(1, new[] { u }, 40);
  }
  // Foreground with attach-thread trick, then a caret click fallback.
  public static bool Focus(uint pid) {
    IntPtr h = Find(pid);
    if (h == IntPtr.Zero) return false;
    var fg = GetForegroundWindow(); uint fgp; uint fgt = (uint)GetWindowThreadProcessId(fg, out fgp);
    uint mt = GetCurrentThreadId();
    AttachThreadInput(mt, fgt, true); ShowWindow(h, 9); SetForegroundWindow(h); AttachThreadInput(mt, fgt, false);
    if (GetForegroundWindow() == h) return true;
    RECT r; GetWindowRect(h, out r);
    // MOUSEEVENTF_ABSOLUTE uses 0..65535 normalized coordinates.
    int cx = ((r.l + r.rr) / 2) * 65535 / GetSystemMetrics(0);
    int cy = ((r.t + r.b) / 2) * 65535 / GetSystemMetrics(1);
    INPUT d = new INPUT(); d.type = 0; d.u.mi.dx = cx; d.u.mi.dy = cy; d.u.mi.flags = 0x8001;
    INPUT u = new INPUT(); u.type = 0; u.u.mi.dx = cx; u.u.mi.dy = cy; u.u.mi.flags = 0x8002;
    SendInput(1, new[] { d }, 40); SendInput(1, new[] { u }, 40);
    System.Threading.Thread.Sleep(200);
    return GetForegroundWindow() == h;
  }
}
'@
}

function Invoke-Scenario {
  param(
    [string]$Name,
    [double]$RateMs,
    [string[]]$Steps,
    [string]$HtaPath = '<verify-root>\gui-latency\probe.hta'
  )
  $env:LLM_IME_LATENCY_DUMP = 'both'
  $env:LLM_IME_DATA_DIR = $dataDir
  $base = if (Test-Path -LiteralPath $logPath) { (Get-Item -LiteralPath $logPath).Length } else { 0 }
  # mshta probe host: the AppX Notepad launched from this session stays
  # windowless, and the mshta window is only sometimes visible at launch, so
  # relaunch until the window is discovered and focused (max 3 launches).
  $focused = $false
  $np = $null
  for ($launch = 1; $launch -le 3 -and -not $focused; $launch++) {
    if ($np) {
      # R2 review F3: stop only this script's previous launch (owned pid),
      # never the user's mshta processes.
      Stop-Process -Id $np.Id -Force -ErrorAction SilentlyContinue
    }
    Start-Sleep -Seconds 1
    $np = Start-Process -FilePath 'mshta.exe' -ArgumentList $htaPath -PassThru
    Start-Sleep -Seconds 4
    for ($k = 0; $k -lt 10 -and -not $focused; $k++) {
      $focused = [ScenarioHost]::Focus([uint32]$np.Id)
      if (-not $focused) { Start-Sleep -Milliseconds 500 }
    }
  }
  Write-Output ("[{0}] scenario={1} pid={2} focused={3}" -f
    (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $Name, $np.Id, $focused)
  if ($focused) {
    # Session-wide reactivation makes LLM IME the context IME (Win+Space via
    # SendInput proved inert); then click the caret area so keys land in the
    # edit element.
    & (Join-Path $wt 'scripts/quit-for-update.ps1') -Reenable -Execute | Out-Null
    Start-Sleep -Seconds 2
    [ScenarioHost]::ClickCenter([ScenarioHost]::Find([uint32]$np.Id))
    Start-Sleep -Milliseconds 300
    & (Join-Path $wt 'scripts/diagnostics/inject-keys.ps1') -RateMs $RateMs -LogFile $timeline -Steps $Steps
  }
  Start-Sleep -Milliseconds 800
  & (Join-Path $wt 'scripts/diagnostics/send-latency-dump.ps1') -TimeoutSec 6 -LogFile $timeline
  $delta = (Get-Item -LiteralPath $logPath).Length - $base
  Write-Output ("[{0}] scenario={1} log_delta={2}" -f
    (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $Name, $delta)
}

# Word sequences (pinyin; space commits top candidate; digits select).
$w = {
  param([string[]]$words)
  $out = @()
  foreach ($word in $words) { $out += $word.ToCharArray(); $out += 'sp' }
  return $out
}

Invoke-Scenario -Name S1-main-150ms -RateMs 150 -Steps (& $w @('ceshi','shurufa','jianpan','moshi','yanchi','sudu'))
Invoke-Scenario -Name S2-fast-80ms -RateMs 80 -Steps (& $w @('xiandian','kuaisu','gengkuaisu'))
Invoke-Scenario -Name S3-slow-300ms -RateMs 300 -Steps (& $w @('mansu','diceshi'))
Invoke-Scenario -Name S4-select -RateMs 150 -Steps @('s','h','u','r','u','f','a','1','c','e','s','h','i','2','n','i','h','a','o','sp')
Invoke-Scenario -Name S5-backspace -RateMs 150 -Steps @('n','i','h','a','o','bksp','bksp','bksp','h','a','o','sp')
$long = & $w @('ceshi','shurufa','jianpan','diannao','wangluo','ruanjian','moshi','yanchi','sudu','kuaisu','mansu','xuexi','gongzuo','shuju','wenjian','chuanru','shuchu','huifu','gengxin','caidan','chuangkou','xitong','anquan','fenxi','baogao')
Invoke-Scenario -Name S6-long-150ms -RateMs 150 -Steps $long

Copy-Item -LiteralPath $logPath -Destination (Join-Path $VerifyDir 'raw-frontend.log') -Force
Write-Output ("[{0}] raw log copied -> {1}" -f
  (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), (Join-Path $VerifyDir 'raw-frontend.log'))