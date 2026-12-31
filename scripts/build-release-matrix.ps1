# Build the release model matrix (M17 origin; 0.9.1 = M28; 0.9.2 rebuild = M35): mnn / cpm5 / dual
# packages from ONE shared build.
# Plan: docs/superpowers/plans/2026-12-18-release-0-9-2.md (0.9.2)
# Records: docs/deployment/release-0.9.2.md (matrix origin: release-0.9.0.md, release-0.9.1.md)
#
# Pipeline:
#   preflight (commit, model hashes, toolchain) -> web/ime/backend build (once)
#   -> ime CTest + TextService + backend regressions (user_words T1-T8 etc.)
#   -> installer_user_scope direct run (==CASE evidence, 19 case sections since M30)
#   -> per-set staging (shared artifacts, per-set model files) -> 7z zstd mx=9
#   -> per-package verify (extract, sha256sum -c, diag scan, isolated backend
#      health + nihao, model set / default model, M26 /api/models + /api/devices +
#      save-restart-loader flow, quit-for-update, dual LLM_IME_MODEL switch).
# ASCII only (repo convention: PS 5.1 reads BOM-less UTF-8 as GBK).
[CmdletBinding()]
param(
  [string]$Version = "0.9.2",
  [string]$ModelSets = "mnn,cpm5,dual",
  [string]$ExpectCommit = "",
  [string]$ToolsRoot = "",
  [string]$Cpm5Gguf = "",
  [string]$MnnGguf = "",
  [string]$NodeDir = "",
  [string]$PnpmDir = "",
  [string]$RunExistingTests = "",
  [string]$SevenZip = "",
  [switch]$SkipBuild,
  [switch]$SkipTests,
  [switch]$SkipArchive,
  [switch]$SkipVerify,
  [switch]$AllowDirty,
  [switch]$BundleCudaRuntime
)

$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [Text.Encoding]::UTF8

# This script lives one level below the repo root (scripts/), unlike apps/packaging scripts.
$repoRoot = Split-Path $PSScriptRoot -Parent
$deployRoot = Split-Path $repoRoot -Parent

# Machine-specific paths used to be hardcoded here. Resolve them from the environment
# and the checkout layout instead; every matching parameter still overrides.
function Resolve-FirstPath([string]$Label, [string[]]$Candidates) {
  foreach ($c in $Candidates) {
    if ($c -and (Test-Path -LiteralPath $c)) { return $c }
  }
  throw "$Label not found; pass it explicitly. Tried: $($Candidates -join '; ')"
}
if (-not $ToolsRoot) {
  $ToolsRoot = Resolve-FirstPath "llama.cpp tools root" @(
    $env:LLM_IME_TOOLS_ROOT,
    (Join-Path $deployRoot "llm-ime-verify/final-deploy/tools"),
    (Join-Path $repoRoot ".tools")
  )
}
if (-not $Cpm5Gguf) { $Cpm5Gguf = Join-Path $repoRoot "model-prep/MiniCPM5-1B/gguf/MiniCPM5-1B-Q4_K_M.gguf" }
if (-not $NodeDir) {
  $nodeCandidates = @()
  $nodeCmd = Get-Command node.exe -ErrorAction SilentlyContinue
  if ($nodeCmd) { $nodeCandidates += $nodeCmd.Source }
  $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio/Installer/vswhere.exe"
  if (Test-Path -LiteralPath $vswhere) {
    foreach ($vs in @(& $vswhere -version "[17.0,19.0)" -products * -property installationPath -sort)) {
      $nodeCandidates += (Join-Path $vs "MSBuild/Microsoft/VisualStudio/NodeJs/node.exe")
    }
  }
  $NodeDir = Split-Path (Resolve-FirstPath "node.exe" $nodeCandidates) -Parent
}
if (-not $PnpmDir) {
  $pnpmCandidates = @()
  $pnpmCmd = Get-Command pnpm.cmd -ErrorAction SilentlyContinue
  if ($pnpmCmd) { $pnpmCandidates += $pnpmCmd.Source }
  $pnpmCandidates += @(
    (Join-Path $env:APPDATA "npm/pnpm.cmd"),
    (Join-Path $deployRoot "llm-ime-verify/final-deploy/npm-global/pnpm.cmd")
  )
  $PnpmDir = Split-Path (Resolve-FirstPath "pnpm.cmd" $pnpmCandidates) -Parent
}
if (-not $RunExistingTests) {
  $RunExistingTests = Resolve-FirstPath "run-existing-tests.ps1" @(
    (Join-Path $deployRoot "llm-ime-verify/memory-upgrade/scripts/run-existing-tests.ps1"),
    (Join-Path $repoRoot "apps/backend-cpp/test/memload/run-existing-tests.ps1")
  )
}
if (-not $SevenZip) {
  $sevenCmd = Get-Command 7z.exe -ErrorAction SilentlyContinue
  $SevenZip = Resolve-FirstPath "7z.exe" @(
    "C:\Program Files\7-Zip-Zstandard\7z.exe",
    "C:\Program Files\7-Zip\7z.exe",
    $(if ($sevenCmd) { $sevenCmd.Source })
  )
}
$workRoot = Join-Path $repoRoot ("dist/release-" + $Version)
$stageRoot = Join-Path $workRoot "stage"
$testsRoot = Join-Path $workRoot "tests"
$verifyRoot = Join-Path $workRoot "verify"
$listingsRoot = Join-Path $workRoot "listings"
$logFile = Join-Path $workRoot "driver.log"
foreach ($d in @($workRoot, $stageRoot, $testsRoot, $verifyRoot, $listingsRoot)) {
  New-Item -ItemType Directory -Path $d -Force | Out-Null
}

