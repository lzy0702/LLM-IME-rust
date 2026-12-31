# Start an isolated llm_ime backend for M21 tail-spike replay (live backend untouched).
#
#   pwsh -NoProfile -File scripts/diagnostics/start-replay-backend.ps1 `
#       -Form pf|worktree [-PipeName llm_ime_m21] [-Port 40011] [-DataDir DIR]
#
# -Form pf        : PF packaged exe (live binary, igpu/OpenVINO, warm ov-cache)
# -Form worktree  : worktree build-m21 exe (CPU-only build; OV toolkit absent)
# Model/assets match live: MiniCPM5-1B-Q4_K_M + PF assets; LLM_IME_PROMPT_DEDUP=1;
# settings.json/user-words.json are expected to be pre-copied into -DataDir.
# Publishes runtime/server.json under -DataDir once the pipe listens; the script
# waits for it (bounded) and prints the discovery line, leaving the backend running.
# ASCII only: Windows PowerShell reads non-BOM UTF-8 as GBK.
[CmdletBinding()]
param(
    [ValidateSet("pf", "worktree")]
    [string]$Form = "pf",
    [ValidateSet("", "cpu", "igpu")]
    [string]$Device = "",
    [string]$ExeDir = "",
    [string]$PipeName = "llm_ime_m21",
    [int]$Port = 40011,
    [string]$DataDir = "",
    [int]$TimeoutSec = 900
)
$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$RepoRoot = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
if ($DataDir -eq "") { $DataDir = Join-Path $RepoRoot ".local/m21-data" }
$Model = "<repo>/model-prep/MiniCPM5-1B/gguf/MiniCPM5-1B-Q4_K_M.gguf"
$Assets = "C:/Program Files/llm-ime/backend/assets"
$LiveSessions = "C:/Users/<user>/AppData/Local/llm-ime/sessions/1"

if ($ExeDir -eq "") {
    if ($Form -eq "pf") { $ExeDir = "C:/Program Files/llm-ime/backend" }
    else { $ExeDir = Join-Path $RepoRoot "apps/backend-cpp/build-m21" }
}
if ($Form -eq "pf") { $Env:PATH = "$ExeDir/openvino;$ExeDir;" + $Env:PATH }
else { $Env:PATH = "$ExeDir;" + $Env:PATH }
if ($Device -eq "igpu") {
    # Worktree igpu runs on the packaged ggml-openvino.dll (M21 stub injection
    # stages it into the llama build tree); the OV runtime DLLs and the warm
    # compiled-model cache come from the PF package / live data dir.
    $Env:PATH = "C:/Program Files/llm-ime/backend/openvino;" + $Env:PATH
    $Env:GGML_OPENVINO_DEVICE = "GPU.0"
    $Env:GGML_OPENVINO_CACHE_DIR = "$LiveSessions/ov-cache"
    $Env:GGML_OPENVINO_COMPILED_MODEL_CACHE_DIR = "$LiveSessions/ov-cache/models"
}

$Env:LLM_IME_MODEL = $Model
$Env:LLM_IME_ASSETS = $Assets
$Env:LLM_IME_DATA_DIR = $DataDir
$Env:LLM_IME_PIPE = "\\.\pipe\$PipeName"
$Env:PORT = "$Port"
$Env:LLM_IME_PROMPT_DEDUP = "1"
if ($Device -eq "") { $Device = if ($Form -eq "pf") { "igpu" } else { "cpu" } }
$Env:LLM_IME_DEVICE = $Device
Remove-Item Env:LLM_IME_BACKEND -ErrorAction SilentlyContinue

New-Item -ItemType Directory -Force -Path $DataDir | Out-Null
foreach ($f in @("settings.json", "user-words.json")) {
    $src = Join-Path $LiveSessions $f
    if ((Test-Path $src) -and -not (Test-Path (Join-Path $DataDir $f))) {
        Copy-Item $src (Join-Path $DataDir $f)
    }
}

$exe = Join-Path $ExeDir "llm_ime_backend.exe"
if (-not (Test-Path $exe)) { throw "backend exe not found: $exe" }
$log = Join-Path $DataDir "backend-replay.log"
$proc = Start-Process -FilePath $exe -WorkingDirectory $ExeDir -RedirectStandardOutput $log -RedirectStandardError "$log.err" -PassThru
Write-Host "replay backend: form=$Form pid=$($proc.Id) exe=$exe data=$DataDir pipe=$PipeName port=$Port"

$deadline = (Get-Date).AddSeconds($TimeoutSec)
$disc = Join-Path $DataDir "runtime/server.json"
while (-not (Test-Path $disc)) {
    if ((Get-Date) -gt $deadline) { throw "no discovery file after ${TimeoutSec}s; see $log" }
    Start-Sleep -Milliseconds 500
}
Get-Content $disc -Raw
Write-Host "replay backend ready: $disc"