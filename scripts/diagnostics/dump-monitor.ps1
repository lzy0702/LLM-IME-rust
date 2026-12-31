# M20 auto-DumpNow monitor (v3): locates the dedicated host process by window
# title, discovers the IME message window via EnumThreadWindows on the host UI
# thread (FindWindowExW under HWND_MESSAGE proved unreliable), and sends
# kLatencyDumpMessage (0x802B) while the host is foreground — edge-triggered
# on each foreground acquisition (every Alt+Tab return), plus a final dump on
# focus loss and a periodic re-dump every $PeriodicSec while held. A
# HWND_BROADCAST send accompanies every dump as a fallback.
[CmdletBinding()]
param(
  [string]$HostTitlePattern = 'LLM IME Dedicated Host',
  [string]$Log = '',
  [int]$IntervalSec = 2,
  [int]$PeriodicSec = 30,
  [int]$MaxMinutes = 40
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
if (-not $Log) { $Log = Join-Path $env:TEMP 'm20-dump-monitor.log' }

if (-not ('M20DumpMon3' -as [type])) {
  Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class M20DumpMon3 {
  public delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  [DllImport("user32.dll")] public static extern bool EnumThreadWindows(uint tid, EnumProc cb, IntPtr lParam);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassNameW(IntPtr hWnd, StringBuilder text, int maxCount);
  [DllImport("user32.dll")] public static extern IntPtr SendMessageTimeoutW(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam, uint flags, uint timeout, out IntPtr result);
}
"@
}

$kLatencyDumpMessage = 0x802B

function Write-MonLog([string]$message) {
  Add-Content -LiteralPath $Log `
    -Value ("[{0}] {1}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss.fff'), $message) `
    -Encoding UTF8
}

function Find-HostProcess([string]$pattern) {
  return @(Get-Process | Where-Object {
      $_.MainWindowHandle -ne [IntPtr]::Zero -and $_.MainWindowTitle -match $pattern
    } | Select-Object -First 1)
}

function Find-ImeMessageWindows($proc) {
  # v4: enumerate ALL threads of the host process — the IME message window
  # was absent from the UI-thread enumeration on host 22696 while the text
  # service was demonstrably active (BackendWorker op lines flowing).
  $script:hits = New-Object System.Collections.Generic.List[IntPtr]
  $cb = [M20DumpMon3+EnumProc] {
    param($hWnd, $lParam)
    $sb = New-Object System.Text.StringBuilder 256
    [M20DumpMon3]::GetClassNameW($hWnd, $sb, 256) | Out-Null
    if ($sb.ToString() -eq 'LlmImeBackendWindow') { $script:hits.Add($hWnd) }
    return $true
  }
  foreach ($t in $proc.Threads) {
    [M20DumpMon3]::EnumThreadWindows([uint32]$t.Id, $cb, [IntPtr]::Zero) | Out-Null
  }
  return $script:hits
}

function Send-Dump($windows, [string]$reason) {
  foreach ($h in $windows) {
    $r = [IntPtr]::Zero
    [M20DumpMon3]::SendMessageTimeoutW($h, $kLatencyDumpMessage, [IntPtr]::Zero, [IntPtr]::Zero, 0, 2000, [ref]$r) | Out-Null
  }
  $rb = [IntPtr]::Zero
  [M20DumpMon3]::SendMessageTimeoutW([IntPtr]65535, $kLatencyDumpMessage, [IntPtr]::Zero, [IntPtr]::Zero, 2, 2000, [ref]$rb) | Out-Null
  Write-MonLog ("DUMP sent to {0} window(s) + broadcast: {1}" -f $windows.Count, $reason)
}

$deadline = (Get-Date).AddMinutes($MaxMinutes)
$lastForeground = $false
$lastWindowCount = -1
$lastPeriodic = [DateTime]::MinValue
Write-MonLog ("monitor v3 start pattern='{0}' interval={1}s periodic={2}s max={3}min" -f $HostTitlePattern, $IntervalSec, $PeriodicSec, $MaxMinutes)

while ((Get-Date) -lt $deadline) {
  Start-Sleep -Milliseconds ($IntervalSec * 1000)
  $hosts = Find-HostProcess $HostTitlePattern
  if ($hosts.Count -eq 0) {
    if ($lastWindowCount -ne -2) { Write-MonLog 'host window not found' ; $lastWindowCount = -2 }
    $lastForeground = $false
    continue
  }
  $hostProc = $hosts[0]
  $hostHwnd = $hostProc.MainWindowHandle
  $windows = Find-ImeMessageWindows $hostProc
  if ($windows.Count -ne $lastWindowCount) {
    Write-MonLog ("pid={0} LlmImeBackendWindow count={1}" -f $hostProc.Id, $windows.Count)
    $lastWindowCount = $windows.Count
  }
  $isForeground = ([M20DumpMon3]::GetForegroundWindow() -eq $hostHwnd)
  if ($isForeground -and $windows.Count -gt 0) {
    if (-not $lastForeground) {
      Send-Dump $windows 'host foreground acquired (edge)'
    } elseif ((Get-Date) -ge $lastPeriodic.AddSeconds($PeriodicSec)) {
      Send-Dump $windows 'periodic re-dump while held'
    }
    $lastPeriodic = Get-Date
  } elseif (-not $isForeground -and $lastForeground -and $windows.Count -gt 0) {
    Send-Dump $windows 'host lost focus (final capture)'
  }
  $lastForeground = $isForeground
}
Write-MonLog 'monitor exited (deadline)'