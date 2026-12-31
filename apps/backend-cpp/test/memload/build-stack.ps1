# Build the upgraded llama.cpp + backend stack into isolated trees; writes nothing
# under the read-only tool caches (OpenVINO toolkit / OpenCL headers / CUDA).
#
#   - llama.cpp <Commit> source copy  -> <ToolsRoot>/llama-cpp-master
#   - llama.cpp build tree            -> <ToolsRoot>/llama-cpp-openvino<suffix>-build
#   - backend build tree              -> <repo>/apps/backend-cpp/build<suffix>
#
# The llama-<Commit>.tar.gz is expected pre-staged under <repo>/.local/llama-src
# (pass -Tarball to copy it from anywhere) so fetch-llama-src.ps1 never downloads.
#
#   pwsh -File build-stack.ps1            # v1.1.1 + OV 2026.5.1 defaults
param(
  [string]$ToolsRoot = "<verify-root>\memory-upgrade\tools",
  [string]$Commit = "1579b02545274244eb159d204218d8dfab37baf0",
  # Pre-staged tarball; copied into <repo>/.local/llama-src when given.
  [string]$Tarball = "",
  [string]$OvToolkit = "E:\temp\llm-ime\.tools\openvino_toolkit_windows_2026.5.1.23908.ab249a03430_x86_64",
  # Directory containing CL/cl2.hpp (Khronos OpenCL-Headers + OpenCL-CLHPP).
  [string]$OpenClHeaders = "E:\temp\llm-ime\.tools\opencl-headers\include",
  [string]$OpenClDll = "C:\Program Files\llm-ime\backend\OpenCL.dll",
  [string]$BuildSuffix = "-memnew",
  [int]$Parallel = 8
)
$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$ProjectDir = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$RepoRoot = Split-Path $ProjectDir -Parent
$BackendBuild = Join-Path $ProjectDir ("build" + $BuildSuffix)

if (-not (Test-Path $OvToolkit)) { throw "OpenVINO toolkit not found: $OvToolkit" }
if (-not (Test-Path (Join-Path $OpenClHeaders "CL/cl2.hpp"))) { throw "CL/cl2.hpp not found under $OpenClHeaders" }
New-Item -ItemType Directory -Force -Path $ToolsRoot | Out-Null

if ($Tarball) {
  $Work = Join-Path $RepoRoot ".local/llama-src"
  New-Item -ItemType Directory -Force -Path $Work | Out-Null
  $dst = Join-Path $Work ("llama-" + $Commit + ".tar.gz")
  if (-not (Test-Path $dst)) {
    Copy-Item $Tarball $dst
    Write-Host "staged tarball -> $dst"
  }
}

$env:LLM_IME_TOOLS_ROOT = $ToolsRoot
$env:INTEL_OPENVINO_DIR = $OvToolkit
# ocl_wrapper.hpp needs CL/cl2.hpp; FindOpenCL env hints lose to PATH/CUDA, so the
# include dir must be passed explicitly (build-llama.ps1 hook).
$env:LLM_IME_CMAKE_EXTRA = "-DOpenCL_INCLUDE_DIR=" + $OpenClHeaders.Replace('\', '/')
Write-Host "LLM_IME_TOOLS_ROOT=$env:LLM_IME_TOOLS_ROOT"
Write-Host "INTEL_OPENVINO_DIR=$env:INTEL_OPENVINO_DIR"
Write-Host "LLM_IME_CMAKE_EXTRA=$env:LLM_IME_CMAKE_EXTRA"

# Each step runs in a fresh child pwsh process: npu-env.ps1 initializes MSVC via
# VsDevCmd.bat, which is not re-entrant — a second run with the first run's
# environment already set (VS*COMNTOOLS & co) dies with an unquoted-path parse
# error ("C:\Program was unexpected at this time."). Child processes inherit the
# $env: settings above, so each sees VsDevCmd exactly once.
$Pwsh = Join-Path $PSHOME "pwsh.exe"

& $Pwsh -NoProfile -File (Join-Path $ProjectDir "fetch-llama-src.ps1") -Commit $Commit -Full
if ($LASTEXITCODE -ne 0) { throw "fetch-llama-src failed" }

& $Pwsh -NoProfile -File (Join-Path $ProjectDir "build-llama.ps1") -Variant openvino -BuildSuffix $BuildSuffix -Parallel $Parallel
if ($LASTEXITCODE -ne 0) { throw "build-llama failed" }

# The backend CMakeLists stages OpenCL.dll from the llama build tree's bin/; the
# llama build does not produce it. Stage the shipped copy (OpenCL 3.0 ICD loader).
$LlamaSuffix = $BuildSuffix -replace "^[-_]", "-"
if ($BuildSuffix -notmatch "^[-_.]") { $LlamaSuffix = "-" + $LlamaSuffix }
$LlamaBin = Join-Path $ToolsRoot ("llama-cpp-openvino" + $LlamaSuffix + "-build\bin")
if (-not (Test-Path (Join-Path $LlamaBin "OpenCL.dll"))) {
  if (-not (Test-Path $OpenClDll)) { throw "OpenCL.dll to stage not found: $OpenClDll" }
  New-Item -ItemType Directory -Force -Path $LlamaBin | Out-Null
  Copy-Item $OpenClDll $LlamaBin
  Write-Host "staged OpenCL.dll into $LlamaBin"
}

& $Pwsh -NoProfile -File (Join-Path $ProjectDir "build.ps1") -Variant openvino -BuildSuffix $BuildSuffix -Parallel $Parallel
if ($LASTEXITCODE -ne 0) { throw "backend build failed" }

# ISA baseline evidence: MSVC must compile ggml-cpu with /arch:AVX2 and nothing
# stronger (no whole-package AVX-512/AMX pinning; OV CPU dispatches at runtime).
$Ninja = Join-Path $ToolsRoot ("llama-cpp-openvino" + $LlamaSuffix + "-build\build.ninja")
if (Test-Path $Ninja) {
  $arch = Select-String -Path $Ninja -Pattern "/arch:[A-Za-z0-9]+" -AllMatches |
    ForEach-Object { $_.Matches.Value } | Sort-Object -Unique
  Write-Host ("ISA baseline in build.ninja: " + ($arch -join ", "))
} else {
  Write-Host "warning: $Ninja not found; ISA baseline not verified"
}
Write-Host "build-stack complete: backend=$BackendBuild"