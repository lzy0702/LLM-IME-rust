# M23 offline build + verification driver for the M21 backend live-deploy assets.
# (ASCII only: Windows PowerShell reads non-BOM UTF-8 as GBK.)
#
# Builds apps/backend-cpp and apps/ime (backend EXCLUDE_FROM_ALL subproject +
# model-gated cancellation regression) from this checkout (M23 worktree @
# e8cb94b = main M21 merge) with the M21 baseline flags:
#   -DCMAKE_BUILD_TYPE=Release -DCMAKE_CXX_FLAGS="/utf-8 /arch:AVX2"
# Tools root: a .tools tree with llama-cpp-master (+ llama-cpp-master-build with
# the M21 stub ggml-openvino.lib). Resolution order: -ToolsRoot, RepoRoot/.tools,
# then any .tower/worktrees/*/.tools. The stub lib / staged PF DLLs are created
# only when missing (shared M21 tree already has them).
#
# Verification, explicit non-zero exit on any failure:
#   1. AVX2 baseline: CMAKE_CXX_FLAGS in both CMake caches contains /arch:AVX2;
#   2. Runtime dispatch: ime_probe <model> cpu prints
#      "device: cpu [CPU (ggml runtime ISA dispatch)]" + "probe: OK"
#      (ggml-cpu picks the ISA at runtime; the backend exe itself is AVX2 baseline);
#   3. PF DLL compatibility (original DLLs stay put): export-name sets of the
#      packaged (Dec 13) runtime DLLs cover the names the new exe imports
#      (dumpbin diff), and the new exe loads + probes OK against those DLLs;
#   4. Backend suite (live model + PF assets, cpu): ime_dict_test,
#      ime_settings_test, ime_context_test, ime_chat_template_test, ime_cand_test;
#   5. ime CTest (13 tests; llm_ime_cancellation_tests full model-gated stack);
#   6. SHA256 manifest (.local/m23/asset-manifest.json + checksums.txt) for the
#      deploy asset (llm_ime_backend.exe + staged runtime DLLs) and the
#      diagnostic frontend DLL (ime-tree LlmIme.dll, verification phase only).
#
# No new model and no config change: the live MiniCPM5-1B-Q4_K_M model, PF
# assets and PF launch-env values are referenced read-only.
#
#   pwsh -NoProfile -File scripts/diagnostics/m23-build-assets.ps1 [-SkipCtest] [-ToolsRoot DIR]
param(
    [switch]$SkipCtest,
    [string]$ToolsRoot = "",
    [string]$Model = "",
    [string]$LocalDir = ""
)

$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$RepoRoot = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
if (-not $LocalDir) { $LocalDir = Join-Path $RepoRoot ".local/m23" }
New-Item -ItemType Directory -Force -Path $LocalDir | Out-Null

function Get-Stamp { Get-Date -Format 'yyyy-MM-dd HH:mm:ss' }
function Log([string]$msg) { Write-Output ("[{0}] m23-build: {1}" -f (Get-Stamp), $msg) }
$script:failures = 0
function Assert-Step([string]$name, [bool]$cond, [string]$detail = '') {
    if ($cond) { Log ("assert PASS " + $name + $(if ($detail) { " " + $detail } else { "" })) }
    else { $script:failures++; Log ("assert FAIL " + $name + $(if ($detail) { " " + $detail } else { "" })) }
}

# --- Paths (machine constants mirror m21-offline-build.ps1 / start-replay-backend.ps1) ---
$PfRoot = "C:/Program Files/llm-ime"
$PfBackend = Join-Path $PfRoot "backend"
$PfAssets = Join-Path $PfBackend "assets"
$PfFrontendDll = Join-Path $PfRoot "frontend/LlmIme.dll"
# Main checkout (git common dir): holds model-prep/ (gitignored, main-only) and
# the tower worktrees whose .tools trees back worktree builds.
$CommonDir = (& git -C $RepoRoot rev-parse --git-common-dir).Trim()
if (-not [IO.Path]::IsPathRooted($CommonDir)) { $CommonDir = Join-Path $RepoRoot $CommonDir }
$MainRoot = Split-Path $CommonDir -Parent
if (-not $Model) {
    $Model = Join-Path $MainRoot "model-prep/MiniCPM5-1B/gguf/MiniCPM5-1B-Q4_K_M.gguf"
}
if (-not (Test-Path $Model)) { throw "model not found: $Model" }
if (-not (Test-Path (Join-Path $PfAssets "dict"))) { throw "PF assets missing under $PfAssets" }
Log "model:  $Model"
Log "assets: $PfAssets"

