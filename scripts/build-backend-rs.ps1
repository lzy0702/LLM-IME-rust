# Build, scan, stage, and test the Rust IME backend (llm_ime_backend.exe).
# Pure ASCII only (compatible with Windows PowerShell 5.1 and pwsh 7).
[CmdletBinding()]
param(
  [ValidateSet("vulkan-cuda", "vulkan", "cuda")]
  [string]$Variant = "vulkan-cuda",

  [string]$BuildSuffix = "",

  [ValidateSet("Release", "Debug")]
  [string]$Configuration = "Release",

  [string]$ToolsRoot = "",

  [switch]$SkipTests,

  [switch]$BundleCudaRuntime,

  [switch]$RequireCudaRuntime
)

$ErrorActionPreference = "Stop"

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

$ProfileDir = if ($Configuration -eq "Release") { "release" } else { "debug" }

$DiagMarkers = @(
  "LLM_IME_LATENCY_DUMP",
  "LLM IME latency",
  "latency chain",
  "latency dump",
  "LLM_IME_CANCEL_TRACE",
  "LLM_IME_CANCEL_EPOCH",
  "cancel: type=",
  "DumpNow",
  "LLM_IME_TEST_MODEL",
  "latency_trace"
)

$ForbiddenNames = @("openvino.dll", "tbb12.dll")

function Test-DiagMarkers([string]$Path) {
  $bytes = [IO.File]::ReadAllBytes($Path)
  $latin1 = [Text.Encoding]::GetEncoding(28591).GetString($bytes)
  $utf16le = [Text.Encoding]::Unicode.GetString($bytes)
  $found = [string[]]@()
  foreach ($m in $DiagMarkers) {
    if ($latin1.Contains($m) -or $utf16le.Contains($m)) {
      $found += $m
    }
  }
  return [string[]]$found
}

function Invoke-Checked([string]$FilePath, [string[]]$Arguments, [string]$Label) {
  & $FilePath @Arguments
  if ($LASTEXITCODE -ne 0) {
    throw "$Label failed with exit code $LASTEXITCODE"
  }
}

function Assert-NoForbiddenArtifacts([string]$Dir) {
  $bad = @()
  $files = Get-ChildItem -LiteralPath $Dir -Recurse -File -ErrorAction SilentlyContinue
  foreach ($f in $files) {
    $lower = $f.Name.ToLowerInvariant()
    if ($ForbiddenNames -contains $lower -or $lower.EndsWith(".pdb")) {
      $bad += $f.FullName
    }
  }
  if ($bad.Count -gt 0) {
    throw ("Forbidden artifacts found in {0}: {1}" -f $Dir, ($bad -join ", "))
  }
}

function Find-DllInBuildTree([string]$BuildRoot, [string]$FileName) {
  $subDirs = @("bin/Release", "bin", "src/Release", "src", "ggml/src/Release", "ggml/src", "Release", "lib", ".")
  foreach ($sub in $subDirs) {
    $dir = if ($sub -eq ".") { $BuildRoot } else { Join-Path $BuildRoot $sub }
    if (-not (Test-Path -LiteralPath $dir -PathType Container)) { continue }
    $candidate = Join-Path $dir $FileName
    if (Test-Path -LiteralPath $candidate -PathType Leaf) {
      return $candidate
    }
  }
  $recursive = Get-ChildItem -LiteralPath $BuildRoot -Recurse -Filter $FileName -File -ErrorAction SilentlyContinue |
    Select-Object -First 1
  if ($recursive) { return $recursive.FullName }
  return $null
}

# ---- 1. Resolve prebuilt llama.cpp tree --------------------------------------
$LlamaDirName = switch ($Variant) {
  "vulkan-cuda" { "llama-cpp-vulkan-cuda$BuildSuffix-build" }
  "vulkan"      { "llama-cpp-vulkan$BuildSuffix-build" }
  "cuda"        { "llama-cpp-cuda$BuildSuffix-build" }
}
$LlamaBuildDir = Join-Path $ToolsRoot $LlamaDirName
if (-not (Test-Path -LiteralPath $LlamaBuildDir -PathType Container)) {
  throw "Prebuilt llama.cpp build directory not found: $LlamaBuildDir (run scripts/build-llama-rs.ps1 -Variant $Variant)"
}
Write-Host ("Using llama.cpp build dir: {0}" -f $LlamaBuildDir)

# ---- 2. Build llm-ime-backend ------------------------------------------------
$cargoArgs = @("build", "-p", "llm-ime-backend")
if ($Configuration -eq "Release") {
  $cargoArgs += "--release"
}

$hadPrevLlamaDir = Test-Path Env:LLM_IME_LLAMA_BUILD_DIR
$prevLlamaDir = $env:LLM_IME_LLAMA_BUILD_DIR
$env:LLM_IME_LLAMA_BUILD_DIR = $LlamaBuildDir

