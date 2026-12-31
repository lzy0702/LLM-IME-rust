[CmdletBinding()]
param(
  [string]$Version = "0.8.0",
  [switch]$SkipBuild,
  # openvino = iGPU/NPU binary, all = cpu+igpu+npu+dgpu single binary (default when built)
  [ValidateSet("auto", "openvino", "all")][string]$BackendVariant = "auto",
  # Stage the layout only (skip the 7z/SFX step) for quick verification.
  [switch]$StageOnly,
  [switch]$Sfx
)

$ErrorActionPreference = "Stop"
# Retired by M17 (0.9.0): scripts/build-release-matrix.ps1 supersedes this builder (model-default.txt,
# matrix README placeholders, NPU/TBB-debug exclusions, per-package verification incl. restart and
# loaded-model assertions). This script still copies install.ps1/the VBS/README but never writes
# backend/model-default.txt, so its packages fail install.ps1 and ship literal {{VERSION}} /
# <!-- BUNDLED-MODELS --> placeholders.
throw "build-full-package.ps1 is retired (0.9.0+): use scripts/build-release-matrix.ps1 -ModelSets mnn,cpm5,dual"
$repoRoot = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$deployRoot = Split-Path $repoRoot -Parent
$distRoot = Join-Path $repoRoot "dist/full-package"
$stageRoot = Join-Path $distRoot "stage"
$fullRoot = Join-Path $stageRoot "llm-ime-$Version-x64-full"
$sevenZip = "C:\Program Files\7-Zip-Zstandard\7z.exe"
$sfxModule = "C:\Program Files\7-Zip-Zstandard\7z.sfx"
if (-not $StageOnly -and -not (Test-Path -LiteralPath $sevenZip -PathType Leaf)) {
  throw "7-Zip-Zstandard was not found: $sevenZip"
}
if ($Sfx -and -not $StageOnly -and -not (Test-Path -LiteralPath $sfxModule -PathType Leaf)) {
  throw "7-Zip GUI SFX module was not found: $sfxModule"
}

if (-not $SkipBuild) {
  & pnpm --filter web build
  if ($LASTEXITCODE -ne 0) { throw "Web build failed: $LASTEXITCODE" }
  & chcp.com 65001
  & pwsh -NoProfile -ExecutionPolicy Bypass -File (Join-Path $repoRoot "apps/ime/scripts/build.ps1")
  if ($LASTEXITCODE -ne 0) { throw "Frontend build failed: $LASTEXITCODE" }
  $buildVariant = if ($BackendVariant -eq "auto") { "all" } else { $BackendVariant }
  & pwsh -NoProfile -ExecutionPolicy Bypass -File (Join-Path $repoRoot "apps/backend-cpp/build.ps1") -Variant $buildVariant
  if ($LASTEXITCODE -ne 0) { throw "C++ backend build failed: $LASTEXITCODE" }
}

$variantDirs = @{ openvino = "build"; cuda = "build-cuda"; all = "build-all" }
$variant = if ($BackendVariant -eq "auto") {
  if (Test-Path (Join-Path $repoRoot "apps/backend-cpp/build-all/llm_ime_backend.exe")) { "all" } else { "openvino" }
} else { $BackendVariant }
$backendBuild = Join-Path $repoRoot ("apps/backend-cpp/" + $variantDirs[$variant])
$backendExe = Join-Path $backendBuild "llm_ime_backend.exe"
if (-not (Test-Path -LiteralPath $backendExe -PathType Leaf)) {
  throw "C++ backend binary missing: $backendExe (run apps/backend-cpp/build.ps1 -Variant $variant)"
}
Write-Host "Packaged backend: $variant ($backendExe)"

# OpenVINO runtime bin dir (DLLs + plugins). Taken from INTEL_OPENVINO_DIR or the local toolkit.
$openvinoRoot = if ($env:INTEL_OPENVINO_DIR) { $env:INTEL_OPENVINO_DIR } else {
  Join-Path $deployRoot ".tools/openvino_toolkit_windows_2026.5.1.23908.ab249a03430_x86_64"
}
$openvinoBin = Join-Path $openvinoRoot "runtime/bin/intel64/Release"
$openvinoTbb = Join-Path $openvinoRoot "runtime/3rdparty/tbb/bin"