# --- Tools root resolution ---
if (-not $ToolsRoot) {
    $candidates = @( (Join-Path $RepoRoot ".tools"), (Join-Path $MainRoot ".tools") )
    $wtRoot = Join-Path $MainRoot ".tower/worktrees"
    if (Test-Path $wtRoot) {
        $candidates += @(Get-ChildItem -Directory $wtRoot |
            ForEach-Object { Join-Path $_.FullName ".tools" })
    }
    $ToolsRoot = $candidates |
        Where-Object { Test-Path (Join-Path $_ "llama-cpp-master/include/llama.h") } |
        Select-Object -First 1
}
if (-not $ToolsRoot -or -not (Test-Path (Join-Path $ToolsRoot "llama-cpp-master/include/llama.h"))) {
    throw "no .tools tree with llama-cpp-master (pass -ToolsRoot)"
}
$LlamaBuild = Join-Path $ToolsRoot "llama-cpp-master-build"
if (-not (Test-Path (Join-Path $LlamaBuild "src/llama.lib"))) {
    throw "llama build tree missing import libs: $LlamaBuild"
}
Log "tools root: $ToolsRoot"

# --- MSVC env (VS2022 pinned, same as m21-offline-build.ps1) ---
$VsWhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio/Installer/vswhere.exe"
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
Log "vs: $VsPath"

# --- Stub OpenVINO import lib + packaged runtime DLLs (only when missing) ---
$OvLibDir = Join-Path $LlamaBuild "ggml/src/ggml-openvino"
$OvLib = Join-Path $OvLibDir "ggml-openvino.lib"
if (-not (Test-Path $OvLib)) {
    New-Item -ItemType Directory -Force -Path $OvLibDir | Out-Null
    $Exports = & dumpbin.exe /EXPORTS (Join-Path $PfBackend "ggml-openvino.dll") |
        Where-Object { $_ -match "^\s+\d+\s+[0-9A-Fa-f]+\s+[0-9A-Fa-f]+\s+\w" } |
        ForEach-Object { ($_ -split "\s+")[-1] } |
        Where-Object { $_ } | Sort-Object -Unique
    $Def = Join-Path $OvLibDir "ggml-openvino.def"
    Set-Content -Path $Def -Value (@("LIBRARY ggml-openvino.dll") +
        (@("EXPORTS") + $Exports | ForEach-Object { "    $_" })) -Encoding ASCII
    & lib.exe /NOLOGO /MACHINE:X64 /DEF:$Def /OUT:$OvLib
    if ($LASTEXITCODE -ne 0) { throw "stub ggml-openvino.lib failed" }
    Log "stub ggml-openvino.lib created ($($Exports.Count) exports)"
}
$BinDir = Join-Path $LlamaBuild "bin"
foreach ($dll in @("ggml-openvino.dll", "OpenCL.dll")) {
    $dst = Join-Path $BinDir $dll
    if (-not (Test-Path $dst)) {
        Copy-Item (Join-Path $PfBackend $dll) $dst
        Log "staged $dll from PF package"
    }
}