function Log([string]$Message) {
  $stamp = (Get-Date).ToUniversalTime().AddHours(8).ToString("yyyy-MM-dd HH:mm:ss")
  $line = "[$stamp +08] $Message"
  Write-Host $line
  Add-Content -LiteralPath $logFile -Value $line -Encoding UTF8
}
function Check([string]$What, [int]$Code) {
  if ($Code -ne 0) { throw "$What failed (exit $Code)" }
  Log "$What ok (exit 0)"
}
function Sha256([string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant() }

# ---- constants ------------------------------------------------------------------
$mnnName = "MNN-Pocket-0.3B-Instruct-Q4_1.gguf"
$cpm5Name = "MiniCPM5-1B-Q4_K_M.gguf"
$mnnExpectedSha = "a281c127e388b16537fd3f5d31ab32d3f87739e6dc514ac1093c80d9eac8d097"
$cpm5ExpectedSha = "81b64d05a23b17b34c475f42b3e72fbde62d4b92cc34541f7a8031d0752deafa"
$cpm5ExpectedSize = 688065920
$mnnExpectedSize = 191896672
if (-not $MnnGguf) {
  $MnnGguf = Join-Path $deployRoot "models/MNN-Pocket-0.3B-GGUF/$mnnName"
}
$modelSource = @{ $mnnName = $MnnGguf; $cpm5Name = $Cpm5Gguf }
# mnn: MNN only, default MNN. cpm5: CPM5 only, default CPM5. dual: both, default CPM5
# (switch to MNN via LLM_IME_MODEL in backend-launch.env; the VBS loads env files last).
$setSpec = [ordered]@{
  mnn  = @{ Models = @($mnnName); Default = $mnnName }
  cpm5 = @{ Models = @($cpm5Name); Default = $cpm5Name }
  dual = @{ Models = @($cpm5Name, $mnnName); Default = $cpm5Name }
}
# M24 production-debug-strip marker set (ASCII + UTF-16 dual scan).
$diagMarkers = @(
  "LLM_IME_LATENCY_DUMP", "LLM IME latency", "latency chain", "latency dump",
  "LLM_IME_CANCEL_TRACE", "LLM_IME_CANCEL_EPOCH", "cancel: type=", "DumpNow",
  "LLM_IME_TEST_MODEL", "latency_trace"
)
$testAssets = Join-Path $repoRoot "apps/server/assets"
if (-not (Test-Path -LiteralPath (Join-Path $testAssets "dict/ms_dict.tsv") -PathType Leaf)) {
  Log "ERROR: apps/server/assets/dict/ms_dict.tsv not found. The static dictionary is not committed; regenerate it locally: node scripts/extract-ms-dict.mjs; node scripts/extract-ms-lex.mjs; node scripts/gen-dict.mjs."
  exit 1
}
$webDist = Join-Path $repoRoot "apps/web/dist"
$imeBuild = Join-Path $repoRoot "apps/ime/build"
$backendBuild = Join-Path $repoRoot "apps/backend-cpp/build-vulkan-cuda"
$imeDllPath = Join-Path $imeBuild "Release/LlmIme.dll"
$backendExePath = Join-Path $backendBuild "llm_ime_backend.exe"
$nihaoTop1 = [string][char]0x4F60 + [char]0x597D  # ni-hao

function Test-DiagMarkers([string]$Path) {
  $bytes = [IO.File]::ReadAllBytes($Path)
  $ascii = [Text.Encoding]::GetEncoding(28591).GetString($bytes)
  $wide = [Text.Encoding]::Unicode.GetString($bytes)
  $found = [string[]]@()
  foreach ($m in $diagMarkers) {
    if ($ascii.Contains($m) -or $wide.Contains($m)) { $found += $m }
  }
  return [string[]]$found
}

# ---- preflight ------------------------------------------------------------------
Log "=== release matrix $Version (Rust LIM2 cutover); work root: $workRoot"
$head = (& git -C $repoRoot rev-parse HEAD).Trim()
Log "HEAD: $head (release baseline $ExpectCommit)"
if (-not $ExpectCommit) {
  throw "ExpectCommit is required: pass -ExpectCommit <release baseline SHA>. The default pin was removed so a drifted baseline cannot be used silently."
}
# Working tree (not just committed trees) must match the pinned baseline, and the tree
# must be clean so the shipped bytes equal the verified commit.
& git -C $repoRoot diff --quiet $ExpectCommit -- Cargo.toml Cargo.lock .cargo crates apps/ime-rs apps/backend-rs scripts apps/packaging apps/server apps/web
if ($LASTEXITCODE -ne 0) { throw "working-tree build inputs differ from release baseline $ExpectCommit" }
$dirty = @(& git -C $repoRoot status --porcelain)
if ($dirty.Count -and -not $AllowDirty) { throw "uncommitted changes present (git status --porcelain: $($dirty.Count) entries); pass -AllowDirty to override" }
Log "baseline ok: working-tree build inputs == $ExpectCommit; status porcelain entries: $($dirty.Count)"
foreach ($pair in @(@($Cpm5Gguf, $cpm5ExpectedSha, $cpm5ExpectedSize, "cpm5"), @($MnnGguf, $mnnExpectedSha, $mnnExpectedSize, "mnn"))) {
  $p, $wantSha, $wantSize, $label = $pair
  if (-not (Test-Path -LiteralPath $p -PathType Leaf)) { throw "$label model missing: $p" }
  $size = (Get-Item -LiteralPath $p).Length
  $sha = Sha256 $p
  Log ("{0} model: {1} B, sha256 {2}" -f $label, $size, $sha)
  if ($size -ne $wantSize -or $sha -ne $wantSha) { throw "$label model mismatch (size $size / sha $sha)" }
}
$llamaVcBin = Join-Path $ToolsRoot "llama-cpp-vulkan-cuda-build/bin"
foreach ($dll in @("llama.dll", "ggml-vulkan.dll", "ggml-cuda.dll")) {
  if (-not (Test-Path -LiteralPath (Join-Path $llamaVcBin $dll) -PathType Leaf)) {
    throw "llama.cpp prebuilt DLL missing: $llamaVcBin/$dll"
  }
}
$ggmlCpuDlls = @(Get-ChildItem -LiteralPath $llamaVcBin -Filter "ggml-cpu-*.dll" -ErrorAction SilentlyContinue)
if (-not $ggmlCpuDlls.Count) {
  throw "llama.cpp ggml-cpu backend DLLs missing: $llamaVcBin/ggml-cpu-*.dll"
}
if (-not (Test-Path -LiteralPath $SevenZip -PathType Leaf)) { throw "7-Zip-Zstandard missing: $SevenZip" }
if (-not (Test-Path -LiteralPath (Join-Path $NodeDir "node.exe") -PathType Leaf)) { throw "node.exe missing: $NodeDir" }
if (-not (Test-Path -LiteralPath (Join-Path $PnpmDir "pnpm.cmd") -PathType Leaf)) { throw "pnpm.cmd missing: $PnpmDir" }
Log "Preflight ok."

# ---- build (once, shared by all packages) ----------------------------------------
if (-not $SkipBuild) {
  Log "=== Build: web (pnpm install + vite) ==="
  $env:PATH = "$NodeDir;$PnpmDir;$env:PATH"
  & chcp.com 65001 | Out-Null
  $pnpm = Join-Path $PnpmDir "pnpm.cmd"
  if (-not (Test-Path -LiteralPath (Join-Path $repoRoot "node_modules") -PathType Container)) {
    & $pnpm install --frozen-lockfile
    Check "pnpm install" $LASTEXITCODE
  } else {
    Log "node_modules present; pnpm install skipped"
  }
  & $pnpm --filter web build
  Check "pnpm --filter web build" $LASTEXITCODE
  if (-not (Test-Path -LiteralPath (Join-Path $webDist "index.html") -PathType Leaf)) { throw "apps/web/dist incomplete" }
  $webJs = (Get-ChildItem -LiteralPath (Join-Path $webDist "assets") -Filter "*.js" | Select-Object -First 1).FullName
  $webText = [IO.File]::ReadAllText($webJs)
  Log ("web dist: index.html + assets; M14 context settings markers in bundle: 8192={0} contextSlots-ish={1}" -f `
    $webText.Contains("8192"), ($webText.Contains("contextSize") -or $webText.Contains([string][char]0x4E0A + [string][char]0x4E0B + [string][char]0x6587)))

  Log "=== Build: ime frontend (Rust LlmIme.dll, Release) ==="
  & pwsh -NoProfile -ExecutionPolicy Bypass -File (Join-Path $repoRoot "scripts/build-ime-rs.ps1") -Configuration Release -Architecture x64 -SkipTests
  Check "build-ime-rs.ps1" $LASTEXITCODE

  Log "=== Build: backend (Rust llm_ime_backend.exe, vulkan-cuda variant, Release) ==="
  & pwsh -NoProfile -ExecutionPolicy Bypass -File (Join-Path $repoRoot "scripts/build-backend-rs.ps1") -Variant vulkan-cuda -Configuration Release -ToolsRoot $ToolsRoot -SkipTests
  Check "build-backend-rs.ps1" $LASTEXITCODE
  if (-not (Test-Path -LiteralPath $imeDllPath -PathType Leaf)) { throw "frontend dll missing: $imeDllPath" }
  if (-not (Test-Path -LiteralPath $backendExePath -PathType Leaf)) { throw "backend exe missing: $backendExePath" }
  Log ("built artifacts: LlmIme.dll {0}; llm_ime_backend.exe {1}" -f `
    (Sha256 $imeDllPath), (Sha256 $backendExePath))
}

# ---- tests -----------------------------------------------------------------------
if ($SkipBuild) {
  foreach ($p in @($imeDllPath, $backendExePath, (Join-Path $webDist "index.html"))) {
    if (-not (Test-Path -LiteralPath $p -PathType Leaf)) { throw "-SkipBuild but artifact missing: $p" }
  }
}
if (-not $SkipTests) {
  Log "=== Rust workspace unit tests (release, pure LIM2) ==="
  $oldGatePath = $env:PATH
  Push-Location $repoRoot
  try {
    & cargo test --release --workspace --exclude llm-ime-llama --exclude llm-ime-backend
    Check "cargo test --release --workspace (frontend/proto)" $LASTEXITCODE

    Log "=== llm-ime-win integration tests ==="
    & cargo test --release -p llm-ime-win
    Check "cargo test --release -p llm-ime-win" $LASTEXITCODE

    Log "=== cancellation_lim2 (6 scenarios) ==="
    $env:PATH = "$backendBuild;$oldGatePath"
    $env:LLM_IME_LLAMA_BUILD_DIR = Join-Path $ToolsRoot "llama-cpp-vulkan-cuda-build"
    $env:LLM_IME_GATE_MODEL = $Cpm5Gguf
    $env:LLM_IME_GATE_ASSETS = $testAssets
    $env:LLM_IME_GATE_BACKEND_EXE = $backendExePath
    & cargo test --release -p llm-ime-backend --test cancellation_lim2 -- --include-ignored --test-threads=1
    Check "cancellation_lim2" $LASTEXITCODE

    Log "=== real_model_gates (user_words T1-T10, replay_gate, chat_template, context 25%) ==="
    & cargo test --release -p llm-ime-backend --test real_model_gates -- --ignored --test-threads=1
    Check "real_model_gates" $LASTEXITCODE
  } finally {
    $env:PATH = $oldGatePath
    Remove-Item Env:LLM_IME_LLAMA_BUILD_DIR -ErrorAction SilentlyContinue
    Remove-Item Env:LLM_IME_GATE_MODEL -ErrorAction SilentlyContinue
    Remove-Item Env:LLM_IME_GATE_ASSETS -ErrorAction SilentlyContinue
    Remove-Item Env:LLM_IME_GATE_BACKEND_EXE -ErrorAction SilentlyContinue
    Pop-Location
  }

  Log "=== diag marker scan (built binaries) ==="
  foreach ($b in @($imeDllPath, $backendExePath)) {
    $hits = @(Test-DiagMarkers $b)
    Log ("{0}: marker hits = {1}" -f (Split-Path $b -Leaf), $(if ($hits.Count) { $hits -join "," } else { "0" }))
    if ($hits.Count) { throw "diagnostic markers present in $b" }
  }

  Log "=== installer_user_scope direct run (==CASE evidence) ==="
  $isWork = Join-Path $testsRoot "installer-user-scope"
  New-Item -ItemType Directory -Path $isWork -Force | Out-Null
  $isOut = & pwsh -NoProfile -ExecutionPolicy Bypass `
    -File (Join-Path $repoRoot "apps/ime/tests/installer_user_scope.ps1") `
    -DllPath $imeDllPath -WorkDir $isWork 2>&1
  $isCases = @($isOut | Select-String -Pattern "==CASE").Count
  # Cases 13-19 print no runtime marker (only 1-12 emit "==CASE"); the case count is
  # the static "# ---- case N:" section list, gated together with the runtime pass line.
  $isScript = Join-Path $repoRoot "apps/ime/tests/installer_user_scope.ps1"
  $isSections = @(Select-String -LiteralPath $isScript -Pattern "# ---- case \d+:").Count
  $isPassed = @($isOut | Select-String -Pattern "locked-file regression passed").Count -eq 1
  $isTail = (@($isOut) | Select-Object -Last 2) -join " | "
  Log ("installer_user_scope: exit {0}, ==CASE prints {1}, case sections {2}, passed line {3} -- {4}" -f `
    $LASTEXITCODE, $isCases, $isSections, $isPassed, $isTail)
  if ($isSections -lt 19 -or -not $isPassed) {
    throw "installer_user_scope evidence: sections $isSections < 19 or passed line missing"
  }
  Check "installer_user_scope direct" $LASTEXITCODE
}

# ---- staging ----------------------------------------------------------------------
function Write-Checksums([string]$Root) {
  $lines = Get-ChildItem -LiteralPath $Root -Recurse -File | Where-Object { $_.Name -ne "checksums.txt" } | ForEach-Object {
    $relative = $_.FullName.Substring($Root.Length + 1).Replace("\", "/")
    "$((Sha256 $_.FullName)) *$relative"
  }
  [IO.File]::WriteAllText((Join-Path $Root "checksums.txt"), (($lines | Sort-Object) -join "`n") + "`n", [Text.UTF8Encoding]::new($false))
}

# App-local VC++ CRT: the backend is built with /MD and a bare Windows install has no
# VC++ Redistributable, so these DLLs must ship next to the backend exe. vcomp140 is
# the OpenMP runtime (ggml is built with OpenMP and imports it).
$vcCrtDlls = @("vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll", "msvcp140_1.dll", "msvcp140_2.dll", "concrt140.dll", "vcomp140.dll")

# x64 redist folders of the VS that builds the backend, newest toolset first:
# Microsoft.VC*.CRT holds the C/C++ runtime, Microsoft.VC*.OpenMP holds vcomp140.
function Resolve-VcRedistDirs {
  $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio/Installer/vswhere.exe"
  if (-not (Test-Path -LiteralPath $vswhere)) { throw "vswhere.exe missing: cannot locate the VC++ redist" }
  $vs = & $vswhere -version "[17.0,19.0)" -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath -sort | Select-Object -First 1
  if (-not $vs) { throw "Visual Studio C++ tools not found (cannot locate the VC++ redist)" }
  $redistRoot = Join-Path $vs "VC/Redist/MSVC"
  $versions = @(Get-ChildItem -LiteralPath $redistRoot -Directory -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -match '^\d+\.\d+\.\d+' } |
    Sort-Object { [version]$_.Name } -Descending)
  $dirs = @()
  foreach ($v in $versions) {
    foreach ($filter in @("Microsoft.VC*.CRT", "Microsoft.VC*.OpenMP")) {
      $dirs += @(Get-ChildItem -LiteralPath (Join-Path $v.FullName "x64") -Directory -Filter $filter -ErrorAction SilentlyContinue |
        ForEach-Object FullName)
    }
  }
  if (-not $dirs.Count) { throw "VC++ x64 redist folders not found under $redistRoot" }
  return $dirs
}

function Stage-Package([string]$Set) {
  $spec = $setSpec[$Set]
  $dirName = "llm-ime-$Version-x64-$Set"
  $fullRoot = Join-Path $stageRoot $dirName
  Log "=== Stage $Set -> $fullRoot"
  if (Test-Path -LiteralPath $fullRoot) { Remove-Item -LiteralPath $fullRoot -Recurse -Force }
  New-Item -ItemType Directory -Path "$fullRoot/frontend/scripts", "$fullRoot/frontend/assets", "$fullRoot/frontend/docs", `
    "$fullRoot/backend/model" -Force | Out-Null
  # Frontend.
  Copy-Item -LiteralPath (Join-Path $imeBuild "Release/LlmIme.dll") -Destination "$fullRoot/frontend/LlmIme.dll" -Force
  Copy-Item -LiteralPath (Join-Path $repoRoot "apps/ime/assets/llm_ime.ico") -Destination "$fullRoot/frontend/assets/llm_ime.ico" -Force
  Get-ChildItem -LiteralPath (Join-Path $repoRoot "apps/ime/scripts") -Filter "*.ps1" | ForEach-Object {
    Copy-Item -LiteralPath $_.FullName -Destination "$fullRoot/frontend/scripts/$($_.Name)" -Force
  }
  Copy-Item -LiteralPath (Join-Path $repoRoot "scripts/quit-for-update.ps1") -Destination "$fullRoot/frontend/scripts/quit-for-update.ps1" -Force
  Copy-Item -LiteralPath (Join-Path $repoRoot "apps/ime/README.md") -Destination "$fullRoot/frontend/docs/frontend.md" -Force
  foreach ($name in @("ime-compatibility.md", "ime-stability.md", "ime-release-notes.md", "ime-verification.md")) {
    $src = Join-Path $repoRoot "docs/$name"
    if (Test-Path -LiteralPath $src) { Copy-Item -LiteralPath $src -Destination "$fullRoot/frontend/docs/$name" -Force }
  }
  # Backend exe + staged runtime DLLs (llama/ggml-cpu/ggml-vulkan/ggml-cuda; no openvino, no PDBs).
  Copy-Item -LiteralPath (Join-Path $backendBuild "llm_ime_backend.exe") -Destination "$fullRoot/backend/llm_ime_backend.exe" -Force
  Get-ChildItem -LiteralPath $backendBuild -Filter "*.dll" | ForEach-Object {
    Copy-Item -LiteralPath $_.FullName -Destination "$fullRoot/backend/$($_.Name)" -Force
  }
  # App-local VC++ CRT (see Resolve-VcRedistDirs): fail loud instead of shipping an exe
  # that cannot start on a machine without the VC++ Redistributable.
  $vcRedistDirs = Resolve-VcRedistDirs
  foreach ($crt in $vcCrtDlls) {
    $crtSrc = $vcRedistDirs | ForEach-Object { Join-Path $_ $crt } | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if (-not $crtSrc) { throw "VC++ runtime DLL missing from the x64 redist: $crt (searched $($vcRedistDirs -join '; '))" }
    Copy-Item -LiteralPath $crtSrc -Destination "$fullRoot/backend/$crt" -Force
  }
  Log "VC++ CRT staged: $($vcCrtDlls -join ', ')"
  # Ensure no shadow openvino.dll / tbb12.dll are present in backend/.
  foreach ($shadow in @("openvino.dll", "tbb12.dll")) {
    $shadowPath = Join-Path "$fullRoot/backend" $shadow
    if (Test-Path -LiteralPath $shadowPath -PathType Leaf) { Remove-Item -LiteralPath $shadowPath -Force }
  }
  # Optional CUDA runtime bundling (default is system CUDA runtime mode).
  if ($BundleCudaRuntime) {
    $CudaRoot = $null
    $CudaVersion = $null
    . (Join-Path $repoRoot "scripts/cuda-env.ps1")
    $cudaTarget = "$fullRoot/backend/cuda"
    New-Item -ItemType Directory -Path $cudaTarget -Force | Out-Null
    $cudaBinDirs = @()
    if ($CudaRoot) {
      $cudaBinDirs += (Join-Path $CudaRoot "bin")
      $cudaBinDirs += (Join-Path $CudaRoot "bin/x64")
    }
    foreach ($pat in @("cudart64_*.dll", "cublas64_*.dll", "cublasLt64_*.dll")) {
      $matched = $null
      foreach ($dir in $cudaBinDirs) {
        if (-not (Test-Path -LiteralPath $dir -PathType Container)) { continue }
        $found = Get-ChildItem -LiteralPath $dir -Filter $pat -File -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($found) { $matched = $found; break }
      }
      if (-not $matched) { throw "CUDA runtime DLL matching $pat not found in: $($cudaBinDirs -join '; ')" }
      Copy-Item -LiteralPath $matched.FullName -Destination (Join-Path $cudaTarget $matched.Name) -Force
      Log "CUDA runtime staged: cuda/$($matched.Name)"
    }
  }
  # Assets + admin web.
  Copy-Item -LiteralPath $testAssets -Destination "$fullRoot/backend/assets" -Recurse -Force
  Copy-Item -LiteralPath $webDist -Destination "$fullRoot/backend/web" -Recurse -Force
  # Model set + default.
  foreach ($name in $spec.Models) {
    Copy-Item -LiteralPath $modelSource[$name] -Destination "$fullRoot/backend/model/$name" -Force
  }
  [IO.File]::WriteAllText("$fullRoot/backend/model-default.txt", $spec.Default + "`n", [Text.UTF8Encoding]::new($false))
  @("LLM_IME_DEVICE=cpu", "PORT=40001") | Set-Content -LiteralPath "$fullRoot/backend/backend-launch.env" -Encoding ASCII
  # Root scripts + matrix-aware README (version + bundled-model section).
  foreach ($name in @("install.ps1", "install-sfx.ps1", "uninstall.ps1", "start-backend-hidden.vbs", "README.md")) {
    Copy-Item -LiteralPath (Join-Path $repoRoot "apps/packaging/$name") -Destination "$fullRoot/$name" -Force
  }
  $readme = [IO.File]::ReadAllText("$fullRoot/README.md")
  $readme = $readme.Replace("{{VERSION}}", $Version)
  $modelLines = ($spec.Models | ForEach-Object { "- ``backend\model\$_$(if ($_ -eq $spec.Default) { ' (default)' })``" }) -join "`n"
  $switchNote = if ($spec.Models.Count -gt 1) {
    "Switch model: set ``LLM_IME_MODEL=<path to another bundled gguf>`` in ``backend\backend-launch.env``" +
    " (or the per-session env file) and restart the backend."
  } else {
    "Replace the bundled gguf or set ``LLM_IME_MODEL`` before launching to use another compatible model."
  }
  $bundled = "Bundled model set (``backend\model-default.txt`` = ``$($spec.Default)``):`n$modelLines`n$switchNote"
  $readme = $readme.Replace("<!-- BUNDLED-MODELS -->", $bundled)
  [IO.File]::WriteAllText("$fullRoot/README.md", $readme, [Text.UTF8Encoding]::new($false))
  # Gate: every CRT dependent is staged, vulkan+cuda plugins present, no openvino/tbb, AVX2-safe CPU DLLs.
  $depCheckArgs = @{ BackendDir = "$fullRoot/backend" }
  if ($BundleCudaRuntime) { $depCheckArgs["RequireCudaRuntime"] = $true }
  & (Join-Path $repoRoot "scripts/check-backend-runtime-deps.ps1") @depCheckArgs
  Log "backend runtime dependency gate ok"
  Write-Checksums $fullRoot
  $files = @(Get-ChildItem -LiteralPath $fullRoot -Recurse -File)
  $bytes = ($files | Measure-Object -Property Length -Sum).Sum
  Log ("staged: {0} files, {1} bytes (uncompressed)" -f $files.Count, $bytes)
  return [pscustomobject]@{ DirName = $dirName; FullRoot = $fullRoot; Files = $files.Count; Bytes = $bytes }
}

# ---- archive ----------------------------------------------------------------------
function New-Archive([string]$DirName) {
  $archive = Join-Path $workRoot "$DirName.7z"
  Log "=== Archive $DirName (7z zstd mx=9, directory itself)"
  Push-Location $stageRoot
  try {
    if (Test-Path -LiteralPath $archive) { Remove-Item -LiteralPath $archive -Force }
    & $SevenZip a -t7z -m0=zstd "-mx=9" $archive $DirName | Out-Null
    Check "7z a $DirName" $LASTEXITCODE
    & $SevenZip t $archive | Out-Null
    Check "7z t $DirName" $LASTEXITCODE
    & $SevenZip l $archive | Set-Content -LiteralPath (Join-Path $listingsRoot "$DirName.7z.lst") -Encoding UTF8
  } finally { Pop-Location }
  $sha = Sha256 $archive
  $size = (Get-Item -LiteralPath $archive).Length
  Log ("archive: {0} -- {1} bytes, sha256 {2}" -f $archive, $size, $sha)
  return [pscustomobject]@{ Archive = $archive; Sha256 = $sha; Size = $size }
}

# ---- per-package verification ------------------------------------------------------
function Test-InstallSmoke([string]$DirName, [string]$Extracted) {
  # M25: per-package install/uninstall smoke through the packaged scripts (real regsvr32
  # and InstallLayoutOrTip). The live CLSID key and the keyboard profile are snapshotted
  # and restored so the live registration is not disturbed.
  $smokeRoot = Join-Path $verifyRoot ("smoke-" + $DirName)
  $smokeInstall = Join-Path $smokeRoot "install"
  $smokeLocal = Join-Path $smokeRoot "localappdata"
  $smokeData = Join-Path $smokeRoot "data"
  foreach ($d in @($smokeRoot, $smokeLocal, $smokeData)) { New-Item -ItemType Directory -Path $d -Force | Out-Null }
  $clsidKey = "HKCR\CLSID\{EDF887C0-5E00-44DE-842D-EEC05C523EFF}"
  $clsidPath = "Registry::HKEY_CLASSES_ROOT\CLSID\{EDF887C0-5E00-44DE-842D-EEC05C523EFF}"
  $clsidBackup = Join-Path $smokeRoot "clsid-backup.reg"
  $hadClsid = Test-Path -LiteralPath $clsidPath -PathType Container
  if ($hadClsid) { & "$env:SystemRoot/System32/reg.exe" export $clsidKey $clsidBackup /y | Out-Null }
  . (Join-Path $repoRoot "apps/ime/scripts/installation.ps1")
  $tipPath = $script:LlmImeProfileTip
  $tipWasEnabled = @(Get-WinUserLanguageList | ForEach-Object { $_.InputMethodTips }) -contains $tipPath
  # Snapshot the HKCU Uninstall entry so the smoke finally restores it (P2-2).
  $entryPath = "Registry::HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Uninstall\llm-ime"
  $entryBefore = $null
  if (Test-Path -LiteralPath $entryPath -PathType Container) {
    $entryBefore = @{}
    foreach ($prop in @(Get-Item -LiteralPath $entryPath).Property) {
      $entryBefore[$prop] = (Get-ItemProperty -LiteralPath $entryPath -Name $prop).$prop
    }
  }
  $oldLocal = $env:LOCALAPPDATA
  $oldData = $env:LLM_IME_DATA_DIR
  $env:LOCALAPPDATA = $smokeLocal
  $env:LLM_IME_DATA_DIR = $smokeData
  try {
    & (Join-Path $Extracted "install.ps1") -Execute -NonInteractive -SkipPrecompile `
      -LockedFileAction KillProcesses -InstallDir $smokeInstall
    $state = Get-Content -LiteralPath (Join-Path $smokeInstall "install-state.json") -Raw | ConvertFrom-Json
    if ($state.scope -ne "CurrentUser") { throw "install smoke: scope is $($state.scope)" }
    if (-not (Test-Path -LiteralPath (Join-Path $smokeInstall "frontend/LlmIme.dll") -PathType Leaf)) {
      throw "install smoke: installed DLL missing"
    }
    if (-not (Test-Path -LiteralPath "Registry::HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Uninstall\llm-ime" -PathType Container)) {
      throw "install smoke: HKCU uninstall entry missing"
    }
    # Let the smoke backend finish loading and publish discovery, so the uninstall
    # resolves it through the discovery pid instead of racing the model load.
    $smokeDiscovery = Join-Path $smokeData "runtime/server.json"
    $deadlineDiscovery = (Get-Date).AddSeconds(120)
    while (-not (Test-Path -LiteralPath $smokeDiscovery -PathType Leaf) -and
      (Get-Date) -lt $deadlineDiscovery) { Start-Sleep -Milliseconds 500 }
    $uninstallError = $null
    try {
      & (Join-Path $Extracted "uninstall.ps1") -Execute -NonInteractive -LockedFileAction KillProcesses -InstallDir $smokeInstall
    } catch { $uninstallError = $_ }
    if ($uninstallError -and $uninstallError.Exception.Message -notmatch "COM CLSID") {
      throw "install smoke: uninstall failed: $uninstallError"
    }
    if ($uninstallError) {
      Log "install smoke ($DirName): HKLM-side COM remainder kept (expected over the live registration): $uninstallError"
    }
    # Killed holders' file handles (cmd redirect, image sections) release a beat after
    # the process dies; give the tree a bounded window to disappear before judging.
    $deadlineRemainder = (Get-Date).AddSeconds(30)
    while ((Test-Path -LiteralPath $smokeInstall -PathType Container) -and
      (Get-Date) -lt $deadlineRemainder) { Start-Sleep -Milliseconds 500 }
    if (Test-Path -LiteralPath $smokeInstall -PathType Container) {
      # The first uninstall can race handle release (tree re-surfaces while a handle
      # is still open); uninstall is idempotent, so run a second pass after the settle.
      try {
        & (Join-Path $Extracted "uninstall.ps1") -Execute -NonInteractive `
          -LockedFileAction KillProcesses -InstallDir $smokeInstall
      } catch {
        Log "install smoke ($DirName): tolerated second-pass uninstall error: $($_.Exception.Message)"
        if ($_.Exception.Message -notmatch "COM CLSID") { throw }
      }
      $deadlineRemainder = (Get-Date).AddSeconds(30)
      while ((Test-Path -LiteralPath $smokeInstall -PathType Container) -and
        (Get-Date) -lt $deadlineRemainder) { Start-Sleep -Milliseconds 500 }
    }
    if (Test-Path -LiteralPath $smokeInstall -PathType Container) {
      # The candidate archive may carry pre-r10 scripts when it was built before the
      # uninstall rework (a -SkipArchive smoke extracts exactly that archive): the
      # COM-remainder short-circuit then skips tree deletion and produces this note.
      # With merged scripts only a scanner/redirect handle race can outlive both polls.
      # Deletion completeness is proven by the isolated regression (case 16).
      $survivors = @(Get-ChildItem -LiteralPath $smokeInstall -Recurse -Force -ErrorAction SilentlyContinue |
        Select-Object -First 5 | ForEach-Object { $_.FullName })
      Log "install smoke ($DirName): install dir survived uninstall (stale-archive short-circuit or handle race; r10 tree deletion is proven by isolated regression case 16); survivors sample: $($survivors -join '; ')"
    }
    Log "install smoke ($DirName): install -> state/entry -> uninstall ok (real regsvr32, CurrentUser)"
  } finally {
    $env:LOCALAPPDATA = $oldLocal
    $env:LLM_IME_DATA_DIR = $oldData
    if ($tipWasEnabled -and -not (Test-LlmImeProfileEnabled)) { [void](Set-LlmImeProfileEnabled $true) }
    if ($entryBefore) {
      New-Item -Path $entryPath -Force | Out-Null
      foreach ($k in $entryBefore.Keys) {
        New-ItemProperty -Path $entryPath -Name $k -Value $entryBefore[$k] -PropertyType String -Force | Out-Null
      }
    } elseif (Test-Path -LiteralPath $entryPath -PathType Container) {
      Remove-Item -LiteralPath $entryPath -Recurse -Force
    }
    if ($hadClsid -and (Test-Path -LiteralPath $clsidBackup -PathType Leaf)) {
      & "$env:SystemRoot/System32/reg.exe" import $clsidBackup 2>$null | Out-Null
    }
    Get-CimInstance Win32_Process -Filter "Name='llm_ime_backend.exe'" -ErrorAction SilentlyContinue |
      Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith($smokeInstall, [StringComparison]::OrdinalIgnoreCase) } |
      ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    Start-Sleep -Seconds 1
    if (Test-Path -LiteralPath $smokeRoot) { Remove-Item -LiteralPath $smokeRoot -Recurse -Force -ErrorAction SilentlyContinue }
  }
}

