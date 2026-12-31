$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class M20SelfTest4 {
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, System.Text.StringBuilder t, int n);
  [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
  [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool attach);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
  [DllImport("user32.dll")] public static extern IntPtr PostMessageW(IntPtr h, uint msg, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern uint MapVirtualKeyW(uint vk, uint m);
}
"@

$p = Get-Process -Id 65200 -ErrorAction SilentlyContinue
if (-not $p) { 'HOST GONE'; exit }
$hostH = $p.MainWindowHandle
"host hwnd=$hostH"

$fg = [M20SelfTest4]::GetForegroundWindow()
$fgPid = 0u
[M20SelfTest4]::GetWindowThreadProcessId($fg, [ref]$fgPid) | Out-Null
$sb = New-Object System.Text.StringBuilder 256
[M20SelfTest4]::GetWindowTextW($fg, $sb, 256) | Out-Null
"cur_fg hwnd=$fg pid=$fgPid title=[$($sb.ToString())]"

$fgTid = 0u
[M20SelfTest4]::GetWindowThreadProcessId($fg, [ref]$fgTid) | Out-Null
$myTid = [M20SelfTest4]::GetCurrentThreadId()
[M20SelfTest4]::AttachThreadInput($myTid, $fgTid, $true) | Out-Null
[M20SelfTest4]::ShowWindow($hostH, 9) | Out-Null
[M20SelfTest4]::SetForegroundWindow($hostH) | Out-Null
Start-Sleep -Milliseconds 60
$ok = ([M20SelfTest4]::GetForegroundWindow() -eq $hostH)
[M20SelfTest4]::AttachThreadInput($fgTid, $myTid, $false) | Out-Null
"tight_fg_ok=$ok"

if (-not $ok) {
  'fallback: PostMessage WM_KEYDOWN/UP to host'
  foreach ($ch in 'nihaoshijie'.ToCharArray()) {
    $vk = [int][char]::ToUpper($ch)
    $scan = [M20SelfTest4]::MapVirtualKeyW([uint32]$vk, 0)
    [M20SelfTest4]::PostMessageW($hostH, 0x100, [IntPtr]$vk, [IntPtr](1 -bor ($scan -shl 16))) | Out-Null
    Start-Sleep -Milliseconds 120
    [M20SelfTest4]::PostMessageW($hostH, 0x101, [IntPtr]$vk, [IntPtr](1 -bor ($scan -shl 16) -bor 0xC0000000)) | Out-Null
    Start-Sleep -Milliseconds 30
  }
}

Start-Sleep -Seconds 5
$H = '<verify-root>/gui-latency/data-host/diagnostics/frontend.log'
if (Test-Path $H) {
  $lines = Get-Content $H
  "host_log_lines=$($lines.Count)"
  "gen1plus=$(($lines | Select-String 'generation=[1-9]').Count)"
  "chains=$(($lines | Select-String 'LLM IME latency chain').Count)"
  $lines | Select-String 'LLM IME latency chain' | Select-Object -First 4 | ForEach-Object { $_.Line.Substring(0, [Math]::Min(150, $_.Line.Length)) }
} else { 'no host log' }