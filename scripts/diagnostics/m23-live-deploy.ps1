# M23 backend-only live deployment (cancel-fix exe swap; original DLLs, PF
# frontend, launch envs and per-session user data/CPM5 config stay untouched).
# Rework r1 (P1-1/P1-2/P2-1/P2-2/P2-3):
#   - fail-closed: every pre-check (manifest/source hash, live exe, backup
#     integrity, scoped ownership, discovery-target identity, vbs) exits 1
#     immediately, before any mutation;
#   - stop scope = current-session instances + discovery target (not a
#     machine-wide name kill); each stop re-verifies pid + Name +
#     ExecutablePath + CreationDate (PID-reuse safe); foreign instances are
#     refused, not stopped;
#   - order: backup live exe -> verify hash -> persist MINIMAL rollback state
#     (deploy-state.json phase=backed-up) -> stop -> overwrite PF exe, so any
#     failure path leaves a recoverable state; the original backup
#     llm_ime_backend.exe.pre-m23 is never overwritten (redeploy versions it
#     to .pre-m23.r2.exe etc. and archives the old state), and an existing
#     deploy-state refuses a blind redeploy unless -Redeploy;
#   - restart freshness uses a NEW discovery instanceId (PID-reuse safe);
#   - snapshot/health children get the explicit -PfRoot/-SessionsDir/-StateDir.
# Short-window file asserts (settings/user-words == pre) are strict here
# because the backend is stopped across the window; long-term evolution
# tolerance lives in health/rollback. Explicit non-zero exit on any failure,
# Beijing time. ASCII only (PS reads non-BOM UTF-8 as GBK).
[CmdletBinding()]
param(
    [string]$SrcExeDir = '',
    [string]$Manifest = '',
    [string]$PfRoot = 'C:\Program Files\llm-ime',
    [string]$SessionsDir = '',
    [string]$StateDir = '<verify-root>\gui-cancel',
    [int]$ReadyTimeoutSec = 300,
    [switch]$NoRestart,
    [switch]$Redeploy
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$RepoRoot = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
if (-not $SrcExeDir) { $SrcExeDir = Join-Path $RepoRoot 'apps/backend-cpp/build-m21' }
if (-not $Manifest) { $Manifest = Join-Path $RepoRoot '.local/m23/asset-manifest.json' }
New-Item -ItemType Directory -Force -Path $StateDir | Out-Null

function Get-Stamp { Get-Date -Format 'yyyy-MM-dd HH:mm:ss' }
function Log([string]$msg) { Write-Output ("[{0}] m23-deploy: {1}" -f (Get-Stamp), $msg) }
$script:failures = 0
function Require([string]$name, [bool]$cond, [string]$detail = '') {
    if ($cond) { Log ("require PASS " + $name + $(if ($detail) { " " + $detail } else { "" })) }
    else { Log ("require FAIL " + $name + $(if ($detail) { " " + $detail } else { "" })); exit 1 }
}
function Assert-Step([string]$name, [bool]$cond, [string]$detail = '') {
    if ($cond) { Log ("assert PASS " + $name + $(if ($detail) { " " + $detail } else { "" })) }
    else { $script:failures++; Log ("assert FAIL " + $name + $(if ($detail) { " " + $detail } else { "" })) }
}
function Get-Sha([string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash }
function Get-SessionId { (Get-Process -Id $PID).SessionId }
function Resolve-SessionsDir([string]$PfRoot2, [string]$Explicit) {
    if ($Explicit) { return $Explicit }
    $txt = Join-Path $PfRoot2 'backend-launch.txt'
    if (Test-Path -LiteralPath $txt) {
        $lines = (Get-Content -LiteralPath $txt -Raw) -split "`r`n"
        if ($lines.Count -gt 3 -and $lines[3].Trim()) { return $lines[3].Trim() }
    }
    return 'C:\Users\<user>\AppData\Local\llm-ime\sessions\1'
}
function Get-ScopeCandidates([int]$Sid, [int]$DiscoveryPid, [string]$PfExe2) {
    $all = @(Get-CimInstance Win32_Process -Filter "Name='llm_ime_backend.exe'")
    $scoped = @($all | Where-Object { $_.SessionId -eq $Sid -or [int]$_.ProcessId -eq $DiscoveryPid })
    $out = @($all | Where-Object { $_.SessionId -ne $Sid -and [int]$_.ProcessId -ne $DiscoveryPid })
    return @{ scoped = $scoped; outOfScope = $out }
}
function Test-DiscoveryTarget($Discovery, [string]$PfExe2) {
    if (-not $Discovery) { return @{ ok = $true; detail = 'no discovery (stale/absent)' } }
    $p = Get-Process -Id ([int]$Discovery.pid) -ErrorAction SilentlyContinue
    if (-not $p) { return @{ ok = $true; detail = "discovery pid=$($Discovery.pid) dead (stale)" } }
    if ($p.ProcessName -ne 'llm_ime_backend') {
        return @{ ok = $false; detail = "discovery pid=$($Discovery.pid) reused by '$($p.ProcessName)'" }
    }
    $cim = Get-CimInstance Win32_Process -Filter "ProcessId=$($Discovery.pid)"
    if ($cim -and $cim.ExecutablePath -ne $PfExe2) {
        return @{ ok = $false; detail = "discovery target path=$($cim.ExecutablePath)" }
    }
    return @{ ok = $true; detail = "discovery pid=$($Discovery.pid) owned" }
}
function Stop-Verified([object]$Proc, [string]$PfExe2) {
    $fresh = Get-CimInstance Win32_Process -Filter "ProcessId=$([int]$Proc.ProcessId)"
    if (-not $fresh) { return $true }
    $same = ($fresh.Name -eq 'llm_ime_backend.exe') -and
            ($fresh.ExecutablePath -eq $PfExe2) -and
            (([DateTime]$fresh.CreationDate) -eq ([DateTime]$Proc.CreationDate))
    if (-not $same) { return $false }
    Stop-Process -Id ([int]$Proc.ProcessId) -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 400
    return (-not (Get-Process -Id ([int]$Proc.ProcessId) -ErrorAction SilentlyContinue))
}
function Wait-FreshDiscovery([string]$Path, [DateTime]$T0, [string]$OldInstanceId, [int]$TimeoutSec) {
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        if ((Test-Path -LiteralPath $Path) -and ([IO.File]::GetLastWriteTime($Path) -gt $T0)) {
            try {
                $d = Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json
                if ($d.instanceId -ne $OldInstanceId) { return $d }
            } catch { }
        }
        Start-Sleep -Milliseconds 500
    }
    return $null
}

# --- Paths ---
$PfBackend = Join-Path $PfRoot 'backend'
$PfExe = Join-Path $PfBackend 'llm_ime_backend.exe'
$Vbs = Join-Path $PfRoot 'start-backend-hidden.vbs'
$SessionsDir = Resolve-SessionsDir $PfRoot $SessionsDir
$discoveryPath = Join-Path $SessionsDir 'runtime\server.json'
$srcExe = Join-Path $SrcExeDir 'llm_ime_backend.exe'
$snapPath = Join-Path $StateDir 'snapshot-pre-deploy.json'
$statePath = Join-Path $StateDir 'deploy-state.json'
Log "pfRoot=$PfRoot sessionsDir=$SessionsDir stateDir=$StateDir srcExeDir=$SrcExeDir"

# --- Check phase (fail-closed, before any mutation) ---
Require 'manifest present' (Test-Path -LiteralPath $Manifest) $Manifest
# NOTE: the parsed object must not reuse the [string]-typed $Manifest param name
# (case-insensitive collision coerces the assignment back to String).
$manObj = Get-Content -LiteralPath $Manifest -Raw | ConvertFrom-Json
Require 'manifest backendExe.sha256' ([bool]$manObj.backendExe.sha256)
$wantSha = $manObj.backendExe.sha256
Require 'source exe present' (Test-Path -LiteralPath $srcExe) $srcExe
$srcSha = Get-Sha $srcExe
Require 'source exe sha256 == manifest' ($srcSha -eq $wantSha) "got=$srcSha want=$wantSha"
Log ("source commit: " + $manObj.sourceCommit)

$launchTxtPath = Join-Path $PfRoot 'backend-launch.txt'
Require 'backend-launch.txt present' (Test-Path -LiteralPath $launchTxtPath) $launchTxtPath
Require 'live PF exe present' (Test-Path -LiteralPath $PfExe -PathType Leaf) $PfExe
Require 'PF backend dir present' (Test-Path -LiteralPath $PfBackend -PathType Container) $PfBackend
$sessionEnvPath = Join-Path $SessionsDir 'backend-launch.env'
Require 'session backend-launch.env present' (Test-Path -LiteralPath $sessionEnvPath) $sessionEnvPath

& (Join-Path $PSScriptRoot 'm23-live-snapshot.ps1') -OutFile $snapPath `
    -PfRoot $PfRoot -SessionsDir $SessionsDir | Out-Null
Require 'pre-snapshot exit 0' ($LASTEXITCODE -eq 0)
$snap = Get-Content -LiteralPath $snapPath -Raw | ConvertFrom-Json
Require 'snapshot backendExe state' ($null -ne $snap.backendExe)
$preExeSha = $snap.backendExe.sha256
Require 'snapshot live exe hash == direct hash' ((Get-Sha $PfExe) -eq $preExeSha) $preExeSha

$dsExists = Test-Path -LiteralPath $statePath
if ($dsExists) {
    Require 'redeploy gate' $Redeploy 'deploy-state.json exists: rollback first or pass -Redeploy'
}
# Backup slot resolution (P1-2, never overwritten):
#   - slot pre-m23 free            -> round 1 (created in the mutation phase);
#   - slot pre-m23 hash == live    -> idempotent retry, reuse (no overwrite);
#   - slot pre-m23 != live, no state -> refuse (unverifiable baseline);
#   - slot pre-m23 != live + state + -Redeploy -> versioned slot .r<N>.exe,
#     every earlier baseline preserved.
$origBackup = Join-Path $StateDir 'llm_ime_backend.exe.pre-m23'
$rCount = @(Get-ChildItem -LiteralPath $StateDir -Filter 'llm_ime_backend.exe.pre-m23.r*.exe' -ErrorAction SilentlyContinue).Count
if (-not (Test-Path -LiteralPath $origBackup)) {
    $backupPath = $origBackup; $backupRound = 1; $backupExists = $false
} elseif ((Get-Sha $origBackup) -eq $preExeSha) {
    $backupPath = $origBackup; $backupRound = 1; $backupExists = $true
    Require 'backup slot-1 integrity (idempotent reuse)' $true
} elseif (-not $dsExists) {
    Require 'backup slot-1 baseline vs stateless deploy' $false `
        "pre-m23=$(Get-Sha $origBackup) != live=$preExeSha with no deploy-state"
} else {
    $backupRound = 2 + $rCount
    $backupPath = Join-Path $StateDir ("llm_ime_backend.exe.pre-m23.r{0}.exe" -f $backupRound)
    $backupExists = Test-Path -LiteralPath $backupPath
    if ($backupExists) { Require 'backup slot integrity' ((Get-Sha $backupPath) -eq $preExeSha) }
}
Log ("backup slot: round=$backupRound path=$backupPath exists=$backupExists")

