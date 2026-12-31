# Build llama.cpp from .tools/llama-cpp-master with the requested ggml backends.
#
# Variants:
#   cuda           GGML_CUDA=ON (dGPU)          -> .tools/llama-cpp-cuda-build
#   cuda-openvino  GGML_CUDA=ON + OPENVINO=ON   -> .tools/llama-cpp-cuda-openvino-build
#   openvino       GGML_OPENVINO=ON only        -> .tools/llama-cpp-openvino-build
#
# Only the libraries are built (tests/examples/tools/app/server are disabled), which keeps the
# build to a few minutes. The produced import libraries + DLLs are what apps/backend-cpp links.
# -BuildSuffix keeps a separate tree per toolchain (for example -vs2026 next to the default).
#
# CUDA: scripts/cuda-env.ps1 picks the newest installed toolkit (override LLM_IME_CUDA_ROOT)
# and prepends its bin/ to PATH, so a stale PATH entry cannot win. CUDA hosts newer than 13.4
# accept VS2026; older ones reject MSVC 19.5x, so cuda-env pins VS2022 in that case.
# ASCII only: Windows PowerShell reads non-BOM UTF-8 as GBK.
param(
	[ValidateSet("cuda", "cuda-openvino", "openvino")][string]$Variant = "cuda",
	[string]$CudaArch = "89",
	# Appended to the build tree name so two toolchains (VS2022 / VS2026) can coexist.
	[string]$BuildSuffix = "",
	[int]$Parallel = 8
)
$ErrorActionPreference = "Stop"
$ProjectDir = $PSScriptRoot
$RepoRoot = Split-Path (Split-Path $ProjectDir -Parent) -Parent

$CudaFlag = if ($Variant -like "cuda*") { "ON" } else { "OFF" }
$OvFlag = if ($Variant -like "*openvino") { "ON" } else { "OFF" }
$CudaRoot = $null
$CudaVersion = $null
if ($CudaFlag -eq "ON") {
	. (Join-Path $RepoRoot "scripts/cuda-env.ps1")
}
# Dot-source the repo env: MSVC (VsDevCmd), OpenVINO setupvars, cmake/ninja paths.
. (Join-Path $RepoRoot "scripts/npu-env.ps1")

$ToolsRoot = if ($env:LLM_IME_TOOLS_ROOT) { $env:LLM_IME_TOOLS_ROOT } else { Join-Path $RepoRoot ".tools" }
$Src = Join-Path $ToolsRoot "llama-cpp-master"
if ($BuildSuffix -and $BuildSuffix -notmatch "^[-_.]") { $BuildSuffix = "-$BuildSuffix" }
$Build = Join-Path $ToolsRoot ("llama-cpp-" + $Variant + $BuildSuffix + "-build")
if (-not (Test-Path (Join-Path $Src "include/llama.h"))) {
	throw "llama.cpp sources missing: $Src (run apps/backend-cpp/fetch-llama-src.ps1)"
}

$ConfigureFlags = @(
	"-DCMAKE_BUILD_TYPE=Release",
	"-DBUILD_SHARED_LIBS=ON",
	# Never optimize for the build host: GGML_NATIVE=ON bakes the builder's ISA
	# (AVX-512/AMX) into ggml-cpu/llama and crashes AVX2-only machines
	# (0xC000001D STATUS_ILLEGAL_INSTRUCTION).
	"-DGGML_NATIVE=OFF",
	# Runtime ISA dispatch: backends are DLLs and ggml-cpu is built once per ISA
	# feature set (ggml-cpu-<isa>.dll); ggml_backend_load_all() picks the best
	# variant for the running CPU. AVX2 (haswell) is the product minimum.
	"-DGGML_BACKEND_DL=ON",
	"-DGGML_CPU_ALL_VARIANTS=ON",
	"-DGGML_CUDA=$CudaFlag",
	"-DGGML_OPENVINO=$OvFlag",
	"-DGGML_VULKAN=OFF",
	"-DLLAMA_CURL=OFF",
	"-DLLAMA_BUILD_TESTS=OFF",
	"-DLLAMA_BUILD_EXAMPLES=OFF",
	"-DLLAMA_BUILD_TOOLS=OFF",
	"-DLLAMA_BUILD_SERVER=OFF",
	"-DLLAMA_BUILD_APP=OFF",
	"-DLLAMA_BUILD_COMMON=OFF",
	"-DCMAKE_C_COMPILER=$env:CC",
	"-DCMAKE_CXX_COMPILER=$env:CXX"
)
# Force MSVC lib.exe as the archiver (CMake may otherwise pick llvm-ar, which rejects /OUT:).
if ($LibExe) { $ConfigureFlags += "-DCMAKE_AR=$($LibExe.Replace('\', '/'))" }
$Rc = Get-Command rc.exe -ErrorAction SilentlyContinue
if ($Rc) { $ConfigureFlags += "-DCMAKE_RC_COMPILER=$($Rc.Source.Replace('\', '/'))" }
if ($CudaFlag -eq "ON") {
	$ConfigureFlags += "-DCMAKE_CUDA_ARCHITECTURES=$CudaArch"
	if ($CudaRoot) {
		$Nvcc = Join-Path $CudaRoot "bin/nvcc.exe"
		$ConfigureFlags += "-DCMAKE_CUDA_COMPILER=$($Nvcc.Replace('\', '/'))"
	}
}

. (Join-Path $RepoRoot "scripts/build-cache.ps1")
# A cached CMakeCache pins the previous CUDA/MSVC compilers; changing them needs a fresh tree.
Reset-CMakeCacheIfChanged -BuildDir $Build -Key CMAKE_CXX_COMPILER -Value $env:CXX
if ($CudaFlag -eq "ON" -and $CudaRoot) {
	Reset-CMakeCacheIfChanged -BuildDir $Build -Key CMAKE_CUDA_COMPILER -Value (Join-Path $CudaRoot "bin/nvcc.exe")
}

if ($OvFlag -eq "ON" -and $Toolchain -and (Test-Path $Toolchain)) {
	# vcpkg toolchain is only needed for the OpenVINO build (it pulls OpenVINO headers/libs).
	$ConfigureFlags += "-DCMAKE_TOOLCHAIN_FILE=$($Toolchain.Replace('\', '/'))"
}
# LLM_IME_CMAKE_EXTRA: semicolon-separated extra -D flags for the local toolchain
# (for example -DOpenCL_INCLUDE_DIR=<dir>: ocl_wrapper.hpp needs CL/cl2.hpp, which
# neither the OpenVINO wheel nor the CUDA toolkit ships). Set by the OpenVINO tree's
# setupvars.ps1; empty on machines whose OpenCL headers come from elsewhere.
if ($env:LLM_IME_CMAKE_EXTRA) {
	foreach ($extra in ($env:LLM_IME_CMAKE_EXTRA -split ';')) {
		if ($extra.Trim()) { $ConfigureFlags += $extra.Trim() }
	}
}

Write-Host "Configuring llama.cpp ($Variant) -> $Build"
& $CMake -S $Src -B $Build -G Ninja @ConfigureFlags
if ($LASTEXITCODE -ne 0) { throw "llama.cpp configuration failed" }
Write-Host "Building llama.cpp ($Variant), parallel=$Parallel"
& $CMake --build $Build --parallel $Parallel
if ($LASTEXITCODE -ne 0) { throw "llama.cpp build failed" }
Write-Host "Built: $Build"