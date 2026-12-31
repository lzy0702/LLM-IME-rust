# Register llm-ime backend to auto-start at logon (persistent background), and start it now.
# Uses HKCU Run key -> hidden VBS launcher (independent of any terminal).
$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path $PSScriptRoot -Parent
$vbs = Join-Path $RepoRoot "scripts\start-backend-hidden.vbs"
$cmd = "wscript.exe `"$vbs`""
Set-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "llm-ime-backend" -Value $cmd
Write-Output "registered HKCU Run: llm-ime-backend"
# start now if not running
$pipe = "\\.\pipe\llm_ime"
try {
	$c = New-Object System.IO.Pipes.NamedPipeClientStream(".", "llm_ime", [System.IO.Pipes.PipeDirection]::InOut)
	$c.Connect(500)
	$c.Close()
	Write-Output "backend already running"
} catch {
	Start-Process wscript.exe -ArgumentList "`"$vbs`""
	Write-Output "backend started"
}
