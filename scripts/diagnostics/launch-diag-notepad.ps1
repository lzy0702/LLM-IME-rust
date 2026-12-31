# Launch a fresh Notepad that loads LlmIme.dll with latency diagnostics on.
# The child inherits LLM_IME_LATENCY_DUMP / LLM_IME_DATA_DIR, so the trace
# records and its diagnostics/frontend.log land in the isolated data dir.
[CmdletBinding()]
param(
  [string]$DataDir = '<verify-root>\gui-latency\data',
  [ValidateSet('off', 'chains', 'summary', 'both')]
  [string]$DumpMode = 'both',
  [string]$Label = 'diag',
  # Host executable: Notepad by default. Windows Terminal is an alternative
  # isolated TSF host when Notepad multiplexes into an existing user instance
  # (Win11 WindowsNotepad opens the new window in the running process, whose
  # text-service module predates the diagnostic build).
  [string]$HostExe = "$env:SystemRoot\System32\notepad.exe"
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

New-Item -ItemType Directory -Force -Path $DataDir | Out-Null
$env:LLM_IME_LATENCY_DUMP = $DumpMode
$env:LLM_IME_DATA_DIR = $DataDir
$proc = Start-Process -FilePath $HostExe -PassThru
Write-Output ("[{0}] launched {1} notepad pid={2} dump={3} data={4}" -f
  (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $Label, $proc.Id, $DumpMode, $DataDir)