# --- Configure + build both trees (M21 baseline flags) ---
$BackendBuild = Join-Path $RepoRoot "apps/backend-cpp/build-m21"
$ImeBuild = Join-Path $RepoRoot "apps/ime/build-m21"
$Flags = @(
    "-DCMAKE_BUILD_TYPE=Release",
    "-DCMAKE_CXX_FLAGS=/utf-8 /arch:AVX2",
    "-DLLM_IME_TOOLS_ROOT=$ToolsRoot",
    "-DLLAMA_SRC=$ToolsRoot/llama-cpp-master",
    "-DLLAMA_BUILD=$LlamaBuild",
    "-DLLM_IME_ENABLE_OPENVINO=ON", "-DLLM_IME_ENABLE_CUDA=OFF"
)
Log "configure+build backend -> $BackendBuild"
& cmake -S (Join-Path $RepoRoot "apps/backend-cpp") -B $BackendBuild -G Ninja @Flags
if ($LASTEXITCODE -ne 0) { throw "backend configure failed" }
& cmake --build $BackendBuild -j 8
if ($LASTEXITCODE -ne 0) { throw "backend build failed" }
Log "configure+build ime -> $ImeBuild"
& cmake -S (Join-Path $RepoRoot "apps/ime") -B $ImeBuild -G Ninja @Flags `
    "-DLLM_IME_TEST_MODEL=$Model" "-DLLM_IME_TEST_ASSETS=$PfAssets"
if ($LASTEXITCODE -ne 0) { throw "ime configure failed" }
& cmake --build $ImeBuild -j 8
if ($LASTEXITCODE -ne 0) { throw "ime build failed" }
Log "builds OK"

# --- 1. AVX2 baseline in both caches ---
foreach ($pair in @(@("backend", $BackendBuild), @("ime", $ImeBuild))) {
    $cache = Join-Path $pair[1] "CMakeCache.txt"
    $line = (Select-String -Path $cache -Pattern "^CMAKE_CXX_FLAGS:STRING=" |
        Select-Object -First 1).Line
    Assert-Step "avx2 baseline ($($pair[0]) cache)" ($line -match "/arch:AVX2") $line
}

# --- 2. Runtime dispatch probe (backend build, staged Dec-15 llama DLLs) ---
$BackendExe = Join-Path $BackendBuild "llm_ime_backend.exe"
$ProbeExe = Join-Path $BackendBuild "ime_probe.exe"
Assert-Step "backend exe built" (Test-Path $BackendExe) $BackendExe
$env:PATH = "$BackendBuild;" + $env:PATH
$probeOut = & $ProbeExe $Model cpu 2>&1 | Out-String
Assert-Step "probe runtime ISA dispatch line" ($probeOut -match "CPU \(ggml runtime ISA dispatch\)")
Assert-Step "probe OK" ($probeOut -match "probe: OK")
Assert-Step "probe exit 0" ($LASTEXITCODE -eq 0) "exit=$LASTEXITCODE"
Log ("probe: " + (($probeOut -split "`n" | Where-Object { $_ -match "device:|loaded:" }) -join " | "))

# --- 3. PF DLL compatibility (export-name coverage + runtime load) ---
$RuntimeDlls = @("llama.dll", "ggml.dll", "ggml-base.dll", "ggml-cpu.dll",
                 "ggml-openvino.dll", "OpenCL.dll")
function Get-ExportNames([string]$Dll) {
    (& dumpbin.exe /EXPORTS $Dll) |
        Where-Object { $_ -match "^\s+\d+\s+[0-9A-Fa-f]+\s+[0-9A-Fa-f]+\s+\w" } |
        ForEach-Object { ($_ -split "\s+")[-1] } | Where-Object { $_ } | Sort-Object -Unique
}
foreach ($dll in $RuntimeDlls) {
    $pfNames = Get-ExportNames (Join-Path $PfBackend $dll)
    $newNames = Get-ExportNames (Join-Path $BinDir $dll)
    $missing = @($newNames | Where-Object { $pfNames -notcontains $_ })
    Assert-Step "pf $dll covers new exports" ($missing.Count -eq 0) $(if ($missing) { "missing=" + ($missing -join ",") } else { "n=$($pfNames.Count)" })
}
$CompatDir = Join-Path $LocalDir "pfdll-compat"
New-Item -ItemType Directory -Force -Path $CompatDir | Out-Null
Copy-Item $ProbeExe $CompatDir -Force
Copy-Item $BackendExe $CompatDir -Force
foreach ($dll in $RuntimeDlls) { Copy-Item (Join-Path $PfBackend $dll) $CompatDir -Force }
$env:PATH = "$CompatDir;" + (Join-Path $PfBackend "openvino") + ";" + $env:PATH
$compatOut = & (Join-Path $CompatDir "ime_probe.exe") $Model cpu 2>&1 | Out-String
Assert-Step "new exe loads against PF (Dec 13) runtime DLLs" ($compatOut -match "probe: OK")
Assert-Step "pf-dll probe exit 0" ($LASTEXITCODE -eq 0) "exit=$LASTEXITCODE"