if (Test-Path -LiteralPath $fullRoot) { Remove-Item -LiteralPath $fullRoot -Recurse -Force }
New-Item -ItemType Directory -Path "$fullRoot/frontend/scripts", "$fullRoot/frontend/assets", "$fullRoot/frontend/docs" -Force | Out-Null
New-Item -ItemType Directory -Path "$fullRoot/backend/model", "$fullRoot/backend/openvino" -Force | Out-Null
Copy-Item -LiteralPath (Join-Path $repoRoot "apps/ime/build/Release/LlmIme.dll") -Destination (Join-Path $fullRoot "frontend/LlmIme.dll") -Force
Copy-Item -LiteralPath (Join-Path $repoRoot "apps/ime/assets/llm_ime.ico") -Destination (Join-Path $fullRoot "frontend/assets/llm_ime.ico") -Force
Get-ChildItem -LiteralPath (Join-Path $repoRoot "apps/ime/scripts") -Filter "*.ps1" | ForEach-Object {
  Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $fullRoot "frontend/scripts/$($_.Name)") -Force
}
Copy-Item -LiteralPath (Join-Path $repoRoot "scripts/quit-for-update.ps1") -Destination (Join-Path $fullRoot "frontend/scripts/quit-for-update.ps1") -Force
Copy-Item -LiteralPath (Join-Path $repoRoot "apps/ime/README.md") -Destination (Join-Path $fullRoot "frontend/docs/frontend.md") -Force
foreach ($name in @("ime-compatibility.md", "ime-stability.md", "ime-release-notes.md", "ime-verification.md")) {
  $source = Join-Path $repoRoot "docs/$name"
  if (Test-Path -LiteralPath $source) {
    Copy-Item -LiteralPath $source -Destination (Join-Path $fullRoot "frontend/docs/$name") -Force
  }
}

# Backend: exe + every runtime DLL staged by the build (llama/ggml/ggml-openvino/ggml-cuda/OpenCL).
Copy-Item -LiteralPath $backendExe -Destination (Join-Path $fullRoot "backend/llm_ime_backend.exe") -Force
Get-ChildItem -LiteralPath $backendBuild -Filter "*.dll" | ForEach-Object {
  Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $fullRoot "backend/$($_.Name)") -Force
}
# CUDA runtime DLLs (cudart/cublas/cublasLt) are not staged by the build; take them from the
# toolkit so dgpu works without a separate CUDA install. Resolve the newest toolkit (the same
# one the backend was built against) and look in bin\x64 (CUDA 13+) then bin (older layouts).
if ($variant -in @("all", "cuda")) {
  . (Join-Path $repoRoot "scripts/cuda-env.ps1")
  $cudaBin = $null
  if ($CudaRoot) {
    foreach ($sub in @("bin/x64", "bin")) {
      $candidate = Join-Path $CudaRoot $sub
      if (Test-Path -Path (Join-Path $candidate "cudart64_*.dll")) { $cudaBin = $candidate; break }
    }
  }
  if ($cudaBin) {
    Get-ChildItem -LiteralPath $cudaBin -Filter "*.dll" | ForEach-Object {
      if ($_.Name -match "^(cudart|cublas)") {
        Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $fullRoot "backend/$($_.Name)") -Force
      }
    }
    Write-Host "CUDA runtime staged from: $cudaBin"
  } else {
    Write-Warning "CUDA toolkit not found; dgpu needs the CUDA runtime (cudart/cublas) on PATH."
  }
}
# OpenVINO runtime (iGPU/NPU plugins + TBB). The backend prepends backend\openvino to PATH.
if (Test-Path -LiteralPath $openvinoBin -PathType Container) {
  Copy-Item -Path (Join-Path $openvinoBin "*") -Destination (Join-Path $fullRoot "backend/openvino") -Force -Recurse
  $plugins = Join-Path $openvinoBin "plugins.xml"
  if (Test-Path -LiteralPath $plugins) {
    Copy-Item -LiteralPath $plugins -Destination (Join-Path $fullRoot "backend/openvino/plugins.xml") -Force
  }
  if (Test-Path -LiteralPath $openvinoTbb -PathType Container) {
    Copy-Item -Path (Join-Path $openvinoTbb "*.dll") -Destination (Join-Path $fullRoot "backend/openvino") -Force
  }
} else {
  Write-Warning "OpenVINO runtime not found under $openvinoBin; igpu/npu will be unavailable in the package."
}
# Assets (dict / pinyin / charset) and the admin web UI.
Copy-Item -LiteralPath (Join-Path $repoRoot "apps/server/assets") -Destination (Join-Path $fullRoot "backend/assets") -Recurse -Force
Copy-Item -LiteralPath (Join-Path $repoRoot "apps/web/dist") -Destination (Join-Path $fullRoot "backend/web") -Recurse -Force
Copy-Item -LiteralPath (Join-Path $deployRoot "models/MNN-Pocket-0.3B-GGUF/MNN-Pocket-0.3B-Instruct-Q4_1.gguf") -Destination (Join-Path $fullRoot "backend/model/MNN-Pocket-0.3B-Instruct-Q4_1.gguf") -Force

