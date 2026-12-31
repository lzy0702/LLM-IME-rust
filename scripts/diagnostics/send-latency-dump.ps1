# Send kLatencyDumpMessage (WM_APP + 43 = 0x802B) to every LlmImeBackendWindow
# message window in this session, triggering LatencyTrace::DumpNow in each
# owning host process. Message-only windows are enumerated under HWND_MESSAGE.
[CmdletBinding()]
param(
  [int]$TimeoutSec = 20,
  [string]$LogFile = ''
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

if (-not ('LlmImeDumpMsg' -as [type])) {
  Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class LlmImeDumpMsg {
  [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  public static extern IntPtr FindWindowExW(IntPtr parent, IntPtr childAfter, string className, string windowTitle);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  public static extern IntPtr SendMessageTimeoutW(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam, uint flags, uint timeout, out IntPtr result);
  [DllImport("user32.dll")]
  public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
}
"@
}

$HWND_MESSAGE = [IntPtr](-3)
$kLatencyDumpMessage = 0x802B
$deadline = (Get-Date).AddSeconds($TimeoutSec)
$windows = @()
while ($true) {
  $windows = @()
  $childAfter = [IntPtr]::Zero
  while ($true) {
    $hwnd = [LlmImeDumpMsg]::FindWindowExW($HWND_MESSAGE, $childAfter, 'LlmImeBackendWindow', $null)
    if ($hwnd -eq [IntPtr]::Zero) { break }
    $windows += $hwnd
    $childAfter = $hwnd
  }
  if ($windows.Count -gt 0 -or (Get-Date) -gt $deadline) { break }
  Start-Sleep -Milliseconds 500
}

$lines = New-Object System.Collections.Generic.List[string]
foreach ($hwnd in $windows) {
  $pid2 = 0u
  [LlmImeDumpMsg]::GetWindowThreadProcessId($hwnd, [ref]$pid2) | Out-Null
  $result = [IntPtr]::Zero
  $ret = [LlmImeDumpMsg]::SendMessageTimeoutW($hwnd, $kLatencyDumpMessage, [IntPtr]::Zero, [IntPtr]::Zero, 0, 2000, [ref]$result)
  $line = ("[{0}] dump hwnd={1} pid={2} sent=1" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss.fff'), $hwnd, $pid2)
  Write-Output $line
  $lines.Add($line)
}
if ($windows.Count -eq 0) {
  $line = ("[{0}] dump no LlmImeBackendWindow found within {1}s" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss.fff'), $TimeoutSec)
  Write-Output $line
  $lines.Add($line)
}
if ($LogFile) { Add-Content -LiteralPath $LogFile -Value $lines -Encoding UTF8 }