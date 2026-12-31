[CmdletBinding()]
param(
  [ValidateSet("Debug", "Release", "RelWithDebInfo", "MinSizeRel")]
  [string]$Configuration = "Release",
  [ValidateSet("x64", "x86", "ARM64")]
  [string]$Architecture = "x64",
  [string]$BuildDir = "",
  [switch]$SkipTests
)

$ErrorActionPreference = "Stop"
$ProjectRoot = Split-Path $PSScriptRoot -Parent
if (-not $BuildDir) {
  $BuildDir = if ($Architecture -eq "x64") { Join-Path $ProjectRoot "build" }
              else { Join-Path $ProjectRoot "build-$Architecture" }
}
$VsWhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio/Installer/vswhere.exe"
$VsPath = & $VsWhere -version "[17.0,18.0)" -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath | Select-Object -First 1
if (-not $VsPath) { throw "Visual Studio 2022 C++ tools were not found" }
$CMakeRoot = Join-Path $VsPath "Common7/IDE/CommonExtensions/Microsoft/CMake"
$CMake = Join-Path $CMakeRoot "CMake/bin/cmake.exe"
$CTests = Join-Path $CMakeRoot "CMake/bin/ctest.exe"
$MSBuild = Join-Path $VsPath "MSBuild/Current/Bin/MSBuild.exe"
foreach ($Tool in @($CMake, $CTests, $MSBuild)) {
  if (-not (Test-Path -LiteralPath $Tool -PathType Leaf)) { throw "Tool not found: $Tool" }
}

& $CMake -S $ProjectRoot -B $BuildDir -G "Visual Studio 17 2022" -A $Architecture "-DCMAKE_CONFIGURATION_TYPES=$Configuration" "-DBUILD_TESTING=ON" "-DLLM_IME_ARCH=$Architecture"
if ($LASTEXITCODE -ne 0) { throw "CMake configure failed: $LASTEXITCODE" }
$Solution = Join-Path $BuildDir "llm_ime_frontend.sln"
& $MSBuild $Solution /m /nologo /verbosity:minimal "/p:Configuration=$Configuration" /p:Platform=$Architecture
if ($LASTEXITCODE -ne 0) { throw "MSBuild failed: $LASTEXITCODE" }
if (-not $SkipTests) {
  & $CTests --test-dir $BuildDir -C $Configuration --output-on-failure
  if ($LASTEXITCODE -ne 0) { throw "CTest failed: $LASTEXITCODE" }
} else {
  Write-Host "Tests skipped for $Architecture; run them on a matching device when available."
}

$Dll = Join-Path $BuildDir "$Configuration/LlmIme.dll"
Write-Host "Built: $Dll"