foreach ($name in @("install.ps1", "install-sfx.ps1", "uninstall.ps1", "start-backend-hidden.vbs", "README.md")) {
  Copy-Item -LiteralPath (Join-Path $PSScriptRoot $name) -Destination (Join-Path $fullRoot $name) -Force
}
@("LLM_IME_DEVICE=cpu", "PORT=40001") |
  Set-Content -LiteralPath (Join-Path $fullRoot "backend/backend-launch.env") -Encoding ASCII

function Write-Checksums([string]$root) {
  $lines = Get-ChildItem -LiteralPath $root -Recurse -File | ForEach-Object {
    $relative = $_.FullName.Substring($root.Length + 1).Replace("\", "/")
    $hash = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash *$relative"
  }
  [IO.File]::WriteAllText((Join-Path $root "checksums.txt"), (($lines | Sort-Object) -join "`n") + "`n", [Text.UTF8Encoding]::new($false))
}
Write-Checksums $fullRoot

if ($StageOnly) {
  Write-Host "Staged: $fullRoot"
  exit 0
}

$archive = Join-Path $distRoot "llm-ime-$Version-x64-full.7z"
$compressionLevel = if ($Sfx) { 19 } else { 9 }
if (Test-Path -LiteralPath $archive) { Remove-Item -LiteralPath $archive -Force }
# Archive the package contents at the archive root (install-sfx.ps1 / backend/ / frontend/),
# so the SFX RunProgram="install-sfx.ps1" resolves at the extraction root.
Push-Location $fullRoot
try {
  & $sevenZip a -t7z -m0=zstd "-mx=$compressionLevel" $archive "*" | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "7z packaging failed: $LASTEXITCODE" }
  & $sevenZip l $archive | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "7z inspection failed: $LASTEXITCODE" }
} finally {
  Pop-Location
}
$size = (Get-Item -LiteralPath $archive).Length
Write-Host "Created: $archive ($size bytes, zstd mx=$compressionLevel)"
if ($Sfx) {
  $config = Join-Path $PSScriptRoot "sfx-full-config.txt"
  $executable = Join-Path $distRoot "llm-ime-$Version-x64-full.exe"
  if (Test-Path -LiteralPath $executable) { Remove-Item -LiteralPath $executable -Force }
  $command = 'copy /b "{0}"+"{1}"+"{2}" "{3}"' -f $sfxModule, $config, $archive, $executable
  & cmd.exe /d /c $command | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "SFX assembly failed: $LASTEXITCODE" }
  & $sevenZip l $executable | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "SFX inspection failed: $LASTEXITCODE" }
  $sfxSize = (Get-Item -LiteralPath $executable).Length
  Write-Host "Created: $executable ($sfxSize bytes, GUI SFX)"
}