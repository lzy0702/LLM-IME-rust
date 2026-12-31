# Layer 3 per-keystroke energy benchmark harness (5-phase timing + 50ms trapezoidal integration).
# Strictly follows docs/superpowers/specs/2026-12-31-e2e-latency-energy-bench.md:
#   pre-idle (10s) -> warmup (3s, excluded) -> measure (30s) -> cooldown (3s, excluded) -> post-idle (10s)
# Option A non-overlapping power domains:
#   cpu  : net(CPU Package Power)
#   igpu : net(CPU Package Power)  [GT/IGPU recorded separately as cross-check only]
#   dgpu : net(CPU Package Power) + net(dGPU Power)
# Sensor source fallback order:
#   1. HWiNFO shared memory (Global\HWiNFO_SENS_SM2) -> sensorSource = "hwinfo-sm2"
#   2. nvidia-smi (dGPU power.draw)                -> sensorSource = "nvidia-smi"
#   3. Windows EMI counter (\Energy Meter(*)\Power) -> sensorSource = "windows-emi"
#   4. none                                         -> sensorSource = "none"
# PURE ASCII ONLY.
[CmdletBinding()]
param(
  [string]$Devices = "cpu",
  [ValidateSet("lim2", "lim1")]
  [string]$Protocol = "lim2",
  [ValidateSet("backend-pipe", "e2e-gui")]
  [string]$Scope = "backend-pipe",
  [ValidateSet("paced-150ms", "burst-70ms", "max-throughput")]
  [string]$Scenario = "paced-150ms",
  [string]$Pipe = "\\.\pipe\llm_ime",
  [string]$LabelPrefix = "bench",
  [int]$PreIdleSec = 10,
  [int]$WarmupSec = 3,
  [int]$MeasureSec = 30,
  [int]$CooldownSec = 3,
  [int]$PostIdleSec = 10,
  [int]$SampleMs = 50,
  [int]$Repeats = 3,
  [string]$OutDir = ""
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
if (-not $OutDir) { $OutDir = Join-Path $RepoRoot ".tools/bench" }
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

$hwLib = Join-Path $RepoRoot "scripts/energy-hwinfo/hwinfo-lib.ps1"
$hasHwInfo = $false
if (Test-Path $hwLib) {
  try {
    . $hwLib
    $probe = Read-HwAll
    if ($probe) { $hasHwInfo = $true }
  } catch {
    $hasHwInfo = $false
  }
}

$hasNvidiaSmi = [bool](Get-Command nvidia-smi -ErrorAction SilentlyContinue)
$sensorSource = "none"
if ($hasHwInfo) {
  $sensorSource = "hwinfo-sm2"
} elseif ($hasNvidiaSmi) {
  $sensorSource = "nvidia-smi"
} else {
  try {
    $emiProbe = Get-Counter "\Energy Meter(*)\Power" -ErrorAction Stop
    if ($emiProbe -and $emiProbe.CounterSamples.Count -gt 0) {
      $sensorSource = "windows-emi"
    }
  } catch {
    $sensorSource = "none"
  }
}

if ($sensorSource -eq "none") {
  Write-Warning "No power sensor readable (HWiNFO SM2 / nvidia-smi / Windows EMI). Recording zeros."
} else {
  Write-Host "Using power sensorSource: $sensorSource"
}

function Read-PowerSnapshot {
  $snap = @{
    pkg  = $null
    dgpu = $null
    gt   = $null
    temp = $null
  }
  if ($sensorSource -eq "hwinfo-sm2") {
    $s = Read-HwSensors
    if ($s) {
      if ($s.ContainsKey("CPU Package Power")) { $snap.pkg = [double]$s["CPU Package Power"] }
      if ($s.ContainsKey("GPU Power")) { $snap.dgpu = [double]$s["GPU Power"] }
      if ($s.ContainsKey("GT Cores Power")) { $snap.gt = [double]$s["GT Cores Power"] }
      elseif ($s.ContainsKey("IGPU Power")) { $snap.gt = [double]$s["IGPU Power"] }
    }
  } elseif ($sensorSource -eq "nvidia-smi") {
    try {
      $raw = (& nvidia-smi --query-gpu=power.draw,temperature.gpu --format=csv,noheader,nounits | Select-Object -First 1)
      if ($raw) {
        $parts = $raw.Split(",")
        if ($parts.Length -ge 1) { $snap.dgpu = [double]($parts[0].Trim()) }
        if ($parts.Length -ge 2) { $snap.temp = [double]($parts[1].Trim()) }
      }
    } catch { }
  } elseif ($sensorSource -eq "windows-emi") {
    try {
      $c = Get-Counter "\Energy Meter(*)\Power" -ErrorAction Stop
      foreach ($cs in $c.CounterSamples) {
        if ($cs.InstanceName -match "cpu|package|total") {
          $snap.pkg = [double]$cs.CookedValue / 1000.0
          break
        }
      }
    } catch { }
  }
  return $snap
}

function Sample-Phase([int]$DurationSec, [int]$IntervalMs) {
  $pkg = New-Object System.Collections.Generic.List[object]
  $dgpu = New-Object System.Collections.Generic.List[object]
  $gt = New-Object System.Collections.Generic.List[object]
  $maxTemp = $null
  $tStart = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.Elapsed.TotalSeconds -lt $DurationSec) {
    $tMs = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    $snap = Read-PowerSnapshot
    if ($null -ne $snap.pkg) { $pkg.Add([pscustomobject]@{ tMs = $tMs; watts = $snap.pkg }) }
    if ($null -ne $snap.dgpu) { $dgpu.Add([pscustomobject]@{ tMs = $tMs; watts = $snap.dgpu }) }
    if ($null -ne $snap.gt) { $gt.Add([pscustomobject]@{ tMs = $tMs; watts = $snap.gt }) }
    if ($null -ne $snap.temp) {
      if ($null -eq $maxTemp -or $snap.temp -gt $maxTemp) { $maxTemp = $snap.temp }
    }
    Start-Sleep -Milliseconds $IntervalMs
  }
  $tEnd = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
  return @{
    tStartMs = $tStart
    tEndMs   = $tEnd
    pkg      = $pkg.ToArray()
    dgpu     = $dgpu.ToArray()
    gt       = $gt.ToArray()
    maxTempC = $maxTemp
  }
}

