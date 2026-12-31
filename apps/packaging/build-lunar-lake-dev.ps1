[CmdletBinding()]
param(
  [string]$Version = "0.8.0"
)

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$deploymentRoot = Split-Path $repoRoot -Parent
$toolsRoot = Join-Path $deploymentRoot ".tools"
$distRoot = Join-Path $repoRoot "dist/lunar-lake"
$stageRoot = Join-Path $distRoot "stage/lunar-lake-dev"
$stageRepo = Join-Path $stageRoot "llm-ime"
$sevenZip = "C:\Program Files\7-Zip-Zstandard\7z.exe"
$openVino = Join-Path $toolsRoot "openvino-2026.4.1"
# C++ backend builds llama.cpp from the repo .tools/llama-cpp-master (see apps/backend-cpp/build-llama.ps1).
$llamaSource = Join-Path $repoRoot ".tools/llama-cpp-master"
$model = Join-Path $deploymentRoot "models/MNN-Pocket-0.3B-GGUF/MNN-Pocket-0.3B-Instruct-Q4_1.gguf"
foreach ($path in @($sevenZip, $openVino, $llamaSource, $model)) {
  if (-not (Test-Path -LiteralPath $path)) { throw "Required input is missing: $path" }
}

if (Test-Path -LiteralPath $distRoot) { Remove-Item -LiteralPath $distRoot -Recurse -Force }
New-Item -ItemType Directory -Path $stageRepo, (Join-Path $stageRoot ".tools"), (Join-Path $stageRoot "models/MNN-Pocket-0.3B-GGUF") -Force | Out-Null
$sourcePaths = @(
  "Cargo.toml", "Cargo.lock", ".cargo", "crates", "apps/ime-rs", "apps/backend-rs",
  "apps/backend-cpp", "apps/server", "apps/ime", "apps/web", "apps/packaging", "scripts", "docs", "packages",
  "package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", "turbo.json", "tsconfig.json", ".npmrc",
  ".gitignore", ".prettierignore", ".prettierrc", ".env.example", "LICENSE", "README.md"
)
$files = & git -C $repoRoot ls-files --cached --others --exclude-standard -- @sourcePaths
if ($LASTEXITCODE -ne 0) { throw "Could not enumerate repository source: $LASTEXITCODE" }
foreach ($relative in $files) {
  if ($relative -match '(^|/)(node_modules|dist|build|out|\.git|\.tower)(/|$)') {
    throw "Excluded repository path was selected: $relative"
  }
  $source = Join-Path $repoRoot $relative
  $target = Join-Path $stageRepo $relative
  New-Item -ItemType Directory -Path (Split-Path $target -Parent) -Force | Out-Null
  Copy-Item -LiteralPath $source -Destination $target -Force
}

Copy-Item -LiteralPath $openVino -Destination (Join-Path $stageRoot ".tools") -Recurse -Force
$llamaTarget = Join-Path $stageRoot ".tools/llama-cpp-master"
New-Item -ItemType Directory -Path $llamaTarget -Force | Out-Null
$llamaPrefix = (Resolve-Path -LiteralPath $llamaSource).Path
Get-ChildItem -LiteralPath $llamaSource -Recurse -File -Force | ForEach-Object {
  $relative = $_.FullName.Substring($llamaPrefix.Length + 1)
  if ($relative -match '(^|[\\/])(\.git|node_modules|build|build-[^\\/]+|localBuilds|out)([\\/]|$)') { return }
  $target = Join-Path $llamaTarget $relative
  New-Item -ItemType Directory -Path (Split-Path $target -Parent) -Force | Out-Null
  Copy-Item -LiteralPath $_.FullName -Destination $target -Force
}
Copy-Item -LiteralPath $model -Destination (Join-Path $stageRoot "models/MNN-Pocket-0.3B-GGUF/MNN-Pocket-0.3B-Instruct-Q4_1.gguf") -Force
Copy-Item -LiteralPath (Join-Path $PSScriptRoot "README-LUNAR-LAKE.md") -Destination (Join-Path $stageRoot "README-LUNAR-LAKE.md") -Force

foreach ($name in @(
  "npu-env.ps1", "cuda-env.ps1", "build-cache.ps1", "probe-latency.mjs", "pipe-workload.mjs",
  "cross-device-candidates.mjs", "suzu-long-ime-eval.mjs", "test-pipe-protocol.mjs",
  "download-model.mjs", "patch-suzu-gguf.py", "lib/lim2-client.mjs"
)) {
  $candidates = @(
    (Join-Path $stageRepo "scripts/$name"),
    (Join-Path $stageRepo "scripts/energy-hwinfo/$name")
  )
  if (-not ($candidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf })) {
    throw "Required development script is missing: $name"
  }
}
$lines = Get-ChildItem -LiteralPath $stageRoot -Recurse -File -Force | ForEach-Object {
  $relative = $_.FullName.Substring($stageRoot.Length + 1).Replace("\", "/")
  $hash = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
  "$hash *$relative"
}
[IO.File]::WriteAllText((Join-Path $stageRoot "checksums.txt"), (($lines | Sort-Object) -join "`n") + "`n", [Text.UTF8Encoding]::new($false))
$archive = Join-Path $distRoot "llm-ime-$Version-lunar-lake-dev.7z"
Push-Location (Split-Path $stageRoot -Parent)
try {
  & $sevenZip a -t7z -m0=zstd -mx=19 $archive (Split-Path $stageRoot -Leaf) | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "Development archive packaging failed: $LASTEXITCODE" }
  & $sevenZip l $archive | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "Development archive inspection failed: $LASTEXITCODE" }
} finally {
  Pop-Location
}
$size = (Get-Item -LiteralPath $archive).Length
$fileCount = (Get-ChildItem -LiteralPath $stageRoot -Recurse -File -Force).Count
Write-Host "Created: $archive ($size bytes, $fileCount files, zstd mx=19)"
