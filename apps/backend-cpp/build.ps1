# Build the C++ IME backend against prebuilt llama.cpp libraries.
#
# Variants (each uses its own llama.cpp build tree and its own build directory):
#   openvino  iGPU + NPU via ggml-openvino (default)   -> build/       .tools/llama-cpp-master-build
#   cuda      dGPU via ggml-cuda only                  -> build-cuda/  .tools/llama-cpp-cuda-build
#   all       iGPU + NPU + dGPU in one binary          -> build-all/   .tools/llama-cpp-cuda-openvino-build
#
# The llama.cpp trees are produced by build-llama.ps1 (see docs/backend-cpp.md).
# Dot-sources the repo MSVC/OpenVINO env (npu-env.ps1) for cl/cmake/ninja paths.
# ASCII only: Windows PowerShell reads non-BOM UTF-8 as GBK.
param(
	[ValidateSet("openvino", "cuda", "all")][string]$Variant = "openvino",
	# Appended to the build directory and (by default) to the llama.cpp tree name, so a second
	# toolchain (for example VS2026 next to VS2022) gets its own tree: -BuildSuffix -vs2026.
	[string]$BuildSuffix = "",
	[int]$Parallel = 8
)
$ErrorActionPreference = "Stop"
$ProjectDir = $PSScriptRoot
$RepoRoot = Split-Path (Split-Path $ProjectDir -Parent) -Parent
# CUDA toolkit first: it prepends the newest installed toolkit's bin/ to PATH (a stale v13.0
# entry otherwise wins) and pins VS2022 only for CUDA releases that reject VS2026.
if ($Variant -like "cuda*") {
	. (Join-Path $RepoRoot "scripts/cuda-env.ps1")
}
# Dot-source the repo env: MSVC (VsDevCmd), OpenVINO setupvars, cmake/ninja paths.
. (Join-Path $RepoRoot "scripts/npu-env.ps1")

$ToolsRoot = if ($env:LLM_IME_TOOLS_ROOT) { $env:LLM_IME_TOOLS_ROOT } else { Join-Path $RepoRoot ".tools" }
if ($BuildSuffix -and $BuildSuffix -notmatch "^[-_.]") { $BuildSuffix = "-$BuildSuffix" }
$LlamaSuffix = $BuildSuffix -replace "^[-_]", "-"
switch ($Variant) {
	"openvino" {
		$BuildDir = Join-Path $ProjectDir "build$BuildSuffix"
		# build-llama.ps1 names it llama-cpp-openvino<suffix>-build; the development package ships
		# a prebuilt tree named llama-cpp-master<suffix>-build, so prefer whichever exists.
		$LlamaCandidates = @(
			(Join-Path $ToolsRoot "llama-cpp-openvino$LlamaSuffix-build"),
			(Join-Path $ToolsRoot "llama-cpp-master$LlamaSuffix-build")
		)
	}
	"cuda" {
		$BuildDir = Join-Path $ProjectDir "build-cuda$BuildSuffix"
		$LlamaCandidates = @(Join-Path $ToolsRoot "llama-cpp-cuda$LlamaSuffix-build")
	}
	"all" {
		$BuildDir = Join-Path $ProjectDir "build-all$BuildSuffix"
		$LlamaCandidates = @(Join-Path $ToolsRoot "llama-cpp-cuda-openvino$LlamaSuffix-build")
	}
}
$LlamaBuild = $LlamaCandidates | Where-Object { Test-Path (Join-Path $_ "src/llama.lib") } | Select-Object -First 1
if (-not $LlamaBuild) { $LlamaBuild = $LlamaCandidates[0] }
Write-Host "llama.cpp tree: $LlamaBuild"

$ConfigureFlags = @(
	"-DCMAKE_BUILD_TYPE=Release",
	# Pass the tools root explicitly: CMakeLists derives its own default from the
	# repository layout (REPO_ROOT/.tools, then DEPLOY_ROOT/.tools), which diverges
	# from this script's $ToolsRoot when LLM_IME_TOOLS_ROOT points elsewhere (e.g.
	# an isolated verification tree) or when the checkout lives in a nested worktree.
	"-DLLM_IME_TOOLS_ROOT=$($ToolsRoot.Replace('\','/'))",
	"-DLLAMA_SRC=$($ToolsRoot.Replace('\','/') + '/llama-cpp-master')",
	"-DLLAMA_BUILD=$($LlamaBuild.Replace('\','/'))",
	"-DCMAKE_C_COMPILER=$env:CC",
	"-DCMAKE_CXX_COMPILER=$env:CXX"
)
if ($Variant -eq "openvino") {
	$ConfigureFlags += "-DLLM_IME_ENABLE_OPENVINO=ON", "-DLLM_IME_ENABLE_CUDA=OFF"
} elseif ($Variant -eq "cuda") {
	$ConfigureFlags += "-DLLM_IME_ENABLE_OPENVINO=OFF", "-DLLM_IME_ENABLE_CUDA=ON"
} else {
	$ConfigureFlags += "-DLLM_IME_ENABLE_OPENVINO=ON", "-DLLM_IME_ENABLE_CUDA=ON"
}
# Force MSVC lib.exe as archiver (CMake may otherwise pick llvm-ar, which rejects /OUT:).
if ($LibExe) { $ConfigureFlags += "-DCMAKE_AR=$($LibExe.Replace('\','/'))" }
$Rc = Get-Command rc.exe -ErrorAction SilentlyContinue
if ($Rc) { $ConfigureFlags += "-DCMAKE_RC_COMPILER=$($Rc.Source.Replace('\','/'))" }

. (Join-Path $RepoRoot "scripts/build-cache.ps1")
# Switching MSVC toolchains (VS2022 <-> VS2026) invalidates the existing build tree.
Reset-CMakeCacheIfChanged -BuildDir $BuildDir -Key CMAKE_CXX_COMPILER -Value $env:CXX

Write-Host "Configuring llm_ime_backend ($Variant) -> $BuildDir"
& $CMake -S $ProjectDir -B $BuildDir -G Ninja @ConfigureFlags
if ($LASTEXITCODE -ne 0) { throw "CMake configuration failed" }
Write-Host "Building"
& $CMake --build $BuildDir --parallel $Parallel
if ($LASTEXITCODE -ne 0) { throw "Build failed" }
Write-Host "Build complete: $BuildDir"