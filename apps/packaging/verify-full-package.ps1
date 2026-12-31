[CmdletBinding()]
param(
  [string]$PackageDir = (Join-Path (Split-Path (Split-Path $PSScriptRoot -Parent) -Parent) "dist/full-package/stage/llm-ime-0.8.0-x64-full"),
  [int]$Port = 43177,
  [int]$TimeoutSeconds = 120,
  # Model file name under backend/model. Default: backend/model-default.txt, falling back to
  # the 0.8.0 MNN name (the matrix driver passes the per-package expectation explicitly).
  [string]$ModelName = "",
  # When set, the first candidate must equal this word (e.g. the nihao top-1).
  [string]$ExpectFirstWord = "",
  # Extra KEY=VALUE lines appended to the generated backend-launch.env (e.g. an LLM_IME_MODEL
  # override proving the dual-package switch).
  [string[]]$EnvExtraLines = @(),
  # Inference device for the isolated launch (cpu default; the driver's iGPU probe passes igpu).
  [string]$Device = "cpu",
  # Loaded-model assertion target: leaf name of the gguf the backend must load per its
  # llama_model_loader log line (default: $ModelName).
  [string]$ExpectLoadedModel = "",
  # M26 model-catalog assertions on the successor process: expected gguf IDs (leaf
  # names) enumerated by GET /api/models, the package default ID (model-default.txt),
  # and the model the running process loaded (default: ExpectDefaultModelId).
  [string[]]$ExpectModelIds = @(),
  [string]$ExpectDefaultModelId = "",
  [string]$ExpectCurrentModelId = "",
  # M26 save flow: when set, POST /api/settings {model=<id>}, restart, and assert the
  # successor's loader log and /api/models current resolve to this ID.
  [string]$SelectModelId = ""
)

$ErrorActionPreference = "Stop"
$root = [IO.Path]::GetFullPath($PackageDir)
$exe = Join-Path $root "backend/llm_ime_backend.exe"
if (-not $ModelName) {
  $defaultFile = Join-Path $root "backend/model-default.txt"
  if (Test-Path -LiteralPath $defaultFile -PathType Leaf) {
    $ModelName = ([IO.File]::ReadAllText($defaultFile)).Trim()
  }
}
if (-not $ModelName) { $ModelName = "MNN-Pocket-0.3B-Instruct-Q4_1.gguf" }
if (-not $ExpectLoadedModel) { $ExpectLoadedModel = $ModelName }
$model = Join-Path $root "backend/model/$ModelName"
$assets = Join-Path $root "backend/assets/dict/ms_dict.tsv"
foreach ($path in @($exe, $model, $assets)) {
  if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
    throw "Package file is missing: $path"
  }
}
$vbs = Join-Path $root "start-backend-hidden.vbs"
$dataDir = Join-Path $root "verify-data"
$discovery = Join-Path $dataDir "runtime/server.json"
$launch = Join-Path $root "backend-launch.txt"
$envFile = Join-Path $root "backend/backend-launch.env"
$oldLaunch = if (Test-Path -LiteralPath $launch) { [IO.File]::ReadAllBytes($launch) } else { $null }
$oldEnv = if (Test-Path -LiteralPath $envFile) { [IO.File]::ReadAllBytes($envFile) } else { $null }
$existingBackendIds = @(Get-Process -Name llm_ime_backend -ErrorAction SilentlyContinue | Where-Object {
  $_.Path -and [StringComparer]::OrdinalIgnoreCase.Equals($_.Path, $exe)
} | ForEach-Object Id)
$oldAppData = $env:APPDATA
$oldLocalAppData = $env:LOCALAPPDATA
if (Test-Path -LiteralPath $dataDir) { Remove-Item -LiteralPath $dataDir -Recurse -Force -ErrorAction SilentlyContinue }
New-Item -ItemType Directory -Path (Split-Path $discovery -Parent) -Force | Out-Null
$env:APPDATA = Join-Path $dataDir "AppData/Roaming"
$env:LOCALAPPDATA = Join-Path $dataDir "AppData/Local"
$pipe = "\\.\pipe\llm_ime_package_verify_$PID"
@($vbs, (Join-Path $root "backend"), "# llm-ime-installer", $dataDir, $pipe) |
  Set-Content -LiteralPath $launch -Encoding UTF8
# The admin restart endpoint spawns wscript via the runtime copy of the launch config
# (installer layout); write it next to discovery so /api/backend/restart can respawn.
@($vbs, (Join-Path $root "backend"), "# llm-ime-installer", $dataDir, $pipe) |
  Set-Content -LiteralPath (Join-Path (Split-Path $discovery -Parent) "backend-launch.txt") -Encoding UTF8
