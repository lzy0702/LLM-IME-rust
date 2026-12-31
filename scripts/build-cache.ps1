# CMake cache helpers shared by the apps/backend-cpp build scripts (dot-source this file).
#
# A CMakeCache remembers the compilers it was configured with: switching toolchains
# (VS2022 <-> VS2026) or CUDA toolkits makes an existing tree unusable ("CMAKE_CXX_COMPILER
# changed"), so the tree has to be removed before reconfiguring.
# ASCII only: Windows PowerShell reads non-BOM UTF-8 as GBK.

function Reset-CMakeCacheIfChanged {
	param(
		[Parameter(Mandatory = $true)][string]$BuildDir,
		[Parameter(Mandatory = $true)][string]$Key,
		[string]$Value = ""
	)
	if (-not $Value) { return }
	$cache = Join-Path $BuildDir "CMakeCache.txt"
	if (-not (Test-Path $cache)) { return }
	$pattern = '^' + [regex]::Escape($Key) + ':[^=]*=(.+)$'
	$match = Select-String -Path $cache -Pattern $pattern | Select-Object -First 1
	if (-not $match) { return }
	$cached = $match.Matches.Groups[1].Value.Trim().Replace('\', '/')
	$wanted = $Value.Trim().Replace('\', '/')
	if ($cached -ne $wanted) {
		Write-Host "$Key changed ($cached -> $wanted); removing $BuildDir to reconfigure"
		Remove-Item -Recurse -Force $BuildDir
	}
}