# --- 4. Backend suite (live model + PF assets, cpu; exit 0 = pass) ---
$SuiteArgs = @{
    "ime_dict_test"          = @($PfAssets)
    "ime_settings_test"      = @()
    "ime_context_test"       = @($Model, "cpu")
    "ime_chat_template_test" = @($Model, "cpu")
    "ime_cand_test"          = @($PfAssets, $Model, "cpu")
}
foreach ($kv in $SuiteArgs.GetEnumerator()) {
    $exe = Join-Path $BackendBuild ($kv.Key + ".exe")
    Assert-Step "$($kv.Key) built" (Test-Path $exe)
    if (Test-Path $exe) {
        Push-Location $BackendBuild
        & $exe @($kv.Value) *> (Join-Path $LocalDir ($kv.Key + ".log"))
        $code = $LASTEXITCODE
        Pop-Location
        Assert-Step "$($kv.Key) exit 0" ($code -eq 0) "exit=$code log=.local/m23/$($kv.Key).log"
    }
}

# --- 5. ime CTest (13 tests; cancellation full stack via cache-injected model) ---
if (-not $SkipCtest) {
    Push-Location $ImeBuild
    & ctest --output-on-failure *> (Join-Path $LocalDir "ctest.log")
    $code = $LASTEXITCODE
    Pop-Location
    Assert-Step "ctest 13/13" ($code -eq 0) "exit=$code log=.local/m23/ctest.log"
} else {
    Log "ctest skipped (-SkipCtest)"
}

# --- 6. SHA256 manifest ---
$ImeFrontendDll = Join-Path $ImeBuild "LlmIme.dll"
function Get-FileState([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return $null }
    $item = Get-Item -LiteralPath $Path
    [pscustomobject]@{
        path   = $Path
        size   = $item.Length
        sha256 = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash
        mtime  = $item.LastWriteTime.ToString("yyyy-MM-dd HH:mm:ss")
    }
}
$commit = (& git -C $RepoRoot rev-parse HEAD).Trim()
$manifest = [ordered]@{
    builtAt     = (Get-Date).ToString("yyyy-MM-dd HH:mm:ss zzz")
    sourceCommit = $commit
    toolsRoot   = $ToolsRoot
    llamaBuild  = $LlamaBuild
    flags       = "Release /utf-8 /arch:AVX2, OPENVINO=ON CUDA=OFF"
    model       = $Model
    assets      = $PfAssets
    backendExe  = Get-FileState $BackendExe
    runtimeDlls = @{}
    frontendDll = Get-FileState $ImeFrontendDll
    pfFrontendDll = Get-FileState $PfFrontendDll
}
foreach ($dll in $RuntimeDlls) {
    $manifest.runtimeDlls[$dll] = Get-FileState (Join-Path $BackendBuild $dll)
}
$manifestJson = $manifest | ConvertTo-Json -Depth 6
$manifestPath = Join-Path $LocalDir "asset-manifest.json"
[IO.File]::WriteAllText($manifestPath, $manifestJson, [Text.UTF8Encoding]::new($false))
$checksums = @()
foreach ($st in @($manifest.backendExe) + @($manifest.runtimeDlls.Values) + @($manifest.frontendDll)) {
    if ($st) { $checksums += ("{0} *{1}" -f $st.sha256.ToLower(), (Split-Path $st.path -Leaf)) }
}
$checksumsPath = Join-Path $LocalDir "checksums.txt"
[IO.File]::WriteAllLines($checksumsPath, $checksums)
Log "manifest: $manifestPath"
Log "checksums: $checksumsPath"
Log ("backend exe sha256: " + $manifest.backendExe.sha256)
Log ("ime-tree LlmIme.dll sha256: " + $manifest.frontendDll.sha256)

if ($script:failures -gt 0) {
    Log ("FAILURES=" + $script:failures)
    exit 1
}
Log "all checks passed"
exit 0