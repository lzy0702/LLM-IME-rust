# Start the C++ IME backend (or a built tool) with an explicit device and isolated pipe.
#
# Examples:
#   pwsh -File start.ps1 -Device igpu -Pipe llm_ime_cpp_igpu -Background
#   pwsh -File start.ps1 -Device npu  -Pipe llm_ime_cpp_npu
#   pwsh -File start.ps1 -Device dgpu -Variant cuda
#   pwsh -File start.ps1                      # device from LLM_IME_DEVICE, variant auto-detected
#
# Device: cpu | igpu | npu | dgpu | cuda | auto (cpp default: igpu, the energy-efficient choice)
# Variant selects the build directory: openvino (build) | cuda (build-cuda) | all (build-all).
# The process is isolated by LLM_IME_PIPE so it never competes with the live \\.\pipe\llm_ime.
# ASCII only: Windows PowerShell reads non-BOM UTF-8 as GBK.
param(
	# Empty = take LLM_IME_DEVICE from the environment (falls back to the cpp default, igpu).
	[ValidateSet("", "cpu", "igpu", "npu", "dgpu", "cuda", "auto")][string]$Device = "",
	# Empty = take LLM_IME_PIPE from the environment (the launcher sets it), default llm_ime_cpp.
	[string]$Pipe = "",
	[string]$Model = "",
	[string]$Assets = "",
	[int]$Ctx = 4096,
	# Empty = auto-detect: prefer "all" (four devices in one binary), then cuda, then openvino.
	[ValidateSet("", "openvino", "cuda", "all")][string]$Variant = "",
	[string]$Exe = "llm_ime_backend.exe",
	[switch]$Background,
	[string]$LogFile = "",
	# Compile the OpenVINO prefill+decode graphs once and exit (populates the persistent cache).
	[switch]$Precompile
)
$ErrorActionPreference = "Stop"
$ProjectDir = $PSScriptRoot
$RepoRoot = Split-Path (Split-Path $ProjectDir -Parent) -Parent

if (-not $Variant) {
	foreach ($candidate in @("all", "cuda", "openvino")) {
		$dir = switch ($candidate) { "openvino" { "build" } "cuda" { "build-cuda" } "all" { "build-all" } }
		if (Test-Path (Join-Path (Join-Path $ProjectDir $dir) $Exe)) { $Variant = $candidate; break }
	}
	if (-not $Variant) { throw "No C++ backend build found under $ProjectDir (run build.ps1)" }
}
$BuildDir = switch ($Variant) {
	"openvino" { Join-Path $ProjectDir "build" }
	"cuda" { Join-Path $ProjectDir "build-cuda" }
	"all" { Join-Path $ProjectDir "build-all" }
}
$Bin = Join-Path $BuildDir $Exe
if (-not (Test-Path $Bin)) { throw "Backend binary missing: $Bin (run build.ps1 -Variant $Variant)" }

if (-not $Device -and $env:LLM_IME_DEVICE) { $Device = $env:LLM_IME_DEVICE }
if (-not $Device) { $Device = "auto" }
if (-not $Pipe -and $env:LLM_IME_PIPE) { $Pipe = $env:LLM_IME_PIPE }
if (-not $Pipe) { $Pipe = "llm_ime_cpp" }

# CUDA variants: the runtime (cudart/cublas) must match the toolkit that built ggml-cuda.dll,
# so prepend the newest installed toolkit to PATH here as well (a stale v13.0 wins otherwise).
if ($Variant -eq "cuda" -or $Variant -eq "all" -or $Device -eq "dgpu" -or $Device -eq "cuda") {
	. (Join-Path $RepoRoot "scripts/cuda-env.ps1")
}
. (Join-Path $RepoRoot "scripts/npu-env.ps1")
if ($Variant -ne "cuda") {
	# OpenVINO runtime + plugins on PATH (setupvars from npu-env already did this); keep the
	# compiled graphs in the per-session data dir so restarts skip compilation. LLM_IME_OV_CACHE
	# overrides the location (install-time precompile and tests use the same dir).
	$OvCache = $env:LLM_IME_OV_CACHE
	if (-not $OvCache) {
		if ($env:LLM_IME_DATA_DIR) { $OvCache = Join-Path $env:LLM_IME_DATA_DIR "ov-cache" }
		else { $OvCache = Join-Path $RepoRoot ".local/ov-cache" }
	}
	$env:GGML_OPENVINO_CACHE_DIR = $OvCache
	$env:GGML_OPENVINO_COMPILED_MODEL_CACHE_DIR = Join-Path $OvCache "models"
	$env:GGML_OPENVINO_ENABLE_FALLBACK = "0"
	if ($Device -eq "igpu") { $env:GGML_OPENVINO_DEVICE = "GPU.0" }
	if ($Device -eq "npu") { $env:GGML_OPENVINO_DEVICE = "NPU" }
}
if ($Precompile) { $env:LLM_IME_PRECOMPILE = "1" }
$env:LLM_IME_DEVICE = $Device
$env:LLM_IME_PIPE = $Pipe
$env:LLM_IME_CTX = "$Ctx"
if ($Model) { $env:LLM_IME_MODEL = $Model }
if ($Assets) { $env:LLM_IME_ASSETS = $Assets }
$env:PATH = "$BuildDir;$env:PATH"

Write-Host "cpp backend: device=$Device variant=$Variant pipe=$Pipe exe=$Bin"
if ($Background) {
	if (-not $LogFile) { $LogFile = Join-Path $RepoRoot ".local/cpp-backend-$Device.log" }
	New-Item -ItemType Directory -Force -Path (Split-Path $LogFile -Parent) | Out-Null
	$proc = Start-Process -FilePath $Bin -PassThru -WindowStyle Hidden -RedirectStandardOutput $LogFile -RedirectStandardError "$LogFile.err"
	Set-Content -Path "$LogFile.pid" -Value $proc.Id
	Write-Host "started pid=$($proc.Id) log=$LogFile pidfile=$LogFile.pid"
	exit 0
}
& $Bin
exit $LASTEXITCODE