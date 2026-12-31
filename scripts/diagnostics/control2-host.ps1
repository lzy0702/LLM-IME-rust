$ErrorActionPreference = 'Continue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class M20Ctl2 {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr parent, IntPtr childAfter, string cls, string title);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr CreateWindowExW(uint ex, string cls, string title, uint style, int x, int y, int w, int h, IntPtr parent, IntPtr menu, IntPtr inst, IntPtr param);
  [DllImport("user32.dll")] public static extern bool DestroyWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern int RegisterClassW(ref WNDCLASSW c);
  [DllImport("user32.dll")] public static extern IntPtr SendMessageTimeoutW(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam, uint flags, uint timeout, out IntPtr result);
  [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)]
  public struct WNDCLASSW { public uint style; public IntPtr lpfnWndProc; public int cbClsExtra; public int cbWndExtra; public IntPtr hInstance; public IntPtr hIcon; public IntPtr hCursor; public IntPtr hbrBackground; public string lpszMenuName; public string lpszClassName; }
}
"@

$identity = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
"elevated=" + $identity.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)

$wc = New-Object M20Ctl2+WNDCLASSW
$wc.lpszClassName = 'M20TestMsgWin2'
$atom = [M20Ctl2]::RegisterClassW([ref]$wc)
"class_atom=$atom"
$t = [M20Ctl2]::CreateWindowExW(0, 'M20TestMsgWin2', 'M20 Test 2', 0, 10, 10, 100, 50, [IntPtr](-3), [IntPtr]::Zero, [IntPtr]::Zero, [IntPtr]::Zero)
"test_msgwin=$t"
$f1 = [M20Ctl2]::FindWindowExW([IntPtr](-3), [IntPtr]::Zero, 'M20TestMsgWin2', $null)
"find_test_by_class=$f1"
$f2 = [M20Ctl2]::FindWindowExW([IntPtr](-3), [IntPtr]::Zero, $null, 'LLM IME backend')
"find_ime_by_title=$f2"
$f3 = [M20Ctl2]::FindWindowExW([IntPtr](-3), [IntPtr]::Zero, 'LlmImeBackendWindow', $null)
"find_ime_by_class=$f3"

$H = '<verify-root>/gui-latency/data-host/diagnostics/frontend.log'
$before = (Get-Content $H -ErrorAction SilentlyContinue).Count
"host_log_before=$before"
$r = [IntPtr]::Zero
$rc = [M20Ctl2]::SendMessageTimeoutW([IntPtr]65535, 0x802B, [IntPtr]::Zero, [IntPtr]::Zero, 2, 2000, [ref]$r)
"broadcast_rc=$rc result=$r"
Start-Sleep -Seconds 2
$after = (Get-Content $H -ErrorAction SilentlyContinue).Count
"host_log_after=$after"
Get-Content $H | Select-String 'LLM IME latency' | Select-Object -First 6 | ForEach-Object { $_.Line.Substring(0, [Math]::Min(140, $_.Line.Length)) }
if ($t -ne [IntPtr]::Zero) { [M20Ctl2]::DestroyWindow($t) | Out-Null }