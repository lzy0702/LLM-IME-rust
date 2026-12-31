# HWiNFO-based energy-efficiency harness: net joules per input character (J/char).
# Net power = (active - idle) background subtraction. Reads HWiNFO shared memory
# (Global\HWiNFO_SENS_SM2, read-only, no admin needed to READ). HWiNFO itself must be
# running with Shared Memory Support enabled (HWiNFO64.INI SensorsSM=1); launching
# HWiNFO requires elevation (requireAdministrator manifest) - see README.
#
# Device -> power domain (avoids double counting):
#   cpu  : net(CPU Package Power)
#   igpu : net(CPU Package Power)              [GT/iGPU is inside the package; GT/IGPU
#                                              marginal reported as cross-check only]
#   npu  : net(CPU Package Power)              [NPU is inside the SoC; HWiNFO exposes no
#                                              separate NPU watt sensor on this platform]
#   dgpu : net(CPU Package Power) + net(GPU Power [NVIDIA])   [discrete, outside package]
#
# Workload = the bench-energy character stream (candidates + commit) over the LIM1 named pipe
# of the C++ backend (-BackendExe; the only backend).
#
# Usage (pwsh 7):
#   pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/energy-hwinfo/measure-energy-hwinfo.ps1 -IdleOnly
#   pwsh ... measure-energy-hwinfo.ps1 -Devices cpu,igpu,npu -BackendExe apps/backend-cpp/build-all/llm_ime_backend.exe -Pipe \\.\pipe\llm_ime_bench
# Results -> .tools/energy-hwinfo/ (json + txt). ASCII-only.
[CmdletBinding()]
param(
  [string]$Devices = "cpu,igpu,npu,dgpu",
  [string]$BackendExe = "apps/backend-cpp/build-all/llm_ime_backend.exe",
  [string]$Pipe = "",
  [int]$Port = 40012,
  [int]$Ctx = 512,
  [int]$WorkSec = 12,
  [int]$IdleSecs = 8,
  [string]$Model = "D:/KimiCode/Config/models/MNN-Pocket-0.3B-GGUF/MNN-Pocket-0.3B-Instruct-Q4_1.gguf",
  [string]$OutDir = "",
  [switch]$IdleOnly
)
$ErrorActionPreference = "Stop"
chcp.com 65001 | Out-Null
. (Join-Path $PSScriptRoot "hwinfo-lib.ps1")
$RepoRoot = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
if (-not $OutDir) { $OutDir = Join-Path $RepoRoot ".tools/energy-hwinfo" }
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
if (-not $Pipe) { $Pipe = "\\.\pipe\llm_ime_bench" }

$domains = [ordered]@{
  pkg  = "CPU Package Power"
  ia   = "IA Cores Power"
  gt   = "GT Cores Power"
  igpu = "IGPU Power"
  gpu  = "GPU Power"
  sa   = "System Agent Power"
}

$probe = Read-HwAll
if (-not $probe) {
  throw "HWiNFO shared memory not readable. Start HWiNFO64 with SensorsSM=1 (Shared Memory Support)."
}
# Record the sensor mapping (label -> sensor name) for the domains we use.
$sensorMap = @{}
foreach ($r in $probe.Readings) {
  if ($domains.Values -contains $r.label -and -not $sensorMap.ContainsKey($r.label)) {
    $sensorMap[$r.label] = $r.sensor
  }
}
$missing = @($domains.Values | Where-Object { -not $sensorMap.ContainsKey($_) })
if ($missing.Count) { Write-Warning "Missing power sensors: $($missing -join ', ')" }

function Sample-HwPower([int]$ms) {
  $acc = @{}; foreach ($k in $domains.Keys) { $acc[$k] = @() }
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.Elapsed.TotalMilliseconds -lt $ms) {
    $s = Read-HwSensors
    if ($s) { foreach ($k in $domains.Keys) { $n = $domains[$k]; if ($s.ContainsKey($n)) { $acc[$k] += $s[$n] } } }
    Start-Sleep -Milliseconds 100
  }
  $mean = @{}; $n = @{}
  foreach ($k in $domains.Keys) {
    $mean[$k] = if ($acc[$k].Count) { ($acc[$k] | Measure-Object -Average).Average } else { 0 }
    $n[$k] = $acc[$k].Count
  }
  return @{ mean = $mean; counts = $n }
}
function Mean-Of($a) { if ($a -and $a.Count) { ($a | Measure-Object -Average).Average } else { 0 } }

