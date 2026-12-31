# M20 dedicated GUI text host (R1 rework, v5): a fresh-PID WinForms TextBox
# host for the IME. The launcher must set LLM_IME_LATENCY_DUMP=both and
# LLM_IME_DATA_DIR before starting this script; the host records pid/env/
# loaded DLL plus focus and typing events so latency chains correlate with
# focus switches. Self-activation uses AttachThreadInput + TopMost dance
# (proven against the foreground lock; v4 without attach never broke it)
# with a 400ms settle before detach. The watchdog discovers the IME message
# window via EnumThreadWindows on the host UI thread (FindWindowExW under
# HWND_MESSAGE proved unreliable); v7 logs state only — the recovery cycle
# itself churned TSF focus (507 show=0 lines per 20min) without persisting
# the window, so a natural user click is the clean activation path.
# No new dependencies (WinForms ships with pwsh 7 on Windows).
[CmdletBinding()]
param(
  [string]$EventLog = ''
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
if (-not $EventLog) { $EventLog = Join-Path $env:TEMP 'm20-host-events.log' }

function Write-HostEvent([string]$message) {
  Add-Content -LiteralPath $EventLog `
    -Value ("[{0}] {1}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss.fff'), $message) `
    -Encoding UTF8
}

Write-HostEvent ("host start pid={0} dump_env=[{1}] data_dir=[{2}]" -f `
  $PID, $env:LLM_IME_LATENCY_DUMP, $env:LLM_IME_DATA_DIR)

Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
if (-not ('M20HostWin5' -as [type])) {
  Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class M20HostWin5 {
  public delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
  [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint idAttach, uint idAttachTo, bool attach);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int cmd);
  [DllImport("user32.dll")] public static extern bool EnumThreadWindows(uint tid, EnumProc cb, IntPtr lParam);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassNameW(IntPtr hWnd, StringBuilder text, int maxCount);
  [DllImport("user32.dll")] public static extern IntPtr SendMessageTimeoutW(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam, uint flags, uint timeout, out IntPtr result);
}
"@
}

$form = New-Object System.Windows.Forms.Form
$form.Text = 'LLM IME Dedicated Host (M20)'
$form.StartPosition = 'CenterScreen'
$form.ClientSize = New-Object System.Drawing.Size(760, 420)
$tb = New-Object System.Windows.Forms.TextBox
$tb.Multiline = $true
$tb.Dock = [System.Windows.Forms.DockStyle]::Fill
$tb.Font = New-Object System.Drawing.Font('Microsoft YaHei', 16)
$tb.AcceptsReturn = $true
$form.Controls.Add($tb)

$script:firstTextLogged = $false

function Write-ImeModules([string]$where) {
  $mods = (Get-Process -Id $PID).Modules |
    Where-Object { $_.ModuleName -like 'LlmIme*' } |
    ForEach-Object FileName
  Write-HostEvent ("host ime modules ({0})={1}" -f $where, (($mods | Sort-Object -Unique) -join ','))
}

function Find-ImeMessageWindow {
  # v9: enumerate ALL threads of this process — the message window was
  # absent from UI-thread enumeration while the service was demonstrably
  # active (external monitors kept count=0 during the user session).
  $script:msgwinHit = [IntPtr]::Zero
  $proc = Get-Process -Id $PID
  foreach ($t in $proc.Threads) {
    $cb = [M20HostWin5+EnumProc] {
      param($hWnd, $lParam)
      $sb = New-Object System.Text.StringBuilder 256
      [M20HostWin5]::GetClassNameW($hWnd, $sb, 256) | Out-Null
      if ($sb.ToString() -eq 'LlmImeBackendWindow') { $script:msgwinHit = $hWnd }
      return $true
    }
    [M20HostWin5]::EnumThreadWindows([uint32]$t.Id, $cb, [IntPtr]::Zero) | Out-Null
    if ($script:msgwinHit -ne [IntPtr]::Zero) { break }
  }
  return $script:msgwinHit
}

function Invoke-ActivationDance([string]$why) {
  $h = $form.Handle
  if ([M20HostWin5]::GetForegroundWindow() -eq $h) { return $true }
  $fgPid = 0u
  $fgTid = [M20HostWin5]::GetWindowThreadProcessId([M20HostWin5]::GetForegroundWindow(), [ref]$fgPid)
  $myTid = [M20HostWin5]::GetCurrentThreadId()
  [M20HostWin5]::AttachThreadInput($myTid, $fgTid, $true) | Out-Null
  [M20HostWin5]::ShowWindow($h, 9) | Out-Null
  $form.TopMost = $true
  $form.Activate()
  $form.BringToFront()
  [M20HostWin5]::SetForegroundWindow($h) | Out-Null
  $form.TopMost = $false
  Start-Sleep -Milliseconds 400
  $ok = ([M20HostWin5]::GetForegroundWindow() -eq $h)
  [M20HostWin5]::AttachThreadInput($fgTid, $myTid, $false) | Out-Null
  Write-HostEvent ("activation dance ({0}) ok={1}" -f $why, $ok)
  return $ok
}

$form.Add_Shown({
  $tb.Focus() | Out-Null
  Write-HostEvent 'host shown; textbox focused'
  Write-ImeModules 'shown'

  $script:actTimer = New-Object System.Windows.Forms.Timer
  $script:actTimer.Interval = 2000
  $script:actTimer.Add_Tick({
    if ([M20HostWin5]::GetForegroundWindow() -eq $form.Handle) {
      $script:actTimer.Stop()
      $script:actTimer.Dispose()
      Write-HostEvent 'host foreground acquired (activation timer)'
      # v8: no post-fg minimize+restore — the churn deactivated the text
      # service (message window destroyed, DumpNow undeliverable). Let the
      # dance's own focus activation stand; the service/window must persist.
      return
    }
    Invoke-ActivationDance 'pre-foreground' | Out-Null
  })
  $script:actTimer.Start()

  $script:watchTimer = New-Object System.Windows.Forms.Timer
  $script:watchTimer.Interval = 5000
  $script:zombieTicks = 0
  $script:watchTimer.Add_Tick({
    $w = Find-ImeMessageWindow
    $fgIsHost = ([M20HostWin5]::GetForegroundWindow() -eq $form.Handle)
    Write-HostEvent ("watchdog msgwin={0} fg_is_host={1}" -f ($w -ne [IntPtr]::Zero), $fgIsHost)
    # v9: auto-dump whenever the message window exists — the ring must reach
    # disk during any fg=host window before a later Deactivate destroys it.
    if ($w -ne [IntPtr]::Zero) {
      $rd = [IntPtr]::Zero
      [M20HostWin5]::SendMessageTimeoutW($w, 0x802B, [IntPtr]::Zero, [IntPtr]::Zero, 0, 2000, [ref]$rd) | Out-Null
      Write-HostEvent 'watchdog auto-dump sent'
    }
    if ($fgIsHost -and ($w -eq [IntPtr]::Zero)) {
      $script:zombieTicks++
    } else {
      $script:zombieTicks = 0
    }
  })
  $script:watchTimer.Start()
  Write-HostEvent 'activation + watchdog timers started (2s/5s)'
})
$tb.Add_GotFocus({
  Write-HostEvent 'textbox gotfocus'
  Write-ImeModules 'gotfocus'
})
$tb.Add_LostFocus({ Write-HostEvent 'textbox lostfocus' })
$tb.Add_TextChanged({
  Write-HostEvent ("text changed len={0}" -f $tb.Text.Length)
  if (-not $script:firstTextLogged) {
    $script:firstTextLogged = $true
    Write-ImeModules 'first-text'
  }
})
$form.Add_FormClosing({ Write-HostEvent ("host closing; final text len={0}" -f $tb.Text.Length) })

Write-HostEvent 'entering message loop'
[System.Windows.Forms.Application]::Run($form)
Write-HostEvent 'host exited'