$sid = Get-SessionId
$disc = if (Test-Path -LiteralPath $discoveryPath) { Get-Content -LiteralPath $discoveryPath -Raw | ConvertFrom-Json } else { $null }
$oldInstanceId = if ($disc) { [string]$disc.instanceId } else { $null }
$dt = Test-DiscoveryTarget $disc $PfExe
Require 'discovery target identity' $dt.ok $dt.detail
$cand = Get-ScopeCandidates $sid $(if ($disc) { [int]$disc.pid } else { -1 }) $PfExe
$foreignScoped = @($cand.scoped | Where-Object { $_.ExecutablePath -ne $PfExe })
Require 'scoped ownership (session + discovery target)' ($foreignScoped.Count -eq 0) `
    $(if ($foreignScoped) { ($foreignScoped | ForEach-Object { "$($_.ProcessId)=$($_.ExecutablePath)" }) -join ';' } else { "scoped n=$($cand.scoped.Count)" })
Log ("out-of-scope backend instances (other sessions, preserved): n=$($cand.outOfScope.Count)")
if (-not $NoRestart) { Require 'start-backend-hidden.vbs present' (Test-Path -LiteralPath $Vbs) $Vbs }

# --- Mutation: backup -> minimal state -> stop -> overwrite (P1-2 order) ---
if (-not $backupExists) {
    Copy-Item -LiteralPath $PfExe -Destination $backupPath -Force
    Require 'backup created, hash == pre-deploy live' ((Get-Sha $backupPath) -eq $preExeSha) $backupPath
} else {
    Log ("backup reused (integrity verified): $backupPath")
}

$runtimeDllNames = @('llama.dll', 'ggml.dll', 'ggml-base.dll', 'ggml-cpu.dll', 'ggml-openvino.dll', 'OpenCL.dll')
$minimal = [ordered]@{
    phase              = 'backed-up'
    deployedAt         = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss zzz')
    sourceCommit       = $manObj.sourceCommit
    manifest           = $Manifest
    srcExe             = $srcExe
    srcExeSha256       = $srcSha
    deployedSha256     = $wantSha
    backupPath         = $backupPath
    backupSha256       = $preExeSha
    preExeSha256       = $preExeSha
    preFrontendSha256  = $snap.frontendDll.sha256
    prePfBackendEnvSha256 = $snap.pfBackendEnv.sha256
    preRuntimeDllSha256 = @{}
    preSessionEnv      = $snap.sessionEnv
    preSettingsSha256  = $snap.settingsState.sha256
    preUserWordsSha256 = $snap.userWordsState.sha256
    snapshotFile       = $snapPath
    pfRoot             = $PfRoot
    sessionsDir        = $SessionsDir
    stateDir           = $StateDir
    discoveryOld       = $disc
    restarted          = (-not $NoRestart)
}
foreach ($dll in $runtimeDllNames) { $minimal.preRuntimeDllSha256[$dll] = $snap.runtimeDlls.$dll.sha256 }
# R2 P1-2: atomic state lifecycle - write the new minimal state to a same-dir
# temp file and round-trip verify it BEFORE anything is moved, so a write
# failure leaves the old deploy-state.json completely untouched (no
# move-then-write window, no truncated JSON at the canonical path).
$tmpMin = "$statePath.min.tmp"
try {
    [IO.File]::WriteAllText($tmpMin, ($minimal | ConvertTo-Json -Depth 6), [Text.UTF8Encoding]::new($false))
    $null = Get-Content -LiteralPath $tmpMin -Raw | ConvertFrom-Json
    Require 'minimal state tmp write+verify' $true
} catch {
    Require 'minimal state tmp write+verify' $false $_.Exception.Message
}
# R3 P1-2: single atomic swap - File.Replace(canonical <- tmp, old -> .prev
# archive) leaves NO post-archive/pre-promote window: any interruption point
# keeps the last valid canonical (on failure the canonical is untouched and
# the tmp is removed). First deploy (no canonical) = plain atomic move.
if (Test-Path -LiteralPath $statePath) {
    $archMin = ($statePath -replace '\.json$', ('.prev-' + (Get-Date).Ticks + '.json'))
    try {
        [IO.File]::Replace($tmpMin, $statePath, $archMin)
        Log ("minimal rollback state swapped atomically (phase=backed-up); previous archived: $archMin")
    } catch {
        Remove-Item -LiteralPath $tmpMin -Force -ErrorAction SilentlyContinue
        Require 'minimal state File.Replace' $false $_.Exception.Message
    }
} else {
    try {
        Move-Item -LiteralPath $tmpMin -Destination $statePath -Force
        Log "minimal rollback state persisted (phase=backed-up): $statePath"
    } catch {
        Require 'minimal state move (first deploy)' $false $_.Exception.Message
    }
}

foreach ($c in $cand.scoped) {
    Require ("stop verified pid=$([int]$c.ProcessId) (name+path+CreationDate)") (Stop-Verified $c $PfExe)
}

try {
    Copy-Item -LiteralPath $srcExe -Destination $PfExe -Force
    Require 'copy new exe into PF' $true
} catch {
    Require 'copy new exe into PF (elevated run?)' $false $_.Exception.Message
}

# --- Post asserts (short window: backend stopped across it -> strict) ---
Require 'live exe sha256 == manifest' ((Get-Sha $PfExe) -eq $wantSha) "got=$(Get-Sha $PfExe)"
foreach ($dll in $runtimeDllNames) {
    Assert-Step "runtime dll untouched: $dll" ((Get-Sha (Join-Path $PfBackend $dll)) -eq $snap.runtimeDlls.$dll.sha256)
}
Assert-Step 'frontend dll untouched' ((Get-Sha $snap.frontendDll.path) -eq $snap.frontendDll.sha256)
Assert-Step 'PF backend-launch.env untouched' ((Get-Sha (Join-Path $PfBackend 'backend-launch.env')) -eq $snap.pfBackendEnv.sha256)
$sessionEnvNow = ((Get-Content -LiteralPath $sessionEnvPath) -join "`n")
Assert-Step 'session backend-launch.env untouched' ($sessionEnvNow -eq ($snap.sessionEnv -join "`n"))
Assert-Step 'settings.json untouched (short window)' ((Get-Sha $snap.settingsState.path) -eq $snap.settingsState.sha256)
Assert-Step 'user-words.json untouched (short window)' ((Get-Sha $snap.userWordsState.path) -eq $snap.userWordsState.sha256)

