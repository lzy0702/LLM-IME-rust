# Run the memory/latency A/B load against one backend build.
#
# Starts an isolated backend instance (own pipe/port/data dir/ov-cache/log),
# samples its process memory, drives test/mem_load.cpp through the fixed
# workload, then runs the in-process engine workload. The live backend
# (\\.\pipe\llm_ime_s1) is never touched.
#
#   pwsh -File run-memload.ps1 -Label old -BuildDir <backend build dir> `
#        -Device igpu -OvLibs <ov runtime dirs, ';' separated>
#
# Outputs under -WorkDir: sampler-<label>.csv, requests-<label>.csv,
# engine-<label>.csv, backend-<label>.log(.err), memload/engine-console-<label>.log,
# run-info-<label>.json
param(
  [Parameter(Mandatory)][string]$Label,
  [Parameter(Mandatory)][string]$BuildDir,
  [Parameter(Mandatory)][string]$OvLibs,
  [ValidateSet("cpu", "igpu")][string]$Device = "igpu",
  # Default: mem_load.exe next to the backend. Point it elsewhere to drive a
  # staged/shipped backend binary (e.g. the installed package) with this harness.
  [string]$MemLoadExe = "",
  [string]$Model = "C:\Program Files\llm-ime\backend\model\MNN-Pocket-0.3B-Instruct-Q4_1.gguf",
  [string]$Assets = "C:\Program Files\llm-ime\backend\assets",
  [string]$WebDist = "C:\Program Files\llm-ime\backend\web",
  [string]$WorkDir = "<verify-root>\memory-upgrade",
  [int]$Ctx = 4096,
  [int]$Port = 40091,
  [switch]$SkipEngine
)
$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [Text.Encoding]::UTF8

if (-not $MemLoadExe) { $MemLoadExe = Join-Path $BuildDir "mem_load.exe" }
$pipeName = "\\.\pipe\llm_ime_memload_$Label"
$dataDir = Join-Path $WorkDir ("data-" + $Label)
$ovCache = Join-Path $WorkDir ("ovcache-" + $Label)
New-Item -ItemType Directory -Force -Path $dataDir, $ovCache | Out-Null
# A killed previous instance leaves its runtime/server.json behind; drop it so the
# discovery wait below cannot mistake a stale file for this run's backend.
Remove-Item (Join-Path $dataDir "runtime\server.json") -ErrorAction SilentlyContinue

$env:LLM_IME_DEVICE = $Device
$env:LLM_IME_PIPE = $pipeName
$env:PORT = "$Port"
$env:LLM_IME_MODEL = $Model
$env:LLM_IME_ASSETS = $Assets
$env:LLM_IME_WEB_DIST = $WebDist
$env:LLM_IME_DATA_DIR = $dataDir
$env:GGML_OPENVINO_CACHE_DIR = $ovCache
$env:GGML_OPENVINO_COMPILED_MODEL_CACHE_DIR = Join-Path $ovCache "models"
$env:GGML_OPENVINO_ENABLE_FALLBACK = "0"
if ($Device -eq "igpu") { $env:GGML_OPENVINO_DEVICE = "GPU.0" }
# -OvLibs may be a semicolon-separated list (the OpenVINO toolkit splits its
# runtime DLLs and TBB across runtime/bin/intel64/Release and 3rdparty/tbb/bin).
$OvDirs = ($OvLibs -split ';') | Where-Object { $_ }
$env:PATH = (@($BuildDir) + $OvDirs + @($env:PATH)) -join ';'

$backendLog = Join-Path $WorkDir ("backend-" + $Label + ".log")
$proc = Start-Process -FilePath (Join-Path $BuildDir "llm_ime_backend.exe") -PassThru `
  -WindowStyle Hidden -RedirectStandardOutput $backendLog -RedirectStandardError "$backendLog.err"
Write-Host "run-memload[$Label]: backend pid=$($proc.Id) pipe=$pipeName port=$Port log=$backendLog"

$samplerCsv = Join-Path $WorkDir ("sampler-" + $Label + ".csv")
$samplerScript = Join-Path $PSScriptRoot "mem-sampler.ps1"
$sampler = Start-Process -FilePath "pwsh" -PassThru -WindowStyle Hidden -ArgumentList @(
  "-NoProfile", "-File", $samplerScript, "-TargetPid", "$($proc.Id)",
  "-OutCsv", $samplerCsv, "-IntervalMs", "250")
Write-Host "run-memload[$Label]: sampler pid=$($sampler.Id) -> $samplerCsv"

# Cold OpenVINO graph compilation at ctx 4096 can take several minutes on
# first launch (empty GGML_OPENVINO cache).
$deadline = (Get-Date).AddSeconds(900)
$disc = $null
while ((Get-Date) -lt $deadline) {
  $sj = Join-Path $dataDir "runtime\server.json"
  if (Test-Path $sj) {
    try { $disc = Get-Content $sj -Raw | ConvertFrom-Json } catch { $disc = $null }
    if ($disc) { break }
  }
  Start-Sleep -Milliseconds 500
}
if (-not $disc) {
  Stop-Process -Id $sampler.Id -ErrorAction SilentlyContinue
  Stop-Process -Id $proc.Id -ErrorAction SilentlyContinue
  throw "run-memload[$Label]: backend did not publish discovery within 900s"
}
Write-Host "run-memload[$Label]: discovery url=$($disc.url) pid=$($disc.pid)"

$rc = 0
$startedUtc = [DateTimeOffset]::UtcNow.ToString("o")
try {
  $reqCsv = Join-Path $WorkDir ("requests-" + $Label + ".csv")
  # Pass the pipe path via env: "\\\\.\\pipe\\..." loses a backslash through
  # PS->native argument quoting (mem_load prefers LLM_IME_MEMLOAD_PIPE).
  $env:LLM_IME_MEMLOAD_PIPE = $pipeName
  & $MemLoadExe pipe $pipeName $dataDir $reqCsv *>&1 |
    Tee-Object -FilePath (Join-Path $WorkDir ("memload-console-" + $Label + ".log"))
  if ($LASTEXITCODE -ne 0) { $rc = 1; Write-Host "run-memload[$Label]: pipe workload exit=$LASTEXITCODE" }

  if (-not $SkipEngine) {
    # The label already encodes the device (e.g. old-igpu / new-cpu).
    $engCsv = Join-Path $WorkDir ("engine-" + $Label + ".csv")
    & $MemLoadExe engine $Model $Device $Ctx $engCsv *>&1 |
      Tee-Object -FilePath (Join-Path $WorkDir ("engine-console-" + $Label + ".log"))
    if ($LASTEXITCODE -ne 0) { $rc = 2; Write-Host "run-memload[$Label]: engine workload exit=$LASTEXITCODE" }
  }
} finally {
  Start-Sleep -Seconds 2
  Stop-Process -Id $proc.Id -ErrorAction SilentlyContinue
  Start-Sleep -Seconds 1
  Stop-Process -Id $sampler.Id -ErrorAction SilentlyContinue
}

$info = [ordered]@{
  label        = $Label
  build_dir    = $BuildDir
  ov_libs      = $OvLibs
  model        = $Model
  assets       = $Assets
  ctx          = $Ctx
  device       = $Device
  pipe         = $pipeName
  port         = $Port
  backend_pid  = $proc.Id
  discovery    = $disc
  started_utc  = $startedUtc
  finished_utc = [DateTimeOffset]::UtcNow.ToString("o")
  exit_code    = $rc
}
$info | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $WorkDir ("run-info-" + $Label + ".json")) -Encoding utf8
Write-Host "run-memload[$Label]: done rc=$rc"
exit $rc