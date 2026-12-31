[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)][string]$DllPath,
  [Parameter(Mandatory = $true)][string]$WorkDir
)

$ErrorActionPreference = "Stop"
$Scripts = Split-Path $PSScriptRoot -Parent
$Scripts = Join-Path $Scripts "scripts"
$RepoRoot = Split-Path (Split-Path (Split-Path $PSScriptRoot -Parent) -Parent) -Parent
$Packaging = Join-Path $RepoRoot "apps/packaging"
foreach ($script in @(
    Get-ChildItem -LiteralPath $Scripts -Filter "*.ps1"
    Get-ChildItem -LiteralPath $Packaging -Filter "*.ps1"
  )) {
  $tokens = $null
  $errors = $null
  [void][Management.Automation.Language.Parser]::ParseFile(
    $script.FullName, [ref]$tokens, [ref]$errors)
  if ($errors.Count -ne 0) { throw "PowerShell syntax error in $($script.FullName): $errors" }
}

$InstallDir = Join-Path ([IO.Path]::GetFullPath($WorkDir)) "dry-run"
$PreviousDataDir = $env:LLM_IME_DATA_DIR
if (Test-Path -LiteralPath $InstallDir) { Remove-Item -LiteralPath $InstallDir -Recurse -Force }
try {
  & (Join-Path $Scripts "register.ps1") -DllPath $DllPath -InstallDir $InstallDir
  & (Join-Path $Scripts "unregister.ps1") -InstallDir $InstallDir
  if (Test-Path -LiteralPath $InstallDir) { throw "Dry run created $InstallDir" }

  . (Join-Path $Scripts "installation.ps1")
  $script:StartProcessCalls = @()
  function Start-Process {
    [CmdletBinding()]
    param(
      [string]$FilePath,
      [string]$ArgumentList,
      [switch]$Wait,
      [switch]$PassThru
    )
    $script:StartProcessCalls += [pscustomobject]@{
      FilePath = $FilePath
      ArgumentList = $ArgumentList
      Wait = [bool]$Wait
      PassThru = [bool]$PassThru
    }
    $exitCode = if ($ArgumentList -match "nonexistent") { 3 } else { 0 }
    return [pscustomobject]@{ ExitCode = $exitCode }
  }
  $dllWithSpaces = "C:\Program Files\llm-ime\LlmIme.dll"
  Invoke-LlmImeComRegistration $dllWithSpaces $true
  Invoke-LlmImeComRegistration $dllWithSpaces $false
  if ($script:StartProcessCalls.Count -ne 2) {
    throw "regsvr32 was not invoked once for register and unregister"
  }
  $expectedRegister = '/s "C:\Program Files\llm-ime\LlmIme.dll"'
  $expectedUnregister = '/s /u "C:\Program Files\llm-ime\LlmIme.dll"'
  if ($script:StartProcessCalls[0].ArgumentList -ne $expectedRegister -or
      $script:StartProcessCalls[1].ArgumentList -ne $expectedUnregister) {
    throw "regsvr32 argument quoting is incorrect"
  }
  foreach ($call in $script:StartProcessCalls) {
    if (-not $call.Wait -or -not $call.PassThru) {
      throw "regsvr32 was not waited on with a process object"
    }
    if ($call.FilePath -notmatch "regsvr32.exe$") {
      throw "Unexpected process path for regsvr32"
    }
  }
  foreach ($register in @($true, $false)) {
    $expectedError = if ($register) { "regsvr32 failed: 3" } else { "regsvr32 /u failed: 3" }
    try {
      Invoke-LlmImeComRegistration "C:\nonexistent\LlmIme.dll" $register
      throw "A nonzero regsvr32 exit code was not propagated"
    } catch {
      if ($_.Exception.Message -ne $expectedError) {
        throw "Incorrect regsvr32 error propagation: $($_.Exception.Message)"
      }
    }
  }
  Remove-Item -Path "Function:\Start-Process"

  # M30: the AllUsers elevation relaunch builds its RunAs child command; Start-Process
  # is shadowed here so this test never triggers UAC.
  $script:ElevationProcessCalls = @()
  function Start-Process {
    [CmdletBinding()]
    param(
      [string]$FilePath,
      [string]$ArgumentList,
      [string]$Verb,
      [switch]$Wait,
      [switch]$PassThru
    )
    $script:ElevationProcessCalls += [pscustomobject]@{
      FilePath = $FilePath
      Verb = $Verb
      ArgumentList = $ArgumentList
      Wait = [bool]$Wait
      PassThru = [bool]$PassThru
    }
    return [pscustomobject]@{ ExitCode = 42 }
  }
  $elevExit = Start-LlmImeInstallerElevation -ScriptPath (Join-Path $Packaging "install.ps1") `
    -ScriptArguments @("-Scope", "AllUsers", "-InstallDir", "C:\Program Files\llm-ime", "-LockedFileAction", "Prompt")
  if ($elevExit -ne 42) { throw "elevation must propagate the child exit code (got $elevExit)" }
  if ($script:ElevationProcessCalls.Count -ne 1) { throw "elevation must invoke Start-Process exactly once" }
  $elevCall = $script:ElevationProcessCalls[0]
  if ($elevCall.Verb -ne "RunAs" -or -not $elevCall.Wait -or -not $elevCall.PassThru) {
    throw "elevation must wait on the RunAs child process"
  }
  if ($elevCall.FilePath -notmatch "pwsh\.exe$") { throw "elevation must re-launch the current PowerShell" }
  # The child script travels as UTF-16LE base64 so CreateProcess cannot expand
  # $ or backticks in a path/argument; decode it before asserting its contents.
  if ($elevCall.ArgumentList -notmatch "-EncodedCommand\s+([A-Za-z0-9+/=]+)") {
    throw "elevation must use -EncodedCommand: $($elevCall.ArgumentList)"
  }
  $encodedCommand = [Convert]::FromBase64String($matches[1])
  $childCommand = [Text.Encoding]::Unicode.GetString($encodedCommand)
  # Parameter names must stay bare: a quoted '-Scope' is a string constant and binds
  # positionally in the child, so assert the parameter token is unquoted. Values that
  # contain whitespace stay single-quoted.
  foreach ($pattern in @("install\.ps1", "(?<!')-Scope\s+'?AllUsers'?(?![\w])",
      "(?<!')-InstallDir\s+'C:\\Program Files\\llm-ime'",
      "(?<!')-LockedFileAction\s+'?Prompt'?(?![\w])",
      "Press Enter to close", [regex]::Escape("exit `$code"))) {
    if ($childCommand -notmatch $pattern) {
      throw "elevation child command is missing ${pattern}: $childCommand"
    }
  }
  # AST cross-check: -Scope/-InstallDir/-LockedFileAction must be parameter tokens.
  $childTokens = $null
  $childParseErrors = $null
  $childAst = [Management.Automation.Language.Parser]::ParseInput(
    $childCommand, [ref]$childTokens, [ref]$childParseErrors)
  if ($childParseErrors.Count) { throw "elevation child command does not parse: $childParseErrors" }
  $childCommandAst = $childAst.Find(
    { param($node) $node -is [Management.Automation.Language.CommandAst] }, $true)
  $parameterNames = @($childCommandAst.CommandElements |
      Where-Object { $_ -is [Management.Automation.Language.CommandParameterAst] } |
      ForEach-Object { $_.ParameterName })
  foreach ($expectedName in @("Scope", "InstallDir", "LockedFileAction")) {
    if ($parameterNames -notcontains $expectedName) {
      throw "elevation child lost parameter -${expectedName} (got: $($parameterNames -join ', ')): $childCommand"
    }
  }
  # -NonInteractive must suppress the Read-Host pause entirely.
  $null = Start-LlmImeInstallerElevation -ScriptPath (Join-Path $Packaging "install.ps1") `
    -ScriptArguments @("-Scope", "AllUsers", "-NonInteractive")
  if ($script:ElevationProcessCalls.Count -ne 2) { throw "elevation must invoke Start-Process once per call" }
  $niEncoded = [regex]::Match($script:ElevationProcessCalls[1].ArgumentList,
    "-EncodedCommand\s+([A-Za-z0-9+/=]+)").Groups[1].Value
  $niCommand = [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($niEncoded))
  if ($niCommand -match "Read-Host") { throw "NonInteractive elevation must not wait at Read-Host: $niCommand" }

  # A trailing newline must not pass the bare-token check: .NET's $ matches before
  # a final \n, so an unquoted "C:\llm-ime`n" would truncate the child command line
  # at the newline. The value must come out single-quoted instead.
  $null = Start-LlmImeInstallerElevation -ScriptPath (Join-Path $Packaging "install.ps1") `
    -ScriptArguments @("-InstallDir", "C:\llm-ime`n")
  $nlCall = $script:ElevationProcessCalls[-1]
  $nlEncoded = [regex]::Match($nlCall.ArgumentList,
    "-EncodedCommand\s+([A-Za-z0-9+/=]+)").Groups[1].Value
  $nlCommand = [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($nlEncoded))
  if ($nlCommand -notmatch "-InstallDir\s+'C:\\llm-ime") {
    throw "an argument with a trailing newline must be single-quoted: $nlCommand"
  }

  # Real execution check (not just decoding): run the generated child command in a
  # fresh pwsh against a stub install.ps1 that mirrors the real parameter block and
  # records how PowerShell actually bound the arguments. The quoted-parameter
  # regression makes this binding fail (ValidateSet on $LockedFileAction).
  $stubRoot = Join-Path ([IO.Path]::GetFullPath($WorkDir)) "elevation-stub"
  New-Item -ItemType Directory -Path $stubRoot -Force | Out-Null
  $stub = Join-Path $stubRoot "install.ps1"
  @'
