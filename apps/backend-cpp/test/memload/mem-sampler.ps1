# Sample one process's memory counters into a CSV until it exits.
#   pwsh -File mem-sampler.ps1 -TargetPid 1234 -OutCsv sampler.csv [-IntervalMs 250]
# Columns: epoch_ms,beijing,private_bytes,working_set_bytes,handles,threads,
#          gpu_dedicated_bytes,gpu_shared_bytes,avail_mb,committed_mb
# GPU/memory counters are best effort (-1 when the counter set is unavailable).
# -IntervalMs is only the sleep between samples; each iteration also runs two
# Get-Counter calls (~1 s), so the measured gap is typically ~1.28 s median even
# when -IntervalMs 250 is passed. Slope/plateau math is timestamp-based, so the
# real gap does not bias results, but do not quote 250 ms as the sampling rate.
param(
  [Parameter(Mandatory)][int]$TargetPid,
  [Parameter(Mandatory)][string]$OutCsv,
  [int]$IntervalMs = 250
)
$ErrorActionPreference = "Continue"
[Console]::OutputEncoding = [Text.Encoding]::UTF8

function Get-Beijing([long]$epochMs) {
  $t = [DateTimeOffset]::FromUnixTimeMilliseconds($epochMs).ToOffset([TimeSpan]::FromHours(8))
  return $t.ToString("yyyy-MM-dd HH:mm:ss.fff")
}

"epoch_ms,beijing,private_bytes,working_set_bytes,handles,threads,gpu_dedicated_bytes,gpu_shared_bytes,avail_mb,committed_mb" |
  Set-Content -Path $OutCsv -Encoding ascii

while ($true) {
  $p = Get-Process -Id $TargetPid -ErrorAction SilentlyContinue
  if (-not $p) { break }
  try { $p.Refresh() } catch { }
  $epoch = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
  $handles = $p.HandleCount
  $threads = -1
  try { $threads = @($p.Threads).Count } catch { }
  $gpuD = -1; $gpuS = -1
  try {
    $c = Get-Counter "\GPU Process Memory(pid_$TargetPid)\Dedicated Usage",
                     "\GPU Process Memory(pid_$TargetPid)\Shared Usage" -ErrorAction Stop
    $gpuD = [math]::Round($c.CounterSamples[0].CookedValue)
    $gpuS = [math]::Round($c.CounterSamples[1].CookedValue)
  } catch { }
  $avail = -1; $commit = -1
  try {
    $m = Get-Counter "\Memory\Available MBytes", "\Memory\Committed Bytes" -ErrorAction Stop
    $avail = [math]::Round($m.CounterSamples[0].CookedValue)
    $commit = [math]::Round($m.CounterSamples[1].CookedValue)
  } catch { }
  ("{0},{1},{2},{3},{4},{5},{6},{7},{8},{9}" -f $epoch, (Get-Beijing $epoch),
    $p.PrivateMemorySize64, $p.WorkingSet64, $handles, $threads,
    $gpuD, $gpuS, $avail, $commit) | Add-Content -Path $OutCsv -Encoding ascii
  Start-Sleep -Milliseconds $IntervalMs
}