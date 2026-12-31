# Run a built backend binary with the MSVC/OpenVINO runtime environment on PATH.
# Usage: pwsh -File run.ps1 <exe-name> [args...]
#   -Variant selects the build directory (build / build-cuda / build-all).
param(
	[Parameter(Mandatory = $true, Position = 0)][string]$Exe,
	[ValidateSet("openvino", "cuda", "all")][string]$Variant = "openvino",
	[Parameter(ValueFromRemainingArguments = $true)][string[]]$Rest
)
$ErrorActionPreference = "Stop"
$ProjectDir = $PSScriptRoot
$RepoRoot = Split-Path (Split-Path $ProjectDir -Parent) -Parent
. (Join-Path $RepoRoot "scripts/npu-env.ps1")
$BuildDir = switch ($Variant) {
	"openvino" { Join-Path $ProjectDir "build" }
	"cuda" { Join-Path $ProjectDir "build-cuda" }
	"all" { Join-Path $ProjectDir "build-all" }
}
$env:PATH = "$BuildDir;$env:PATH"
& (Join-Path $BuildDir $Exe) @Rest
exit $LASTEXITCODE