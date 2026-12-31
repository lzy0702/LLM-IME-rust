# Paced SendInput key injection into the foreground window. The IME sees
# ordinary VK key events (KeyDown records them). Tokens: sp, enter, bksp, tab,
# esc, del, pgup, pgdn, home, end, lwin, rwin, lctrl, lalt, lshift;
# single chars a-z / 0-9 are literal.
# Rate is the target interval between key presses in milliseconds; the actual
# per-key interval is logged so pacing drift stays visible.
[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)][string[]]$Steps,
  [double]$RateMs = 150,
  [string]$LogFile = ''
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

if (-not ('LlmImeKeyInj' -as [type])) {
  Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class LlmImeKeyInj {
  [StructLayout(LayoutKind.Sequential)]
  public struct MOUSEINPUT { public int dx; public int dy; public uint mouseData; public uint flags; public uint time; public UIntPtr extraInfo; }
  [StructLayout(LayoutKind.Sequential)]
  public struct KEYBDINPUT { public ushort vk; public ushort scan; public uint flags; public uint time; public UIntPtr extraInfo; }
  // Overlapping union: Sequential would sum mi/ki sizes (64) and break the
  // cbSize=40 contract SendInput expects on x64.
  [StructLayout(LayoutKind.Explicit)]
  public struct INPUTUNION {
    [FieldOffset(0)] public MOUSEINPUT mi;
    [FieldOffset(0)] public KEYBDINPUT ki;
  }
  [StructLayout(LayoutKind.Sequential)]
  public struct INPUT { public uint type; public INPUTUNION u; }
  [DllImport("user32.dll", SetLastError = true)]
  public static extern uint SendInput(uint n, INPUT[] inputs, int size);
  [DllImport("user32.dll")]
  public static extern ushort MapVirtualKeyW(uint vk, uint mapType);
}
"@
}

function Resolve-Vk([string]$token) {
  switch ($token) {
    'sp' { return 0x20 }
    'enter' { return 0x0D }
    'bksp' { return 0x08 }
    'tab' { return 0x09 }
    'esc' { return 0x1B }
    'del' { return 0x2E }
    'pgup' { return 0x21 }
    'pgdn' { return 0x22 }
    'home' { return 0x24 }
    'end' { return 0x23 }
    'lwin' { return 0x5B }
    'rwin' { return 0x5C }
    'lctrl' { return 0xA2 }
    'lalt' { return 0xA4 }
    'lshift' { return 0xA0 }
  }
  if ($token.Length -eq 1 -and $token -match '[a-zA-Z0-9]') { return [int][char]::ToUpper($token[0]) }
  throw "unknown key token: $token"
}

function Send-Events($vkFlags) {
  $inputs = @()
  foreach ($vf in $vkFlags) {
    $vk = [ushort]$vf[0]
    $flags = [uint32]$vf[1]
    $scan = [LlmImeKeyInj]::MapVirtualKeyW($vk, 0)
    $ev = New-Object LlmImeKeyInj+INPUT
    $ev.type = 1
    $ev.u.ki.vk = $vk; $ev.u.ki.scan = $scan; $ev.u.ki.flags = $flags
    $inputs += $ev
  }
  $sent = [LlmImeKeyInj]::SendInput([uint32]$inputs.Length, $inputs, [Runtime.InteropServices.Marshal]::SizeOf([type][LlmImeKeyInj+INPUT]))
  if ($sent -ne $inputs.Length) { throw "SendInput sent $sent/$($inputs.Length)" }
}

function Send-Key([ushort]$vk) {
  Send-Events @(
    @([int]$vk, 0),
    @([int]$vk, 2)
  )
}

$lines = New-Object System.Collections.Generic.List[string]
function Log([string]$m) {
  $line = ("[{0}] {1}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss.fff'), $m)
  Write-Output $line
  $lines.Add($line)
}

Log ("inject start steps={0} target_rate_ms={1}" -f $Steps.Count, $RateMs)
$sw = [System.Diagnostics.Stopwatch]::StartNew()
$lastMs = 0.0
$intervals = New-Object System.Collections.Generic.List[double]
for ($i = 0; $i -lt $Steps.Count; $i++) {
  $targetMs = ($i + 1) * $RateMs
  while ($sw.Elapsed.TotalMilliseconds -lt $targetMs) { Start-Sleep -Milliseconds 2 }
  $step = $Steps[$i]
  if ($step.Contains('>')) {
    $mod, $key = $step.Split('>')
    $modVk = [int](Resolve-Vk $mod)
    $keyVk = [int](Resolve-Vk $key)
    Send-Events @(
      @($modVk, 0),
      @($keyVk, 0),
      @($keyVk, 2),
      @($modVk, 2)
    )
  } else {
    Send-Key (Resolve-Vk $step)
  }
  $nowMs = $sw.Elapsed.TotalMilliseconds
  $interval = $nowMs - $lastMs
  $lastMs = $nowMs
  $intervals.Add($interval)
  Log ("step[{0}]={1} actual_interval_ms={2:F1}" -f $i, $Steps[$i], $interval)
}
$sw.Stop()
$sorted = @($intervals | Sort-Object)
$mean = ($intervals | Measure-Object -Average).Average
Log ("inject done n={0} elapsed_ms={1:F0} mean_interval_ms={2:F1} min_ms={3:F1} max_ms={4:F1}" -f
  $Steps.Count, $sw.Elapsed.TotalMilliseconds, $mean, $sorted[0], $sorted[-1])

if ($LogFile) {
  Add-Content -LiteralPath $LogFile -Value $lines -Encoding UTF8
}