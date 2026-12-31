# Bring a window to the foreground for focus-switch scenarios (no key input is
# sent here; the IME only sees what inject-keys.ps1 injects into the
# foreground window).
[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)][string]$TitlePattern,
  [int]$ProcessId = 0
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

if (-not ('LlmImeActivate' -as [type])) {
  Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class LlmImeActivate {
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int cmd);
  [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
  [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint idAttach, uint idAttachTo, bool attach);
}
"@
}

$candidates = @(Get-Process | Where-Object {
    $_.MainWindowHandle -ne [IntPtr]::Zero -and
    ($_.MainWindowTitle -match $TitlePattern) -and
    ($ProcessId -eq 0 -or $_.Id -eq $ProcessId)
  })
if ($candidates.Count -eq 0) { throw "no window matching '$TitlePattern' (pid filter $ProcessId)" }
$proc = $candidates[0]
$hwnd = $proc.MainWindowHandle

if ([LlmImeActivate]::IsIconic($hwnd)) { [LlmImeActivate]::ShowWindow($hwnd, 9) | Out-Null }
$fg = [LlmImeActivate]::GetForegroundWindow()
$fgPid = 0u; $fgTid = [LlmImeActivate]::GetWindowThreadProcessId($fg, [ref]$fgPid)
$myTid = [LlmImeActivate]::GetCurrentThreadId()
[LlmImeActivate]::AttachThreadInput($myTid, $fgTid, $true) | Out-Null
[LlmImeActivate]::SetForegroundWindow($hwnd) | Out-Null
[LlmImeActivate]::AttachThreadInput($myTid, $fgTid, $false) | Out-Null
Start-Sleep -Milliseconds 300
$now = [LlmImeActivate]::GetForegroundWindow()
$ok = ($now -eq $hwnd)
Write-Output ("[{0}] activate pid={1} title='{2}' hwnd={3} foreground_ok={4}" -f
  (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $proc.Id, $proc.MainWindowTitle, $hwnd, $ok)
if (-not $ok) { throw "foreground activation failed for pid=$($proc.Id)" }