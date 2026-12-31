# Shared build environment for the C++ backend (dot-source this file).
# Sets up MSVC + OpenVINO + CMake/Ninja so apps/backend-cpp/build.ps1 and build-llama.ps1
# resolve the same compilers and toolchain. ASCII-only: Windows PowerShell 5.1 reads
# non-BOM UTF-8 as GBK.

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path $PSScriptRoot -Parent
$DeploymentRoot = Split-Path $RepoRoot -Parent
$ToolsRoot = if ($env:LLM_IME_TOOLS_ROOT) { $env:LLM_IME_TOOLS_ROOT } else { Join-Path $DeploymentRoot ".tools" }
$OpenVinoRoot = if ($env:INTEL_OPENVINO_DIR) {
	$env:INTEL_OPENVINO_DIR
} else {
	Join-Path $ToolsRoot "openvino_toolkit_windows_2026.5.1.23908.ab249a03430_x86_64"
}
$VcpkgRoot = if ($env:VCPKG_ROOT) { $env:VCPKG_ROOT } else { Join-Path $ToolsRoot "vcpkg" }
$VsWhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio/Installer/vswhere.exe"
# VS2022 (17.x) and VS2026 (18.x) are both supported; the newest installed one wins.
# Use -sort so Build Tools/Insiders installations come back newest first.
$VsRange = if ($env:LLM_IME_VS_RANGE) { $env:LLM_IME_VS_RANGE } else { "[17.0,19.0)" }
$VsPath = & $VsWhere -version $VsRange -prerelease -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath -sort
if (-not $VsPath) { throw "Visual Studio 2022/2026 C++ tools were not found (vswhere range $VsRange)" }
$VsPath = $VsPath | Select-Object -First 1
Write-Verbose "Visual Studio: $VsPath"
$VsDevCmd = Join-Path $VsPath "Common7/Tools/VsDevCmd.bat"
$CMakeRoot = Join-Path $VsPath "Common7/IDE/CommonExtensions/Microsoft/CMake"
$CMake = Join-Path $CMakeRoot "CMake/bin/cmake.exe"
$Ninja = Join-Path $CMakeRoot "Ninja/ninja.exe"
$OpenVinoSetup = Join-Path $OpenVinoRoot "setupvars.ps1"
$Toolchain = Join-Path $VcpkgRoot "scripts/buildsystems/vcpkg.cmake"

& cmd.exe /d /s /c "`"$VsDevCmd`" -no_logo -arch=x64 -host_arch=x64 && set" | ForEach-Object {
	$Name, $Value = $_ -split "=", 2
	if ($null -ne $Value -and $Name -match "^[A-Za-z_][A-Za-z0-9_]*$") {
		Set-Item -Path "Env:$Name" -Value $Value
	}
}
if ($LASTEXITCODE -ne 0) { throw "Failed to initialize the MSVC environment" }
. $OpenVinoSetup
$env:PATH = "$(Join-Path $CMakeRoot 'CMake/bin');$(Join-Path $CMakeRoot 'Ninja');$env:PATH"
$Cl = (Get-Command cl.exe -ErrorAction Stop).Source
$env:CC = $Cl.Replace("\", "/")
$env:CXX = $Cl.Replace("\", "/")
# Force MSVC lib.exe as archiver; CMake may otherwise pick Llvm llvm-ar which rejects /OUT: flags.
$LibExe = Join-Path (Split-Path $Cl -Parent) "lib.exe"
if (-not (Test-Path $LibExe)) { throw "MSVC lib.exe not found: $LibExe" }
$env:CMAKE_GENERATOR = "Ninja"
# llama.cpp sources contain UTF-8 literals; inject /utf-8 via CL so CMAKE_CXX_FLAGS defaults (with /EHsc) are preserved.
$env:CL = "/utf-8"
