# Layer 1 black-box end-to-end keystroke latency driver.
# Compiles scripts/bench/E2eKeystrokeProbe.cs into .tools/bench/E2eKeystrokeProbe.exe
# and runs it against an unmodified Release LlmIme.dll and active backend.
# PURE ASCII ONLY.
[CmdletBinding()]
param(
  [string]$Keys = "nihao",
  [int]$Rounds = 5,
  [int]$IntervalMs = 150,
  [int]$BurstIntervalMs = 70,
  [switch]$MeasureDwmPresent,
  [string]$Label = "e2e-latency",
  [string]$OutDir = ""
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
if (-not $OutDir) { $OutDir = Join-Path $RepoRoot ".tools/bench" }
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

$csPath = Join-Path $PSScriptRoot "E2eKeystrokeProbe.cs"
$exePath = Join-Path $OutDir "E2eKeystrokeProbe.exe"
$outJson = Join-Path $OutDir ("{0}-{1}.json" -f $Label, (Get-Date -Format "yyyyMMdd-HHmmss"))

if (-not (Test-Path $exePath) -or ((Get-Item $csPath).LastWriteTimeUtc -gt (Get-Item $exePath).LastWriteTimeUtc)) {
  Write-Host "Compiling E2eKeystrokeProbe.cs -> $exePath"
  Add-Type -Path $csPath -OutputAssembly $exePath -OutputType ConsoleApplication
}

$probeArgs = @(
  "--keys", $Keys,
  "--rounds", "$Rounds",
  "--interval-ms", "$IntervalMs",
  "--burst-interval-ms", "$BurstIntervalMs",
  "--out", $outJson
)
if ($MeasureDwmPresent) {
  $probeArgs += "--measure-dwm"
}

Write-Host "Running Layer 1 E2E probe ($Label): $exePath $($probeArgs -join ' ')"
& $exePath @probeArgs
if ($LASTEXITCODE -ne 0) {
  throw "E2eKeystrokeProbe exited with code $LASTEXITCODE"
}

Write-Host "Saved Layer 1 result: $outJson"
