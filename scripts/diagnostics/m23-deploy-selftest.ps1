# M23 deploy/rollback/health offline failure-injection selftest (r1 + r2).
# Everything runs in a unique temp tree (no live PF write, no UAC, no real
# backend restart): fake PF roots / sessions / state dirs + real built exes.
# Strict negative controls: every negative case asserts the exit code AND the
# no-mutation effects (backup/state/live-exe hashes). Coverage:
#   D1 missing manifest            D2 wrong source hash        D3 missing source exe
#   D4 missing live exe            D5 foreign process          D6 wrong existing backup
#   P1 deploy success (-NoRestart, custom PfRoot/SessionsDir/StateDir,
#      snapshot child receives the custom paths)
#   D7 blind redeploy refused      D8 -Redeploy (state archived, backup versioned,
#      original backup preserved)
#   RootB: deploy interruption (empty vbs + 5s freshness) -> backup+minimal
#      state retained (phase=backed-up), live==deployed; external-update
#      rollback refused -> -Force restores; rollback-state archived on
#      second rollback
#   RootC: PID reuse (discovery pid = selftest pwsh) -> deploy+health refuse
#   RootD: SessionsDir resolved from backend-launch.txt[3] (custom path)
#   RootE: two same-session instances -> health uniqueness refuses
#   RootA: real fake backend -> health success; user-words evolution tolerated
#      (valid JSON) and corrupt JSON refused
#   r2 P1-1: F1 non-test backend (unregistered, outside the selftest tree)
#      refused by deploy ownership AND preserved through the finally cleanup
#      (negative control: selftest exit does not touch it)
#   r2 P1-2: RootG atomic deploy-state injections - I1 minimal-state tmp write
#      failure (old state byte-identical, no archive window, rollback usable);
#      I2 full-state tmp write failure (minimal backed-up retained, old state
#      archived, rollback usable); I3 rollback-state tmp write failure (old
#      record intact, restore done)
#   r3 P1-2: I4 canonical File.Replace failure (locked canonical -> swap
#      skipped, canonical byte-identical + valid, no orphan tmp, rollback
#      usable); I5 rollback-state File.Replace failure (same semantics)
#   r3 P1-1: N1 in-tree foreign (unregistered, under this tree) preserved;
#      N2 registered fake with deliberately wrong CreationDate preserved
#      (identity re-verify); N3 concurrent-round backend (other-round tree,
#      unregistered) preserved - the machine-wide path-pattern fallback is
#      gone (registry-only cleanup + report-only unregistered pass)
#   P0 parser check over all m23 scripts.
# Process boundary (r3 P1-1): cleanup stops ONLY registered test processes
# (Start-FakeBackend registry, CIM-sourced CreationDate) whose
# pid+Name+ExecutablePath+CreationDate re-verify; unregistered/identity-
# mismatch/other-round backends are preserved and reported. A start-of-run
# guard refuses to run (exit 2) when ANY machine-wide backend is already
# present (no registry ownership yet; no path-pattern leniency).
# Exit 0 = all cases behaved as specified. Beijing time. ASCII only.
[CmdletBinding()]
param(
    [string]$Root = ''
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$RepoRoot = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$CommonDir = (& git -C $RepoRoot rev-parse --git-common-dir).Trim()
if (-not [IO.Path]::IsPathRooted($CommonDir)) { $CommonDir = Join-Path $RepoRoot $CommonDir }
$MainRoot = Split-Path $CommonDir -Parent
if (-not $Root) { $Root = Join-Path $env:TEMP ("m23-selftest-" + (Get-Date -Format 'yyyyMMdd-HHmmss')) }
New-Item -ItemType Directory -Force -Path $Root | Out-Null

$BuildDir23 = Join-Path $RepoRoot 'apps/backend-cpp/build-m21'
$BuildDir21 = Join-Path $MainRoot '.tower/worktrees/wt-21/apps/backend-cpp/build-m21'
$Manifest23 = Join-Path $RepoRoot '.local/m23/asset-manifest.json'
$Model = Join-Path $MainRoot 'model-prep/MiniCPM5-1B/gguf/MiniCPM5-1B-Q4_K_M.gguf'
$PfAssets = 'C:/Program Files/llm-ime/backend/assets'
$PfFrontendDll = 'C:/Program Files/llm-ime/frontend/LlmIme.dll'
$PfVbs = 'C:/Program Files/llm-ime/start-backend-hidden.vbs'
$OrigExe = Join-Path $BuildDir21 'llm_ime_backend.exe'
$DeployExe = Join-Path $BuildDir23 'llm_ime_backend.exe'
$RuntimeDlls = @('llama.dll', 'ggml.dll', 'ggml-base.dll', 'ggml-cpu.dll', 'ggml-openvino.dll', 'OpenCL.dll')

foreach ($p in @($Manifest23, $Model, $OrigExe, $DeployExe, $PfFrontendDll, $PfVbs, $PfAssets)) {
    if (-not (Test-Path -LiteralPath $p)) { throw "selftest prerequisite missing: $p" }
}
$OrigSha = (Get-FileHash -LiteralPath $OrigExe -Algorithm SHA256).Hash
$DeploySha = (Get-FileHash -LiteralPath $DeployExe -Algorithm SHA256).Hash
$env:PATH = "$BuildDir23;" + $env:PATH

function Get-Stamp { Get-Date -Format 'yyyy-MM-dd HH:mm:ss' }
function Log([string]$msg) { Write-Output ("[{0}] m23-selftest: {1}" -f (Get-Stamp), $msg) }
$script:casePass = 0; $script:caseFail = 0
function Case([string]$name, [scriptblock]$body) {
    try {
        & $body
        $script:casePass++
        Write-Output ("[{0}] CASE PASS {1}" -f (Get-Stamp), $name)
    } catch {
        $script:caseFail++
        Write-Output ("[{0}] CASE FAIL {1}: {2}" -f (Get-Stamp), $name, $_.Exception.Message)
    }
}
function Must([string]$name, [bool]$cond, [string]$detail = '') {
    if (-not $cond) { throw ("$name $detail") }
}
function Run-Cli([string]$Script, [hashtable]$CliArgs) {
    $code = 0
    try {
        & $Script @CliArgs *> $null
        $code = $LASTEXITCODE
    } catch { $code = -9 }
    return $code
}
function New-FakeTree([string]$TreeRoot, [string]$OriginalExe) {
    $pf = Join-Path $TreeRoot 'pf'
    $be = Join-Path $pf 'backend'
    $se = Join-Path $TreeRoot 'sessions'
    foreach ($d in @($be, (Join-Path $pf 'frontend'), (Join-Path $pf 'model'), (Join-Path $pf 'web'),
                     $se, (Join-Path $se 'runtime'), (Join-Path $se 'ov-cache'), (Join-Path $se 'diagnostics'))) {
        New-Item -ItemType Directory -Force -Path $d | Out-Null
    }
    Copy-Item -LiteralPath $OriginalExe -Destination (Join-Path $be 'llm_ime_backend.exe') -Force
    foreach ($dll in $RuntimeDlls) { Copy-Item -LiteralPath (Join-Path $BuildDir23 $dll) -Destination (Join-Path $be $dll) -Force }
    Copy-Item -LiteralPath $PfFrontendDll -Destination (Join-Path $pf 'frontend\LlmIme.dll') -Force
    Copy-Item -LiteralPath $PfVbs -Destination (Join-Path $pf 'start-backend-hidden.vbs') -Force
    Set-Content -LiteralPath (Join-Path $pf 'checksums.txt') -Value 'selftest' -Encoding ASCII
    Set-Content -LiteralPath (Join-Path $be 'backend-launch.env') -Value "LLM_IME_DEVICE=cpu`r`nPORT=40001" -Encoding ASCII
    $txt = @(
        (Join-Path $pf 'start-backend-hidden.vbs'),
        (Join-Path $pf 'backend'),
        '# m23-selftest',
        $se,
        '\\.\pipe\llm_ime_selftest'
    )
    [IO.File]::WriteAllText((Join-Path $pf 'backend-launch.txt'), ($txt -join "`r`n") + "`r`n")
    Set-Content -LiteralPath (Join-Path $se 'backend-launch.env') `
        -Value "LLM_IME_DEVICE=cpu`r`nLLM_IME_PROMPT_DEDUP=1`r`nLLM_IME_MODEL=$Model" -Encoding ASCII
    Set-Content -LiteralPath (Join-Path $se 'settings.json') -Value '{"fontSize":22}' -Encoding ASCII
    Set-Content -LiteralPath (Join-Path $se 'user-words.json') -Value '[]' -Encoding ASCII
    Set-Content -LiteralPath (Join-Path $se 'diagnostics\frontend.log') -Value 'selftest' -Encoding ASCII
    return @{ pf = $pf; sessions = $se; state = (Join-Path $TreeRoot 'state'); be = $be }
}
# r2 P1-1: registry of test-spawned backends (pid + exe path + CreationDate at
# registration). Cleanup re-verifies identity before stopping; foreign (not
# registered, outside the selftest tree pattern) is preserved, never stopped.
$script:fakes = @()
$script:foPid = 0
function Start-FakeBackend([string]$ExeDir, [string]$DataDir, [int]$Port, [string]$Pipe, [switch]$Register = $true) {
    $env:LLM_IME_MODEL = $Model
    $env:LLM_IME_ASSETS = $PfAssets
    $env:LLM_IME_DATA_DIR = $DataDir
    $env:LLM_IME_PIPE = "\\.\pipe\$Pipe"
    $env:PORT = "$Port"
    $env:LLM_IME_DEVICE = 'cpu'
    $exePath = Join-Path $ExeDir 'llm_ime_backend.exe'
    $p = Start-Process -FilePath $exePath -WorkingDirectory $ExeDir -PassThru
    if ($Register) {
        # Register CreationDate from CIM (same source as the cleanup re-check;
        # Get-Process vs CIM ticks can differ and would fail the identity match).
        $cimReg = Get-CimInstance Win32_Process -Filter "ProcessId=$($p.Id)" -ErrorAction SilentlyContinue
        $script:fakes += @{ pid = $p.Id; exePath = $exePath;
                            creation = if ($cimReg) { [DateTime]$cimReg.CreationDate } else { $null } }
    }
    return $p
}
function Stop-RegisteredFakes([string]$Reason) {
    foreach ($rec in $script:fakes) {
        $cim = Get-CimInstance Win32_Process -Filter "ProcessId=$($rec.pid)" -ErrorAction SilentlyContinue
        if (-not $cim) { continue }
        $same = ($cim.Name -eq 'llm_ime_backend.exe') -and
                ($cim.ExecutablePath -eq $rec.exePath) -and
                ($rec.creation -and ([DateTime]$cim.CreationDate) -eq ([DateTime]$rec.creation))
        if ($same) {
            Stop-Process -Id $rec.pid -Force -ErrorAction SilentlyContinue
            Log ("cleanup($Reason): stopped identity-verified pid=$($rec.pid)")
        } else {
            Log ("cleanup($Reason): identity mismatch preserved pid=$($rec.pid)")
        }
    }
    # R3 P1-1: NO machine-wide path-pattern fallback - registry-only cleanup.
    # Backends outside this run's registry (unregistered, prior/parallel runs)
    # are reported as preserved, never stopped.
    $regPids = @($script:fakes | ForEach-Object { [int]$_.pid })
    Get-CimInstance Win32_Process -Filter "Name='llm_ime_backend.exe'" -ErrorAction SilentlyContinue |
        ForEach-Object {
            if ($regPids -notcontains [int]$_.ProcessId) {
                Log ("cleanup($Reason): UNREGISTERED backend preserved pid=$([int]$_.ProcessId) path=$($_.ExecutablePath)")
            }
        }
    Start-Sleep -Milliseconds 400
}
function Wait-Discovery([string]$SessionsDir, [DateTime]$T0, [int]$TimeoutSec) {
    $path = Join-Path $SessionsDir 'runtime\server.json'
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        if ((Test-Path -LiteralPath $path) -and ([IO.File]::GetLastWriteTime($path) -gt $T0)) {
            return (Get-Content -LiteralPath $path -Raw | ConvertFrom-Json)
        }
        Start-Sleep -Milliseconds 500
    }
    return $null
}
function Get-Sha([string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash }
function Norm([string]$Path) { ($Path -replace '\\', '/').TrimEnd('/').ToLower() }

$Deploy = Join-Path $PSScriptRoot 'm23-live-deploy.ps1'
$Rollback = Join-Path $PSScriptRoot 'm23-live-rollback.ps1'
$Health = Join-Path $PSScriptRoot 'm23-live-health.ps1'

Log "root: $Root"
Log "orig sha (wt-21 exe): $OrigSha"
Log "deploy sha (wt-23 exe, manifest): $DeploySha"

# R3 P1-1 start-of-run guard (strict): ANY machine-wide backend present now
# lacks this run's registry ownership -> refuse to run (exit 2), preserve it.
# No path-pattern leniency (the r2 pattern fallback is gone for good).
$preExisting = @(Get-CimInstance Win32_Process -Filter "Name='llm_ime_backend.exe'" -ErrorAction SilentlyContinue)
if ($preExisting.Count -gt 0) {
    Log ("refuse to run: pre-existing backend(s) without registry ownership: " +
        (($preExisting | ForEach-Object { "$($_.ProcessId)=$($_.ExecutablePath)" }) -join ';'))
    exit 2
}

try {
    # ---------------- RootA: negative gauntlet + success + redeploy ----------------
    $A = New-FakeTree (Join-Path $Root 'A') $OrigExe
    $AState = $A.state
    function ADeployArgs {
        @{ PfRoot = $A.pf; SessionsDir = $A.sessions; StateDir = $AState;
           SrcExeDir = $BuildDir23; Manifest = $Manifest23; NoRestart = $true }
    }

    Case 'D1 missing manifest' {
        $h = ADeployArgs; $h.Manifest = (Join-Path $AState 'nope.json')
        Must 'exit 1' ((Run-Cli $Deploy $h) -eq 1) "code=$(Run-Cli $Deploy $h)"
        Must 'no backup' (-not (Test-Path (Join-Path $AState 'llm_ime_backend.exe.pre-m23')))
        Must 'no state' (-not (Test-Path (Join-Path $AState 'deploy-state.json')))
        Must 'live unchanged' ((Get-Sha (Join-Path $A.be 'llm_ime_backend.exe')) -eq $OrigSha)
    }
    New-Item -ItemType Directory -Force -Path $AState | Out-Null
    $badManifest = Join-Path $AState 'bad-manifest.json'
    $man = Get-Content -LiteralPath $Manifest23 -Raw | ConvertFrom-Json
    $man.backendExe.sha256 = ('F' * 64)
    [IO.File]::WriteAllText($badManifest, ($man | ConvertTo-Json -Depth 6))
    Case 'D2 wrong source hash' {
        $h = ADeployArgs; $h.Manifest = $badManifest
        Must 'exit 1' ((Run-Cli $Deploy $h) -eq 1)
        Must 'no backup' (-not (Test-Path (Join-Path $AState 'llm_ime_backend.exe.pre-m23')))
        Must 'live unchanged' ((Get-Sha (Join-Path $A.be 'llm_ime_backend.exe')) -eq $OrigSha)
    }
    Case 'D3 missing source exe' {
        $emptySrc = Join-Path $AState 'empty-src'
        New-Item -ItemType Directory -Force -Path $emptySrc | Out-Null
        $h = ADeployArgs; $h.SrcExeDir = $emptySrc
        Must 'exit 1' ((Run-Cli $Deploy $h) -eq 1)
        Must 'live unchanged' ((Get-Sha (Join-Path $A.be 'llm_ime_backend.exe')) -eq $OrigSha)
    }
    Case 'D4 missing live exe' {
        Rename-Item -LiteralPath (Join-Path $A.be 'llm_ime_backend.exe') -NewName 'llm_ime_backend.exe.hold'
        try { Must 'exit 1' ((Run-Cli $Deploy (ADeployArgs)) -eq 1) }
        finally { Rename-Item -LiteralPath (Join-Path $A.be 'llm_ime_backend.exe.hold') -NewName 'llm_ime_backend.exe' }
        Must 'live unchanged' ((Get-Sha (Join-Path $A.be 'llm_ime_backend.exe')) -eq $OrigSha)
    }
    Case 'D5 foreign process refused (not stopped)' {
        $foreignDir = Join-Path $Root 'A-foreign'
        New-Item -ItemType Directory -Force -Path $foreignDir | Out-Null
        Copy-Item -LiteralPath $OrigExe -Destination (Join-Path $foreignDir 'llm_ime_backend.exe') -Force
        $fp = Start-FakeBackend $foreignDir $A.sessions 40131 'llm_ime_selftest_foreign'
        Start-Sleep -Seconds 1
        Must 'exit 1' ((Run-Cli $Deploy (ADeployArgs)) -eq 1)
        Must 'no backup' (-not (Test-Path (Join-Path $AState 'llm_ime_backend.exe.pre-m23')))
        Must 'no state' (-not (Test-Path (Join-Path $AState 'deploy-state.json')))
        Must 'live unchanged' ((Get-Sha (Join-Path $A.be 'llm_ime_backend.exe')) -eq $OrigSha)
        Must 'foreign still alive (refused, not stopped)' (-not $fp.HasExited)
        Stop-Process -Id $fp.Id -Force -ErrorAction SilentlyContinue
    }
    Case 'D6 wrong existing backup refused (never overwritten)' {
        $backupPath = Join-Path $AState 'llm_ime_backend.exe.pre-m23'
        Copy-Item -LiteralPath $OrigExe -Destination $backupPath -Force
        Set-Content -LiteralPath $backupPath -Value ((Get-Sha $OrigExe) + '-tamper') -Encoding ASCII
        $garbageSha = Get-Sha $backupPath
        Must 'exit 1' ((Run-Cli $Deploy (ADeployArgs)) -eq 1)
        Must 'garbage backup preserved' ((Get-Sha $backupPath) -eq $garbageSha)
        Remove-Item -LiteralPath $backupPath -Force
    }
    Case 'P1 deploy success + custom paths reach children' {
        Must 'exit 0' ((Run-Cli $Deploy (ADeployArgs)) -eq 0)
        Must 'live == deploy sha' ((Get-Sha (Join-Path $A.be 'llm_ime_backend.exe')) -eq $DeploySha)
        Must 'backup == orig sha' ((Get-Sha (Join-Path $AState 'llm_ime_backend.exe.pre-m23')) -eq $OrigSha)
        $ds = Get-Content -LiteralPath (Join-Path $AState 'deploy-state.json') -Raw | ConvertFrom-Json
        Must 'state phase deployed' ($ds.phase -eq 'deployed')
        Must 'state deployedSha256' ($ds.deployedSha256 -eq $DeploySha)
        Must 'state preExeSha256' ($ds.preExeSha256 -eq $OrigSha)
        $snap = Get-Content -LiteralPath (Join-Path $AState 'snapshot-pre-deploy.json') -Raw | ConvertFrom-Json
        Must 'snapshot pfRoot == custom' ((Norm $snap.pfRoot) -eq (Norm $A.pf)) $snap.pfRoot
        Must 'snapshot sessionsDir == custom' ((Norm $snap.sessionsDir) -eq (Norm $A.sessions)) $snap.sessionsDir
    }
    Case 'D7 blind redeploy refused' {
        $statePath = Join-Path $AState 'deploy-state.json'
        $before = Get-Content -LiteralPath $statePath -Raw
        Must 'exit 1' ((Run-Cli $Deploy (ADeployArgs)) -eq 1)
        Must 'state untouched' ((Get-Content -LiteralPath $statePath -Raw) -eq $before)
        Must 'live untouched' ((Get-Sha (Join-Path $A.be 'llm_ime_backend.exe')) -eq $DeploySha)
    }
    Case 'D8 -Redeploy: state archived, backup versioned, original preserved' {
        $h = ADeployArgs; $h.Redeploy = $true
        Must 'exit 0' ((Run-Cli $Deploy $h) -eq 0)
        $prev = @(Get-ChildItem -LiteralPath $AState -Filter 'deploy-state.prev-*.json')
        Must 'state archived' ($prev.Count -ge 1)
        $r2 = Join-Path $AState 'llm_ime_backend.exe.pre-m23.r2.exe'
        Must 'versioned backup exists' (Test-Path $r2)
        Must 'versioned backup == round-2 pre (deploy sha)' ((Get-Sha $r2) -eq $DeploySha)
        Must 'original backup preserved' ((Get-Sha (Join-Path $AState 'llm_ime_backend.exe.pre-m23')) -eq $OrigSha)
        Must 'live == deploy sha' ((Get-Sha (Join-Path $A.be 'llm_ime_backend.exe')) -eq $DeploySha)
    }

    # ---------------- RootB: interruption, external-update rollback, state archive ----------------
    $B = New-FakeTree (Join-Path $Root 'B') $OrigExe
    Set-Content -LiteralPath (Join-Path $B.pf 'start-backend-hidden.vbs') -Value '' -Encoding ASCII
    Case 'B1 deploy interruption keeps recoverable state' {
        $h = @{ PfRoot = $B.pf; SessionsDir = $B.sessions; StateDir = $B.state;
                SrcExeDir = $BuildDir23; Manifest = $Manifest23; ReadyTimeoutSec = 5 }
        $code = Run-Cli $Deploy $h
        Must 'exit 1 (freshness timeout)' ($code -eq 1) "code=$code"
        $ds = Get-Content -LiteralPath (Join-Path $B.state 'deploy-state.json') -Raw | ConvertFrom-Json
        Must 'state phase backed-up (interrupted)' ($ds.phase -eq 'backed-up') "phase=$($ds.phase)"
        Must 'backup retained' ((Get-Sha $ds.backupPath) -eq $OrigSha)
        Must 'live == deployed (overwrite happened)' ((Get-Sha (Join-Path $B.be 'llm_ime_backend.exe')) -eq $DeploySha)
    }
    Case 'B2 external update refused, -Force restores' {
        $rb = @{ PfRoot = $B.pf; SessionsDir = $B.sessions; StateDir = $B.state; NoRestart = $true }
        Set-Content -LiteralPath (Join-Path $B.be 'llm_ime_backend.exe') -Value ('G' * 64) -Encoding ASCII
        $garbageSha = Get-Sha (Join-Path $B.be 'llm_ime_backend.exe')
        Must 'refused exit 1' ((Run-Cli $Rollback $rb) -eq 1)
        Must 'live still external (garbage preserved)' ((Get-Sha (Join-Path $B.be 'llm_ime_backend.exe')) -eq $garbageSha)
        $rb2 = @{}; foreach ($k in $rb.Keys) { $rb2[$k] = $rb[$k] }; $rb2.Force = $true
        Must 'force exit 0' ((Run-Cli $Rollback $rb2) -eq 0)
        Must 'live restored == orig' ((Get-Sha (Join-Path $B.be 'llm_ime_backend.exe')) -eq $OrigSha)
        Must 'rollback-state written' (Test-Path (Join-Path $B.state 'rollback-state.json'))
    }
    Case 'B3 rollback-state archived on second rollback' {
        $rb = @{ PfRoot = $B.pf; SessionsDir = $B.sessions; StateDir = $B.state; NoRestart = $true; Force = $true }
        Must 'exit 0' ((Run-Cli $Rollback $rb) -eq 0)
        $prev = @(Get-ChildItem -LiteralPath $B.state -Filter 'rollback-state.prev-*.json')
        Must 'previous rollback-state archived' ($prev.Count -ge 1)
        Must 'live == orig' ((Get-Sha (Join-Path $B.be 'llm_ime_backend.exe')) -eq $OrigSha)
    }

    # ---------------- RootC: PID reuse ----------------
    $C = New-FakeTree (Join-Path $Root 'C') $OrigExe
    Case 'C1 PID-reused discovery pid refuses deploy + health' {
        $nowMs = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        $disc = @{ url = 'http://127.0.0.1:40199'; host = '127.0.0.1'; port = 40199; pid = $PID;
                   instanceId = "$PID-$nowMs"; startedAt = $nowMs }
        [IO.File]::WriteAllText((Join-Path $C.sessions 'runtime\server.json'), ($disc | ConvertTo-Json))
        $h = @{ PfRoot = $C.pf; SessionsDir = $C.sessions; StateDir = $C.state;
                SrcExeDir = $BuildDir23; Manifest = $Manifest23; NoRestart = $true }
        Must 'deploy exit 1' ((Run-Cli $Deploy $h) -eq 1)
        Must 'no backup' (-not (Test-Path (Join-Path $C.state 'llm_ime_backend.exe.pre-m23')))
        Must 'no state' (-not (Test-Path (Join-Path $C.state 'deploy-state.json')))
        Must 'live unchanged' ((Get-Sha (Join-Path $C.be 'llm_ime_backend.exe')) -eq $OrigSha)
        Must 'health exit 1' ((Run-Cli $Health @{ PfRoot = $C.pf; SessionsDir = $C.sessions; StateDir = $C.state; ExpectDevice = 'cpu' }) -eq 1)
    }

    # ---------------- RootD: SessionsDir resolution from launch txt ----------------
    $D = New-FakeTree (Join-Path $Root 'D') $OrigExe
    $Dcustom = Join-Path $D.state 'custom-sessions'
    Copy-Item -LiteralPath $D.sessions -Destination $Dcustom -Recurse -Force
    $lines = (Get-Content -LiteralPath (Join-Path $D.pf 'backend-launch.txt') -Raw) -split "`r`n"
    $lines[3] = $Dcustom
    [IO.File]::WriteAllText((Join-Path $D.pf 'backend-launch.txt'), ($lines -join "`r`n"))
    Case 'D9 SessionsDir resolved from backend-launch.txt[3]' {
        $h = @{ PfRoot = $D.pf; StateDir = $D.state; SrcExeDir = $BuildDir23; Manifest = $Manifest23; NoRestart = $true }
        Must 'exit 0' ((Run-Cli $Deploy $h) -eq 0)
        $snap = Get-Content -LiteralPath (Join-Path $D.state 'snapshot-pre-deploy.json') -Raw | ConvertFrom-Json
        Must 'snapshot sessionsDir == resolved custom' ((Norm $snap.sessionsDir) -eq (Norm $Dcustom)) $snap.sessionsDir
        Must 'live == deploy sha' ((Get-Sha (Join-Path $D.be 'llm_ime_backend.exe')) -eq $DeploySha)
    }

    # ---------------- RootE: two same-session instances ----------------
    $E = New-FakeTree (Join-Path $Root 'E') $OrigExe
    Case 'E1 health uniqueness refuses two instances' {
        Stop-RegisteredFakes 'E1-start'
        $t0 = Get-Date
        $p1 = Start-FakeBackend $E.be $E.sessions 40141 'llm_ime_selftest_e1'
        $p2 = Start-FakeBackend $E.be $E.sessions 40142 'llm_ime_selftest_e2'
        $disc = Wait-Discovery $E.sessions $t0 90
        Must 'discovery appeared' ($null -ne $disc)
        Must 'health exit 1 (uniqueness)' ((Run-Cli $Health @{ PfRoot = $E.pf; SessionsDir = $E.sessions;
            StateDir = $E.state; ExpectedExeSha256 = $OrigSha; ExpectDevice = 'cpu' }) -eq 1)
    }

    # ---------------- RootA health: real instance + user-words evolution ----------------
    Case 'A2 health success + user-words evolution tolerant + corrupt refused' {
        Stop-RegisteredFakes 'A2-start'
        $t0 = Get-Date
        $p = Start-FakeBackend $A.be $A.sessions 40151 'llm_ime_selftest'
        $disc = Wait-Discovery $A.sessions $t0 90
        Must 'discovery appeared' ($null -ne $disc)
        $hArgs = @{ PfRoot = $A.pf; SessionsDir = $A.sessions; StateDir = $AState;
                    SnapshotFile = (Join-Path $AState 'snapshot-pre-deploy.json'); ExpectDevice = 'cpu' }
        Must 'health exit 0 (baseline)' ((Run-Cli $Health $hArgs) -eq 0)
        $uw = Join-Path $A.sessions 'user-words.json'
        Set-Content -LiteralPath $uw -Value '["evolved-word"]' -Encoding ASCII
        Must 'health exit 0 (evolution tolerated)' ((Run-Cli $Health $hArgs) -eq 0)
        Set-Content -LiteralPath $uw -Value '{"broken":' -Encoding ASCII
        Must 'health exit 1 (corrupt user-words)' ((Run-Cli $Health $hArgs) -eq 1)
        Set-Content -LiteralPath $uw -Value '[]' -Encoding ASCII
    }

    # ---------------- r2 P1-2: RootG atomic-state injections ----------------
    $G = New-FakeTree (Join-Path $Root 'G') $OrigExe
    function GDeployArgs {
        @{ PfRoot = $G.pf; SessionsDir = $G.sessions; StateDir = $G.state;
           SrcExeDir = $BuildDir23; Manifest = $Manifest23; NoRestart = $true }
    }
    function GRbArgs {
        @{ PfRoot = $G.pf; SessionsDir = $G.sessions; StateDir = $G.state; NoRestart = $true }
    }
    $GStatePath = Join-Path $G.state 'deploy-state.json'
    $GRbPath = Join-Path $G.state 'rollback-state.json'

    Case 'I1 minimal-state write failure: old state intact + rollback usable' {
        # Clean slate: A2's fake backend (alive, A-tree path) would be foreign
        # for the G tree and fail the seed deploy's scoped ownership check.
        Stop-RegisteredFakes 'I1-seed'
        Must 'seed deploy exit 0' ((Run-Cli $Deploy (GDeployArgs)) -eq 0)
        $oldContent = Get-Content -LiteralPath $GStatePath -Raw
        # r3: the seed deploy's full update legitimately archives the minimal
        # state (File.Replace backup) -> assert the INJECTED deploy adds no
        # archive (count unchanged), not count == 0.
        $prevBefore = @(Get-ChildItem -LiteralPath $G.state -Filter 'deploy-state.prev-*.json').Count
        $tmpMin = "$GStatePath.min.tmp"
        New-Item -ItemType Directory -Force -Path $tmpMin | Out-Null
        try {
            $h = GDeployArgs; $h.Redeploy = $true
            Must 'deploy exit 1 (minimal tmp write fail)' ((Run-Cli $Deploy $h) -eq 1)
            Must 'old state byte-identical' ((Get-Content -LiteralPath $GStatePath -Raw) -eq $oldContent)
            Must 'no archive window (prev count unchanged)' (@(Get-ChildItem -LiteralPath $G.state -Filter 'deploy-state.prev-*.json').Count -eq $prevBefore)
            Must 'live untouched' ((Get-Sha (Join-Path $G.be 'llm_ime_backend.exe')) -eq $DeploySha)
            $rb = GRbArgs
            Must 'rollback usable exit 0' ((Run-Cli $Rollback $rb) -eq 0)
            Must 'live restored == orig' ((Get-Sha (Join-Path $G.be 'llm_ime_backend.exe')) -eq $OrigSha)
        } finally {
            Remove-Item -LiteralPath $tmpMin -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    Case 'I2 full-state write failure: minimal retained + old archived + rollback usable' {
        $tmpFull = "$GStatePath.full.tmp"
        New-Item -ItemType Directory -Force -Path $tmpFull | Out-Null
        try {
            $h = GDeployArgs; $h.Redeploy = $true
            Must 'deploy exit 1 (full tmp write fail)' ((Run-Cli $Deploy $h) -eq 1)
            $st = Get-Content -LiteralPath $GStatePath -Raw | ConvertFrom-Json
            Must 'state = minimal backed-up' ($st.phase -eq 'backed-up') "phase=$($st.phase)"
            Must 'old state archived' (@(Get-ChildItem -LiteralPath $G.state -Filter 'deploy-state.prev-*.json').Count -ge 1)
            Must 'live == deployed (overwrite happened)' ((Get-Sha (Join-Path $G.be 'llm_ime_backend.exe')) -eq $DeploySha)
            Must 'rollback usable exit 0' ((Run-Cli $Rollback (GRbArgs)) -eq 0)
            Must 'live restored == orig' ((Get-Sha (Join-Path $G.be 'llm_ime_backend.exe')) -eq $OrigSha)
        } finally {
            Remove-Item -LiteralPath $tmpFull -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    Case 'I3 rollback-state write failure: restore done + old record intact' {
        Must 'state exists (I2 rollback)' (Test-Path -LiteralPath $GRbPath)
        $oldRb = Get-Content -LiteralPath $GRbPath -Raw
        $prevBefore = @(Get-ChildItem -LiteralPath $G.state -Filter 'rollback-state.prev-*.json').Count
        $tmpRb = "$GRbPath.tmp"
        New-Item -ItemType Directory -Force -Path $tmpRb | Out-Null
        try {
            $rb = GRbArgs; $rb.Force = $true
            Must 'rollback exit 1 (state write fail)' ((Run-Cli $Rollback $rb) -eq 1)
            Must 'live restored == orig' ((Get-Sha (Join-Path $G.be 'llm_ime_backend.exe')) -eq $OrigSha)
            Must 'old rollback-state intact' ((Get-Content -LiteralPath $GRbPath -Raw) -eq $oldRb)
            Must 'no new archive (write failed before archive)' (@(Get-ChildItem -LiteralPath $G.state -Filter 'rollback-state.prev-*.json').Count -eq $prevBefore)
        } finally {
            Remove-Item -LiteralPath $tmpRb -Recurse -Force -ErrorAction SilentlyContinue
        }
        $rb2 = GRbArgs; $rb2.Force = $true
        Must 'rollback clean after tmp removal exit 0' ((Run-Cli $Rollback $rb2) -eq 0)
        Must 'new rollback-state valid' ($null -ne (Get-Content -LiteralPath $GRbPath -Raw | ConvertFrom-Json).rolledBackAt)
    }

    # ---------------- r3 P1-2: File.Replace failure injections ----------------
    # I4/I5 run BEFORE F1: F1's unregistered foreign backend stays alive until
    # the finally cleanup, and the G-tree rollbacks' scoped-ownership check
    # would otherwise refuse it as foreign (exit 1 before the record step).
    Case 'I4 canonical File.Replace failure: swap skipped, canonical intact + rollback usable' {
        $before = Get-Content -LiteralPath $GStatePath -Raw
        # Share ReadWrite (not None): blocks the DELETE access ReplaceFile
        # needs (swap fails) while still allowing readers (assertions).
        $fs = [IO.File]::Open($GStatePath, 'Open', 'ReadWrite', 'ReadWrite')
        try {
            $h = GDeployArgs; $h.Redeploy = $true
            Must 'deploy exit 1 (replace fails on locked canonical)' ((Run-Cli $Deploy $h) -eq 1)
            Must 'canonical byte-identical' ((Get-Content -LiteralPath $GStatePath -Raw) -eq $before)
            $st = Get-Content -LiteralPath $GStatePath -Raw | ConvertFrom-Json
            Must 'canonical valid JSON' ($null -ne $st.phase)
            Must 'no orphan minimal tmp' (-not (Test-Path "$GStatePath.min.tmp"))
        } finally { $fs.Dispose() }
        $rb = GRbArgs; $rb.Force = $true
        Must 'rollback usable exit 0' ((Run-Cli $Rollback $rb) -eq 0)
        Must 'live restored == orig' ((Get-Sha (Join-Path $G.be 'llm_ime_backend.exe')) -eq $OrigSha)
    }
    Case 'I5 rollback-state File.Replace failure: canonical record intact + restore done' {
        $rbBefore = Get-Content -LiteralPath $GRbPath -Raw
        $prevBefore = @(Get-ChildItem -LiteralPath $G.state -Filter 'rollback-state.prev-*.json').Count
        $fs = [IO.File]::Open($GRbPath, 'Open', 'ReadWrite', 'ReadWrite')
        try {
            $rb = GRbArgs; $rb.Force = $true
            Must 'rollback exit 1 (rb replace fails)' ((Run-Cli $Rollback $rb) -eq 1)
            Must 'live restored == orig' ((Get-Sha (Join-Path $G.be 'llm_ime_backend.exe')) -eq $OrigSha)
            Must 'rb canonical intact' ((Get-Content -LiteralPath $GRbPath -Raw) -eq $rbBefore)
            Must 'no new archive' (@(Get-ChildItem -LiteralPath $G.state -Filter 'rollback-state.prev-*.json').Count -eq $prevBefore)
            Must 'no orphan rb tmp' (-not (Test-Path "$GRbPath.tmp"))
        } finally { $fs.Dispose() }
        $rb2 = GRbArgs; $rb2.Force = $true
        Must 'rollback clean exit 0' ((Run-Cli $Rollback $rb2) -eq 0)
    }

    # ---------------- r2 P1-1: F1 non-test backend refused + preserved ----------------
    # Runs after the G injections (a stray backend from any earlier case would
    # be foreign for every subsequent tree); the finally cleanup must preserve
    # this unregistered foreign backend (negative control), then kill it.
    Case 'F1 foreign backend refused by deploy + survives cleanup' {
        Stop-RegisteredFakes 'F1-start'
        $foDir = Join-Path $env:TEMP ('m23-foreign-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
        New-Item -ItemType Directory -Force -Path $foDir | Out-Null
        Copy-Item -LiteralPath $OrigExe -Destination (Join-Path $foDir 'llm_ime_backend.exe') -Force
        $fo = Start-FakeBackend $foDir $A.sessions 40161 'llm_ime_selftest_f1' -Register:$false
        $script:foPid = $fo.Id
        Start-Sleep -Seconds 1
        $h = ADeployArgs; $h.Redeploy = $true
        Must 'deploy exit 1 (foreign ownership refused)' ((Run-Cli $Deploy $h) -eq 1)
        $foNow = Get-Process -Id $fo.Id -ErrorAction SilentlyContinue
        Must 'foreign alive after refusal (not stopped)' ($foNow -and $foNow.ProcessName -eq 'llm_ime_backend')
        # Not killed here: the finally cleanup must preserve it (negative control).
    }

    # ---------------- r3 P1-1: survival negative controls (no path fallback) ----------------
    Case 'N1 in-tree foreign (unregistered, under this tree) preserved' {
        $dir = Join-Path $Root 'N1-foreign'
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        Copy-Item -LiteralPath $OrigExe -Destination (Join-Path $dir 'llm_ime_backend.exe') -Force
        $p = Start-FakeBackend $dir $A.sessions 40171 'llm_ime_selftest_n1' -Register:$false
        Stop-RegisteredFakes 'N1'
        $alive = Get-Process -Id $p.Id -ErrorAction SilentlyContinue
        Must 'in-tree foreign alive after registry-only cleanup' ($alive -and $alive.ProcessName -eq 'llm_ime_backend')
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    }
    Case 'N2 registered fake with wrong CreationDate preserved (identity re-verify)' {
        $dir = Join-Path $Root 'N2-badcreation'
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        Copy-Item -LiteralPath $OrigExe -Destination (Join-Path $dir 'llm_ime_backend.exe') -Force
        $p = Start-FakeBackend $dir $A.sessions 40172 'llm_ime_selftest_n2'
        $rec = $script:fakes[-1]
        $rec.creation = ([DateTime]$rec.creation).AddHours(-1)
        Stop-RegisteredFakes 'N2'
        $alive = Get-Process -Id $p.Id -ErrorAction SilentlyContinue
        Must 'wrong-creation fake alive (identity mismatch preserved)' ($alive -and $alive.ProcessName -eq 'llm_ime_backend')
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    }
    Case 'N3 concurrent-round backend (other-round tree, unregistered) preserved' {
        $dir = Join-Path $env:TEMP ('m23-selftest-parallel-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        Copy-Item -LiteralPath $OrigExe -Destination (Join-Path $dir 'llm_ime_backend.exe') -Force
        $p = Start-FakeBackend $dir $A.sessions 40173 'llm_ime_selftest_n3' -Register:$false
        Stop-RegisteredFakes 'N3'
        $alive = Get-Process -Id $p.Id -ErrorAction SilentlyContinue
        Must 'concurrent-round backend alive (unregistered preserved)' ($alive -and $alive.ProcessName -eq 'llm_ime_backend')
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    }

    # ---------------- Parser check over all m23 scripts ----------------
    Case 'P0 parser check (all m23 scripts)' {
        foreach ($f in (Get-ChildItem -LiteralPath $PSScriptRoot -Filter 'm23-*.ps1')) {
            $errs = $null
            [System.Management.Automation.Language.Parser]::ParseFile($f.FullName, [ref]$null, [ref]$errs) | Out-Null
            Must "$($f.Name) parse" ($errs.Count -eq 0) "$(if ($errs) { $errs[0].Message } else { '' })"
        }
    }
}
finally {
    Stop-RegisteredFakes 'end'
    # r2 P1-1 negative control: the unregistered foreign backend survived the
    # cleanup (preserved, never stopped), then is killed case-level.
    if ($script:foPid) {
        $fo = Get-Process -Id $script:foPid -ErrorAction SilentlyContinue
        if ($fo -and $fo.ProcessName -eq 'llm_ime_backend') {
            Log "negative control: non-test backend pid=$($script:foPid) preserved through cleanup"
        } else {
            $script:caseFail++
            Log "negative control FAIL: foreign pid=$($script:foPid) not alive after cleanup"
        }
        Stop-Process -Id $script:foPid -Force -ErrorAction SilentlyContinue
    }
    Log "cases: pass=$script:casePass fail=$script:caseFail root=$Root"
}
if ($script:caseFail -gt 0) { exit 1 }
exit 0