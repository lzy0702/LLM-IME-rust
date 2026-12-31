# Short-lived diagnostic frontend deployment, in order:
#   1. quit-for-update.ps1 -Execute -SkipBackendStop (session-wide IME switch
#      away from LLM IME, processor release, backend keeps running)
#   2. elevated deploy-frontend-dll.ps1 (UAC) - .bak/.old convention + hashes
#   3. quit-for-update.ps1 -Reenable (profile re-enable + session-wide
#      LLM IME reactivation)
# Everything is logged to <LogDir>/deploy.log.
[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)][string]$Source,
  [string]$Target = 'C:\Program Files\llm-ime\frontend\LlmIme.dll',
  [string]$LogDir = '<verify-root>\gui-latency',
  [string]$RepoRoot = ''
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

if (-not $RepoRoot) { $RepoRoot = Split-Path (Split-Path $PSScriptRoot -Parent) }
$quit = Join-Path $RepoRoot 'scripts/quit-for-update.ps1'
$deploy = Join-Path $PSScriptRoot 'deploy-frontend-dll.ps1'
if (-not (Test-Path -LiteralPath $quit)) { throw "quit-for-update missing: $quit" }
New-Item -ItemType Directory -Force -Path $LogDir | Out-Null
$log = Join-Path $LogDir 'deploy.log'

function Section([string]$title) {
  ("=== {0} [{1}] ===" -f $title, (Get-Date -Format 'yyyy-MM-dd HH:mm:ss')) |
    Out-File -LiteralPath $log -Append -Encoding utf8
  Write-Output $title
}

Section 'quit-for-update -Execute -SkipBackendStop'
& $quit -Execute -SkipBackendStop *>> $log

Section 'elevated dll swap'
$elevatedCommand = "& '$deploy' -Source '$Source' -Target '$Target' *>> '$log'"
# Pin the Program Files PowerShell 7 install: the WindowsApps Store alias can
# fail under RunAs elevation. The UAC consent can be declined; retry so one
# orchestrator run does not need a manual relaunch per prompt.
$elevatedPwsh = Join-Path $env:ProgramFiles 'PowerShell\7\pwsh.exe'
if (-not (Test-Path -LiteralPath $elevatedPwsh)) { $elevatedPwsh = 'pwsh' }
$swapExit = $null
for ($attempt = 1; $attempt -le 3; $attempt++) {
  try {
    $started = Start-Process $elevatedPwsh -Verb RunAs -Wait -PassThru -ArgumentList @(
      '-NoProfile', '-ExecutionPolicy', 'Bypass', '-Command', $elevatedCommand
    )
    $swapExit = $started.ExitCode
    break
  } catch {
    Write-Output "elevated swap attempt $attempt failed: $_"
    if ($attempt -lt 3) { Start-Sleep -Seconds 5 }
  }
}
if ($null -eq $swapExit) { throw 'elevated dll swap never started (3 UAC declines)' }
Write-Output "elevated swap exit=$swapExit"

Section 'quit-for-update -Reenable'
& $quit -Reenable *>> $log

Section 'deploy complete'