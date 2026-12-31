# HWiNFO shared-memory reader (read-only, no admin needed for reading).
# Shared memory name: Global\HWiNFO_SENS_SM2 (created by HWiNFO with SensorsSM=1).
# Layout (HWiNFO v8.6x, verified empirically):
#   header uint32[12]: [0]=sig "HWiS" [1]=version [2]=revision [3]=poll/time
#     [5]=offset_section1 [6]=size_element1 [7]=count_section1  (sensors)
#     [8]=offset_section2 [9]=size_element2 [10]=count_section2 (readings)
#   sensor element: +0 sensor handle, +8 nameUser[128] (array index = sensor id)
#   reading element: +0 category, +4 sensorIndex, +8 readingID, +12 labelUser[128],
#     +140 labelOrig[128], +268 unit[16], +284 value(double), +292 min, +300 max, +308 avg
Add-Type -Path (Join-Path $PSScriptRoot "HwInfo.cs")

function Read-HwRaw {
  return [HwInfo]::ReadAll()
}

function Read-HwAll {
  # Returns @{ Sensors = @{idx -> name}; Readings = @(@{sensor; label; unit; value; min; max; avg}) }
  $b = [HwInfo]::ReadAll()
  if ($b.Length -lt 48) { return $null }
  $off1 = [BitConverter]::ToUInt32($b, 20); $size1 = [BitConverter]::ToUInt32($b, 24); $cnt1 = [BitConverter]::ToUInt32($b, 28)
  $off2 = [BitConverter]::ToUInt32($b, 32); $size2 = [BitConverter]::ToUInt32($b, 36); $cnt2 = [BitConverter]::ToUInt32($b, 40)
  function _Str([byte[]]$bb, [int]$o, [int]$m) {
    $e = $o; while ($e -lt $o+$m -and $bb[$e] -ne 0) { $e++ }
    return [System.Text.Encoding]::UTF8.GetString($bb, $o, $e-$o)
  }
  $sensors = @{}
  for ($i = 0; $i -lt $cnt1; $i++) {
    $s = $off1 + $i*$size1
    if ($s + 136 -gt $b.Length) { break }
    $sensors[$i] = (_Str $b ($s+8) 128)
  }
  $readings = @()
  for ($i = 0; $i -lt $cnt2; $i++) {
    $e = $off2 + $i*$size2
    if ($e + 316 -gt $b.Length) { break }
    $si = [int][BitConverter]::ToUInt32($b, $e+4)
    $readings += [pscustomobject]@{
      sensorIdx = $si
      sensor    = $(if ($sensors.ContainsKey($si)) { $sensors[$si] } else { "sensor#$si" })
      label     = (_Str $b ($e+12) 128)
      unit      = (_Str $b ($e+268) 16)
      value     = [BitConverter]::ToDouble($b, $e+284)
      min       = [BitConverter]::ToDouble($b, $e+292)
      max       = [BitConverter]::ToDouble($b, $e+300)
      avg       = [BitConverter]::ToDouble($b, $e+308)
    }
  }
  return @{ Sensors = $sensors; Readings = $readings }
}

function Read-HwPowerSensors {
  # All readings whose unit is W (watts). Robust to index shifts: keyed by label+sensor.
  $all = Read-HwAll
  if (-not $all) { return $null }
  return @($all.Readings | Where-Object { $_.unit -eq "W" })
}

function Read-HwSensors {
  # Compatibility helper: name -> value for a fixed set of power domains (Watts).
  $want = @("CPU Package Power","IA Cores Power","GT Cores Power","Total DRAM Power","System Agent Power","IGPU Power","GPU Power")
  $res = @{}
  $power = Read-HwPowerSensors
  if (-not $power) { return $res }
  foreach ($r in $power) {
    if ($want -contains $r.label -and -not $res.ContainsKey($r.label)) { $res[$r.label] = $r.value }
  }
  return $res
}