@("LLM_IME_DEVICE=$Device", "PORT=$Port") + $EnvExtraLines | Set-Content -LiteralPath $envFile -Encoding ASCII
$started = $false
try {
  & "$env:SystemRoot\System32\wscript.exe" //B //Nologo $vbs
  if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) {
    throw "Backend launcher failed: $LASTEXITCODE"
  }
  $started = $true
  $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
  $info = $null
  do {
    Start-Sleep -Milliseconds 500
    # try/catch: a restart can delete server.json between Test-Path and Get-Content
    # (ErrorActionPreference=Stop would make that a terminating error; M35 r3 mnn hit it).
    if (Test-Path -LiteralPath $discovery -PathType Leaf) {
      try { $info = Get-Content -LiteralPath $discovery -Raw | ConvertFrom-Json } catch { $info = $null }
    }
  } until ($info -or [DateTime]::UtcNow -ge $deadline)
  if (-not $info) { throw "Backend did not create discovery within $TimeoutSeconds seconds" }
  $health = Invoke-RestMethod -Uri ($info.url + "/api/ime/health") -Method Get -TimeoutSec 15
  $session = Invoke-RestMethod -Uri ($info.url + "/api/ime/session") -Method Post `
    -ContentType "application/json" -Body (@{ sessionId = "package-verify" } | ConvertTo-Json) -TimeoutSec 15
  $candidates = Invoke-RestMethod -Uri ($info.url + "/api/ime/candidates") -Method Post `
    -ContentType "application/json" -Body (@{ sessionId = "package-verify"; keys = "nihao" } | ConvertTo-Json) -TimeoutSec 30
  if (-not $candidates.candidates -or $candidates.candidates.Count -eq 0) {
    throw "Backend returned no candidates"
  }
  $first = $candidates.candidates[0]
  if (-not $first.word) { throw "Candidate response has no word" }
  if ($ExpectFirstWord -and $first.word -ne $ExpectFirstWord) {
    throw "Expected first candidate '$ExpectFirstWord', got '$($first.word)'"
  }
  # Loaded-model assertion: the backend loader log must name the expected gguf (catches a
  # model-default fallback to the wrong bundled model).
  $runLog = @(Get-ChildItem -LiteralPath $dataDir -Filter "backend-run*.log" |
    Sort-Object LastWriteTime -Descending | Select-Object -First 1)[0]
  if (-not $runLog) { throw "no backend-run log in $dataDir" }
  $loadedLine = @(Select-String -LiteralPath $runLog.FullName -Pattern "llama_model_loader: loaded meta data .* from (.+\.gguf)" |
    Select-Object -First 1)
  if (-not $loadedLine) { throw "no llama_model_loader line in $($runLog.Name)" }
  $loadedName = (Split-Path $loadedLine.Matches[0].Groups[1].Value -Leaf)
  if ($loadedName -ne $ExpectLoadedModel) { throw "loaded model '$loadedName' != expected '$ExpectLoadedModel'" }
  # Restart round-trip: /api/backend/restart must retire the old process and the successor
  # must bind and serve (per-launch log names keep the redirect from being contended).
  # Retention regression (P2-1, non-vacuous): seed 5 later-named logs so the count exceeds
  # keep=5; the held log is the successor's (newest name, held by its live cmd redirect),
  # which becomes a deletion candidate; the guarded RetainLogs must skip the held file.
  1..5 | ForEach-Object {
    Set-Content -LiteralPath (Join-Path $dataDir ("backend-run-20991231_00000{0}.log" -f $_)) -Value "seed" -Encoding ASCII
  }
  $oldPid = $info.pid
  $restart = Invoke-RestMethod -Uri ($info.url + "/api/backend/restart") -Method Post -TimeoutSec 30
  $deadlineRestart = [DateTime]::UtcNow.AddSeconds(120)
  $newInfo = $null
  do {
    Start-Sleep -Milliseconds 500
    if (Test-Path -LiteralPath $discovery -PathType Leaf) {
      try { $c = Get-Content -LiteralPath $discovery -Raw | ConvertFrom-Json } catch { $c = $null }
      if ($c -and $c.pid -ne $oldPid) { $newInfo = $c }
    }
  } until ($newInfo -or [DateTime]::UtcNow -ge $deadlineRestart)
  if (-not $newInfo) { throw "restart: no successor backend within 120s (restarting=$($restart.restarting))" }
  $oldGone = $false
  $deadlineOld = [DateTime]::UtcNow.AddSeconds(15)
  do {
    Start-Sleep -Milliseconds 500
    $oldGone = -not [bool](Get-Process -Id $oldPid -ErrorAction SilentlyContinue)
  } until ($oldGone -or [DateTime]::UtcNow -ge $deadlineOld)
  if (-not $oldGone) { throw "restart: old backend pid $oldPid still alive" }
  $heldName = @(Get-ChildItem -LiteralPath $dataDir -Filter "backend-run-*.log" |
    Sort-Object Name -Descending | Select-Object -First 1).Name
  if (-not $heldName) { throw "retention: no backend-run log after restart" }
  if (-not (Test-Path -LiteralPath (Join-Path $dataDir $heldName))) {
    throw "retention: held log '$heldName' was deleted by the guarded RetainLogs"
  }
  $health2 = Invoke-RestMethod -Uri ($newInfo.url + "/api/ime/health") -Method Get -TimeoutSec 15
  # M26: model catalog + device availability truth on the successor process.
  $modelDir = Join-Path $root "backend/model"
  $models = Invoke-RestMethod -Uri ($newInfo.url + "/api/models") -Method Get -TimeoutSec 15
  $wantIds = if ($ExpectModelIds.Count) { @($ExpectModelIds | Sort-Object) } else {
    @(Get-ChildItem -LiteralPath $modelDir -Filter "*.gguf" | ForEach-Object Name | Sort-Object)
  }
  $gotIds = @($models.models | ForEach-Object id | Sort-Object)
  if (($gotIds -join ",") -ne ($wantIds -join ",")) {
    throw "api/models catalog mismatch: $($gotIds -join ',') vs $($wantIds -join ',')"
  }
  if (-not $ExpectDefaultModelId) { $ExpectDefaultModelId = $ModelName }
  if ($models.defaultId -ne $ExpectDefaultModelId) {
    throw "api/models defaultId '$($models.defaultId)' != '$ExpectDefaultModelId'"
  }
  $defEntry = @($models.models | Where-Object { $_.isDefault })
  if ($defEntry.Count -ne 1 -or $defEntry[0].id -ne $ExpectDefaultModelId) {
    throw "api/models isDefault entry != '$ExpectDefaultModelId'"
  }
  if (-not $ExpectCurrentModelId) { $ExpectCurrentModelId = $ExpectDefaultModelId }
  if ($models.current.id -ne $ExpectCurrentModelId) {
    throw "api/models current.id '$($models.current.id)' != '$ExpectCurrentModelId'"
  }
  if ([IO.Path]::GetFullPath([string]$models.catalogDir) -ne [IO.Path]::GetFullPath($modelDir)) {
    throw "api/models catalogDir '$($models.catalogDir)' != '$modelDir'"
  }
  # M26: device availability truth — the packages drop the NPU runtime, so the npu
  # entry must report available=false; cpu/igpu are available on this host.
  # Deterministic parse + bounded retry: the successor process had one transient
  # "cpu not available" observation (r3); keep the raw body in the failure message.
  $devicesRaw = $null
  $devMap = @{}
  for ($try = 0; $try -lt 3; $try++) {
    $devicesRaw = (Invoke-WebRequest -Uri ($newInfo.url + "/api/devices") -TimeoutSec 15).Content
    $devMap = @{}
    foreach ($d in @($devicesRaw | ConvertFrom-Json)) { $devMap[[string]$d.kind] = [bool]$d.available }
    if ($devMap.ContainsKey("cpu") -and $devMap["cpu"]) { break }
    Start-Sleep -Seconds 2
  }
  if (-not $devMap.ContainsKey("cpu") -or -not $devMap["cpu"]) { throw "api/devices: cpu not available (raw: $devicesRaw)" }
  if (-not $devMap.ContainsKey("npu") -or $devMap["npu"]) { throw "api/devices: npu should be unavailable (NPU runtime excluded)" }
  $igpuAvailable = $devMap.ContainsKey("igpu") -and $devMap["igpu"]

  # M26 save flow: POST the selection, restart, and prove the successor loads it.
  $selectLaunch = $null
  $quitPid = $newInfo.pid
  $quitUrl = $newInfo.url
  if ($SelectModelId) {
    $saved = Invoke-RestMethod -Uri ($newInfo.url + "/api/settings") -Method Post `
      -ContentType "application/json" -Body (@{ model = $SelectModelId } | ConvertTo-Json) -TimeoutSec 15
    if (-not $saved.modelSync.written) { throw "api/settings model save: modelSync.written false" }
    $restart2 = Invoke-RestMethod -Uri ($newInfo.url + "/api/backend/restart") -Method Post -TimeoutSec 30
    $deadlineSel = [DateTime]::UtcNow.AddSeconds(120)
    $selInfo = $null
    do {
      Start-Sleep -Milliseconds 500
      if (Test-Path -LiteralPath $discovery -PathType Leaf) {
        try { $c = Get-Content -LiteralPath $discovery -Raw | ConvertFrom-Json } catch { $c = $null }
        if ($c -and $c.pid -ne $newInfo.pid) { $selInfo = $c }
      }
    } until ($selInfo -or [DateTime]::UtcNow -ge $deadlineSel)
    if (-not $selInfo) { throw "select-model: no successor backend within 120s (restarting=$($restart2.restarting))" }
    $runLog2 = @(Get-ChildItem -LiteralPath $dataDir -Filter "backend-run*.log" |
      Sort-Object LastWriteTime -Descending | Select-Object -First 1)[0]
    if (-not $runLog2) { throw "select-model: no backend-run log in $dataDir" }
    $loadedLine2 = @(Select-String -LiteralPath $runLog2.FullName -Pattern "llama_model_loader: loaded meta data .* from (.+\.gguf)" |
      Select-Object -First 1)
    if (-not $loadedLine2) { throw "select-model: no llama_model_loader line in $($runLog2.Name)" }
    $loadedSel = (Split-Path $loadedLine2.Matches[0].Groups[1].Value -Leaf)
    if ($loadedSel -ne $SelectModelId) { throw "select-model: successor loaded '$loadedSel' != '$SelectModelId'" }
    $models2 = Invoke-RestMethod -Uri ($selInfo.url + "/api/models") -Method Get -TimeoutSec 15
    if ($models2.current.id -ne $SelectModelId) {
      throw "select-model: post-save current.id '$($models2.current.id)' != '$SelectModelId'"
    }
    $selectLaunch = @{
      Model            = $SelectModelId
      LoaderModel      = $loadedSel
      CurrentAfterSave = $models2.current.id
      NewPid           = $selInfo.pid
    }
    $quitPid = $selInfo.pid
    $quitUrl = $selInfo.url
  }
  # quit-for-update (spawn=0): graceful exit without relaunch; discovery removed.
  $quit = Invoke-RestMethod -Uri ($quitUrl + "/api/quit-for-update?spawn=0") -Method Post -TimeoutSec 10
  $deadlineQuit = [DateTime]::UtcNow.AddSeconds(20)
  $quitExited = $false
  do {
    Start-Sleep -Milliseconds 500
    $quitExited = -not [bool](Get-Process -Id $quitPid -ErrorAction SilentlyContinue)
  } until ($quitExited -or [DateTime]::UtcNow -ge $deadlineQuit)
  if (-not $quitExited) { throw "quit-for-update: pid $quitPid still alive" }
  $result = [PSCustomObject]@{
    Url = $info.url
    Health = ($health | ConvertTo-Json -Compress)
    CandidateCount = $candidates.candidates.Count
    FirstCandidate = $first.word
    ModelName = $ModelName
    Device = $Device
    LoadedModel = $loadedName
    Restart = @{
      OldPid = $oldPid; NewPid = $newInfo.pid; Url = $newInfo.url
      Health = ($health2 | ConvertTo-Json -Compress); OldExited = $oldGone
    }
    ModelApi = @{
      CatalogDir = [string]$models.catalogDir; ModelIds = $gotIds
      DefaultId = [string]$models.defaultId; CurrentId = [string]$models.current.id
    }
    DeviceApi = @{ Available = $devMap; IGpuAvailable = $igpuAvailable }
    SelectLaunch = $selectLaunch
    QuitForUpdate = @{ Pid = $quitPid; Exited = $quitExited; Respawn = [bool]$quit.spawn }
  }
  Write-Host ($result | ConvertTo-Json -Compress)
  return $result
} finally {
  if ($started) {
    $discoveryPid = $null
    if (Test-Path -LiteralPath $discovery -PathType Leaf) {
      try {
        $info = Get-Content -LiteralPath $discovery -Raw | ConvertFrom-Json
        $discoveryPid = $info.pid
      } catch { $discoveryPid = $null }
    }
    $processes = Get-Process -Name llm_ime_backend -ErrorAction SilentlyContinue | Where-Object {
      $_.Path -and [StringComparer]::OrdinalIgnoreCase.Equals($_.Path, $exe) -and
      ($_.Id -eq $discoveryPid -or $_.Id -notin $existingBackendIds)
    }
    foreach ($process in $processes) {
      # The quit-for-update check may leave a terminating-state process in the
      # -Name enumeration; Stop-Process on an already-exited pid is benign.
      Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
      Wait-Process -Id $process.Id -Timeout 10 -ErrorAction SilentlyContinue
    }
  }
  if ($null -ne $oldLaunch) { [IO.File]::WriteAllBytes($launch, $oldLaunch) }
  elseif (Test-Path -LiteralPath $launch) { Remove-Item -LiteralPath $launch -Force }
  if ($null -ne $oldEnv) { [IO.File]::WriteAllBytes($envFile, $oldEnv) }
  $env:APPDATA = $oldAppData
  $env:LOCALAPPDATA = $oldLocalAppData
  if (Test-Path -LiteralPath $dataDir) { Remove-Item -LiteralPath $dataDir -Recurse -Force -ErrorAction SilentlyContinue }
}