$powerPlan = ""
try { $powerPlan = (& powercfg /getactivescheme) -join " " } catch { }
$acPower = $null
try {
  $bat = Get-CimInstance -Namespace root\wmi -ClassName BatteryStatus -ErrorAction Stop | Select-Object -First 1
  if ($bat) { $acPower = [bool]$bat.PowerOnline }
} catch { }

$nodeScript = Join-Path $PSScriptRoot "keystroke-pipe-bench.mjs"
$corpusPath = Join-Path $PSScriptRoot "corpus-keystrokes.json"
$analyzeScript = Join-Path $PSScriptRoot "analyze-bench.mjs"
$runFiles = @()

foreach ($dev in $Devices.Split(",")) {
  $dev = $dev.Trim().ToLowerInvariant()
  if (-not $dev) { continue }

  for ($rep = 1; $rep -le $Repeats; $rep++) {
    $label = "{0}-{1}-{2}-{3}-r{4}" -f $LabelPrefix, $Protocol, $dev, $Scenario, $rep
    Write-Host "=== [$label] pre-idle ${PreIdleSec}s ==="
    $pre = Sample-Phase -DurationSec $PreIdleSec -IntervalMs $SampleMs

    $workloadJob = $null
    $e2eExe = Join-Path $OutDir "E2eKeystrokeProbe.exe"
    $totalWorkSec = $WarmupSec + $MeasureSec + $CooldownSec

    if ($Scope -eq "backend-pipe") {
      $psi = New-Object System.Diagnostics.ProcessStartInfo
      $psi.FileName = "node"
      $psi.Arguments = ('"{0}" --pipe "{1}" --protocol {2} --corpus "{3}" --scenario {4} --stdin-control' -f $nodeScript, $Pipe, $Protocol, $corpusPath, $Scenario)
      $psi.UseShellExecute = $false
      $psi.RedirectStandardInput = $true
      $psi.RedirectStandardOutput = $true
      $psi.RedirectStandardError = $false
      $proc = [System.Diagnostics.Process]::Start($psi)
    } else {
      $csPath = Join-Path $PSScriptRoot "E2eKeystrokeProbe.cs"
      if (-not (Test-Path $e2eExe)) {
        Add-Type -Path $csPath -OutputAssembly $e2eExe -OutputType ConsoleApplication
      }
      $psi = New-Object System.Diagnostics.ProcessStartInfo
      $psi.FileName = $e2eExe
      $psi.Arguments = "--keys nihao --rounds 20 --interval-ms 150 --burst-interval-ms 70"
      $psi.UseShellExecute = $false
      $psi.RedirectStandardOutput = $true
      $psi.RedirectStandardError = $false
      $proc = [System.Diagnostics.Process]::Start($psi)
    }

    Write-Host "=== [$label] warmup ${WarmupSec}s (excluded) ==="
    Start-Sleep -Seconds $WarmupSec

    if ($Scope -eq "backend-pipe") {
      $proc.StandardInput.WriteLine("START")
      $proc.StandardInput.Flush()
    }

    Write-Host "=== [$label] measure ${MeasureSec}s (sampling ${SampleMs}ms) ==="
    $active = Sample-Phase -DurationSec $MeasureSec -IntervalMs $SampleMs

    if ($Scope -eq "backend-pipe") {
      $proc.StandardInput.WriteLine("STOP")
      $proc.StandardInput.Flush()
      $proc.StandardInput.Close()
    }

    Write-Host "=== [$label] cooldown ${CooldownSec}s (excluded) ==="
    Start-Sleep -Seconds $CooldownSec

    $stdout = $proc.StandardOutput.ReadToEnd()
    $proc.WaitForExit(15000) | Out-Null

    Write-Host "=== [$label] post-idle ${PostIdleSec}s ==="
    $post = Sample-Phase -DurationSec $PostIdleSec -IntervalMs $SampleMs

    $workload = $null
    try { $workload = $stdout.Trim() | ConvertFrom-Json } catch { $workload = $null }

    $domainsObj = [ordered]@{
      pkg = [ordered]@{
        preIdleSamples  = $pre.pkg
        activeSamples   = $active.pkg
        postIdleSamples = $post.pkg
      }
    }
    if ($dev -eq "dgpu" -and ($pre.dgpu.Count -gt 0 -or $active.dgpu.Count -gt 0)) {
      $domainsObj["dgpu"] = [ordered]@{
        preIdleSamples  = $pre.dgpu
        activeSamples   = $active.dgpu
        postIdleSamples = $post.dgpu
      }
    }
    if ($dev -eq "igpu" -and ($active.gt.Count -gt 0)) {
      # Recorded for cross-check only; never added to pkg.
      $domainsObj["gt_crosscheck"] = [ordered]@{
        preIdleSamples  = $pre.gt
        activeSamples   = $active.gt
        postIdleSamples = $post.gt
      }
    }

    $runObj = [ordered]@{
      label         = $label
      protocol      = $Protocol
      device        = $dev
      scope         = $Scope
      scenario      = $Scenario
      sensorSource  = $sensorSource
      tStartMs      = $active.tStartMs
      tEndMs        = $active.tEndMs
      durationSec   = [Math]::Round(($active.tEndMs - $active.tStartMs) / 1000.0, 3)
      physicalKeys  = $(if ($workload -and $null -ne $workload.physicalKeys) { $workload.physicalKeys } else { 0 })
      completedKeys = $(if ($workload -and $null -ne $workload.completedKeys) { $workload.completedKeys } else { 0 })
      cancelledKeys = $(if ($workload -and $null -ne $workload.cancelledKeys) { $workload.cancelledKeys } else { 0 })
      commits       = $(if ($workload -and $null -ne $workload.commits) { $workload.commits } else { 0 })
      chars         = $(if ($workload -and $null -ne $workload.chars) { $workload.chars } else { 0 })
      candP50       = $(if ($workload -and $null -ne $workload.candP50) { $workload.candP50 } else { 0 })
      candP95       = $(if ($workload -and $null -ne $workload.candP95) { $workload.candP95 } else { 0 })
      candP99       = $(if ($workload -and $null -ne $workload.candP99) { $workload.candP99 } else { 0 })
      powerPlan     = $powerPlan
      acPower       = $acPower
      maxTempC      = $active.maxTempC
      domains       = $domainsObj
    }

    $outPath = Join-Path $OutDir ("{0}-{1}.json" -f $label, (Get-Date -Format "yyyyMMdd-HHmmss"))
    ($runObj | ConvertTo-Json -Depth 6) | Set-Content -Path $outPath -Encoding ASCII
    $runFiles += $outPath
    Write-Host "Saved Layer 3 run: $outPath"
  }
}

if ($runFiles.Count -gt 0) {
  $reportPath = Join-Path $OutDir ("report-{0}-{1}.md" -f $LabelPrefix, (Get-Date -Format "yyyyMMdd-HHmmss"))
  & node $analyzeScript @runFiles --out $reportPath
  Write-Host "Generated Markdown report: $reportPath"
}
