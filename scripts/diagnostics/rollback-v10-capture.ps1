# M20 v10 capture rollback (R2 review F3/F4 hardened): stop the host recorded
# in v10-host.pid after verifying process identity (pwsh + dedicated-host.ps1
# command line; PID-reuse safe - a foreign/stale pid is preserved, never
# killed blindly, and a failed stop is reported as FAIL), clear the HKCU COM
# CLSID override, delete any user-level LLM_IME_LATENCY_DUMP, broadcast
# WM_SETTINGCHANGE, re-enable the LLM IME profile via quit-for-update, then
# ASSERT with explicit pass/fail and a non-zero exit on any failure:
# live DLL sha256/size vs snapshot expectations, HKCU override absence,
# user env absence, backend health 200, profile reactivation.
[CmdletBinding()]
param(
  [string]$Wt = (Split-Path (Split-Path $PSScriptRoot -Parent) -Parent),
  [string]$VerifyDir = '<verify-root>\gui-latency',
  [string]$ExpectedSha256 = 'C50626ADE0E92F3FECB491DB0418F51FF9B43A5498B7489C6037C5067DFF469C',
  [string]$ExpectedSize = '748032'
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

function Get-Stamp { Get-Date -Format 'yyyy-MM-dd HH:mm:ss' }

$script:failures = 0
function Assert-Step([string]$name, [bool]$cond, [string]$detail = '') {
  if ($cond) {
    Write-Output ("[{0}] assert PASS {1} {2}" -f (Get-Stamp), $name, $detail)
  } else {
    $script:failures++
    Write-Output ("[{0}] assert FAIL {1} {2}" -f (Get-Stamp), $name, $detail)
  }
}

$pidFile = Join-Path $VerifyDir 'v10-host.pid'
if (Test-Path -LiteralPath $pidFile) {
  $hostPid = (Get-Content -LiteralPath $pidFile -Raw).Trim()
  if ($hostPid) {
    $proc = Get-Process -Id ([int]$hostPid) -ErrorAction SilentlyContinue
    if (-not $proc) {
      Assert-Step "host pid=$hostPid absent (already stopped)" $true
    } else {
      $cli = ''
      try {
        $cli = (Get-CimInstance Win32_Process -Filter "ProcessId=$hostPid").CommandLine
      } catch { $cli = "<cim-failed: $($_.Exception.Message)>" }
      $owned = ($proc.ProcessName -match '^pwsh$') -and ($cli -match 'dedicated-host\.ps1')
      if ($owned) {
        Stop-Process -Id ([int]$hostPid) -Force
        Start-Sleep -Milliseconds 600
        Assert-Step "host pid=$hostPid (pwsh+dedicated-host identity verified) stopped" `
          (-not (Get-Process -Id ([int]$hostPid) -ErrorAction SilentlyContinue))
      } else {
        # PID reuse / foreign process: preserve the scene, never kill blindly.
        Assert-Step "host pid=$hostPid owned-identity" $false `
          "name=$($proc.ProcessName) cli=$cli"
      }
    }
  }
  Remove-Item -LiteralPath $pidFile -Force -ErrorAction SilentlyContinue
} else {
  Write-Output ("[{0}] rollback: no pidfile at {1}" -f (Get-Stamp), $pidFile)
}

& (Join-Path $PSScriptRoot 'set-com-clsid-override.ps1') -Mode Clear | Out-Null
$eff = (Get-ItemProperty -LiteralPath 'Registry::HKEY_CLASSES_ROOT\CLSID\{EDF887C0-5E00-44DE-842D-EEC05C523EFF}\InprocServer32').'(default)'
Assert-Step 'com override effective=PF' `
  ($eff -eq 'C:\Program Files\llm-ime\frontend\LlmIme.dll') "effective=$eff"

reg delete 'HKCU\Environment' /v LLM_IME_LATENCY_DUMP /f 2>&1 | Out-Null
$userEnv = [Environment]::GetEnvironmentVariable('LLM_IME_LATENCY_DUMP', 'User')
Assert-Step 'user env LLM_IME_LATENCY_DUMP absent' ([string]::IsNullOrEmpty($userEnv)) "value=$userEnv"

Add-Type -TypeDefinition 'using System;using System.Runtime.InteropServices;public static class RbWm{[DllImport("user32.dll",CharSet=CharSet.Unicode)]public static extern IntPtr SendMessageTimeoutW(IntPtr hWnd,uint msg,IntPtr wParam,string lParam,uint flags,uint timeout,out IntPtr result);}'
$broadcast = [IntPtr]::Zero
[RbWm]::SendMessageTimeoutW([IntPtr]0xFFFF, 0x1A, [IntPtr]::Zero, 'Environment', 2, 5000, [ref]$broadcast) | Out-Null
Write-Output ("[{0}] rollback: WM_SETTINGCHANGE broadcast done" -f (Get-Stamp))

# 6>&1 merges the information stream (quit-for-update reports via Write-Host).
$qfu = & (Join-Path $Wt 'scripts\quit-for-update.ps1') -Reenable -Execute 6>&1 2>&1 | Out-String
Assert-Step 'profile reactivated (activate:0x0 or already enabled)' `
  ($qfu -match 'activate:0x00000000|already enabled')

$live = 'C:\Program Files\llm-ime\frontend\LlmIme.dll'
$hash = (Get-FileHash -LiteralPath $live -Algorithm SHA256).Hash
$size = (Get-Item -LiteralPath $live).Length
Assert-Step 'live sha256 == expected' ($hash -eq $ExpectedSha256) "got=$hash want=$ExpectedSha256"
Assert-Step 'live size == expected' ("$size" -eq $ExpectedSize) "got=$size want=$ExpectedSize"
$hkcuExists = Test-Path -LiteralPath 'HKCU:\Software\Classes\CLSID\{EDF887C0-5E00-44DE-842D-EEC05C523EFF}'
Assert-Step 'hkcu override key absent' (-not $hkcuExists)
$healthOk = $false
$healthDetail = ''
try {
  $health = Invoke-WebRequest -Uri 'http://127.0.0.1:40001/health' -UseBasicParsing -TimeoutSec 5
  $healthOk = ($health.StatusCode -eq 200)
  $healthDetail = "code=$($health.StatusCode)"
} catch { $healthDetail = $_.Exception.Message }
Assert-Step 'backend health 200' $healthOk $healthDetail

if ($script:failures -gt 0) {
  Write-Output ("[{0}] rollback: FAILURES={1}" -f (Get-Stamp), $script:failures)
  exit 1
}
Write-Output ("[{0}] rollback: all assertions passed" -f (Get-Stamp))
exit 0