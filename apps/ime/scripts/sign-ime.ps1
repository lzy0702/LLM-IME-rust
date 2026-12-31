[CmdletBinding()]
param(
  [string]$DllPath = (Join-Path (Split-Path $PSScriptRoot -Parent) "build/Release/LlmIme.dll"),
  [string]$Thumbprint = "",
  [switch]$CreateTestCertificate,
  [switch]$Execute
)

$ErrorActionPreference = "Stop"
if (-not (Test-Path -LiteralPath $DllPath -PathType Leaf)) { throw "DLL not found: $DllPath" }
$DllPath = (Resolve-Path -LiteralPath $DllPath).Path
Write-Host "LLM IME signing plan for $DllPath"
Write-Host "  SHA-256 file digest + RFC3161 timestamp, then signtool verification."
Write-Host "  Test certificates are for an isolated test account/VM only; production CA signing is separate."
if (-not $Execute) {
  Write-Host "Dry run only. Use -Execute with -Thumbprint or -CreateTestCertificate."
  exit 0
}

if ($CreateTestCertificate) {
  $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject "CN=LLM IME Test" `
    -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddDays(30)
  $Thumbprint = $cert.Thumbprint
  $publicCert = Join-Path (Split-Path $PSScriptRoot -Parent) "build/llm-ime-test.cer"
  Export-Certificate -Cert $cert -FilePath $publicCert | Out-Null
  Write-Host "Created test-only certificate $($cert.Thumbprint); public cert: $publicCert"
}
if (-not $Thumbprint) { throw "Provide -Thumbprint or use -CreateTestCertificate" }
$certificate = Get-Item -LiteralPath "Cert:\CurrentUser\My\$Thumbprint"
if (-not $certificate.HasPrivateKey) { throw "The signing certificate has no private key" }
$signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" |
  Sort-Object FullName -Descending | Select-Object -First 1
if (-not $signtool) { throw "Windows SDK signtool.exe was not found" }
& $signtool.FullName sign /fd SHA256 /tr "http://timestamp.digicert.com" /td SHA256 /sha1 $Thumbprint $DllPath
if ($LASTEXITCODE -ne 0) { throw "signtool sign failed: $LASTEXITCODE" }
& $signtool.FullName verify /pa /all $DllPath
if ($LASTEXITCODE -ne 0) { throw "signtool verify failed: $LASTEXITCODE" }
Write-Host "Signed and verified: $DllPath"
