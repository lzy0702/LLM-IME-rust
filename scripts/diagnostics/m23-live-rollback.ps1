# M23 rollback: restore the pre-deploy PF backend exe from the deploy backup.
# Rework r1 (P1-1/P1-3/P2-1/P2-2/P2-3):
#   - fail-closed check phase: deploy-state fields, backup integrity
#     (backupSha256 == preExeSha256), current live exe hash == deployedSha256
#     (an externally updated exe is REFUSED unless -Force), scoped ownership
#     (current session + discovery target, PID-reuse safe) - all before any
#     mutation, immediate exit 1 on failure;
#   - stop scope/re-verification identical to deploy (pid + Name +
#     ExecutablePath + CreationDate);
#   - long-term user data (settings/user-words) is evolution-tolerant here:
#     valid JSON + current hash recorded, newest user data preserved (the
#     backend legitimately learns words during the verification round);
#     strict hash equality only applied to package-invariant files
#     (runtime DLLs, frontend DLL, PF/session launch envs);
#   - restart freshness uses a NEW discovery instanceId; health child gets
#     explicit -PfRoot/-SessionsDir/-StateDir;
#   - rollback-state.json is never silently overwritten (archived to
#     rollback-state.prev-<ts>.json).
# Explicit non-zero exit on any failure, Beijing time. ASCII only.
[CmdletBinding()]
param(
    [string]$PfRoot = 'C:\Program Files\llm-ime',
    [string]$SessionsDir = '',
    [string]$StateDir = '<verify-root>\gui-cancel',
    [int]$ReadyTimeoutSec = 300,
    [switch]$NoRestart,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

function Get-Stamp { Get-Date -Format 'yyyy-MM-dd HH:mm:ss' }
function Log([string]$msg) { Write-Output ("[{0}] m23-rollback: {1}" -f (Get-Stamp), $msg) }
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
function Get-ScopeCandidates([int]$Sid, [int]$DiscoveryPid) {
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
$statePath = Join-Path $StateDir 'deploy-state.json'
$rbPath = Join-Path $StateDir 'rollback-state.json'

# --- Check phase (fail-closed, before any mutation) ---
Require 'deploy-state.json present' (Test-Path -LiteralPath $statePath) $statePath
$ds = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
foreach ($f in @('backupPath', 'backupSha256', 'preExeSha256', 'deployedSha256')) {
    Require ("deploy-state field $f") ([bool]$ds.$f)
}
Require 'backup present' (Test-Path -LiteralPath $ds.backupPath) $ds.backupPath
$backupSha = Get-Sha $ds.backupPath
Require 'backup sha256 == deploy-state' ($backupSha -eq $ds.backupSha256) "got=$backupSha want=$($ds.backupSha256)"
Require 'backup sha256 == pre-deploy live sha256' ($backupSha -eq $ds.preExeSha256) "pre=$($ds.preExeSha256)"
Require 'live PF exe present' (Test-Path -LiteralPath $PfExe -PathType Leaf) $PfExe
$liveSha = Get-Sha $PfExe
if ($liveSha -ne $ds.deployedSha256) {
    Require 'current live exe == deployedSha256 (external update refused; -Force to override)' $Force `
        "live=$liveSha deployed=$($ds.deployedSha256)"
    Log ("external update detected (live=$liveSha); -Force accepted, overriding")
} else {
    Log "current live exe == deployedSha256"
}
$sid = Get-SessionId
$disc = if (Test-Path -LiteralPath $discoveryPath) { Get-Content -LiteralPath $discoveryPath -Raw | ConvertFrom-Json } else { $null }
$oldInstanceId = if ($disc) { [string]$disc.instanceId } else { $null }
$dt = Test-DiscoveryTarget $disc $PfExe
Require 'discovery target identity' $dt.ok $dt.detail
$cand = Get-ScopeCandidates $sid $(if ($disc) { [int]$disc.pid } else { -1 })
$foreignScoped = @($cand.scoped | Where-Object { $_.ExecutablePath -ne $PfExe })
Require 'scoped ownership (session + discovery target)' ($foreignScoped.Count -eq 0) `
    $(if ($foreignScoped) { ($foreignScoped | ForEach-Object { "$($_.ProcessId)=$($_.ExecutablePath)" }) -join ';' } else { "scoped n=$($cand.scoped.Count)" })
Log ("out-of-scope backend instances (other sessions, preserved): n=$($cand.outOfScope.Count)")
if (-not $NoRestart) { Require 'start-backend-hidden.vbs present' (Test-Path -LiteralPath $Vbs) $Vbs }

# --- Mutation: stop (verified) -> restore ---
foreach ($c in $cand.scoped) {
    Require ("stop verified pid=$([int]$c.ProcessId) (name+path+CreationDate)") (Stop-Verified $c $PfExe)
}
Copy-Item -LiteralPath $ds.backupPath -Destination $PfExe -Force
$restored = Get-Sha $PfExe
Require 'restored exe sha256 == pre-deploy' ($restored -eq $ds.preExeSha256) "got=$restored"

# --- Untouched re-asserts (package-invariant strict; user data tolerant) ---
foreach ($dll in $ds.preRuntimeDllSha256.PSObject.Properties) {
    Assert-Step "runtime dll untouched: $($dll.Name)" ((Get-Sha (Join-Path $PfBackend $dll.Name)) -eq $dll.Value)
}
$frontPath = Join-Path $PfRoot 'frontend\LlmIme.dll'
Assert-Step 'frontend dll untouched' ((Get-Sha $frontPath) -eq $ds.preFrontendSha256)
Assert-Step 'PF backend-launch.env untouched' `
    ((Get-Sha (Join-Path $PfBackend 'backend-launch.env')) -eq $ds.prePfBackendEnvSha256)
$sessionEnvPath = Join-Path $SessionsDir 'backend-launch.env'
$sessionEnvNow = ((Get-Content -LiteralPath $sessionEnvPath) -join "`n")
Assert-Step 'session backend-launch.env untouched' ($sessionEnvNow -eq ($ds.preSessionEnv -join "`n"))
# P2-2: settings/user-words legitimately evolve (backend learning / admin page);
# validity + newest data preserved, not equality with the deploy-time snapshot.
foreach ($f in @('settings.json', 'user-words.json')) {
    $p = Join-Path $SessionsDir $f
    $valid = $false; $detail = 'missing'
    if (Test-Path -LiteralPath $p) {
        try { $null = Get-Content -LiteralPath $p -Raw | ConvertFrom-Json; $valid = $true } catch { $detail = $_.Exception.Message }
        $detail = "sha256=$(Get-Sha $p) (current, evolution kept)"
    }
    Assert-Step "$f valid JSON (evolution-tolerant)" $valid $detail
}

# --- Restart + freshness (new instanceId) + health (explicit paths) ---
if (-not $NoRestart) {
    $t0 = Get-Date
    Start-Process -FilePath (Join-Path $env:WINDIR 'System32\wscript.exe') `
        -ArgumentList '//B', ('"{0}"' -f $Vbs) -WindowStyle Hidden
    $fresh = Wait-FreshDiscovery $discoveryPath $t0 $oldInstanceId $ReadyTimeoutSec
    Assert-Step 'fresh discovery (new instanceId)' ($null -ne $fresh) $(if ($fresh) { $fresh.instanceId } else { "timeout ${ReadyTimeoutSec}s" })
    $snapForHealth = if ($ds.snapshotFile -and (Test-Path -LiteralPath $ds.snapshotFile)) { $ds.snapshotFile } else { '' }
    & (Join-Path $PSScriptRoot 'm23-live-health.ps1') -PfRoot $PfRoot -SessionsDir $SessionsDir `
        -StateDir $StateDir -ExpectedExeSha256 $ds.preExeSha256 -SnapshotFile $snapForHealth
    Assert-Step 'health exit 0' ($LASTEXITCODE -eq 0) "exit=$LASTEXITCODE"
} else {
    Log 'restart skipped (-NoRestart)'
}

# --- Record (never silently overwritten; R2 P1-2 atomic tmp+verify+replace) ---
$rb = [ordered]@{
    rolledBackAt   = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss zzz')
    restoredSha256 = $restored
    preExeSha256   = $ds.preExeSha256
    forceUsed      = [bool]$Force
    discovery      = if (Test-Path -LiteralPath $discoveryPath) { Get-Content -LiteralPath $discoveryPath -Raw | ConvertFrom-Json } else { $null }
    restarted      = (-not $NoRestart)
}
# R3 P1-2: same atomic pattern as deploy-state - tmp + verify + File.Replace
# (canonical <- tmp, old -> .prev archive); no move-away/move-in window.
$tmpRb = "$rbPath.tmp"
try {
    [IO.File]::WriteAllText($tmpRb, ($rb | ConvertTo-Json -Depth 6), [Text.UTF8Encoding]::new($false))
    $null = Get-Content -LiteralPath $tmpRb -Raw | ConvertFrom-Json
    if (Test-Path -LiteralPath $rbPath) {
        $archRb = ($rbPath -replace '\.json$', ('.prev-' + (Get-Date).Ticks + '.json'))
        [IO.File]::Replace($tmpRb, $rbPath, $archRb)
        Log ("rollback-state swapped atomically; previous archived: $archRb")
    } else {
        Move-Item -LiteralPath $tmpRb -Destination $rbPath -Force
        Log "rollback-state: $rbPath"
    }
} catch {
    Remove-Item -LiteralPath $tmpRb -Force -ErrorAction SilentlyContinue
    $script:failures++
    Log ("rollback-state write failed (canonical retained): " + $_.Exception.Message)
}

if ($script:failures -gt 0) {
    Log ("FAILURES=" + $script:failures)
    exit 1
}
Log 'rollback complete'
exit 0