$httpWorkload = {
  param($base, $sec)
  $keys = @("nihao","women","zhongguo","shuru","ceshi","pinyin")
  $chars = 0; $n = 0
  $end = (Get-Date).AddSeconds($sec)
  while ((Get-Date) -lt $end) {
    try {
      $k = $keys[$n % $keys.Count]
      Invoke-RestMethod -Uri "$base/api/candidates" -Method Post -Body (@{keys=$k}|ConvertTo-Json) -ContentType "application/json" -TimeoutSec 10 | Out-Null
      Invoke-RestMethod -Uri "$base/api/commit" -Method Post -Body (@{text=[string][char]0x4F60;new=$true}|ConvertTo-Json) -ContentType "application/json; charset=utf-8" -TimeoutSec 10 | Out-Null
      $chars++
    } catch { }
    $n++
  }
  return $chars
}

# C++ backend runtime environment: OpenVINO (iGPU/NPU) and CUDA (dGPU) DLLs must be on PATH
# for the child process. Mirror apps/backend-cpp/start.ps1 (cuda-env + npu-env), and add the
# CUDA 13 bin\x64 layout explicitly (cuda-env prepends bin only).
if ($BackendExe) {
  . (Join-Path $RepoRoot "scripts/cuda-env.ps1")
  . (Join-Path $RepoRoot "scripts/npu-env.ps1")
  if ($CudaRoot) { $env:PATH = "$CudaRoot\bin\x64;$CudaRoot\bin;$env:PATH" }
}

$results = @()
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
foreach ($dev in $Devices.Split(",")) {
  $dev = $dev.Trim()
  $scratch = Join-Path $OutDir "data-$dev"
  New-Item -ItemType Directory -Path $scratch -Force | Out-Null
  $env:LLM_IME_DEVICE = $dev
  $env:LLM_IME_CONTEXT_SIZE = "$Ctx"
  $env:LLM_IME_CTX = "$Ctx"
  $env:LLM_IME_MODEL_PATH = $Model
  $env:LLM_IME_MODEL = $Model
  $env:PORT = "$Port"
  $env:LLM_IME_PIPE = $Pipe
  $env:LLM_IME_DATA_DIR = $scratch
  $env:LLM_IME_DYNAMIC_WORDS_PATH = (Join-Path $scratch "user-words.json")

  Write-Host "=== device=$dev idle baseline ($IdleSecs s) ==="
  $idlePre = (Sample-HwPower ($IdleSecs * 1000)).mean
  Write-Host ("  idle pkg={0:F2} ia={1:F2} gt={2:F2} igpu={3:F2} gpu={4:F2} sa={5:F2} W" -f $idlePre.pkg,$idlePre.ia,$idlePre.gt,$idlePre.igpu,$idlePre.gpu,$idlePre.sa)

  if ($IdleOnly) {
    $results += [pscustomobject]@{ device=$dev; mode="idle-only"; idlePre=$idlePre; sensorMap=$sensorMap }
    continue
  }

  # Start the backend under test (only this process; never touch live sessions).
  $proc = $null; $base = "http://127.0.0.1:$Port"; $usePipe = [bool]$BackendExe
  if ($usePipe) {
    $exe = if ([IO.Path]::IsPathRooted($BackendExe)) { $BackendExe } else { Join-Path $RepoRoot $BackendExe }
    $env:GGML_OPENVINO_CACHE_DIR = Join-Path $scratch "ov-cache"
    $env:GGML_OPENVINO_ENABLE_FALLBACK = "0"
    if ($dev -eq "igpu") { $env:GGML_OPENVINO_DEVICE = "GPU.0" }
    elseif ($dev -eq "npu") { $env:GGML_OPENVINO_DEVICE = "NPU" }
    else { $env:GGML_OPENVINO_DEVICE = "" }
    $env:PATH = "$(Split-Path $exe -Parent);$env:PATH"
    $proc = Start-Process -FilePath $exe -WorkingDirectory (Split-Path $exe -Parent) -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $scratch "backend.log") -RedirectStandardError (Join-Path $scratch "backend.err")
    # C++ backend serves HTTP; poll /api/status. NPU/iGPU OpenVINO compilation of a 0.8B model
    # can take minutes on first load, so allow a generous wall-clock window.
    $ready = $false
    $deadline = (Get-Date).AddSeconds(240)
    while ((Get-Date) -lt $deadline) {
      try { Invoke-RestMethod -Uri "$base/api/status" -TimeoutSec 2 | Out-Null; $ready = $true; break } catch { Start-Sleep -Milliseconds 500 }
    }
  } else {
    throw "BackendExe is required: the node backend has been removed."
  }
  if (-not $ready) { if ($proc -and -not $proc.HasExited) { Stop-Process -Id $proc.Id -Force }; throw "backend not ready (device=$dev)" }
  Start-Sleep -Seconds 2

  $chars = 0
  $latency = $null
  try {
    if ($usePipe) {
      $job = Start-Job -ScriptBlock { param($node,$script,$pipe,$sec) & $node $script --pipe $pipe --sec $sec } -ArgumentList "node",(Join-Path $PSScriptRoot "pipe-workload.mjs"),$Pipe,($WorkSec+2)
    } else {
      $job = Start-Job -ScriptBlock $httpWorkload -ArgumentList $base,($WorkSec+2)
    }
    Start-Sleep -Seconds 2
    $active = (Sample-HwPower ($WorkSec * 1000)).mean
    $out = Receive-Job $job -Wait
    Remove-Job $job -Force
    if ($usePipe) {
      $latency = ($out | Out-String) | ConvertFrom-Json
      $chars = [int]$latency.chars
    } else { $chars = [int]$out }
  } finally {
    if ($proc -and -not $proc.HasExited) { Stop-Process -Id $proc.Id -Force }
    Start-Sleep -Seconds 2
  }
  $idlePost = (Sample-HwPower ($IdleSecs * 1000)).mean
  $idle = @{}; foreach ($k in $domains.Keys) { $idle[$k] = ($idlePre[$k]+$idlePost[$k])/2 }
  $net = @{}; foreach ($k in $domains.Keys) { $net[$k] = [Math]::Max(0, $active[$k]-$idle[$k]) }
  $netW = $net.pkg + $(if ($dev -eq "dgpu") { $net.gpu } else { 0 })
  $jPerChar = if ($chars -gt 0) { $netW * $WorkSec / $chars } else { [double]::NaN }
  Write-Host ("  chars={0} netPkg={1:F2} netGPU={2:F2} netGT={3:F2} netIGPU={4:F2} netW={5:F2} J/char={6:F3}" -f $chars,$net.pkg,$net.gpu,$net.gt,$net.igpu,$netW,$jPerChar)
  $results += [pscustomobject]@{
    device=$dev; mode=$(if($usePipe){"pipe"}else{"http"}); ctx=$Ctx; workSec=$WorkSec; chars=$chars
    candP50=if($latency){$latency.candP50}else{$null}; candP95=if($latency){$latency.candP95}else{$null}
    commitP50=if($latency){$latency.commitP50}else{$null}; commitP95=if($latency){$latency.commitP95}else{$null}
    idlePre=$idlePre; idlePost=$idlePost; idle=$idle; active=$active; net=$net
    netW=$netW; JperChar=$jPerChar; sensorMap=$sensorMap
  }
}