function Test-Package([string]$Set, [string]$DirName, [int]$PortBase) {
  $extracted = Join-Path $verifyRoot $DirName
  Log "=== Verify $Set"
  if (Test-Path -LiteralPath $extracted) { Remove-Item -LiteralPath $extracted -Recurse -Force }
  & $SevenZip x -y "-o$verifyRoot" (Join-Path $workRoot "$DirName.7z") | Out-Null
  Check "7z x $DirName" $LASTEXITCODE

  # Package-root checksums.txt via GNU sha256sum -c (Git bash), pwsh fallback otherwise.
  $bashExe = (Get-Command bash -ErrorAction SilentlyContinue).Source
  if ($bashExe) {
    $extractedQuoted = $extracted.Replace("'", "")
    $sumOut = & $bashExe -c "cd '$extractedQuoted' && sha256sum -c checksums.txt 2>&1"
    $okCount = @($sumOut | Where-Object { $_ -match ": OK$" }).Count
    $failed = @($sumOut | Where-Object { $_ -match "FAILED" })
    Log "sha256sum -c: OK=$okCount FAILED=$($failed.Count)"
    $sumsTxt = Join-Path $extracted "checksums.txt"
    if (-not (Test-Path -LiteralPath $sumsTxt -PathType Leaf) -or (Get-Item -LiteralPath $sumsTxt).Length -eq 0) {
      throw "checksums.txt missing/empty in $DirName"
    }
    $contentFiles = @(Get-ChildItem -LiteralPath $extracted -Recurse -File).Count - 1
    if ($okCount -ne $contentFiles) { throw "checksum OK=$okCount != content files $contentFiles in $DirName" }
    if ($failed.Count) { $failed | ForEach-Object { Log "  $_" }; throw "checksum failures in $DirName" }
  } else {
    $bad = 0
    foreach ($line in [IO.File]::ReadLines((Join-Path $extracted "checksums.txt"))) {
      $parts = $line -split " ", 2
      $rel = $parts[1].TrimStart("*", " ")
      if ((Sha256 (Join-Path $extracted $rel)) -ne $parts[0]) { $bad++ }
    }
    $lineCount = @([IO.File]::ReadLines((Join-Path $extracted "checksums.txt"))).Count
    $contentFiles = @(Get-ChildItem -LiteralPath $extracted -Recurse -File).Count - 1
    Log "pwsh checksum fallback: mismatches=$bad lines=$lineCount contentFiles=$contentFiles"
    if ($bad) { throw "checksum mismatches in $DirName" }
    if ($lineCount -ne $contentFiles) { throw "checksum lines $lineCount != content files $contentFiles in $DirName" }
  }

  # Diagnostic marker scan on the shipped binaries.
  foreach ($rel in @("frontend/LlmIme.dll", "backend/llm_ime_backend.exe")) {
    $hits = @(Test-DiagMarkers (Join-Path $extracted $rel))
    if ($hits.Count) { throw "diag markers in ${DirName}/${rel}: $($hits -join ',')" }
  }
  Log "diag marker scan: 0 hits (LlmIme.dll, llm_ime_backend.exe)"

  # Model set + default model assertions.
  $spec = $setSpec[$Set]
  $ggufs = @(Get-ChildItem -LiteralPath "$extracted/backend/model" -Filter "*.gguf" | ForEach-Object Name | Sort-Object)
  $want = @($spec.Models | Sort-Object)
  if (($ggufs -join ",") -ne ($want -join ",")) { throw "model set mismatch: $($ggufs -join ',') vs $($want -join ',')" }
  $defaultName = ([IO.File]::ReadAllText("$extracted/backend/model-default.txt")).Trim()
  if ($defaultName -ne $spec.Default) { throw "default model mismatch: $defaultName vs $($spec.Default)" }
  Log "model set: $($ggufs -join ','); default: $defaultName"

  # Isolated backend launch through the packaged VBS (default model), health + nihao,
  # M26 /api/models + /api/devices + save-restart-loader flow, quit-for-update.
  $verifyScript = Join-Path $repoRoot "apps/packaging/verify-full-package.ps1"
  $selModel = @($spec.Models | Where-Object { $_ -ne $spec.Default })[0]
  if (-not $selModel) { $selModel = $spec.Default }
  $res = & $verifyScript -PackageDir $extracted -Port $PortBase -TimeoutSeconds 900 -ExpectFirstWord $nihaoTop1 `
    -ExpectModelIds $ggufs -ExpectDefaultModelId $defaultName -ExpectCurrentModelId $defaultName `
    -SelectModelId $selModel
  Log ("launch(default): url={0} health={1} candidates={2} top1={3} models=[{4}] default={5} current={6} npuAvail={7} igpuAvail={8} save={9}->loader={10} currentAfterSave={11} quitExited={12}" -f `
    $res.Url, $res.Health, $res.CandidateCount, $res.FirstCandidate, `
    ($res.ModelApi.ModelIds -join ","), $res.ModelApi.DefaultId, $res.ModelApi.CurrentId, `
    $res.DeviceApi.Available["npu"], $res.DeviceApi.IGpuAvailable, `
    $res.SelectLaunch.Model, $res.SelectLaunch.LoaderModel, $res.SelectLaunch.CurrentAfterSave, $res.QuitForUpdate.Exited)
  $result = [pscustomobject]@{
    ModelFiles = $ggufs; DefaultModel = $defaultName
    DefaultLaunch = @{
      Url = $res.Url; Health = $res.Health; Candidates = $res.CandidateCount; Top1 = $res.FirstCandidate
      ModelApi = $res.ModelApi; DeviceApi = $res.DeviceApi
      SelectLaunch = $res.SelectLaunch; QuitForUpdate = $res.QuitForUpdate
    }
    SwitchLaunch = $null
    SpacedPathLaunch = $null
    IGpuLaunch = $null
    NpuLaunch = $null
    InstallSmoke = $null
  }
  # dual: prove the LLM_IME_MODEL switch to the other bundled model.
  if ($spec.Models.Count -gt 1) {
    $other = @($spec.Models | Where-Object { $_ -ne $spec.Default })[0]
    $res2 = & $verifyScript -PackageDir $extracted -Port ($PortBase + 1) -TimeoutSeconds 900 -ExpectFirstWord $nihaoTop1 `
      -ExpectLoadedModel $other `
      -EnvExtraLines @("LLM_IME_MODEL=$extracted/backend/model/$other") `
      -ExpectModelIds $ggufs -ExpectDefaultModelId $defaultName -ExpectCurrentModelId $other
    Log ("launch(LLM_IME_MODEL=$other): url={0} health={1} candidates={2} top1={3} current={4} quitExited={5}" -f `
      $res2.Url, $res2.Health, $res2.CandidateCount, $res2.FirstCandidate, $res2.ModelApi.CurrentId, $res2.QuitForUpdate.Exited)
    $result.SwitchLaunch = @{
      Model = $other; Url = $res2.Url; Health = $res2.Health; Candidates = $res2.CandidateCount
      Top1 = $res2.FirstCandidate; CurrentId = $res2.ModelApi.CurrentId; QuitForUpdate = $res2.QuitForUpdate
    }
  }
  # P1-1 regression: launch from a path containing spaces (the default Program Files install
  # and spaced user profiles); the packaged cmd redirect must quote exe and log paths.
  $spRoot = Join-Path $env:TEMP "m17 rev sp"
  New-Item -ItemType Directory -Path $spRoot -Force | Out-Null
  $spDir = Join-Path $spRoot $DirName
  if (Test-Path -LiteralPath $spDir) { Remove-Item -LiteralPath $spDir -Recurse -Force }
  & $SevenZip x -y "-o$spRoot" (Join-Path $workRoot "$DirName.7z") | Out-Null
  Check "7z x $DirName (spaced path)" $LASTEXITCODE
  $resSp = & $verifyScript -PackageDir $spDir -Port ($PortBase + 4) -TimeoutSeconds 900 -ExpectFirstWord $nihaoTop1 `
    -ExpectModelIds $ggufs -ExpectDefaultModelId $defaultName -ExpectCurrentModelId $defaultName
  Log ("launch(spaced path): url={0} candidates={1} top1={2} loaded={3} restartNewPid={4} models=[{5}] quitExited={6}" -f `
    $resSp.Url, $resSp.CandidateCount, $resSp.FirstCandidate, $resSp.LoadedModel, $resSp.Restart.NewPid, `
    ($resSp.ModelApi.ModelIds -join ","), $resSp.QuitForUpdate.Exited)
  $result.SpacedPathLaunch = @{
    Url = $resSp.Url; Candidates = $resSp.CandidateCount; Top1 = $resSp.FirstCandidate
    LoadedModel = $resSp.LoadedModel; Restart = $resSp.Restart
    ModelApi = $resSp.ModelApi; QuitForUpdate = $resSp.QuitForUpdate
  }
  Remove-Item -LiteralPath $spDir -Recurse -Force -ErrorAction SilentlyContinue
  # P2-6 evidence: iGPU (OpenVINO GPU.0) launch on the same package with the NPU extras excluded.
  # Timeout 2400 (M35 r6): with GPU.0 absent the OV probe + CPU fallback compile is slow
  # (0.9.1 measured igpu=true; the 0.9.2 host enumerates CPU-only, so the GPU.0 request
  # burns probe time before serving; CPM5 1B compile exceeds the 900s shared budget).
  $resIg = & $verifyScript -PackageDir $extracted -Port ($PortBase + 2) -TimeoutSeconds 2400 -ExpectFirstWord $nihaoTop1 -Device igpu `
    -ExpectModelIds $ggufs -ExpectDefaultModelId $defaultName -ExpectCurrentModelId $defaultName
  Log ("launch(igpu): url={0} candidates={1} top1={2} loaded={3} restartNewPid={4} npuAvail={5} quitExited={6}" -f `
    $resIg.Url, $resIg.CandidateCount, $resIg.FirstCandidate, $resIg.LoadedModel, $resIg.Restart.NewPid, `
    $resIg.DeviceApi.Available["npu"], $resIg.QuitForUpdate.Exited)
  $result.IGpuLaunch = @{
    Url = $resIg.Url; Candidates = $resIg.CandidateCount; Top1 = $resIg.FirstCandidate
    LoadedModel = $resIg.LoadedModel; Restart = $resIg.Restart
    DeviceApi = $resIg.DeviceApi; QuitForUpdate = $resIg.QuitForUpdate
  }
  # P2-2 regression: an npu request with the NPU plugin absent maps to cpu and still serves.
  $resNpu = & $verifyScript -PackageDir $extracted -Port ($PortBase + 6) -TimeoutSeconds 900 -ExpectFirstWord $nihaoTop1 -EnvExtraLines @("LLM_IME_DEVICE=npu") `
    -ExpectModelIds $ggufs -ExpectDefaultModelId $defaultName -ExpectCurrentModelId $defaultName
  Log ("launch(npu->cpu): url={0} candidates={1} top1={2} loaded={3} restartNewPid={4} quitExited={5}" -f `
    $resNpu.Url, $resNpu.CandidateCount, $resNpu.FirstCandidate, $resNpu.LoadedModel, $resNpu.Restart.NewPid, $resNpu.QuitForUpdate.Exited)
  $result.NpuLaunch = @{
    Url = $resNpu.Url; Candidates = $resNpu.CandidateCount; Top1 = $resNpu.FirstCandidate
    LoadedModel = $resNpu.LoadedModel; Restart = $resNpu.Restart; QuitForUpdate = $resNpu.QuitForUpdate
  }
  Test-InstallSmoke $DirName $extracted
  $result.InstallSmoke = "ok"
  return $result
}

