# Run the repo's existing backend test binaries against one build directory.
#   pwsh -File run-existing-tests.ps1 -Label old -BuildDir <path> -OvLibs <dir> -Device igpu
# Starts an isolated backend instance (own pipe/port/data dir), runs
# ime_dict_test / ime_cand_test / ime_probe / ime_test_client against it, then
# stops the instance. The live backend is not touched.
param(
  [Parameter(Mandatory)][string]$Label,
  [Parameter(Mandatory)][string]$BuildDir,
  [Parameter(Mandatory)][string]$OvLibs,
  [ValidateSet("cpu", "igpu")][string]$Device = "igpu",
  [string]$Model = "C:\Program Files\llm-ime\backend\model\MNN-Pocket-0.3B-Instruct-Q4_1.gguf",
  [string]$Assets = "C:\Program Files\llm-ime\backend\assets",
  [string]$WebDist = "C:\Program Files\llm-ime\backend\web",
  [string]$WorkDir = "<verify-root>\memory-upgrade"
)
$ErrorActionPreference = "Continue"
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$pipeName = "\\.\pipe\llm_ime_test_$Label"
$dataDir = Join-Path $WorkDir ("data-test-" + $Label)
$ovCache = Join-Path $WorkDir ("ovcache-test-" + $Label)
New-Item -ItemType Directory -Force -Path $dataDir, $ovCache | Out-Null
Remove-Item (Join-Path $dataDir "runtime\server.json") -ErrorAction SilentlyContinue

$env:LLM_IME_DEVICE = $Device
$env:LLM_IME_PIPE = $pipeName
$env:PORT = "40092"
$env:LLM_IME_MODEL = $Model
$env:LLM_IME_ASSETS = $Assets
$env:LLM_IME_WEB_DIST = $WebDist
$env:LLM_IME_DATA_DIR = $dataDir
$env:GGML_OPENVINO_CACHE_DIR = $ovCache
$env:GGML_OPENVINO_COMPILED_MODEL_CACHE_DIR = Join-Path $ovCache "models"
$env:GGML_OPENVINO_ENABLE_FALLBACK = "0"
if ($Device -eq "igpu") { $env:GGML_OPENVINO_DEVICE = "GPU.0" }
$OvDirs = ($OvLibs -split ';') | Where-Object { $_ }
$env:PATH = (@($BuildDir) + $OvDirs + @($env:PATH)) -join ';'

$log = Join-Path $WorkDir ("tests-backend-" + $Label + ".log")
$proc = Start-Process -FilePath (Join-Path $BuildDir "llm_ime_backend.exe") -PassThru `
  -WindowStyle Hidden -RedirectStandardOutput $log -RedirectStandardError "$log.err"
Write-Host "run-existing-tests[$Label]: backend pid=$($proc.Id) pipe=$pipeName"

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
  Stop-Process -Id $proc.Id -ErrorAction SilentlyContinue
  throw "run-existing-tests[$Label]: no discovery within 900s"
}
Write-Host "run-existing-tests[$Label]: discovery $($disc.url) pid=$($disc.pid)"

$results = @()
function Run-Test([string]$name, [scriptblock]$body) {
  $out = & $body 2>&1
  $code = $LASTEXITCODE
  $script:results += [pscustomobject]@{ test = $name; exit = $code }
  Write-Host ("=== {0} (exit {1}) ===" -f $name, $code)
  $out | Select-Object -First 25 | ForEach-Object { Write-Host $_ }
}

Run-Test "ime_dict_test" {
  & (Join-Path $BuildDir "ime_dict_test.exe") $Assets | Out-String
}
Run-Test "ime_cand_test" {
  & (Join-Path $BuildDir "ime_cand_test.exe") $Assets $Model $Device | Out-String
}
Run-Test "ime_probe" {
  & (Join-Path $BuildDir "ime_probe.exe") $Model $Device 4096 | Out-String
}
Run-Test "ime_test_client nihao" {
  & (Join-Path $BuildDir "ime_test_client.exe") nihao json $pipeName | Out-String
}
Run-Test "ime_test_client ctx1" {
  & (Join-Path $BuildDir "ime_test_client.exe") nihao json $pipeName ctx1 | Out-String
}

Stop-Process -Id $proc.Id -ErrorAction SilentlyContinue
Start-Sleep -Seconds 1
$results | ForEach-Object { Write-Host ("RESULT {0}: exit {1}" -f $_.test, $_.exit) }
$failed = @($results | Where-Object { $_.exit -ne 0 })
Write-Host ("run-existing-tests[{0}]: {1}/{2} passed" -f $Label, ($results.Count - $failed.Count), $results.Count)
if ($failed.Count) { exit 1 }
exit 0