Write-Host ("=== Building llm-ime-backend ({0}, variant={1}) ===" -f $Configuration, $Variant)
Push-Location $RepoRoot
try {
  Invoke-Checked "cargo" $cargoArgs "cargo build -p llm-ime-backend"
} finally {
  Pop-Location
  if ($hadPrevLlamaDir) {
    $env:LLM_IME_LLAMA_BUILD_DIR = $prevLlamaDir
  } else {
    Remove-Item Env:LLM_IME_LLAMA_BUILD_DIR -ErrorAction SilentlyContinue
  }
}

$builtExe = Join-Path $RepoRoot ("target/{0}/llm_ime_backend.exe" -f $ProfileDir)
if (-not (Test-Path -LiteralPath $builtExe -PathType Leaf)) {
  $altExe = Join-Path $RepoRoot ("target/{0}/llm-ime-backend.exe" -f $ProfileDir)
  if (Test-Path -LiteralPath $altExe -PathType Leaf) {
    $builtExe = $altExe
  } else {
    throw "Expected built backend executable not found: $builtExe (or $altExe)"
  }
}

# ---- 3. Diagnostic marker scan (ISO-8859-1 + UTF-16LE) -----------------------
$markerHits = @(Test-DiagMarkers $builtExe)
if ($markerHits.Count -gt 0) {
  throw ("Forbidden diagnostic markers found in {0}: {1}" -f $builtExe, ($markerHits -join ", "))
}
Write-Host "Diagnostic marker scan: PASS (0 hits)"

# ---- 4. Stage artifacts ------------------------------------------------------
$StageDir = Join-Path $RepoRoot ("apps/backend-cpp/build-" + $Variant + $BuildSuffix)
New-Item -ItemType Directory -Path $StageDir -Force | Out-Null

# Remove any stale forbidden artifacts before staging.
foreach ($staleName in @("openvino.dll", "tbb12.dll")) {
  $stalePath = Join-Path $StageDir $staleName
  if (Test-Path -LiteralPath $stalePath -PathType Leaf) {
    Remove-Item -LiteralPath $stalePath -Force
  }
}
Get-ChildItem -LiteralPath $StageDir -Filter "*.pdb" -File -ErrorAction SilentlyContinue |
  ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force }

$stagedExe = Join-Path $StageDir "llm_ime_backend.exe"
Copy-Item -LiteralPath $builtExe -Destination $stagedExe -Force
Write-Host ("Staged: {0}" -f $stagedExe)

# Core runtime DLLs.
$coreDlls = @("llama.dll", "ggml.dll", "ggml-base.dll")
foreach ($dllName in $coreDlls) {
  $src = Find-DllInBuildTree -BuildRoot $LlamaBuildDir -FileName $dllName
  if (-not $src) {
    throw "Required DLL '$dllName' not found in $LlamaBuildDir"
  }
  Copy-Item -LiteralPath $src -Destination (Join-Path $StageDir $dllName) -Force
  Write-Host ("Staged: {0}" -f $dllName)
}

# CPU ISA dispatch plugins (ggml-cpu-*.dll, plus ggml-cpu.dll if present).
$cpuDlls = @(Get-ChildItem -LiteralPath $LlamaBuildDir -Recurse -File -ErrorAction SilentlyContinue |
  Where-Object { $_.Name -like "ggml-cpu-*.dll" -or $_.Name -ieq "ggml-cpu.dll" } |
  Sort-Object Name -Unique)
if ($cpuDlls.Count -eq 0) {
  throw "No ggml-cpu*.dll plugins found in $LlamaBuildDir"
}
foreach ($dll in $cpuDlls) {
  Copy-Item -LiteralPath $dll.FullName -Destination (Join-Path $StageDir $dll.Name) -Force
  Write-Host ("Staged: {0}" -f $dll.Name)
}

# Variant backend plugins.
$pluginDlls = switch ($Variant) {
  "vulkan-cuda" { @("ggml-vulkan.dll", "ggml-cuda.dll") }
  "vulkan"      { @("ggml-vulkan.dll") }
  "cuda"        { @("ggml-cuda.dll") }
}
foreach ($plugin in $pluginDlls) {
  $src = Find-DllInBuildTree -BuildRoot $LlamaBuildDir -FileName $plugin
  if (-not $src) {
    throw "Required backend plugin '$plugin' for variant '$Variant' not found in $LlamaBuildDir"
  }
  Copy-Item -LiteralPath $src -Destination (Join-Path $StageDir $plugin) -Force
  Write-Host ("Staged: {0}" -f $plugin)
}

