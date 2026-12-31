# Build llama.cpp from .tools/llama-cpp-master with the requested ggml backends
# for the Rust IME backend (OpenVINO-free).
#
# Variants:
#   vulkan-cuda  GGML_VULKAN=ON + GGML_CUDA=ON  -> .tools/llama-cpp-vulkan-cuda<suffix>-build
#   vulkan       GGML_VULKAN=ON only            -> .tools/llama-cpp-vulkan<suffix>-build
#   cuda         GGML_CUDA=ON only              -> .tools/llama-cpp-cuda<suffix>-build
#
# Pure ASCII only (compatible with Windows PowerShell 5.1 and pwsh 7).
[CmdletBinding()]
param(
  [ValidateSet("vulkan-cuda", "vulkan", "cuda")]
  [string]$Variant = "vulkan-cuda",

  [string]$CudaArch = "all",

  [string]$BuildSuffix = "",

  [int]$Parallel = 0,

  [string]$ToolsRoot = ""
)

$ErrorActionPreference = "Stop"

$ExpectedCommit = "1579b02545274244eb159d204218d8dfab37baf0"
$RepoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..")).Path

if (-not $ToolsRoot) {
  $ToolsRoot = if ($env:LLM_IME_TOOLS_ROOT) {
    $env:LLM_IME_TOOLS_ROOT
  } else {
    Join-Path $RepoRoot ".tools"
  }
}

if ($BuildSuffix -and $BuildSuffix -notmatch "^[-_.]") {
  $BuildSuffix = "-$BuildSuffix"
}

$Src = Join-Path $ToolsRoot "llama-cpp-master"
$Build = Join-Path $ToolsRoot ("llama-cpp-" + $Variant + $BuildSuffix + "-build")

if (-not (Test-Path -LiteralPath (Join-Path $Src "include/llama.h") -PathType Leaf)) {
  throw "llama.cpp sources missing: $Src (expected include/llama.h at commit $ExpectedCommit)"
}

# Warn if source tree is not at the pinned commit.
$gitCmd = Get-Command git -ErrorAction SilentlyContinue
if ($gitCmd -and (Test-Path -LiteralPath (Join-Path $Src ".git"))) {
  $actualCommit = (& $gitCmd.Source -C $Src rev-parse HEAD 2>$null | Select-Object -First 1)
  if ($LASTEXITCODE -eq 0 -and $actualCommit) {
    $actualCommit = $actualCommit.Trim()
    if ($actualCommit -ne $ExpectedCommit) {
      Write-Warning ("llama.cpp HEAD is {0}, expected pinned commit {1}" -f $actualCommit, $ExpectedCommit)
    }
  }
}

$VulkanFlag = if ($Variant -eq "vulkan-cuda" -or $Variant -eq "vulkan") { "ON" } else { "OFF" }
$CudaFlag = if ($Variant -eq "vulkan-cuda" -or $Variant -eq "cuda") { "ON" } else { "OFF" }

$CudaRoot = $null
$CudaVersion = $null
if ($CudaFlag -eq "ON") {
  . (Join-Path $RepoRoot "scripts/cuda-env.ps1")
}

