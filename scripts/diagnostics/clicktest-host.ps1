$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class M20Click {
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int x; public int y; }
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int l; public int t; public int r; public int b; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [StructLayout(LayoutKind.Sequential)]
  public struct MOUSEINPUT { public int dx; public int dy; public uint mouseData; public uint flags; public uint time; public UIntPtr extraInfo; }
  [StructLayout(LayoutKind.Sequential)]
  public struct KEYBDINPUT { public ushort vk; public ushort scan; public uint flags; public uint time; public UIntPtr extraInfo; }
  [StructLayout(LayoutKind.Sequential)]
  public struct INPUT { public uint type; public UIntPtr union0; public MOUSEINPUT mi; public UIntPtr union1; }
  [DllImport("user32.dll")] public static extern uint SendInput(uint n, INPUT[] a, int size);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr parent, IntPtr childAfter, string cls, string title);
}
"@
$proc = Get-Process -Id 26040 -ErrorAction SilentlyContinue
if (-not $proc) { 'HOST GONE (26040)'; exit }
$h = $proc.MainWindowHandle
$rect = New-Object M20Click+RECT
[M20Click]::GetWindowRect($h, [ref]$rect) | Out-Null
"host hwnd=$h visible=$([M20Click]::IsWindowVisible($h)) rect=($($rect.l),$($rect.t))-($($rect.r),$($rect.b))"
$cx = [int](($rect.l + $rect.r) / 2)
$cy = [int](($rect.t + $rect.b) / 2)
[M20Click]::SetCursorPos($cx, $cy) | Out-Null
Start-Sleep -Milliseconds 300
$down = New-Object M20Click+INPUT
$down.type = 0
$down.mi.flags = 2
[M20Click]::SendInput(1, @($down), [Runtime.InteropServices.Marshal]::SizeOf([type][M20Click+INPUT])) | Out-Null
Start-Sleep -Milliseconds 80
$up = New-Object M20Click+INPUT
$up.type = 0
$up.mi.flags = 4
[M20Click]::SendInput(1, @($up), [Runtime.InteropServices.Marshal]::SizeOf([type][M20Click+INPUT])) | Out-Null
Start-Sleep -Seconds 2
$fg = [M20Click]::GetForegroundWindow()
$fgPid = 0u
[M20Click]::GetWindowThreadProcessId($fg, [ref]$fgPid) | Out-Null
"after_click fg=$fg pid=$fgPid is_host=$($fg -eq $h)"
$w = [M20Click]::FindWindowExW([IntPtr](-3), [IntPtr]::Zero, 'LlmImeBackendWindow', $null)
"ime_msgwin=$w"
Start-Sleep -Seconds 2
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class M20ClickEnum {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumThreadWindows(uint tid, EnumProc cb, IntPtr l);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
}
"@
$tid = 0u
[M20ClickEnum]::GetWindowThreadProcessId($h, [ref]$tid) | Out-Null
$hits = New-Object System.Collections.Generic.List[string]
$cb = [M20ClickEnum+EnumProc]{ param($hh,$ll) $sb=New-Object Text.StringBuilder 256; [M20ClickEnum]::GetClassNameW($hh,$sb,256)|Out-Null; $hits.Add($sb.ToString()); return $true }
[M20ClickEnum]::EnumThreadWindows($tid, $cb, [IntPtr]::Zero) | Out-Null
"ui_tid=$tid windows=$($hits.Count) classes=$($hits -join '|')"
$H = '<verify-root>/gui-latency/data-host/diagnostics/frontend.log'
$lines = Get-Content $H -ErrorAction SilentlyContinue
"host_log_lines=$($lines.Count)"
$lines | Select-Object -Last 6 | ForEach-Object { $_ }
'== monitor tail =='
Get-Content '<verify-root>/gui-latency/dump-monitor.log' | Select-Object -Last 4