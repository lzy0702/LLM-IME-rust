# Point the LLM IME COM CLSID at a diagnostic DLL without elevation:
# HKCU\Software\Classes\CLSID overrides the HKLM registration in the merged
# HKCR view, so newly activated hosts load -DllPath while the Program Files
# install stays untouched.
#   -Mode Set   mirrors every HKLM InprocServer32 value and overrides the
#               default server path with -DllPath (CLSID-level description
#               mirrored too).
#   -Mode Clear removes the per-user override so HKLM (Program Files install)
#               wins again.
[CmdletBinding()]
param(
  [ValidateSet('Set', 'Clear')]
  [string]$Mode = 'Set',
  [string]$DllPath = '',
  [string]$Clsid = '{EDF887C0-5E00-44DE-842D-EEC05C523EFF}'
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$hklmClsid = "Registry::HKEY_CLASSES_ROOT\CLSID\$Clsid"
$hklmKey = "$hklmClsid\InprocServer32"
$hkcuClsid = "HKCU:\Software\Classes\CLSID\$Clsid"
$hkcuKey = "$hkcuClsid\InprocServer32"

if ($Mode -eq 'Clear') {
  if (Test-Path -LiteralPath $hkcuClsid) {
    Remove-Item -LiteralPath $hkcuClsid -Recurse -Force
  }
} else {
  if (-not $DllPath) { throw '-DllPath is required for Set' }
  if (-not (Test-Path -LiteralPath $DllPath -PathType Leaf)) { throw "dll missing: $DllPath" }
  $src = Get-Item -LiteralPath $hklmKey
  if (-not (Test-Path -LiteralPath $hkcuClsid)) { New-Item -Path $hkcuClsid -Force | Out-Null }
  if (-not (Test-Path -LiteralPath $hkcuKey)) { New-Item -Path $hkcuKey -Force | Out-Null }
  foreach ($name in $src.Property) {
    Set-ItemProperty -LiteralPath $hkcuKey -Name $name -Value (Get-ItemProperty -LiteralPath $hklmKey).$name
  }
  Set-ItemProperty -LiteralPath $hkcuKey -Name '(default)' -Value $DllPath
  $clsDesc = (Get-ItemProperty -LiteralPath $hklmClsid).'(default)'
  if ($clsDesc) { Set-ItemProperty -LiteralPath $hkcuClsid -Name '(default)' -Value $clsDesc }
}

$effective = (Get-ItemProperty -LiteralPath "$hklmClsid\InprocServer32").'(default)'
Write-Output ("[{0}] mode={1} effective_inprocserver32={2}" -f
  (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $Mode, $effective)