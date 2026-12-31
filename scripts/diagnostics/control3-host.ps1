$ErrorActionPreference = 'Continue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class M20Ctl3 {
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr parent, IntPtr childAfter, string cls, string title);
  [DllImport("user32.dll")] public static extern IntPtr SendMessageTimeoutW(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam, uint flags, uint timeout, out IntPtr result);
}
"@
try {
  $f2 = [M20Ctl3]::FindWindowExW([IntPtr](-3), [IntPtr]::Zero, $null, 'LLM IME backend')
  "find_ime_by_title=$f2"
  $f3 = [M20Ctl3]::FindWindowExW([IntPtr](-3), [IntPtr]::Zero, 'LlmImeBackendWindow', $null)
  "find_ime_by_class=$f3"
  $H = '<verify-root>/gui-latency/data-host/diagnostics/frontend.log'
  $before = (Get-Content $H -ErrorAction SilentlyContinue).Count
  "host_log_before=$before"
  $r = [IntPtr]::Zero
  $rc = [M20Ctl3]::SendMessageTimeoutW([IntPtr]65535, 0x802B, [IntPtr]::Zero, [IntPtr]::Zero, 2, 2000, [ref]$r)
  "broadcast_rc=$rc"
  Start-Sleep -Seconds 2
  $after = (Get-Content $H -ErrorAction SilentlyContinue).Count
  "host_log_after=$after"
  Get-Content $H | Select-String 'LLM IME latency' | Select-Object -First 6 | ForEach-Object { $_.Line.Substring(0, [Math]::Min(140, $_.Line.Length)) }
} catch {
  "ERROR: $_"
}