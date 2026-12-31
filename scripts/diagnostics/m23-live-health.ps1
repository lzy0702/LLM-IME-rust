# M23 live health verification for the backend-only cancel-fix deployment.
# Rework r1 (P2-1/P2-2/P2-3):
#   - uniqueness: exactly ONE llm_ime_backend instance in the CURRENT session
#     (extra instances fail; the discovery target must be that instance);
#   - identity cross-validation: discovery pid ProcessName, pid == session
#     instance, executable == PF exe, and startedAt/instanceId/file-mtime vs
#     process CreationDate (freshness is not PID-only; PID-reuse safe);
#   - long-term user data (settings/user-words) is evolution-tolerant: valid
#     JSON + current hash recorded (the backend legitimately learns words
#     during the verification round); strict equality only for package
#     invariants (frontend DLL, PF launch env, CPM5 model size);
#   - -ExpectDevice for non-live trees (selftest passes cpu).
# Explicit pass/fail assertions, non-zero exit on any failure, Beijing time.
# ASCII only (PS reads non-BOM UTF-8 as GBK).
[CmdletBinding()]
param(
    [string]$PfRoot = 'C:\Program Files\llm-ime',
    [string]$SessionsDir = '',
    [string]$StateDir = '<verify-root>\gui-cancel',
    [string]$ExpectedExeSha256 = '',
    [string]$SnapshotFile = '',
    [string]$ExpectDevice = 'igpu'
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

function Get-Stamp { Get-Date -Format 'yyyy-MM-dd HH:mm:ss' }
$script:failures = 0
function Assert-Step([string]$name, [bool]$cond, [string]$detail = '') {
    if ($cond) {
        Write-Output ("[{0}] assert PASS {1} {2}" -f (Get-Stamp), $name, $detail)
    } else {
        $script:failures++
        Write-Output ("[{0}] assert FAIL {1} {2}" -f (Get-Stamp), $name, $detail)
    }
}

$PfBackend = Join-Path $PfRoot 'backend'
$PfExe = Join-Path $PfBackend 'llm_ime_backend.exe'
if (-not $SessionsDir) {
    $txt = Join-Path $PfRoot 'backend-launch.txt'
    if (Test-Path -LiteralPath $txt) {
        $lines = (Get-Content -LiteralPath $txt -Raw) -split "`r`n"
        if ($lines.Count -gt 3 -and $lines[3].Trim()) { $SessionsDir = $lines[3].Trim() }
    }
    if (-not $SessionsDir) { $SessionsDir = 'C:\Users\<user>\AppData\Local\llm-ime\sessions\1' }
}
if (-not $SnapshotFile) { $SnapshotFile = Join-Path $StateDir 'snapshot-live.json' }
$snap = if (Test-Path -LiteralPath $SnapshotFile) { Get-Content -LiteralPath $SnapshotFile -Raw | ConvertFrom-Json } else { $null }

$deployStatePath = Join-Path $StateDir 'deploy-state.json'
$deployState = if (Test-Path -LiteralPath $deployStatePath) { Get-Content -LiteralPath $deployStatePath -Raw | ConvertFrom-Json } else { $null }
if (-not $ExpectedExeSha256 -and $deployState) { $ExpectedExeSha256 = $deployState.deployedSha256 }

# --- 1. Unique current-session instance + discovery identity ---
$sid = (Get-Process -Id $PID).SessionId
$all = @(Get-CimInstance Win32_Process -Filter "Name='llm_ime_backend.exe'")
$inst = @($all | Where-Object { $_.SessionId -eq $sid })
Assert-Step 'unique current-session backend instance' ($inst.Count -eq 1) `
    $(if ($inst.Count -eq 1) { "pid=$([int]$inst[0].ProcessId)" } else { ($all | ForEach-Object { "$($_.ProcessId)(sess=$($_.SessionId))" }) -join ';' })
$discoveryPath = Join-Path $SessionsDir 'runtime\server.json'
Assert-Step 'discovery file present' (Test-Path -LiteralPath $discoveryPath) $discoveryPath
$discovery = if (Test-Path -LiteralPath $discoveryPath) { Get-Content -LiteralPath $discoveryPath -Raw | ConvertFrom-Json } else { $null }
if ($discovery -and $inst.Count -ge 1) {
    $target = @($inst | Where-Object { [int]$_.ProcessId -eq [int]$discovery.pid })
    Assert-Step 'discovery pid == session instance' ($target.Count -eq 1) "pid=$($discovery.pid)"
    if ($target.Count -eq 1) {
        Assert-Step 'backend exe == PF path' ($target[0].ExecutablePath -eq $PfExe) $target[0].ExecutablePath
        # PID-reuse guard: the process at the discovery pid must be the backend.
        $gp = Get-Process -Id ([int]$discovery.pid) -ErrorAction SilentlyContinue
        Assert-Step 'discovery pid process is llm_ime_backend' ($gp -and $gp.ProcessName -eq 'llm_ime_backend') $(if ($gp) { $gp.ProcessName } else { 'absent' })
        # startedAt/instanceId/mtime vs CreationDate cross-validation.
        try {
            $cd = [DateTime]$target[0].CreationDate
            $started = [DateTimeOffset]::FromUnixTimeMilliseconds([long]$discovery.startedAt).LocalDateTime
            $deltaStart = ($started - $cd).TotalSeconds
            Assert-Step 'CreationDate <= startedAt within 180s (model load before discovery)' ($deltaStart -ge -5 -and $deltaStart -le 180) ("delta={0:N1}s" -f $deltaStart)
            $mt = [IO.File]::GetLastWriteTime($discoveryPath)
            $deltaMtime = ($mt - $started).TotalSeconds
            Assert-Step 'discovery mtime ~= startedAt within 30s' ([Math]::Abs($deltaMtime) -le 30) ("delta={0:N1}s" -f $deltaMtime)
        } catch {
            Assert-Step 'startedAt cross-validation parseable' $false $_.Exception.Message
        }
        Assert-Step 'instanceId prefix == pid' ("$($discovery.instanceId)" -like "$($discovery.pid)-*") "instanceId=$($discovery.instanceId)"
    }
}

# --- 2. HTTP health on the discovery port (/api/ime/health is the dedicated
# endpoint; plain /health falls through to the SPA catch-all, which 503s when
# web_dist/index.html is absent) ---
$healthOk = $false; $healthDetail = ''
if ($discovery) {
    try {
        $r = Invoke-WebRequest -Uri ("http://{0}:{1}/api/ime/health" -f $discovery.host, $discovery.port) -UseBasicParsing -TimeoutSec 10
        $healthOk = ($r.StatusCode -eq 200); $healthDetail = "code=$($r.StatusCode)"
    } catch { $healthDetail = $_.Exception.Message }
}
Assert-Step 'backend health 200' $healthOk $healthDetail

# --- 3. Named pipe present (backend-launch.txt line 5, 0-based index 4) ---
$pipeName = $null
$launchTxtPath = Join-Path $PfRoot 'backend-launch.txt'
if (Test-Path -LiteralPath $launchTxtPath) {
    $lines = (Get-Content -LiteralPath $launchTxtPath -Raw) -split "`r`n"
    if ($lines.Count -gt 4) { $pipeName = $lines[4] }
}
$pipeOk = [bool]$pipeName -and (Test-Path -LiteralPath $pipeName)
Assert-Step 'named pipe present' $pipeOk $pipeName

# --- 4. Live exe hash == expected ---
if ($ExpectedExeSha256) {
    $hash = (Get-FileHash -LiteralPath $PfExe -Algorithm SHA256).Hash
    Assert-Step 'live backend exe sha256 == expected' ($hash -eq $ExpectedExeSha256) "got=$hash want=$ExpectedExeSha256"
} else {
    Assert-Step 'expected exe sha256 available' $false 'pass -ExpectedExeSha256 or deploy-state.json'
}

# --- 5. Package invariants strict vs snapshot; user data evolution-tolerant ---
if ($snap) {
    Assert-Step 'frontend dll sha256 == snapshot' ((Get-FileHash -LiteralPath $snap.frontendDll.path -Algorithm SHA256).Hash -eq $snap.frontendDll.sha256)
    if ($snap.pfBackendEnv) {
        Assert-Step 'PF backend-launch.env sha256 == snapshot' ((Get-FileHash -LiteralPath (Join-Path $PfBackend 'backend-launch.env') -Algorithm SHA256).Hash -eq $snap.pfBackendEnv.sha256)
    }
    foreach ($f in @('settings.json', 'user-words.json')) {
        $p = Join-Path $SessionsDir $f
        $valid = $false; $detail = 'missing'
        if (Test-Path -LiteralPath $p) {
            try { $null = Get-Content -LiteralPath $p -Raw | ConvertFrom-Json; $valid = $true } catch { $detail = $_.Exception.Message }
            $detail = "sha256=$(Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash (current, evolution kept)"
        }
        Assert-Step "$f valid JSON (evolution-tolerant)" $valid $detail
    }
} else {
    Write-Output ("[{0}] m23-health: no snapshot at {1} (invariant checks skipped)" -f (Get-Stamp), $SnapshotFile)
}

# --- 6. CPM5 launch config intact ---
$sessionEnvPath = Join-Path $SessionsDir 'backend-launch.env'
$envMap = @{}
if (Test-Path -LiteralPath $sessionEnvPath) {
    Get-Content -LiteralPath $sessionEnvPath | ForEach-Object {
        $k, $v = $_ -split '=', 2
        if ($k) { $envMap[$k.Trim()] = $v.Trim() }
    }
}
Assert-Step "session LLM_IME_DEVICE==$ExpectDevice" ($envMap['LLM_IME_DEVICE'] -eq $ExpectDevice) "got=$($envMap['LLM_IME_DEVICE'])"
$dedup = $envMap['LLM_IME_PROMPT_DEDUP']
if ($dedup -eq '0') {
    Write-Output ("[{0}] m23-health: WARN LLM_IME_PROMPT_DEDUP=0 - historical double prompt injection (B3 default is single)" -f (Get-Stamp))
} else {
    Assert-Step 'session LLM_IME_PROMPT_DEDUP unset or 1' ([string]::IsNullOrEmpty($dedup) -or $dedup -eq '1') "got=$dedup"
}
$model = $envMap['LLM_IME_MODEL']
$modelOk = ($model -and (Test-Path -LiteralPath $model))
Assert-Step 'CPM5 model file present' $modelOk $model
if ($modelOk) {
    $m = Get-Item -LiteralPath $model
    Assert-Step 'CPM5 model size == snapshot value' ((-not $snap) -or (-not $snap.model) -or ($m.Length -eq $snap.model.size)) "size=$($m.Length)"
}

if ($script:failures -gt 0) {
    Write-Output ("[{0}] m23-health: FAILURES={1}" -f (Get-Stamp), $script:failures)
    exit 1
}
Write-Output ("[{0}] m23-health: all assertions passed" -f (Get-Stamp))
exit 0