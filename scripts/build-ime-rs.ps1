# Build, stage, and verify the Rust TSF frontend (LlmIme.dll).
# Pure ASCII only (compatible with Windows PowerShell 5.1 and pwsh 7).
[CmdletBinding()]
param(
  [ValidateSet("Release", "Debug")]
  [string]$Configuration = "Release",

  [ValidateSet("x64", "x86", "ARM64")]
  [string]$Architecture = "x64",

  [switch]$LegacyCppBackend,

  [string]$GrantAppContainerAcl = "",

  [switch]$SkipTests
)

$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..")).Path

$targetMap = @{
  "x64"   = "x86_64-pc-windows-msvc"
  "x86"   = "i686-pc-windows-msvc"
  "ARM64" = "aarch64-pc-windows-msvc"
}
$targetTriple = $targetMap[$Architecture]
$profileDir = if ($Configuration -eq "Release") { "release" } else { "debug" }

$diagMarkers = @(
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

$expectedExports = @(
  "DllCanUnloadNow",
  "DllGetClassObject",
  "DllRegisterServer",
  "DllUnregisterServer"
)

function Test-DiagMarkers([string]$Path) {
  $bytes = [IO.File]::ReadAllBytes($Path)
  $latin1 = [Text.Encoding]::GetEncoding(28591).GetString($bytes)
  $utf16le = [Text.Encoding]::Unicode.GetString($bytes)
  $found = [string[]]@()
  foreach ($m in $diagMarkers) {
    if ($latin1.Contains($m) -or $utf16le.Contains($m)) {
      $found += $m
    }
  }
  return [string[]]$found
}

function Resolve-Dumpbin {
  $cmd = Get-Command dumpbin.exe -ErrorAction SilentlyContinue
  if ($cmd) { return $cmd.Source }

  $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio/Installer/vswhere.exe"
  if (-not (Test-Path -LiteralPath $vswhere)) {
    throw "dumpbin.exe not on PATH and vswhere.exe not found"
  }
  $vs = & $vswhere -version "[17.0,19.0)" -products * `
    -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
    -property installationPath -sort | Select-Object -First 1
  if (-not $vs) {
    throw "Visual Studio C++ tools not found"
  }
  $toolsRoot = Join-Path $vs "VC/Tools/MSVC"
  $msvc = Get-ChildItem -LiteralPath $toolsRoot -Directory |
    Sort-Object { try { [version]$_.Name } catch { [version]"0.0" } } -Descending |
    Select-Object -First 1
  if (-not $msvc) {
    throw "No MSVC toolset directory found under $toolsRoot"
  }
  $exe = Join-Path $msvc.FullName "bin/Hostx64/x64/dumpbin.exe"
  if (-not (Test-Path -LiteralPath $exe)) {
    throw "dumpbin.exe not found at $exe"
  }
  return $exe
}

function Invoke-Checked([string]$FilePath, [string[]]$Arguments, [string]$Label) {
  & $FilePath @Arguments
  if ($LASTEXITCODE -ne 0) {
    throw "$Label failed with exit code $LASTEXITCODE"
  }
}

# ---- 1. Build ----------------------------------------------------------------
$cargoArgs = @("build", "-p", "llm-ime-dll", "--target", $targetTriple)
if ($Configuration -eq "Release") {
  $cargoArgs += "--release"
}
if ($LegacyCppBackend) {
  $cargoArgs += @("--features", "llm-ime-win/legacy-cpp-backend")
}

Write-Host ("=== Building llm-ime-dll ({0}, {1} -> {2}, legacy-cpp-backend={3}) ===" -f `
  $Configuration, $Architecture, $targetTriple, [bool]$LegacyCppBackend)
Push-Location $repoRoot
try {
  Invoke-Checked "cargo" $cargoArgs "cargo build"
} finally {
  Pop-Location
}

$builtDll = Join-Path $repoRoot ("target/{0}/{1}/LlmIme.dll" -f $targetTriple, $profileDir)
if (-not (Test-Path -LiteralPath $builtDll -PathType Leaf)) {
  throw "Expected built DLL not found: $builtDll"
}

# ---- 2. Stage (without modifying tracked files under apps/ime/**) ------------
$stageRoot = if ($Architecture -eq "x64") {
  Join-Path $repoRoot ("apps/ime/build/{0}" -f $Configuration)
} else {
  Join-Path $repoRoot ("apps/ime/build-{0}/{1}" -f $Architecture, $Configuration)
}
New-Item -ItemType Directory -Path $stageRoot -Force | Out-Null
$stagedDll = Join-Path $stageRoot "LlmIme.dll"
Copy-Item -LiteralPath $builtDll -Destination $stagedDll -Force
Write-Host ("Staged: {0}" -f $stagedDll)

# ---- 3. Diagnostic marker scan (ISO-8859-1 + UTF-16LE) -----------------------
$markerHits = @(Test-DiagMarkers $stagedDll)
if ($markerHits.Count -gt 0) {
  throw ("Forbidden diagnostic markers found in {0}: {1}" -f $stagedDll, ($markerHits -join ", "))
}
Write-Host "Diagnostic marker scan: PASS (0 hits)"

# ---- 4. dumpbin /exports and /dependents checks ------------------------------
$dumpbin = Resolve-Dumpbin
Write-Host ("Using dumpbin: {0}" -f $dumpbin)

$exportsOut = & $dumpbin /nologo /exports $stagedDll 2>&1
if ($LASTEXITCODE -ne 0) {
  throw ("dumpbin /exports failed: {0}" -f ($exportsOut -join "`n"))
}
$actualExports = @()
$inExportsTable = $false
$numFunctions = $null
$numNames = $null
foreach ($line in $exportsOut) {
  $text = [string]$line
  if (-not $inExportsTable) {
    if ($text -match '^\s*(\d+)\s+number of functions\s*$') {
      $numFunctions = [int]$Matches[1]
      continue
    }
    if ($text -match '^\s*(\d+)\s+number of names\s*$') {
      $numNames = [int]$Matches[1]
      continue
    }
    if ($text -match '^\s*ordinal\s+hint\s+RVA\s+name\s*$') {
      $inExportsTable = $true
      continue
    }
    continue
  }
  if ($text -match '^\s*Summary\s*$') { break }
  if ([string]::IsNullOrWhiteSpace($text)) { continue }
  if ($text -match '^\s*\d+\s+[0-9A-Fa-f]+\s+[0-9A-Fa-f]+\s+(\S+)') {
    $actualExports += $Matches[1]
  } elseif ($text -match '^\s*\d+\s+[0-9A-Fa-f]+\s+(\S+)\s+\(forwarded to') {
    $actualExports += $Matches[1]
  } elseif ($text -match '^\s*\d+\s+[0-9A-Fa-f]+\s+(\[NONAME\])') {
    $actualExports += $Matches[1]
  } else {
    throw ("Unrecognized line in dumpbin /exports table for {0}: '{1}'" -f $stagedDll, $text)
  }
}
if ($null -ne $numFunctions -and $numFunctions -ne $expectedExports.Count) {
  throw ("Export function count mismatch in {0}: expected {1}, got {2}" -f `
    $stagedDll, $expectedExports.Count, $numFunctions)
}
if ($null -ne $numNames -and $numNames -ne $expectedExports.Count) {
  throw ("Export name count mismatch in {0}: expected {1}, got {2}" -f `
    $stagedDll, $expectedExports.Count, $numNames)
}
$actualSorted = @($actualExports | Sort-Object)
$expectedSorted = @($expectedExports | Sort-Object)
if (($actualSorted -join ",") -ne ($expectedSorted -join ",")) {
  throw ("Export mismatch in {0}: expected [{1}], got [{2}]" -f `
    $stagedDll, ($expectedSorted -join ", "), ($actualSorted -join ", "))
}
Write-Host ("Exports check: PASS ({0})" -f ($actualSorted -join ", "))

$depsOut = & $dumpbin /nologo /dependents $stagedDll 2>&1
if ($LASTEXITCODE -ne 0) {
  throw ("dumpbin /dependents failed: {0}" -f ($depsOut -join "`n"))
}
$actualDeps = @()
$inDepsSection = $false
foreach ($line in $depsOut) {
  $text = [string]$line
  if ($text -match 'Image has the following (delay load )?dependencies:') {
    $inDepsSection = $true
    continue
  }
  if (-not $inDepsSection) { continue }
  if ($text -match '^\s*Summary\s*$') { break }
  $trimmed = $text.Trim()
  if ($trimmed -match '\.dll$') {
    $actualDeps += $trimmed
  }
}
$vcruntimeDeps = @($actualDeps | Where-Object { $_ -match '^vcruntime' })
if ($vcruntimeDeps.Count -gt 0) {
  throw ("Forbidden vcruntime imports in {0}: {1}" -f $stagedDll, ($vcruntimeDeps -join ", "))
}
if (-not $LegacyCppBackend) {
  $winhttpDeps = @($actualDeps | Where-Object { $_ -ieq "winhttp.dll" })
  if ($winhttpDeps.Count -gt 0) {
    throw ("Unexpected winhttp.dll import in {0} without -LegacyCppBackend" -f $stagedDll)
  }
}
Write-Host ("Dependents check: PASS ({0})" -f ($actualDeps -join ", "))

# ---- 5. PE VersionInfo check -------------------------------------------------
$versionInfo = (Get-Item -LiteralPath $stagedDll).VersionInfo
$expectedDesc = "LLM IME TSF Text Service"
if ($versionInfo.FileDescription -ne $expectedDesc) {
  throw ("PE FileDescription mismatch in {0}: expected '{1}', got '{2}'" -f `
    $stagedDll, $expectedDesc, $versionInfo.FileDescription)
}
$fileVersion = if ($null -ne $versionInfo.FileVersion) { $versionInfo.FileVersion.Trim() } else { "" }
if ($fileVersion -notmatch '^\d+\.\d+\.\d+\.\d+$') {
  throw ("PE FileVersion is not 4-part dotted version in {0}: '{1}'" -f $stagedDll, $fileVersion)
}
Write-Host ("PE VersionInfo check: PASS (FileDescription='{0}', FileVersion='{1}')" -f `
  $versionInfo.FileDescription, $fileVersion)

# ---- 6. Optional AppContainer ACL grant --------------------------------------
if ($GrantAppContainerAcl -ne "") {
  Write-Host ("Granting AppContainer RX ACL on: {0}" -f $GrantAppContainerAcl)
  Invoke-Checked "icacls" @($GrantAppContainerAcl, "/grant", "*S-1-15-2-1:(OI)(CI)(RX)") "icacls"
  Write-Host "AppContainer ACL grant: PASS"
}

# ---- 7. Tests (unless -SkipTests) --------------------------------------------
if (-not $SkipTests) {
  $testArgs = @("test", "--workspace")
  if ($LegacyCppBackend) {
    $testArgs += @("--features", "llm-ime-win/legacy-cpp-backend")
  }
  $testDataDir = Join-Path ([IO.Path]::GetTempPath()) ("llm-ime-rs-data-" + $PID + "-" + [Guid]::NewGuid().ToString("N"))
  New-Item -ItemType Directory -Path $testDataDir -Force | Out-Null
  $hadPrevDataDir = Test-Path Env:LLM_IME_DATA_DIR
  $prevDataDir = $env:LLM_IME_DATA_DIR
  Write-Host ("=== Running cargo {0} (LLM_IME_DATA_DIR={1}) ===" -f ($testArgs -join " "), $testDataDir)
  Push-Location $repoRoot
  try {
    $env:LLM_IME_DATA_DIR = $testDataDir
    Invoke-Checked "cargo" $testArgs "cargo test"
  } finally {
    Pop-Location
    if ($hadPrevDataDir) {
      $env:LLM_IME_DATA_DIR = $prevDataDir
    } else {
      Remove-Item Env:LLM_IME_DATA_DIR -ErrorAction SilentlyContinue
    }
    if (Test-Path -LiteralPath $testDataDir) {
      Remove-Item -LiteralPath $testDataDir -Recurse -Force -ErrorAction SilentlyContinue
    }
  }

  $pwshExe = (Get-Command pwsh -ErrorAction SilentlyContinue)
  if ($pwshExe) {
    $shellExe = $pwshExe.Source
  } else {
    $shellExe = (Get-Process -Id $PID).Path
  }

  $psSuites = @(
    "apps/ime/tests/install_scripts.ps1",
    "apps/ime/tests/upgrade_matrix.ps1",
    "apps/ime/tests/installer_user_scope.ps1"
  )
  $psTempRoot = Join-Path ([IO.Path]::GetTempPath()) ("llm-ime-rs-ps-" + $PID + "-" + [Guid]::NewGuid().ToString("N"))
  New-Item -ItemType Directory -Path $psTempRoot -Force | Out-Null
  try {
    foreach ($relSuite in $psSuites) {
      $suitePath = Join-Path $repoRoot $relSuite
      if (-not (Test-Path -LiteralPath $suitePath -PathType Leaf)) {
        throw "Regression suite not found: $suitePath"
      }
      $suiteName = [IO.Path]::GetFileNameWithoutExtension($suitePath)
      $suiteWorkDir = Join-Path $psTempRoot $suiteName
      New-Item -ItemType Directory -Path $suiteWorkDir -Force | Out-Null
      Write-Host ("=== Running {0} ===" -f $relSuite)
      Invoke-Checked $shellExe @(
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy", "Bypass",
        "-File", $suitePath,
        "-DllPath", $stagedDll,
        "-WorkDir", $suiteWorkDir
      ) $relSuite
    }
  } finally {
    if (Test-Path -LiteralPath $psTempRoot) {
      Remove-Item -LiteralPath $psTempRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
  }
} else {
  Write-Host "Skipping tests (-SkipTests)."
}

Write-Host "=== build-ime-rs.ps1 completed successfully ==="
