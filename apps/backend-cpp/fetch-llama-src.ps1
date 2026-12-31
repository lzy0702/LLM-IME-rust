# Fetch/refresh the llama.cpp sources used by apps/backend-cpp.
#
# The development archive ships a trimmed llama.cpp snapshot at .tools/llama-cpp-master that
# omits src/models/ (the packer excluded every "models" directory), which makes the tree
# impossible to build from source. This script downloads the tarball for the pinned commit
# and copies back any missing files, so `build-llama.ps1` works.
#
#   pwsh -File apps/backend-cpp/fetch-llama-src.ps1                 # sync into .tools
#   pwsh -File apps/backend-cpp/fetch-llama-src.ps1 -Commit <sha>   # other revision
#   pwsh -File apps/backend-cpp/fetch-llama-src.ps1 -Full           # replace the whole tree
#
# ASCII only: Windows PowerShell reads non-BOM UTF-8 as GBK.
param(
	[string]$Commit = "1579b02545274244eb159d204218d8dfab37baf0",
	[switch]$Full
)
$ErrorActionPreference = "Stop"
$ProjectDir = $PSScriptRoot
$RepoRoot = Split-Path (Split-Path $ProjectDir -Parent) -Parent
$ToolsRoot = if ($env:LLM_IME_TOOLS_ROOT) { $env:LLM_IME_TOOLS_ROOT } else { Join-Path $RepoRoot ".tools" }
$Dest = Join-Path $ToolsRoot "llama-cpp-master"
$Work = Join-Path $RepoRoot ".local/llama-src"
$Tarball = Join-Path $Work "llama-$Commit.tar.gz"

New-Item -ItemType Directory -Force -Path $Work | Out-Null
if (-not (Test-Path $Tarball)) {
	$Url = "https://codeload.github.com/ggml-org/llama.cpp/tar.gz/$Commit"
	Write-Host "Downloading $Url"
	& curl.exe -sSL -o $Tarball $Url
	if ($LASTEXITCODE -ne 0 -or -not (Test-Path $Tarball)) { throw "download failed: $Url" }
}
$Extract = Join-Path $Work $Commit
$Src = Get-ChildItem $Extract -Directory -ErrorAction SilentlyContinue |
	Where-Object { $_.Name -like "llama.cpp-*" } | Select-Object -First 1
if (-not $Src) {
	New-Item -ItemType Directory -Force -Path $Extract | Out-Null
	# Use CMake's tar: GNU tar from Git Bash parses "D:/..." as a remote host and fails.
	. (Join-Path $RepoRoot "scripts/npu-env.ps1")
	Push-Location $Extract
	try {
		& $CMake -E tar xzf $Tarball
		if ($LASTEXITCODE -ne 0) { throw "extract failed: $Tarball" }
	} finally { Pop-Location }
	$Src = Get-ChildItem $Extract -Directory | Where-Object { $_.Name -like "llama.cpp-*" } | Select-Object -First 1
}
if (-not $Src) { throw "unexpected archive layout under $Extract" }

if ($Full) {
	Write-Host "Replacing $Dest with a fresh copy of $($Src.Name)"
	Remove-Item -Recurse -Force $Dest -ErrorAction SilentlyContinue
	Copy-Item -Recurse $Src.FullName $Dest
} else {
	# Copy only what the existing snapshot is missing (src/models/ in the shipped archive).
	# Only sync what the library build needs; the archive ships the dev-only trees separately.
	$skip = @("^ui/", "^docs/", "^examples/", "^tools/", "^tests/", "^\.github/", "^\.devops/",
		"^media/", "^scripts/", "^models/")
	$missing = 0
	Get-ChildItem -Recurse -File $Src.FullName | ForEach-Object {
		$rel = $_.FullName.Substring($Src.FullName.Length + 1).Replace('', '/')
		if ($skip | Where-Object { $rel -match $_ }) { return }
		$target = Join-Path $Dest $rel
		if (-not (Test-Path $target)) {
			New-Item -ItemType Directory -Force -Path (Split-Path $target -Parent) | Out-Null
			Copy-Item $_.FullName $target
			$missing++
		}
	}
	Write-Host "Synced $missing missing file(s) into $Dest"
}
if (-not (Test-Path (Join-Path $Dest "src/models/models.h"))) {
	throw "src/models/models.h still missing; rerun with -Full"
}
Write-Host "llama.cpp sources ready: $Dest ($Commit)"