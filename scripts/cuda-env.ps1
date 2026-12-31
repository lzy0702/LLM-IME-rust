# Shared CUDA toolkit resolution for apps/backend-cpp build scripts (dot-source this file).
#
# A stale PATH entry wins over a freshly installed toolkit (for example v13.0 in PATH while
# v13.5 is installed), so the newest installed toolkit under
#   C:\Program Files\NVIDIA GPU Computing Toolkit\CUDA\v*
# is selected explicitly and its bin/ is prepended to PATH for this process.
# Override with LLM_IME_CUDA_ROOT. Sets $CudaRoot / $CudaVersion in the caller's scope.
# ASCII only: Windows PowerShell reads non-BOM UTF-8 as GBK.

function Resolve-CudaRoot {
	if ($env:LLM_IME_CUDA_ROOT) {
		$override = $env:LLM_IME_CUDA_ROOT.TrimEnd('\', '/')
		if (Test-Path (Join-Path $override "bin/nvcc.exe")) { return $override }
		Write-Warning "LLM_IME_CUDA_ROOT does not contain bin/nvcc.exe: $override"
	}
	$root = Join-Path $env:ProgramFiles "NVIDIA GPU Computing Toolkit/CUDA"
	if (-not (Test-Path $root)) { return $null }
	$best = $null
	$bestVersion = $null
	foreach ($dir in (Get-ChildItem $root -Directory -ErrorAction SilentlyContinue)) {
		if (-not (Test-Path (Join-Path $dir.FullName "bin/nvcc.exe"))) { continue }
		$name = $dir.Name -replace "^v", ""
		$version = $null
		if (-not [version]::TryParse(($name -replace "([0-9]+\.[0-9]+).*", '$1'), [ref]$version)) { continue }
		if (-not $bestVersion -or $version -gt $bestVersion) {
			$bestVersion = $version
			$best = $dir.FullName
		}
	}
	return $best
}

$CudaRoot = Resolve-CudaRoot
$CudaVersion = $null
if ($CudaRoot) {
	$CudaVersion = [version](($CudaRoot -split '\\' | Select-Object -Last 1) -replace "^v", "" -replace "^([0-9]+\.[0-9]+).*", '$1')
	$env:CUDA_PATH = $CudaRoot
	$env:PATH = "$CudaRoot\bin;$env:PATH"
	Write-Host "CUDA: $CudaRoot (v$CudaVersion, prepended to PATH)"
} else {
	Write-Warning "No CUDA toolkit found under Program Files (set LLM_IME_CUDA_ROOT)"
}

# CUDA releases accept only a range of MSVC versions: 13.0 rejects MSVC 19.5x (VS2026),
# 13.5 accepts it (its host_config.h allows _MSC_VER < 1960). Pin VS2022 only when needed.
if ($CudaVersion -and $CudaVersion -lt [version]"13.5" -and -not $env:LLM_IME_VS_RANGE) {
	$env:LLM_IME_VS_RANGE = "[17.0,18.0)"
	Write-Host "CUDA $CudaVersion rejects VS2026 -> pinning VS2022 (LLM_IME_VS_RANGE=$env:LLM_IME_VS_RANGE)"
}