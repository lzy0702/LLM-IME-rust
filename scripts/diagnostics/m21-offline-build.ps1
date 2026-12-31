# M21 offline build driver (ASCII only: Windows PowerShell reads non-BOM UTF-8
# as GBK). Reproducible build for the tail-spike fix on machines whose .tools
# tree lacks the OpenVINO toolkit:
#   1. imports the VS2022/2026 MSVC environment (VsDevCmd) + VS cmake/ninja;
#   2. injects a stub ggml-openvino.lib + the packaged ggml-openvino.dll /
#      OpenCL.dll into the llama.cpp build tree, so the stock backend
#      CMakeLists (M15-owned, untouched) configures with its default
#      LLM_IME_ENABLE_OPENVINO=ON and the staged ggml-openvino.dll still
#      provides the OpenVINO device at runtime (GGML_OPENVINO=OFF core llama
#      build);
#   3. configures + builds apps/backend-cpp/build-m21 and apps/ime/build-m21
#      with -DCMAKE_CXX_FLAGS="/utf-8 /arch:AVX2" (backend test targets carry
#      UTF-8 literals without their own /utf-8; AVX2 is the M21 baseline, no
#      AVX-512/AMX requirement).
#
#   pwsh -NoProfile -File scripts/diagnostics/m21-offline-build.ps1 [-Ctest]
param([switch]$Ctest)

$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$RepoRoot = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$ToolsRoot = Join-Path $RepoRoot ".tools"
if (-not (Test-Path (Join-Path $ToolsRoot "llama-cpp-master/include/llama.h"))) {
    throw "llama.cpp source tree missing under $ToolsRoot (fetch-llama-src.ps1)"
}

$VsWhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio/Installer/vswhere.exe"
# Pin VS2022 (17.x): the build-m21 cache was configured with its cl (19.44);
# VS2026 headers (19.52) against the cached 19.44 cl trip STL1001.
$VsPath = & $VsWhere -version "[17.0,18.0)" -prerelease -products * `
    -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
    -property installationPath -sort | Select-Object -First 1
if (-not $VsPath) { throw "Visual Studio C++ tools not found (vswhere)" }
$VsDevCmd = Join-Path $VsPath "Common7/Tools/VsDevCmd.bat"
& cmd.exe /d /s /c "`"$VsDevCmd`" -no_logo -arch=x64 -host_arch=x64 && set" |
    ForEach-Object {
        $Name, $Value = $_ -split "=", 2
        if ($null -ne $Value -and $Name -match "^[A-Za-z_][A-Za-z0-9_]*$") {
            Set-Item -Path "Env:$Name" -Value $Value
        }
    }
if ($LASTEXITCODE -ne 0) { throw "VsDevCmd failed" }
$CMakeRoot = Join-Path $VsPath "Common7/IDE/CommonExtensions/Microsoft/CMake"
$env:PATH = (Join-Path $CMakeRoot "CMake/bin") + ";" + (Join-Path $CMakeRoot "Ninja") + ";" + $env:PATH

# 2. Stub OpenVINO import lib + packaged runtime DLLs in the llama build tree.
# The stub must carry the packaged ggml-openvino.dll's export entries: an
# empty lib links but leaves the DLL out of the import table, so it is never
# loaded, no OPENVINO ggml device registers, and igpu silently falls back to
# CPU (observed: device=cpu in the backend log).
$OvLibDir = Join-Path $ToolsRoot "llama-cpp-master-build/ggml/src/ggml-openvino"
$OvLib = Join-Path $OvLibDir "ggml-openvino.lib"
$PfBackend = "C:/Program Files/llm-ime/backend"
if (-not (Test-Path $OvLib)) {
    New-Item -ItemType Directory -Force -Path $OvLibDir | Out-Null
    $PfOvDll = Join-Path $PfBackend "ggml-openvino.dll"
    $Exports = & dumpbin.exe /EXPORTS $PfOvDll |
        Where-Object { $_ -match "^\s+\d+\s+[0-9A-Fa-f]+\s+[0-9A-Fa-f]+\s+\w" } |
        ForEach-Object { ($_ -split "\s+")[-1] } |
        Where-Object { $_ } | Sort-Object -Unique
    $Def = Join-Path $OvLibDir "ggml-openvino.def"
    Set-Content -Path $Def -Value (@("LIBRARY ggml-openvino.dll") +
        (@("EXPORTS") + $Exports | ForEach-Object { "    $_" })) -Encoding ASCII
    & lib.exe /NOLOGO /MACHINE:X64 /DEF:$Def /OUT:$OvLib
    if ($LASTEXITCODE -ne 0) { throw "stub ggml-openvino.lib failed" }
    Write-Host "m21: stub ggml-openvino.lib created ($($Exports.Count) exports)"
}
$PfBackend = "C:/Program Files/llm-ime/backend"
$BinDir = Join-Path $ToolsRoot "llama-cpp-master-build/bin"
foreach ($dll in @("ggml-openvino.dll", "OpenCL.dll")) {
    $dst = Join-Path $BinDir $dll
    if (-not (Test-Path $dst)) {
        Copy-Item (Join-Path $PfBackend $dll) $dst
        Write-Host "m21: staged $dll from PF package"
    }
}

# 3. Configure + build both trees.
$Flags = "-DCMAKE_BUILD_TYPE=Release", "-DCMAKE_CXX_FLAGS=/utf-8 /arch:AVX2",
         "-DLLM_IME_TOOLS_ROOT=$ToolsRoot",
         "-DLLM_IME_ENABLE_OPENVINO=ON", "-DLLM_IME_ENABLE_CUDA=OFF"
& cmake -S apps/backend-cpp -B apps/backend-cpp/build-m21 -G Ninja @Flags
if ($LASTEXITCODE -ne 0) { throw "backend configure failed" }
& cmake --build apps/backend-cpp/build-m21 -j 8
if ($LASTEXITCODE -ne 0) { throw "backend build failed" }
& cmake -S apps/ime -B apps/ime/build-m21 -G Ninja @Flags
if ($LASTEXITCODE -ne 0) { throw "ime configure failed" }
& cmake --build apps/ime/build-m21 -j 8
if ($LASTEXITCODE -ne 0) { throw "ime build failed" }
Write-Host "m21: builds OK"

if ($Ctest) {
    & ctest --test-dir apps/ime/build-m21 --output-on-failure
    if ($LASTEXITCODE -ne 0) { throw "ctest failed" }
}