# --- Restart + freshness (new instanceId) + health (explicit paths) ---
$fresh = $null
if (-not $NoRestart) {
    $t0 = Get-Date
    Start-Process -FilePath (Join-Path $env:WINDIR 'System32\wscript.exe') `
        -ArgumentList '//B', ('"{0}"' -f $Vbs) -WindowStyle Hidden
    $fresh = Wait-FreshDiscovery $discoveryPath $t0 $oldInstanceId $ReadyTimeoutSec
    Assert-Step 'fresh discovery (new instanceId)' ($null -ne $fresh) $(if ($fresh) { $fresh.instanceId } else { "timeout ${ReadyTimeoutSec}s" })
    & (Join-Path $PSScriptRoot 'm23-live-health.ps1') -PfRoot $PfRoot -SessionsDir $SessionsDir `
        -StateDir $StateDir -ExpectedExeSha256 $wantSha -SnapshotFile $snapPath
    Assert-Step 'health exit 0' ($LASTEXITCODE -eq 0) "exit=$LASTEXITCODE"
} else {
    Log 'restart skipped (-NoRestart)'
}

# --- Full state (same record evolves minimal -> deployed; failure paths keep
# the minimal backed-up record so rollback inputs always exist) ---
if ($script:failures -eq 0) {
    $full = [ordered]@{}
    foreach ($kv in $minimal.GetEnumerator()) { $full[$kv.Key] = $kv.Value }
    $full.phase = 'deployed'
    $full.deployedAt = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss zzz')
    $full.discovery = if (Test-Path -LiteralPath $discoveryPath) { Get-Content -LiteralPath $discoveryPath -Raw | ConvertFrom-Json } else { $null }
    $full.healthPassed = if ($NoRestart) { $null } else { ($fresh -ne $null) }
    # R2 P1-2: tmp write + verify + atomic replace (no truncation window on
    # the canonical path); a failure here keeps the minimal backed-up record
    # (still a complete rollback input).
    $tmpFull = "$statePath.full.tmp"
    try {
        [IO.File]::WriteAllText($tmpFull, ($full | ConvertTo-Json -Depth 6), [Text.UTF8Encoding]::new($false))
        $null = Get-Content -LiteralPath $tmpFull -Raw | ConvertFrom-Json
        if (Test-Path -LiteralPath $statePath) {
            $archFull = ($statePath -replace '\.json$', ('.prev-' + (Get-Date).Ticks + '.json'))
            [IO.File]::Replace($tmpFull, $statePath, $archFull)
        } else {
            Move-Item -LiteralPath $tmpFull -Destination $statePath -Force
        }
        Log "deploy-state (phase=deployed): $statePath"
    } catch {
        Remove-Item -LiteralPath $tmpFull -Force -ErrorAction SilentlyContinue
        $script:failures++
        Log ("full deploy-state write failed (canonical retained): " + $_.Exception.Message)
    }
} else {
    Log ("failure path: deploy-state remains phase=" + $minimal.phase + " (recoverable)")
}

if ($script:failures -gt 0) {
    Log ("FAILURES=" + $script:failures + " (recoverable: backup + deploy-state retained)")
    exit 1
}
Log 'deploy complete'
exit 0