# Optional CUDA runtime bundling (system CUDA Runtime is the default).
$usesCuda = ($Variant -eq "vulkan-cuda" -or $Variant -eq "cuda")
if ($usesCuda -and ($BundleCudaRuntime -or $RequireCudaRuntime)) {
  $CudaRoot = $null
  $CudaVersion = $null
  . (Join-Path $RepoRoot "scripts/cuda-env.ps1")
  $cudaBinDirs = @()
  if ($CudaRoot) {
    $cudaBinDirs += (Join-Path $CudaRoot "bin")
    $cudaBinDirs += (Join-Path $CudaRoot "bin/x64")
  }
  $cudaPatterns = @("cudart64_*.dll", "cublas64_*.dll", "cublasLt64_*.dll")
  $CudaStageDir = Join-Path $StageDir "cuda"
  $bundledCount = 0
  $missingPatterns = @()
  foreach ($pat in $cudaPatterns) {
    $matched = $null
    foreach ($dir in $cudaBinDirs) {
      if (-not (Test-Path -LiteralPath $dir -PathType Container)) { continue }
      $found = Get-ChildItem -LiteralPath $dir -Filter $pat -File -ErrorAction SilentlyContinue |
        Select-Object -First 1
      if ($found) {
        $matched = $found
        break
      }
    }
    if ($matched) {
      New-Item -ItemType Directory -Path $CudaStageDir -Force | Out-Null
      Copy-Item -LiteralPath $matched.FullName -Destination (Join-Path $CudaStageDir $matched.Name) -Force
      Write-Host ("Staged CUDA runtime: cuda/{0}" -f $matched.Name)
      $bundledCount++
    } else {
      $missingPatterns += $pat
    }
  }
  if ($missingPatterns.Count -gt 0) {
    $msg = "Missing CUDA runtime DLL(s): " + ($missingPatterns -join ", ")
    if ($RequireCudaRuntime) {
      throw $msg
    } else {
      Write-Warning $msg
    }
  }
}

# Assert no forbidden artifacts exist in the staged directory.
Assert-NoForbiddenArtifacts -Dir $StageDir
Write-Host ("Forbidden artifact check (openvino.dll, tbb12.dll, *.pdb): PASS ({0})" -f $StageDir)

# Mirror to apps/backend-cpp/build/ for the default vulkan-cuda build with empty suffix.
if ($Variant -eq "vulkan-cuda" -and $BuildSuffix -eq "") {
  $MirrorDir = Join-Path $RepoRoot "apps/backend-cpp/build"
  New-Item -ItemType Directory -Path $MirrorDir -Force | Out-Null
  foreach ($staleName in @("openvino.dll", "tbb12.dll")) {
    $stalePath = Join-Path $MirrorDir $staleName
    if (Test-Path -LiteralPath $stalePath -PathType Leaf) {
      Remove-Item -LiteralPath $stalePath -Force
    }
  }
  Get-ChildItem -LiteralPath $MirrorDir -Filter "*.pdb" -File -ErrorAction SilentlyContinue |
    ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force }
  Get-ChildItem -LiteralPath $StageDir -File | ForEach-Object {
    Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $MirrorDir $_.Name) -Force
  }
  $StageCudaDir = Join-Path $StageDir "cuda"
  if (Test-Path -LiteralPath $StageCudaDir -PathType Container) {
    $MirrorCudaDir = Join-Path $MirrorDir "cuda"
    New-Item -ItemType Directory -Path $MirrorCudaDir -Force | Out-Null
    Get-ChildItem -LiteralPath $StageCudaDir -File | ForEach-Object {
      Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $MirrorCudaDir $_.Name) -Force
    }
  }
  Assert-NoForbiddenArtifacts -Dir $MirrorDir
  Write-Host ("Mirrored default backend to: {0}" -f $MirrorDir)
}

# ---- 5. Tests (unless -SkipTests) --------------------------------------------
if (-not $SkipTests) {
  Push-Location $RepoRoot
  try {
    Write-Host "=== Running cargo test --workspace --exclude llm-ime-llama --exclude llm-ime-backend ==="
    Invoke-Checked "cargo" @("test", "--workspace", "--exclude", "llm-ime-llama", "--exclude", "llm-ime-backend") "cargo test --workspace --exclude llm-ime-llama --exclude llm-ime-backend"
    Write-Host "=== Running cargo test -p llm-ime-llama --no-default-features ==="
    Invoke-Checked "cargo" @("test", "-p", "llm-ime-llama", "--no-default-features") "cargo test -p llm-ime-llama --no-default-features"
    Write-Host "=== Running cargo test -p llm-ime-backend --no-default-features ==="
    Invoke-Checked "cargo" @("test", "-p", "llm-ime-backend", "--no-default-features") "cargo test -p llm-ime-backend --no-default-features"
  } finally {
    Pop-Location
  }
} else {
  Write-Host "Skipping tests (-SkipTests)."
}

Write-Host "=== build-backend-rs.ps1 completed successfully ==="