[CmdletBinding()]
param(
  [string]$InstallDir = "",
  [ValidateSet("CurrentUser", "AllUsers")][string]$Scope = "",
  [ValidateSet("Prompt", "KillProcesses", "ScheduleAfterReboot", "Abort")][string]$LockedFileAction = "Prompt",
  [switch]$NonInteractive
)
@{
  Scope = $Scope
  InstallDir = $InstallDir
  LockedFileAction = $LockedFileAction
  NonInteractive = [bool]$NonInteractive
} | ConvertTo-Json | Set-Content -LiteralPath $env:LLM_IME_ELEVATION_BINDINGS -Encoding UTF8
'@ | Set-Content -LiteralPath $stub -Encoding ASCII
  $bindingFile = Join-Path $stubRoot "bindings.json"
  $env:LLM_IME_ELEVATION_BINDINGS = $bindingFile
  # A bindings.json left over from an earlier run would make the assertions below a
  # false green when the child fails before writing it: start from a clean slate.
  Remove-Item -LiteralPath $bindingFile -Force -ErrorAction SilentlyContinue
  try {
    $null = Start-LlmImeInstallerElevation -ScriptPath $stub `
      -ScriptArguments @("-Scope", "AllUsers", "-InstallDir", "C:\Program Files\llm-ime", "-LockedFileAction", "Prompt", "-NonInteractive")
    $stubCall = $script:ElevationProcessCalls[-1]
    $stubEncoded = [regex]::Match($stubCall.ArgumentList,
      "-EncodedCommand\s+([A-Za-z0-9+/=]+)").Groups[1].Value
    $stubCommand = [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($stubEncoded))
    $childOut = & $stubCall.FilePath -NoProfile -ExecutionPolicy Bypass -EncodedCommand $stubEncoded 2>&1
    if ($LASTEXITCODE -ne 0) {
      throw "elevated child command failed (exit $LASTEXITCODE): $($childOut | Out-String)`n$stubCommand"
    }
    if (-not (Test-Path -LiteralPath $bindingFile -PathType Leaf)) {
      throw "elevated child command produced no bindings: $($childOut | Out-String)`n$stubCommand"
    }
    $bindings = Get-Content -LiteralPath $bindingFile -Raw | ConvertFrom-Json
    if ($bindings.Scope -ne "AllUsers") { throw "Scope bound to '$($bindings.Scope)' instead of AllUsers" }
    if ($bindings.InstallDir -ne "C:\Program Files\llm-ime") { throw "InstallDir bound to '$($bindings.InstallDir)'" }
    if ($bindings.LockedFileAction -ne "Prompt") { throw "LockedFileAction bound to '$($bindings.LockedFileAction)'" }
    if (-not $bindings.NonInteractive) { throw "-NonInteractive did not bind" }
  } finally {
    Remove-Item Env:LLM_IME_ELEVATION_BINDINGS -ErrorAction SilentlyContinue
  }
  Remove-Item -Path "Function:\Start-Process"

  $target = Join-Path $InstallDir "LlmIme.dll"
  New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
  Copy-Item -LiteralPath $DllPath -Destination $target
  $backup = New-LlmImeBackup $InstallDir $target
  $manifest = Get-Content -LiteralPath (Join-Path $backup "manifest.json") -Raw | ConvertFrom-Json
  if (-not $manifest.previousDll -or -not $manifest.previousVersion -or
      -not $manifest.createdAtUtc) { throw "Versioned backup metadata is incomplete" }
  if (-not (Test-Path -LiteralPath (Join-Path $backup "LlmIme.previous.dll") -PathType Leaf)) {
    throw "Previous DLL backup is missing"
  }
  if ($script:LlmImeProfileTip -notmatch '^0804:\{[0-9A-F-]{36}\}\{[0-9A-F-]{36}\}$') {
    throw "Profile TIP format is invalid"
  }

  $rollbackRoot = Join-Path ([IO.Path]::GetFullPath($WorkDir)) "rollback-dry-run"
  New-Item -ItemType Directory -Path (Join-Path $rollbackRoot ".backup") -Force | Out-Null
  @{ previousVersion = "0.6.0.0"; createdAtUtc = "2026-01-01T00:00:00Z" } |
    ConvertTo-Json | Set-Content -LiteralPath (Join-Path $rollbackRoot ".backup/manifest.json") -Encoding ASCII
  & (Join-Path $Scripts "rollback.ps1") -InstallDir $rollbackRoot
  & (Join-Path $Scripts "sign-ime.ps1") -DllPath $DllPath
  & (Join-Path $Scripts "pipe-security.ps1") -PipePath "\\.\pipe\llm_ime_isolated_dry_run"
  if (Test-Path -LiteralPath $rollbackRoot) { Remove-Item -LiteralPath $rollbackRoot -Recurse -Force }

  # M29: apps/packaging installers execute by default; -DryRun only prints the plan.
  $pkgDryRoot = Join-Path ([IO.Path]::GetFullPath($WorkDir)) "pkg-dry"
  $pkgDryInstall = Join-Path ([IO.Path]::GetFullPath($WorkDir)) "pkg-dry-install"
  New-Item -ItemType Directory -Path "$pkgDryRoot/frontend/scripts", "$pkgDryRoot/backend/model", `
    "$pkgDryRoot/backend/assets/dict" -Force | Out-Null
  Get-ChildItem -LiteralPath $Scripts -Filter "*.ps1" | ForEach-Object {
    Copy-Item -LiteralPath $_.FullName -Destination "$pkgDryRoot/frontend/scripts" -Force
  }
  foreach ($name in @("install.ps1", "uninstall.ps1", "start-backend-hidden.vbs")) {
    Copy-Item -LiteralPath (Join-Path $Packaging $name) -Destination $pkgDryRoot -Force
  }
  Copy-Item -LiteralPath $DllPath -Destination "$pkgDryRoot/frontend/LlmIme.dll" -Force
  Copy-Item -LiteralPath "$env:SystemRoot/System32/ping.exe" -Destination "$pkgDryRoot/backend/llm_ime_backend.exe" -Force
  "TestModel.gguf" | Set-Content -LiteralPath "$pkgDryRoot/backend/model-default.txt" -Encoding ASCII
  "dummy-model" | Set-Content -LiteralPath "$pkgDryRoot/backend/model/TestModel.gguf" -Encoding ASCII
  "dummy-dict" | Set-Content -LiteralPath "$pkgDryRoot/backend/assets/dict/ms_dict.tsv" -Encoding ASCII
  "dummy-checksum" | Set-Content -LiteralPath "$pkgDryRoot/checksums.txt" -Encoding ASCII
  $dryOut = & (Join-Path $pkgDryRoot "install.ps1") -DryRun -NonInteractive -SkipPrecompile -InstallDir $pkgDryInstall 6>&1
  if ($LASTEXITCODE -ne 0) { throw "install.ps1 -DryRun exit $LASTEXITCODE" }
  $dryText = ($dryOut | Out-String)
  if ($dryText -notmatch "Dry run only") { throw "install.ps1 -DryRun missing the dry-run line: $dryText" }
  if (Test-Path -LiteralPath $pkgDryInstall) { throw "install.ps1 -DryRun created $pkgDryInstall" }
  $dryOut2 = & (Join-Path $pkgDryRoot "uninstall.ps1") -DryRun -NonInteractive -InstallDir $pkgDryInstall 6>&1
  if ($LASTEXITCODE -ne 0) { throw "uninstall.ps1 -DryRun exit $LASTEXITCODE" }
  if ((($dryOut2 | Out-String)) -notmatch "Dry run only") { throw "uninstall.ps1 -DryRun missing the dry-run line" }
  if (Test-Path -LiteralPath $pkgDryInstall) { throw "uninstall.ps1 -DryRun created $pkgDryInstall" }

  # The extracted package carries frontend/LlmIme.dll but no install-state.json.
  # Running uninstall.ps1 from there must resolve the scope default, not delete the
  # extracted package itself. The registry view is isolated through the documented
  # $global:LlmImeUninstallRegistryPath seam so a real host HKCU/HKLM entry cannot
  # make this pass or fail depending on the machine. DryRun keeps it non-mutating.
  $previousLocal = $env:LOCALAPPDATA
  $previousUninstallReg = $global:LlmImeUninstallRegistryPath
  $uninstallRegRoot = "Registry::HKEY_CURRENT_USER\Software\llm-ime-install-scripts-$PID"
  try {
    $global:LlmImeUninstallRegistryPath = Join-Path $uninstallRegRoot "Uninstall\llm-ime"
    $env:LOCALAPPDATA = Join-Path ([IO.Path]::GetFullPath($WorkDir)) "uninstall-localappdata"
    $extractOut = & (Join-Path $pkgDryRoot "uninstall.ps1") -DryRun -NonInteractive 6>&1
    $extractText = ($extractOut | Out-String)
    $expectedDir = Join-Path $env:LOCALAPPDATA "Programs/llm-ime"
    if ($extractText -notmatch [regex]::Escape($expectedDir)) {
      throw "uninstall.ps1 from an extracted package must resolve the CurrentUser install dir: $extractText"
    }
    if ($extractText -match ("install dir: " + [regex]::Escape($pkgDryRoot))) {
      throw "uninstall.ps1 mistook the extracted package for the install dir: $extractText"
    }

    # Registry InstallLocation corroboration: a registered dir carrying
    # install-state.json wins over the scope default ...
    $registeredDir = Join-Path ([IO.Path]::GetFullPath($WorkDir)) "registered-install"
    New-Item -ItemType Directory -Path (Join-Path $registeredDir "frontend/scripts") -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $Scripts "installation.ps1") `
      -Destination (Join-Path $registeredDir "frontend/scripts/installation.ps1") -Force
    @{ version = 1; scope = "CurrentUser"; installDir = $registeredDir } | ConvertTo-Json |
      Set-Content -LiteralPath (Join-Path $registeredDir "install-state.json") -Encoding ASCII
    New-Item -Path $global:LlmImeUninstallRegistryPath -Force | Out-Null
    New-ItemProperty -Path $global:LlmImeUninstallRegistryPath -Name InstallLocation `
      -Value $registeredDir -PropertyType String -Force | Out-Null
    $registeredText = ((& (Join-Path $pkgDryRoot "uninstall.ps1") -DryRun -NonInteractive 6>&1) | Out-String)
    if ($registeredText -notmatch ("install dir: " + [regex]::Escape($registeredDir))) {
      throw "uninstall.ps1 must honour a corroborated registry InstallLocation: $registeredText"
    }
    # ... but an InstallLocation without install-state.json is not trusted.
    Remove-Item -LiteralPath (Join-Path $registeredDir "install-state.json") -Force
    $uncorroboratedText = ((& (Join-Path $pkgDryRoot "uninstall.ps1") -DryRun -NonInteractive 6>&1) | Out-String)
    if ($uncorroboratedText -match [regex]::Escape($registeredDir)) {
      throw "uninstall.ps1 must not trust an uncorroborated InstallLocation: $uncorroboratedText"
    }
    Remove-Item -LiteralPath $uninstallRegRoot -Recurse -Force

    # PSScriptRoot carrying install-state.json: the script's own directory is the install.
    $selfDir = Join-Path ([IO.Path]::GetFullPath($WorkDir)) "self-install"
    New-Item -ItemType Directory -Path (Join-Path $selfDir "frontend/scripts") -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $Packaging "uninstall.ps1") -Destination $selfDir -Force
    Copy-Item -LiteralPath (Join-Path $Scripts "installation.ps1") `
      -Destination (Join-Path $selfDir "frontend/scripts/installation.ps1") -Force
    @{ version = 1; scope = "CurrentUser"; installDir = $selfDir } | ConvertTo-Json |
      Set-Content -LiteralPath (Join-Path $selfDir "install-state.json") -Encoding ASCII
    $selfText = ((& (Join-Path $selfDir "uninstall.ps1") -DryRun -NonInteractive 6>&1) | Out-String)
    if ($selfText -notmatch ("install dir: " + [regex]::Escape($selfDir))) {
      throw "uninstall.ps1 must treat its own install-state.json directory as the install: $selfText"
    }
  } finally {
    $env:LOCALAPPDATA = $previousLocal
    $global:LlmImeUninstallRegistryPath = $previousUninstallReg
    if (Test-Path -LiteralPath $uninstallRegRoot) { Remove-Item -LiteralPath $uninstallRegRoot -Recurse -Force }
  }

  $env:LLM_IME_DATA_DIR = Join-Path ([IO.Path]::GetFullPath($WorkDir)) "data"
  Write-LlmImeBackendLaunchConfig $RepoRoot
  $launchPath = Get-LlmImeBackendLaunchConfigPath
  if (-not (Test-Path -LiteralPath $launchPath -PathType Leaf)) {
    throw "Backend launch config was not created"
  }
  $launchLines = @(Get-Content -LiteralPath $launchPath)
  if ($launchLines.Count -ne 5 -or $launchLines[2] -ne "# llm-ime-installer" -or
      $launchLines[4] -notmatch '^\\\\\.\\pipe\\llm_ime_s[0-9]+$') {
    throw "Backend launch config marker is missing"
  }
  Remove-LlmImeBackendLaunchConfig
  if (Test-Path -LiteralPath $launchPath) { throw "Owned backend launch config was not removed" }
  @("custom-script.vbs", "custom-working-dir") | Set-Content -LiteralPath $launchPath -Encoding UTF8
  Remove-LlmImeBackendLaunchConfig
  if (-not (Test-Path -LiteralPath $launchPath)) { throw "User-owned launch config was deleted" }
} finally {
  $env:LLM_IME_DATA_DIR = $PreviousDataDir
  if (Test-Path -LiteralPath $InstallDir) { Remove-Item -LiteralPath $InstallDir -Recurse -Force }
  $testDataDir = Join-Path ([IO.Path]::GetFullPath($WorkDir)) "data"
  if (Test-Path -LiteralPath $testDataDir) { Remove-Item -LiteralPath $testDataDir -Recurse -Force }
  $rollbackRoot = Join-Path ([IO.Path]::GetFullPath($WorkDir)) "rollback-dry-run"
  if (Test-Path -LiteralPath $rollbackRoot) { Remove-Item -LiteralPath $rollbackRoot -Recurse -Force }
  $pkgDryRoot = Join-Path ([IO.Path]::GetFullPath($WorkDir)) "pkg-dry"
  if (Test-Path -LiteralPath $pkgDryRoot) { Remove-Item -LiteralPath $pkgDryRoot -Recurse -Force }
}
Write-Host "LLM IME install-script syntax, dry-run, and isolated backup tests passed"
