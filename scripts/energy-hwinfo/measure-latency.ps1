# Per-device candidate/commit latency at near-full context for the C++ backend.
# Starts an isolated instance per device, measures first-load (time to HTTP ready), then runs
# probe-latency.mjs --external (fills context, measures candidates + commit avg/p50/p95/p99).
# ASCII-only. Run AFTER energy measurements (no concurrent inference load).
[CmdletBinding()]
param(
  [string]$Devices = "cpu,igpu,npu,dgpu",
  [string]$BackendExe = "apps/backend-cpp/build-all/llm_ime_backend.exe",
  [string]$Model = "D:/KimiCode/Config/models/Qwen3.5-0.8B-GGUF/Qwen_Qwen3.5-0.8B-Q4_K_M.gguf",
  [int]$Ctx = 4096,
  [int]$Port = 40999,
  [int]$Fill = 3500,
  [int]$Requests = 40,
  [int]$CommitRequests = 20,
  [string]$OutDir = ""
)
$ErrorActionPreference = "Stop"
chcp.com 65001 | Out-Null
$RepoRoot = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
if (-not $OutDir) { $OutDir = Join-Path $RepoRoot ".tools/energy-hwinfo" }
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
. (Join-Path $RepoRoot "scripts/cuda-env.ps1")
. (Join-Path $RepoRoot "scripts/npu-env.ps1")
if ($CudaRoot) { $env:PATH = "$CudaRoot\bin\x64;$CudaRoot\bin;$env:PATH" }
$exe = if ([IO.Path]::IsPathRooted($BackendExe)) { $BackendExe } else { Join-Path $RepoRoot $BackendExe }
$exeDir = Split-Path $exe -Parent
$env:PATH = "$exeDir;$env:PATH"
$probe = Join-Path $RepoRoot "scripts/probe-latency.mjs"
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$log = Join-Path $OutDir "latency-$stamp.txt"
"" | Set-Content -LiteralPath $log -Encoding UTF8

foreach ($dev in $Devices.Split(",")) {
  $dev = $dev.Trim()
  $scratch = Join-Path $OutDir "lat-data-$dev"
  New-Item -ItemType Directory -Path $scratch -Force | Out-Null
  $env:LLM_IME_DEVICE = $dev
  $env:LLM_IME_MODEL = $Model
  $env:LLM_IME_CTX = "$Ctx"
  $env:LLM_IME_PIPE = "\\.\pipe\llm_ime_lat_$dev"
  $env:LLM_IME_DATA_DIR = $scratch
  $env:PORT = "$Port"
  $env:GGML_OPENVINO_CACHE_DIR = Join-Path $scratch "ov-cache"
  $env:GGML_OPENVINO_ENABLE_FALLBACK = "0"
  if ($dev -eq "igpu") { $env:GGML_OPENVINO_DEVICE = "GPU.0" }
  elseif ($dev -eq "npu") { $env:GGML_OPENVINO_DEVICE = "NPU" }
  else { $env:GGML_OPENVINO_DEVICE = "" }

  $sw = [Diagnostics.Stopwatch]::StartNew()
  $proc = Start-Process -FilePath $exe -WorkingDirectory $exeDir -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $scratch "backend.log") -RedirectStandardError (Join-Path $scratch "backend.err")
  $ready = $false
  for ($i = 0; $i -lt 600; $i++) {
    try { Invoke-RestMethod -Uri "http://127.0.0.1:$Port/api/status" -TimeoutSec 2 | Out-Null; $ready = $true; break } catch { Start-Sleep -Milliseconds 300 }
  }
  $firstLoadMs = [int]$sw.Elapsed.TotalMilliseconds
  if (-not $ready) {
    "device=$dev FIRST-LOAD FAILED (timeout)" | Tee-Object -FilePath $log -Append
    if ($proc -and -not $proc.HasExited) { Stop-Process -Id $proc.Id -Force }
    continue
  }
  "device=$dev firstLoadMs=$firstLoadMs" | Tee-Object -FilePath $log -Append
  try {
    & node $probe --external --port $Port --model qwen --fill $Fill --requests $Requests --commit-requests $CommitRequests 2>&1 |
      ForEach-Object { "$_" | Tee-Object -FilePath $log -Append }
  } finally {
    if ($proc -and -not $proc.HasExited) { Stop-Process -Id $proc.Id -Force }
    Start-Sleep -Seconds 2
  }
}
Write-Host "Written: $log"