$json = $results | ConvertTo-Json -Depth 8
$jsonPath = Join-Path $OutDir "energy-hwinfo-$stamp.json"
[System.IO.File]::WriteAllText($jsonPath, $json, [System.Text.UTF8Encoding]::new($false))
$txtPath = Join-Path $OutDir "energy-hwinfo-$stamp.txt"
$lines = @("HWiNFO energy harness  stamp=$stamp  idleOnly=$IdleOnly", "sensor map:")
foreach ($k in $sensorMap.Keys) { $lines += ("  {0,-22} -> {1}" -f $k, $sensorMap[$k]) }
$lines += "results:"
foreach ($r in $results) {
  if ($r.mode -eq "idle-only") {
    $lines += ("  {0,-5} idle pkg={1:F2} gpu={2:F2} gt={3:F2} igpu={4:F2} W" -f $r.device,$r.idlePre.pkg,$r.idlePre.gpu,$r.idlePre.gt,$r.idlePre.igpu)
  } else {
    $lines += ("  {0,-5} chars={1} netW={2:F2} J/char={3:F3} candP50={4} candP95={5} commitP50={6} commitP95={7}" -f $r.device,$r.chars,$r.netW,$r.JperChar,$r.candP50,$r.candP95,$r.commitP50,$r.commitP95)
  }
}
[System.IO.File]::WriteAllText($txtPath, ($lines -join "`n") + "`n", [System.Text.UTF8Encoding]::new($false))
Write-Host "Written: $jsonPath"
Write-Host "Written: $txtPath"