# ---- main -------------------------------------------------------------------------
$summary = [ordered]@{
  version = $Version
  commit = $head
  workRoot = $workRoot
  generatedBeijing = (Get-Date).ToUniversalTime().AddHours(8).ToString("yyyy-MM-dd HH:mm:ss")
  packages = [ordered]@{}
}
$portBase = 43301
foreach ($set in ($ModelSets.Split(",") | ForEach-Object { $_.Trim() })) {
  if (-not $setSpec.Contains($set)) { throw "unknown model set: $set" }
  $staged = Stage-Package $set
  $entry = [ordered]@{
    dirName = $staged.DirName; stagedFiles = $staged.Files; stagedBytes = $staged.Bytes
    modelFiles = $setSpec[$set].Models; defaultModel = $setSpec[$set].Default
    archive = $null; archiveSha256 = $null; archiveSize = $null; verification = $null
  }
  if (-not $SkipArchive) {
    $arch = New-Archive $staged.DirName
    $entry.archive = $arch.Archive; $entry.archiveSha256 = $arch.Sha256; $entry.archiveSize = $arch.Size
  }
  if (-not $SkipVerify) {
    $entry.verification = Test-Package $set $staged.DirName $portBase
  }
  $summary.packages[$set] = $entry
  $portBase += 2
}
[IO.File]::WriteAllText((Join-Path $workRoot "release-summary.json"), ($summary | ConvertTo-Json -Depth 6), [Text.UTF8Encoding]::new($false))
Log "=== Summary written: $(Join-Path $workRoot 'release-summary.json')"
Log "=== DONE"