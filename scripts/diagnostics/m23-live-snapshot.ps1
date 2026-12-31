# M23 live snapshot for the backend-only cancel-fix deployment (backend-centric
# complement of snapshot-live-state.ps1, which stays frontend/IME-centric).
# Records, as JSON: PF package file states (backend exe + runtime DLLs +
# frontend DLL + launch envs + checksums.txt), per-session data (backend-launch.env,
# settings.json, user-words.json, runtime/server.json discovery, ov-cache,
# diagnostics logs), the live CPM5 model file, the running backend process
# (pid/path/start + ownership vs the PF exe path), the HKCU COM CLSID override
# and the session IME profile state. Timestamps are Beijing time (UTC+8).
# ASCII only: Windows PowerShell reads non-BOM UTF-8 as GBK.
[CmdletBinding()]
param(
    [string]$OutFile = '<verify-root>\gui-cancel\snapshot-live.json',
    [string]$PfRoot = 'C:\Program Files\llm-ime',
    [string]$SessionsDir = 'C:\Users\<user>\AppData\Local\llm-ime\sessions\1',
    [switch]$WithModelHash
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$RepoRoot = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
. (Join-Path $RepoRoot 'apps/ime/scripts/installation.ps1')

if (-not (Test-Path -LiteralPath $PfRoot)) { throw "PF root missing: $PfRoot" }

function Get-FileState([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $null }
    $item = Get-Item -LiteralPath $Path
    [pscustomobject]@{
        path   = $Path
        size   = $item.Length
        sha256 = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash
        mtime  = $item.LastWriteTime.ToString('yyyy-MM-dd HH:mm:ss')
    }
}

$backendDir = Join-Path $PfRoot 'backend'
$pfExe = Join-Path $backendDir 'llm_ime_backend.exe'
$runtimeDlls = @('llama.dll', 'ggml.dll', 'ggml-base.dll', 'ggml-cpu.dll',
                 'ggml-openvino.dll', 'OpenCL.dll')

$procs = @(Get-CimInstance Win32_Process -Filter "Name='llm_ime_backend.exe'" |
    ForEach-Object {
        [pscustomobject]@{
            pid       = [int]$_.ProcessId
            sessionId = [int]$_.SessionId
            startTime = ([DateTime]$_.CreationDate).ToString('yyyy-MM-dd HH:mm:ss')
            path      = $_.ExecutablePath
        }
    })

# Discovery (per-session runtime/server.json).
$discovery = $null
$discoveryPath = Join-Path $SessionsDir 'runtime/server.json'
if (Test-Path -LiteralPath $discoveryPath -PathType Leaf) {
    $discovery = Get-Content -LiteralPath $discoveryPath -Raw | ConvertFrom-Json
}

# Launch envs: PF root backend-launch.txt (lines: vbs, backendDir, comment,
# dataDir, pipe), PF backend-launch.env, per-session override.
$launchTxt = $null
$launchTxtPath = Join-Path $PfRoot 'backend-launch.txt'
if (Test-Path -LiteralPath $launchTxtPath) {
    $launchTxt = (Get-Content -LiteralPath $launchTxtPath -Raw) -split "`r`n"
}
$pipeName = if ($launchTxt -and $launchTxt.Count -gt 4) { $launchTxt[4] } else { $null }
$dataDirFromTxt = if ($launchTxt -and $launchTxt.Count -gt 3) { $launchTxt[3] } else { $null }

$sessionEnv = $null
$sessionEnvPath = Join-Path $SessionsDir 'backend-launch.env'
if (Test-Path -LiteralPath $sessionEnvPath) {
    $sessionEnv = Get-Content -LiteralPath $sessionEnvPath |
        Where-Object { $_ -match '=' } | ForEach-Object {
            $k, $v = $_ -split '=', 2; "$k=$v"
        }
}
$modelPath = ($sessionEnv | Where-Object { $_ -like 'LLM_IME_MODEL=*' }) -replace '^LLM_IME_MODEL=', ''

# CPM5 model file state (read-only; hashing optional - 688MB).
$modelState = Get-FileState $modelPath
if ($WithModelHash -and $modelState) {
    $modelState.sha256 = (Get-FileHash -LiteralPath $modelPath -Algorithm SHA256).Hash
}

# HKCU COM override + effective InprocServer32 + profile state.
$clsid = '{EDF887C0-5E00-44DE-842D-EEC05C523EFF}'
$hkcuOvr = Get-ItemProperty -LiteralPath "HKCU:\Software\Classes\CLSID\$clsid\InprocServer32" `
    -ErrorAction SilentlyContinue
$eff = (Get-ItemProperty -LiteralPath "Registry::HKEY_CLASSES_ROOT\CLSID\$clsid\InprocServer32" `
    -ErrorAction SilentlyContinue).'(default)'

$state = [ordered]@{
    capturedAt       = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss zzz')
    pfRoot           = $PfRoot
    sessionsDir      = $SessionsDir
    backendExe       = Get-FileState $pfExe
    runtimeDlls      = @{}
    frontendDll      = Get-FileState (Join-Path $PfRoot 'frontend/LlmIme.dll')
    pfChecksums      = Get-FileState (Join-Path $PfRoot 'checksums.txt')
    pfBackendEnv     = Get-FileState (Join-Path $backendDir 'backend-launch.env')
    launchTxt        = $launchTxt
    dataDirFromTxt   = $dataDirFromTxt
    pipeName         = $pipeName
    backendProcs     = $procs
    backendOwnership = @($procs | Where-Object { $_.path -eq $pfExe }).Count -gt 0
    discovery        = $discovery
    sessionEnv       = $sessionEnv
    model            = $modelState
    settingsJson     = if (Test-Path -LiteralPath (Join-Path $SessionsDir 'settings.json')) { Get-Content -LiteralPath (Join-Path $SessionsDir 'settings.json') -Raw } else { $null }
    settingsState    = Get-FileState (Join-Path $SessionsDir 'settings.json')
    userWordsState   = Get-FileState (Join-Path $SessionsDir 'user-words.json')
    ovCacheDir       = (Test-Path -LiteralPath (Join-Path $SessionsDir 'ov-cache'))
    frontendLog      = Get-FileState (Join-Path $SessionsDir 'diagnostics/frontend.log')
    comOverride      = [ordered]@{
        hkcuExists  = [bool]$hkcuOvr
        hkcuValue   = if ($hkcuOvr) { $hkcuOvr.'(default)' } else { $null }
        effective   = $eff
        profileTip  = $script:LlmImeProfileTip
        comRegistry = $script:LlmImeComRegistryPath
        profileEnabled = (Test-LlmImeProfileEnabled)
    }
}
foreach ($dll in $runtimeDlls) {
    $state.runtimeDlls[$dll] = Get-FileState (Join-Path $backendDir $dll)
}

$json = $state | ConvertTo-Json -Depth 8
if ($OutFile) {
    $dir = Split-Path -Parent $OutFile
    if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    [IO.File]::WriteAllText($OutFile, $json, [Text.UTF8Encoding]::new($false))
    Write-Output ("[{0}] m23-snapshot -> {1}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $OutFile)
}
Write-Output $json
# Explicit exit: callers (deploy) gate on $LASTEXITCODE, which is $null in a
# fresh -File process when no native command has run yet.
exit 0