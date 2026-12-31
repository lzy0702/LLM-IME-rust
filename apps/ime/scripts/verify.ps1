[CmdletBinding()]
param(
  [string]$InstallDir = (Join-Path $env:ProgramFiles "llm-ime")
)

$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "installation.ps1")
$Target = Join-Path ([IO.Path]::GetFullPath($InstallDir)) "LlmIme.dll"
$failures = @()

if (Test-Path -LiteralPath $Target -PathType Leaf) {
  Write-Host "OK installed DLL: $Target"
} else {
  $failures += "Missing installed DLL: $Target"
}

$serverPath = Join-Path $script:LlmImeComRegistryPath "InprocServer32"
if (Test-Path -LiteralPath $serverPath -PathType Container) {
  $server = Get-ItemProperty -LiteralPath $serverPath
  if ($server."(default)" -eq $Target -and $server.ThreadingModel -eq "Apartment") {
    Write-Host "OK COM InprocServer32 and Apartment threading"
  } else {
    $failures += "COM registration points to another DLL or has the wrong threading model"
  }
} else {
  $failures += "Missing COM InprocServer32: $serverPath"
}

if (Test-LlmImeProfileEnabled) {
  Write-Host "OK current-user zh-CN keyboard profile: $script:LlmImeProfileTip"
} else {
  $failures += "The current-user keyboard profile is not enabled"
}

if ($failures.Count -eq 0) {
  Write-Host "Registration checks passed. Windows Settings visibility and typing still require an interactive desktop check."
  exit 0
}
$failures | ForEach-Object { Write-Error $_ }
exit 1
