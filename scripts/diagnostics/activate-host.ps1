# Bring the dedicated M20 host window to the foreground by PID (title-agnostic):
# enumerate top-level windows for the pid, restore, tap Alt (releases the
# foreground lock), then SetForegroundWindow. Reports hwnd/title/visibility/fg.
[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)][int]$ProcessId
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

if (-not ('M20ActivateHost' -as [type])) {
  Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class M20ActivateHost {
  public delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc lpEnumFunc, IntPtr lParam);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr hWnd, StringBuilder text, int maxCount);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int cmd);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern uint SendInput(uint nInputs, INPUT[] pInputs, int cbSize);
  [StructLayout(LayoutKind.Sequential)]
  public struct MOUSEINPUT { public int dx; public int dy; public uint mouseData; public uint flags; public uint time; public UIntPtr extraInfo; }
  [StructLayout(LayoutKind.Sequential)]
  public struct KEYBDINPUT { public ushort vk; public ushort scan; public uint flags; public uint time; public UIntPtr extraInfo; }
  [StructLayout(LayoutKind.Sequential)]
  public struct INPUT { public uint type; public UIntPtr union0; public KEYBDINPUT ki; public UIntPtr union1; }
}
"@
}

$proc = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
if (-not $proc) { throw "process $ProcessId not found" }

$targets = New-Object System.Collections.Generic.List[IntPtr]
$callback = [M20ActivateHost+EnumProc] {
  param($hWnd, $lParam)
  $pid2 = 0u
  [M20ActivateHost]::GetWindowThreadProcessId($hWnd, [ref]$pid2) | Out-Null
  if ($pid2 -eq $ProcessId) { $targets.Add($hWnd) }
  return $true
}
[M20ActivateHost]::EnumWindows($callback, [IntPtr]::Zero) | Out-Null

foreach ($h in $targets) {
  $sb = New-Object System.Text.StringBuilder 256
  [M20ActivateHost]::GetWindowTextW($h, $sb, 256) | Out-Null
  Write-Output ("win hwnd={0} visible={1} title=[{2}]" -f $h, [M20ActivateHost]::IsWindowVisible($h), $sb.ToString())
}
if ($targets.Count -eq 0) { throw "no top-level window for pid $ProcessId" }

$hWnd = $targets[0]
[M20ActivateHost]::ShowWindow($hWnd, 9) | Out-Null
$alt = New-Object M20ActivateHost+INPUT
$alt.type = 1
$alt.ki.vk = 0x12
[M20ActivateHost]::SendInput(1, @($alt), [Runtime.InteropServices.Marshal]::SizeOf([type][M20ActivateHost+INPUT])) | Out-Null
$alt2 = New-Object M20ActivateHost+INPUT
$alt2.type = 2
$alt2.ki.vk = 0x12
[M20ActivateHost]::SendInput(1, @($alt2), [Runtime.InteropServices.Marshal]::SizeOf([type][M20ActivateHost+INPUT])) | Out-Null
Start-Sleep -Milliseconds 150
[M20ActivateHost]::SetForegroundWindow($hWnd) | Out-Null
Start-Sleep -Milliseconds 400
$fg = [M20ActivateHost]::GetForegroundWindow()
Write-Output ("[{0}] activate pid={1} hwnd={2} fg_ok={3}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss.fff'), $ProcessId, $hWnd, ($fg -eq $hWnd))