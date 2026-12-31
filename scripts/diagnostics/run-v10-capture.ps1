# M20 v10 bounded live-capture launcher (offline asset; run only after the
# user explicitly approves the live phase). Steps: point the HKCU COM CLSID
# override at the v10 diagnostic DLL, then start the dedicated WinForms host
# (new pid) with inline env LLM_IME_LATENCY_DUMP=both, isolated data dir and
# bare-name pipe llm_ime_s1. The v10 in-process flush timer (5s, armed at
# backend-window creation while the dump mode is not Off) writes latency
# chains to <VerifyDir>\data-host\diagnostics\frontend.log; dedicated-host
# watchdog 0x802B stays as a redundant external trigger. The host pid is
# recorded to <VerifyDir>\v10-host.pid for rollback-v10-capture.ps1.
[CmdletBinding()]
param(
  [string]$Wt = (Split-Path (Split-Path $PSScriptRoot -Parent) -Parent),
  [string]$VerifyDir = '<verify-root>\gui-latency',
  [string]$DiagnosticsDir = ''
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

if (-not $DiagnosticsDir) {
  $DiagnosticsDir = Join-Path $Wt 'apps\ime\build-latency-diag\Release'
}
$Dll = Join-Path $DiagnosticsDir 'LlmIme.dll'
if (-not (Test-Path -LiteralPath $Dll -PathType Leaf)) { throw "dll missing: $Dll" }

$stamp = Get-Date -Format 'yyyy-MM-dd HH:mm:ss'
$hash = (Get-FileHash -LiteralPath $Dll -Algorithm SHA256).Hash
Write-Output ("[{0}] run-v10-capture: dll={1} sha256={2}" -f $stamp, $Dll, $hash)

& (Join-Path $PSScriptRoot 'set-com-clsid-override.ps1') -Mode Set -DllPath $Dll

$hostEvents = Join-Path $VerifyDir 'host-events-v10.log'
$dataDir = Join-Path $VerifyDir 'data-host'
$env:LLM_IME_LATENCY_DUMP = 'both'
$env:LLM_IME_DATA_DIR = $dataDir
$env:LLM_IME_PIPE = 'llm_ime_s1'
$hostScript = Join-Path $PSScriptRoot 'dedicated-host.ps1'
$proc = Start-Process -FilePath 'pwsh' -PassThru -ArgumentList @(
  '-NoProfile', '-File', $hostScript, '-EventLog', $hostEvents)
$proc.Id | Out-File -LiteralPath (Join-Path $VerifyDir 'v10-host.pid') -Encoding utf8

Write-Output ("[{0}] host started pid={1} dump=[{2}] data=[{3}] pipe=[{4}] events={5} pidfile={6}" -f `
  (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $proc.Id,
  $env:LLM_IME_LATENCY_DUMP, $env:LLM_IME_DATA_DIR, $env:LLM_IME_PIPE,
  $hostEvents, (Join-Path $VerifyDir 'v10-host.pid'))
Write-Output 'User matrix: click the host window; type ~60s at 5-8 keys/s (pinyin + space/digit select + occasional backspace); >=2 Alt+Tab round trips; keep the candidate window visible for a few seconds. Chains flush in-process every 5s (v10 timer); analyze with scripts/diagnostics/analyze-gui-latency.py.'