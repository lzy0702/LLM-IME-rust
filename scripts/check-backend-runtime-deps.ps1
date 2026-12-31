# Gate for a staged backend directory:
#  - every VC++ CRT DLL imported by llm_ime_backend.exe / llama.dll / ggml*.dll must be
#    present next to them (the backend is /MD and a bare Windows install has no VC++
#    Redistributable)
#  - the baseline and AVX2 ggml-cpu DLLs must contain no AVX-512/AMX instructions.
#    AVX-512 variants are exempt: ggml_backend_load_all() only loads a variant after
#    its CPU feature score matched the running CPU.
# ASCII only (repo convention: Windows PowerShell reads BOM-less UTF-8 as GBK).
[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)][string]$BackendDir,
  [string]$Dumpbin = "",
  [switch]$RequireCudaRuntime
)
$ErrorActionPreference = "Stop"

# CRT DLLs that are not part of Windows.
$CrtPattern = '^(vcruntime|msvcp|concrt|vccorlib|vcomp)\d[^\\/]*\.dll$'
$Avx512Pattern = '\bzmm\d+\b|\bk[0-7]\b|\bvpternlog|\bvdpbf16ps\b|\bvcvtneps2bf16\b'
$AmxPattern = '\b(tileloadd|tilestored|tilezero|ldtilecfg|sttilecfg|tilerelease|tdpbssd|tdpbsud|tdpbusd|tdpbuud|tdpbf16ps)\b'
$IsaPattern = "$Avx512Pattern|$AmxPattern"

function Resolve-Dumpbin([string]$Explicit) {
  if ($Explicit) {
    if (-not (Test-Path -LiteralPath $Explicit)) { throw "dumpbin not found: $Explicit" }
    return $Explicit
  }
  $cmd = Get-Command dumpbin.exe -ErrorAction SilentlyContinue
  if ($cmd) { return $cmd.Source }
  $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio/Installer/vswhere.exe"
  if (-not (Test-Path -LiteralPath $vswhere)) { throw "dumpbin.exe not on PATH and vswhere.exe not found" }
  $vs = & $vswhere -version "[17.0,19.0)" -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath -sort | Select-Object -First 1
  if (-not $vs) { throw "Visual Studio C++ tools not found" }
  $toolsRoot = Join-Path $vs "VC/Tools/MSVC"
  $msvc = Get-ChildItem -LiteralPath $toolsRoot -Directory |
    Sort-Object { try { [version]$_.Name } catch { [version]"0.0" } } -Descending | Select-Object -First 1
  $exe = Join-Path $msvc.FullName "bin/Hostx64/x64/dumpbin.exe"
  if (-not (Test-Path -LiteralPath $exe)) { throw "dumpbin.exe not found under $toolsRoot" }
  return $exe
}

$backend = (Resolve-Path -LiteralPath $BackendDir).Path
$dumpbinPath = Resolve-Dumpbin $Dumpbin
Write-Host "backend dir: $backend"
Write-Host "dumpbin: $dumpbinPath"

# ---- Backend DLL composition check ------------------------------------------------
foreach ($requiredBackendDll in @("ggml-vulkan.dll", "ggml-cuda.dll")) {
  $p = Join-Path $backend $requiredBackendDll
  if (-not (Test-Path -LiteralPath $p -PathType Leaf)) {
    throw "missing required backend DLL $requiredBackendDll in $backend"
  }
}
foreach ($forbiddenDll in @("openvino.dll", "tbb12.dll")) {
  $p = Join-Path $backend $forbiddenDll
  if (Test-Path -LiteralPath $p -PathType Leaf) {
    throw "forbidden DLL present in ${backend}: $forbiddenDll"
  }
}
if ($RequireCudaRuntime) {
  $cudaDir = Join-Path $backend "cuda"
  if (-not (Test-Path -LiteralPath $cudaDir -PathType Container)) {
    throw "missing CUDA runtime directory: $cudaDir"
  }
  foreach ($pattern in @("cudart64_*.dll", "cublas64_*.dll", "cublasLt64_*.dll")) {
    $found = @(Get-ChildItem -LiteralPath $cudaDir -Filter $pattern -File -ErrorAction SilentlyContinue)
    if (-not $found.Count) {
      throw "missing CUDA runtime DLL matching $pattern in $cudaDir"
    }
  }
  Write-Host "ggml-cuda.dll: bundled CUDA runtime OK ($cudaDir)"
} else {
  Write-Host "ggml-cuda.dll: system CUDA runtime mode"
}

# ---- CRT dependency check ---------------------------------------------------------
$binaries = @()
foreach ($required in @("llm_ime_backend.exe", "llama.dll")) {
  $p = Join-Path $backend $required
  if (-not (Test-Path -LiteralPath $p -PathType Leaf)) { throw "missing $required in $backend" }
  $binaries += $p
}
$ggmlDlls = @(Get-ChildItem -LiteralPath $backend -Filter "ggml*.dll" | Sort-Object Name)
if (-not $ggmlDlls.Count) { throw "no ggml*.dll in $backend" }
$binaries += @($ggmlDlls | ForEach-Object FullName)

$missing = @()
foreach ($bin in $binaries) {
  $out = & $dumpbinPath /nologo /dependents $bin 2>&1
  if ($LASTEXITCODE -ne 0) { throw "dumpbin /dependents failed: $bin" }
  $crt = @($out | ForEach-Object { "$_".Trim() } | Where-Object { $_ -match $CrtPattern } | Sort-Object -Unique)
  foreach ($dep in $crt) {
    if (-not (Test-Path -LiteralPath (Join-Path $backend $dep) -PathType Leaf)) {
      $missing += "$dep (imported by $(Split-Path $bin -Leaf))"
    }
  }
  Write-Host ("{0}: {1}" -f (Split-Path $bin -Leaf), $(if ($crt.Count) { $crt -join ", " } else { "no CRT imports" }))
}
if ($missing.Count) { throw ("CRT DLLs missing next to the backend: " + ($missing -join "; ")) }
Write-Host "CRT dependency check: OK (every imported CRT DLL is staged)"

# ---- ISA spot check ---------------------------------------------------------------
$cpuDlls = @(Get-ChildItem -LiteralPath $backend -Filter "ggml-cpu*.dll" | Sort-Object Name)
if (-not $cpuDlls.Count) { throw "no ggml-cpu*.dll in $backend" }
$checked = 0
$exempt = @()
foreach ($dll in $cpuDlls) {
  $name = $dll.Name
  # Baseline fallback plus the AVX2 variant that every supported CPU loads.
  if ($name -match '^(ggml-cpu|ggml-cpu-(x64|sse42|sandybridge|haswell))\.dll$') {
    $hits = @(& $dumpbinPath /nologo /disasm $dll.FullName 2>&1 | Select-String -Pattern $IsaPattern -AllMatches)
    if ($LASTEXITCODE -ne 0) { throw "dumpbin /disasm failed: $($dll.FullName)" }
    if ($hits.Count) {
      throw ("$name contains AVX-512/AMX instructions ({0} hit lines), first: {1}" -f $hits.Count, $hits[0].Line.Trim())
    }
    Write-Host "${name}: no AVX-512/AMX instructions"
    $checked++
  } else {
    $exempt += $name
  }
}
if ($exempt.Count) {
  Write-Host ("ISA variants exempt (loaded only after a CPU feature score match): " + ($exempt -join ", "))
}
Write-Host "ISA check: OK ($checked baseline/AVX2 DLL(s) checked)"
