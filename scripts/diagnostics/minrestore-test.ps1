$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class M20MinRest {
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr parent, IntPtr childAfter, string cls, string title);
}
"@
$proc = Get-Process -Id 27484 -ErrorAction SilentlyContinue
if (-not $proc) { 'HOST GONE (27484)'; exit }
$h = $proc.MainWindowHandle
[M20MinRest]::ShowWindow($h, 6) | Out-Null
Start-Sleep -Milliseconds 700
[M20MinRest]::ShowWindow($h, 9) | Out-Null
Start-Sleep -Milliseconds 1500
$fg = [M20MinRest]::GetForegroundWindow()
$fgPid = 0u
[M20MinRest]::GetWindowThreadProcessId($fg, [ref]$fgPid) | Out-Null
"after_minrestore fg=$fg pid=$fgPid is_host=$($fg -eq $h)"
$w = [M20MinRest]::FindWindowExW([IntPtr](-3), [IntPtr]::Zero, 'LlmImeBackendWindow', $null)
"ime_msgwin=$w"
& '<repo>/.tower/worktrees/wt-20/scripts/diagnostics/inject-keys.ps1' -Steps n,i,h,a,o,s,h,i,j,e -RateMs 150 -LogFile '<verify-root>/gui-latency/selftest-inject7.log' | Select-Object -Last 1
Start-Sleep -Seconds 4
$H = '<verify-root>/gui-latency/data-host/diagnostics/frontend.log'
$lines = Get-Content $H -ErrorAction SilentlyContinue
"host_log_lines=$($lines.Count)"
"gen1plus=$(($lines | Select-String 'LLM IME backend' | Where-Object { $_.Line -notmatch 'generation=0 ' }).Count)"
"chains=$(($lines | Select-String 'LLM IME latency chain').Count)"
$lines | Select-Object -Last 8 | ForEach-Object { $_ }
'== host-events tail =='
Get-Content '<verify-root>/gui-latency/host-events.log' | Select-Object -Last 6
'== monitor tail =='
Get-Content '<verify-root>/gui-latency/dump-monitor.log' | Select-Object -Last 5