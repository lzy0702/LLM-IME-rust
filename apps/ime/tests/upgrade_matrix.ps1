[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)][string]$DllPath,
  [Parameter(Mandatory = $true)][string]$WorkDir
)

$ErrorActionPreference = "Stop"
$Scripts = Join-Path (Split-Path $PSScriptRoot -Parent) "scripts"
. (Join-Path $Scripts "installation.ps1")
$Root = [IO.Path]::GetFullPath($WorkDir)
$InstallDir = Join-Path $Root "installed"
$DataDir = Join-Path $Root "data"
$global:LlmImeComRegistryPath = "Registry::HKEY_CURRENT_USER\Software\llm-ime-matrix-$PID\CLSID\{EDF887C0-5E00-44DE-842D-EEC05C523EFF}"
$global:LlmImeProfileEnabled = $false

function global:Assert-LlmImeAdministrator([string]$Operation) {}
function global:Set-LlmImeProfileEnabled([bool]$Enabled) {
  $global:LlmImeProfileEnabled = $Enabled
  return $true
}
function global:Test-LlmImeProfileEnabled {
  return [bool]$global:LlmImeProfileEnabled
}
function global:Invoke-LlmImeComRegistration([string]$Dll, [bool]$Register) {
  if ($Register) {
    $server = Join-Path $global:LlmImeComRegistryPath "InprocServer32"
    New-Item -Path $server -Force | Out-Null
    New-ItemProperty -Path $global:LlmImeComRegistryPath -Name "(default)" `
      -Value "LLM IME Text Service" -PropertyType String -Force | Out-Null
    New-ItemProperty -Path $server -Name "(default)" -Value $Dll -PropertyType String -Force | Out-Null
    New-ItemProperty -Path $server -Name "ThreadingModel" -Value "Apartment" -PropertyType String -Force | Out-Null
  } elseif (Test-Path -LiteralPath $global:LlmImeComRegistryPath) {
    Remove-Item -LiteralPath $global:LlmImeComRegistryPath -Recurse -Force
  }
}

function Get-Hash([string]$Path) {
  return Get-LlmImeFileHash $Path
}
function Install-Version([string]$Path) {
  & (Join-Path $Scripts "register.ps1") -DllPath $Path -InstallDir $InstallDir -Execute
}
function Assert-UserData([string]$SettingsHash, [string]$WordsHash) {
  if ((Get-Hash (Join-Path $DataDir "settings.json")) -ne $SettingsHash) {
    throw "Settings changed during upgrade/rollback"
  }
  if ((Get-Hash (Join-Path $DataDir "user-words.json")) -ne $WordsHash) {
    throw "User word data changed during upgrade/rollback"
  }
}

$previousDataDir = $env:LLM_IME_DATA_DIR
try {
  if (Test-Path -LiteralPath $Root) { Remove-Item -LiteralPath $Root -Recurse -Force }
  New-Item -ItemType Directory -Path $Root, $DataDir -Force | Out-Null
  $oldDll = Join-Path $Root "LlmIme-old.dll"
  $newDll = Join-Path $Root "LlmIme-new.dll"
  Copy-Item -LiteralPath $DllPath -Destination $oldDll
  Copy-Item -LiteralPath $DllPath -Destination $newDll
  [IO.File]::AppendAllText($newDll, "M8-upgrade")
  $oldHash = Get-Hash $oldDll
  $newHash = Get-Hash $newDll

  $settings = Join-Path $DataDir "settings.json"
  $words = Join-Path $DataDir "user-words.json"
  '{"pageSize":7,"punctStyle":"auto","custom":true}' | Set-Content -LiteralPath $settings -Encoding UTF8
  '{"words":[{"word":"用户词","count":42}]}' | Set-Content -LiteralPath $words -Encoding UTF8
  $settingsHash = Get-Hash $settings
  $wordsHash = Get-Hash $words
  $env:LLM_IME_DATA_DIR = $DataDir

  Install-Version $oldDll
  $target = Join-Path $InstallDir "LlmIme.dll"
  if ((Get-Hash $target) -ne $oldHash -or -not $global:LlmImeProfileEnabled -or
      -not (Test-Path -LiteralPath $global:LlmImeComRegistryPath)) {
    throw "Fresh install failed"
  }
  Assert-UserData $settingsHash $wordsHash

  Install-Version $newDll
  if ((Get-Hash $target) -ne $newHash) { throw "Upgrade did not install the new DLL" }
  $previous = Join-Path $InstallDir ".backup/LlmIme.previous.dll"
  if ((Get-Hash $previous) -ne $oldHash) { throw "Upgrade did not back up the old DLL" }
  Assert-UserData $settingsHash $wordsHash

  & (Join-Path $Scripts "rollback.ps1") -InstallDir $InstallDir -Execute
  if ((Get-Hash $target) -ne $oldHash) { throw "Rollback did not restore the old DLL" }
  Assert-UserData $settingsHash $wordsHash

  Install-Version $newDll
  if ((Get-Hash $target) -ne $newHash) { throw "Reinstall after rollback failed" }
  Assert-UserData $settingsHash $wordsHash

  & (Join-Path $Scripts "unregister.ps1") -InstallDir $InstallDir -Execute
  if ((Test-Path -LiteralPath $target) -or (Test-Path -LiteralPath $global:LlmImeComRegistryPath) -or
      $global:LlmImeProfileEnabled) {
    throw "Uninstall left DLL/COM/profile residue"
  }
  if (Test-Path -LiteralPath (Get-LlmImeBackendLaunchConfigPath)) {
    throw "Installer-owned backend config remains after uninstall"
  }
  Assert-UserData $settingsHash $wordsHash
  & (Join-Path $Scripts "unregister.ps1") -InstallDir $InstallDir -Execute
  Write-Host "LLM IME isolated fresh/upgrade/rollback/reinstall/uninstall matrix passed"
} finally {
  $env:LLM_IME_DATA_DIR = $previousDataDir
  $registryRoot = "Registry::HKEY_CURRENT_USER\Software\llm-ime-matrix-$PID"
  if (Test-Path -LiteralPath $registryRoot) { Remove-Item -LiteralPath $registryRoot -Recurse -Force }
  if (Test-Path -LiteralPath $Root) { Remove-Item -LiteralPath $Root -Recurse -Force }
}