# Resolve MSVC environment directly without dot-sourcing OpenVINO setupvars.
function Initialize-MsvcEnvironment {
  $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio/Installer/vswhere.exe"
  if (-not (Test-Path -LiteralPath $vswhere -PathType Leaf)) {
    throw "vswhere.exe not found at $vswhere"
  }
  $vsRange = if ($env:LLM_IME_VS_RANGE) { $env:LLM_IME_VS_RANGE } else { "[17.0,19.0)" }
  $vsPath = & $vswhere -version $vsRange -prerelease -products * `
    -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
    -property installationPath -sort | Select-Object -First 1
  if (-not $vsPath) {
    throw "Visual Studio C++ tools not found (vswhere range $vsRange)"
  }
  $vsDevCmd = Join-Path $vsPath "Common7/Tools/VsDevCmd.bat"
  if (-not (Test-Path -LiteralPath $vsDevCmd -PathType Leaf)) {
    throw "VsDevCmd.bat not found at $vsDevCmd"
  }
  & cmd.exe /d /s /c "`"$vsDevCmd`" -no_logo -arch=x64 -host_arch=x64 && set" | ForEach-Object {
    $name, $value = $_ -split "=", 2
    if ($null -ne $value -and $name -match "^[A-Za-z_][A-Za-z0-9_]*$") {
      Set-Item -Path "Env:$name" -Value $value
    }
  }
  if ($LASTEXITCODE -ne 0) {
    throw "Failed to initialize MSVC environment via VsDevCmd.bat"
  }

  $cmakeRoot = Join-Path $vsPath "Common7/IDE/CommonExtensions/Microsoft/CMake"
  $vsCmakeBin = Join-Path $cmakeRoot "CMake/bin"
  $vsNinjaDir = Join-Path $cmakeRoot "Ninja"
  if (Test-Path -LiteralPath $vsCmakeBin -PathType Container) {
    $env:PATH = "$vsCmakeBin;$env:PATH"
  }
  if (Test-Path -LiteralPath $vsNinjaDir -PathType Container) {
    $env:PATH = "$vsNinjaDir;$env:PATH"
  }

  $cmakeExe = (Get-Command cmake.exe -ErrorAction Stop).Source
  $ninjaExe = (Get-Command ninja.exe -ErrorAction Stop).Source
  $clExe = (Get-Command cl.exe -ErrorAction Stop).Source
  $libExe = Join-Path (Split-Path $clExe -Parent) "lib.exe"
  if (-not (Test-Path -LiteralPath $libExe -PathType Leaf)) {
    throw "MSVC lib.exe not found: $libExe"
  }
  $rcCmd = Get-Command rc.exe -ErrorAction SilentlyContinue
  $rcExe = if ($rcCmd) { $rcCmd.Source } else { $null }

  $env:CC = $clExe.Replace("\", "/")
  $env:CXX = $clExe.Replace("\", "/")
  $env:CMAKE_GENERATOR = "Ninja"
  # llama.cpp sources contain UTF-8 literals; preserve default flags via CL.
  $env:CL = "/utf-8"

  return @{
    CMake  = $cmakeExe
    Ninja  = $ninjaExe
    LibExe = $libExe
    RcExe  = $rcExe
  }
}

$Toolchain = Initialize-MsvcEnvironment
$CMake = $Toolchain.CMake
$LibExe = $Toolchain.LibExe
$RcExe = $Toolchain.RcExe

if ($Parallel -le 0) {
  $Parallel = [Math]::Max(1, [Environment]::ProcessorCount)
}

$ConfigureFlags = @(
  "-DCMAKE_BUILD_TYPE=Release",
  "-DBUILD_SHARED_LIBS=ON",
  # Never optimize for the build host: avoid baking AVX-512/AMX into baseline DLLs.
  "-DGGML_NATIVE=OFF",
  "-DGGML_BACKEND_DL=ON",
  "-DGGML_CPU_ALL_VARIANTS=ON",
  "-DGGML_OPENVINO=OFF",
  "-DGGML_VULKAN=$VulkanFlag",
  "-DGGML_CUDA=$CudaFlag",
  "-DLLAMA_CURL=OFF",
  "-DLLAMA_BUILD_TESTS=OFF",
  "-DLLAMA_BUILD_EXAMPLES=OFF",
  "-DLLAMA_BUILD_TOOLS=OFF",
  "-DLLAMA_BUILD_SERVER=OFF",
  "-DLLAMA_BUILD_APP=OFF",
  "-DLLAMA_BUILD_COMMON=OFF",
  "-DCMAKE_C_COMPILER=$env:CC",
  "-DCMAKE_CXX_COMPILER=$env:CXX",
  "-DCMAKE_AR=$($LibExe.Replace('\', '/'))"
)

if ($RcExe) {
  $ConfigureFlags += "-DCMAKE_RC_COMPILER=$($RcExe.Replace('\', '/'))"
}

if ($CudaFlag -eq "ON") {
  $ConfigureFlags += "-DCMAKE_CUDA_ARCHITECTURES=$CudaArch"
  if ($CudaRoot) {
    $Nvcc = Join-Path $CudaRoot "bin/nvcc.exe"
    if (Test-Path -LiteralPath $Nvcc -PathType Leaf) {
      $ConfigureFlags += "-DCMAKE_CUDA_COMPILER=$($Nvcc.Replace('\', '/'))"
    }
  }
}

$BuildCacheScript = Join-Path $RepoRoot "scripts/build-cache.ps1"
if (Test-Path -LiteralPath $BuildCacheScript -PathType Leaf) {
  . $BuildCacheScript
  Reset-CMakeCacheIfChanged -BuildDir $Build -Key CMAKE_CXX_COMPILER -Value $env:CXX
  if ($CudaFlag -eq "ON" -and $CudaRoot) {
    Reset-CMakeCacheIfChanged -BuildDir $Build -Key CMAKE_CUDA_COMPILER -Value (Join-Path $CudaRoot "bin/nvcc.exe")
  }
}

if ($env:LLM_IME_CMAKE_EXTRA) {
  foreach ($extra in ($env:LLM_IME_CMAKE_EXTRA -split ";")) {
    $trimmed = $extra.Trim()
    if ($trimmed) {
      $ConfigureFlags += $trimmed
    }
  }
}

Write-Host ("=== Configuring llama.cpp ({0}, vulkan={1}, cuda={2}, openvino=OFF) -> {3} ===" -f `
  $Variant, $VulkanFlag, $CudaFlag, $Build)
& $CMake -S $Src -B $Build -G Ninja @ConfigureFlags
if ($LASTEXITCODE -ne 0) {
  throw "llama.cpp configuration failed with exit code $LASTEXITCODE"
}

Write-Host ("=== Building llama.cpp ({0}, parallel={1}) ===" -f $Variant, $Parallel)
& $CMake --build $Build --parallel $Parallel
if ($LASTEXITCODE -ne 0) {
  throw "llama.cpp build failed with exit code $LASTEXITCODE"
}

Write-Host ("Built: {0}" -f $Build)
