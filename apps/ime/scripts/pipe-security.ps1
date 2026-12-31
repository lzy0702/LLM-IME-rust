[CmdletBinding()]
param(
  [string]$PipePath = "",
  [ValidateSet("Get", "Grant", "Restore")]
  [string]$Action = "Get",
  [string]$BackupFile = "",
  [switch]$Execute
)

$ErrorActionPreference = "Stop"
$sessionId = (Get-Process -Id $PID).SessionId
if (-not $PipePath) { $PipePath = "\\.\pipe\llm_ime_s$sessionId" }
if (-not $BackupFile) { $BackupFile = Join-Path $env:LOCALAPPDATA "llm-ime/sessions/$sessionId/runtime/pipe-security-backup.sddl" }
Write-Host "LLM IME pipe ACL plan: $Action on $PipePath"
Write-Host "  Low-integrity SDDL: D:(A;;GA;;;WD)S:(ML;;NW;;;LW)"
Write-Host "  Existing SDDL is saved before Grant; Restore uses that backup. Backend recreation resets ACL."
if (-not $Execute) {
  Write-Host "Dry run only. Re-run with -Execute after the backend has created the isolated pipe."
  exit 0
}

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class LlmImePipeAcl {
  [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  public static extern IntPtr CreateFileW(string name, uint access, uint share, IntPtr security,
    uint disposition, uint flags, IntPtr template);
  [DllImport("kernel32.dll", SetLastError=true)]
  public static extern bool CloseHandle(IntPtr handle);
  [DllImport("advapi32.dll", SetLastError=true)]
  public static extern uint GetSecurityInfo(IntPtr handle, uint type, uint info,
    IntPtr owner, IntPtr group, IntPtr dacl, IntPtr sacl, out IntPtr descriptor);
  [DllImport("advapi32.dll", SetLastError=true)]
  public static extern uint SetSecurityInfo(IntPtr handle, uint type, uint info,
    IntPtr owner, IntPtr group, IntPtr dacl, IntPtr sacl);
  [DllImport("advapi32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  public static extern bool ConvertSecurityDescriptorToStringSecurityDescriptorW(
    IntPtr descriptor, uint revision, uint info, out IntPtr text, IntPtr size);
  [DllImport("advapi32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  public static extern bool ConvertStringSecurityDescriptorToSecurityDescriptorW(
    string text, uint revision, out IntPtr descriptor, out uint size);
  [DllImport("advapi32.dll", SetLastError=true)]
  public static extern bool GetSecurityDescriptorDacl(IntPtr descriptor, out bool present,
    out IntPtr dacl, out bool defaulted);
  [DllImport("advapi32.dll", SetLastError=true)]
  public static extern bool GetSecurityDescriptorSacl(IntPtr descriptor, out bool present,
    out IntPtr sacl, out bool defaulted);
  [DllImport("kernel32.dll", SetLastError=true)]
  public static extern IntPtr LocalFree(IntPtr memory);
}
"@
$pipe = [LlmImePipeAcl]::CreateFileW($PipePath, 0x000e0080, 0, [IntPtr]::Zero, 3, 0, [IntPtr]::Zero)
if ($pipe -eq [IntPtr]::Zero -or $pipe -eq [IntPtr]::new(-1)) {
  throw "Could not open pipe for ACL inspection: $PipePath ($LASTEXITCODE)"
}
try {
  $descriptor = [IntPtr]::Zero
  $status = [LlmImePipeAcl]::GetSecurityInfo($pipe, 6, 0x00000004, [IntPtr]::Zero,
    [IntPtr]::Zero, [IntPtr]::Zero, [IntPtr]::Zero, [ref]$descriptor)
  if ($status -ne 0) { throw "GetSecurityInfo failed: $status" }
  $text = [IntPtr]::Zero
  if (-not [LlmImePipeAcl]::ConvertSecurityDescriptorToStringSecurityDescriptorW(
      $descriptor, 1, 0x00000004, [ref]$text, [IntPtr]::Zero)) {
    throw "SDDL conversion failed: $LASTEXITCODE"
  }
  $current = [Runtime.InteropServices.Marshal]::PtrToStringUni($text)
  [void][LlmImePipeAcl]::LocalFree($text)
  [void][LlmImePipeAcl]::LocalFree($descriptor)
  if ($Action -eq "Get") {
    Write-Host $current
    exit 0
  }
  if ($Action -eq "Grant") {
    $directory = Split-Path $BackupFile -Parent
    New-Item -ItemType Directory -Path $directory -Force | Out-Null
    $current | Set-Content -LiteralPath $BackupFile -Encoding UTF8
    $newSddl = "D:(A;;GA;;;WD)S:(ML;;NW;;;LW)"
  } else {
    if (-not (Test-Path -LiteralPath $BackupFile -PathType Leaf)) {
      throw "ACL backup not found: $BackupFile"
    }
    $newSddl = (Get-Content -LiteralPath $BackupFile -Raw).Trim()
  }
  $newDescriptor = [IntPtr]::Zero
  $size = [uint32]0
  if (-not [LlmImePipeAcl]::ConvertStringSecurityDescriptorToSecurityDescriptorW(
      $newSddl, 1, [ref]$newDescriptor, [ref]$size)) {
    throw "SDDL parsing failed: $LASTEXITCODE"
  }
  $present = $false
  $defaulted = $false
  $dacl = [IntPtr]::Zero
  $sacl = [IntPtr]::Zero
  [void][LlmImePipeAcl]::GetSecurityDescriptorDacl($newDescriptor, [ref]$present, [ref]$dacl, [ref]$defaulted)
  [void][LlmImePipeAcl]::GetSecurityDescriptorSacl($newDescriptor, [ref]$present, [ref]$sacl, [ref]$defaulted)
  $status = [LlmImePipeAcl]::SetSecurityInfo($pipe, 6, 0x0000001c, [IntPtr]::Zero,
    [IntPtr]::Zero, $dacl, $sacl)
  [void][LlmImePipeAcl]::LocalFree($newDescriptor)
  if ($status -ne 0) { throw "SetSecurityInfo failed: $status" }
  Write-Host "Applied $Action ACL to $PipePath"
} finally {
  [void][LlmImePipeAcl]::CloseHandle($pipe)
}
