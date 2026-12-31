# HWiNFO energy harness

Net energy per input character (**J/char**) for each inference device, using HWiNFO
power sensors with **active − idle background subtraction**. Replaces the
LibreHardwareMonitor/nvidia-smi path in `scripts/bench-energy.ps1` (which needs admin
and a signed driver) with HWiNFO shared memory, which is **read-only accessible
without elevation**.

## Files

- `HwInfo.cs` — read-only viewer of `Global\HWiNFO_SENS_SM2` (FILE_MAP_READ only).
- `hwinfo-lib.ps1` — dot-source; `Read-HwAll`, `Read-HwPowerSensors`, `Read-HwSensors`.
- `measure-energy-hwinfo.ps1` — the harness (idle baseline + per-device workload).
- `pipe-workload.mjs` — character-stream workload over the LIM1 named pipe (C++ backend).

## HWiNFO readiness (one-time)

1. Portable package extracted to `.tools/hwinfo` (official `hwi_860.zip`, hwinfo.com).
   A copy also lives at `D:\hwi_861_6130`.
2. `HWiNFO64.INI` must contain `[Settings]` `SensorsSM=1` (Shared Memory Support).
3. **Launching HWiNFO requires elevation** — its manifest is `requireAdministrator`
   (uiAccess). Start it from an elevated terminal, or via `cmd /c start "" HWiNFO64.exe`
   and approve the UAC prompt. `Start-Process` directly fails with "request not supported"
   because of the uiAccess trusted-location check; use the shell `start` path.
4. Once running, the shared memory is readable by **non-elevated** processes (read-only).
   Verify: `pwsh -File scripts/energy-hwinfo/measure-energy-hwinfo.ps1 -IdleOnly`.

The actual shared-memory name is `Global\HWiNFO_SENS_SM2` (not `..._SENSORS_SM2`).

## Sensor map (this machine: Core Ultra 9 185H + RTX 4090 Laptop + Intel NPU)

| Domain | HWiNFO label | Sensor |
|---|---|---|
| CPU package | `CPU Package Power` | CPU [#0] … Enhanced |
| CPU cores | `IA Cores Power` | CPU [#0] … Enhanced |
| Intel iGPU (GT) | `GT Cores Power` | CPU [#0] … Enhanced |
| Intel iGPU | `IGPU Power` | iGPU [#0]: Intel Arc Graphics |
| NVIDIA dGPU | `GPU Power` | dGPU [#2]: NVIDIA GeForce RTX 4090 Laptop |
| SoC / uncore | `System Agent Power` | CPU [#0] … Enhanced |

**NPU has no watt sensor** on this platform (only `NPU Clock` MHz / `NPU D3D Usage` %),
so NPU energy is inferred from the CPU package (NPU is inside the SoC).

## Device → net power (no double counting)

- `cpu`  = net(CPU Package Power)
- `igpu` = net(CPU Package Power) — GT/iGPU is *inside* the package; GT/IGPU marginal is
  reported as a cross-check only, never added.
- `npu`  = net(CPU Package Power) — NPU is inside the SoC.
- `dgpu` = net(CPU Package Power) + net(GPU Power [NVIDIA]) — discrete, outside the package.

`net = max(0, active − idle)`, idle = mean of fresh idle samples before and after the run.
`J/char = netW * WorkSec / chars`.

## Usage

```powershell
# idle baseline + sensor map only (no backend, no workload)
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/energy-hwinfo/measure-energy-hwinfo.ps1 -IdleOnly

# node HTTP backend
pwsh ... measure-energy-hwinfo.ps1 -Devices cpu,dgpu -Port 40012 -Ctx 512 -WorkSec 12

# future C++ pipe backend
pwsh ... measure-energy-hwinfo.ps1 -Devices cpu,igpu,npu `
  -BackendExe apps/backend-cpp/build-all/llm_ime_backend.exe -Pipe \\.\pipe\llm_ime_bench
```

Parameters: `-Devices cpu,igpu,npu,dgpu`, `-BackendExe`, `-Pipe`, `-Port`, `-Ctx`,
`-WorkSec`, `-IdleSecs`, `-Model`, `-OutDir`, `-IdleOnly`.

Results (json + txt) land in `.tools/energy-hwinfo/`. Each run uses an isolated
`LLM_IME_DATA_DIR` under the output dir, so live sessions and user data are never
touched. Only the backend the harness starts is stopped.

## Status

Idle-baseline sampling and sensor reading verified on this machine. The full per-device
workload bench is triggered by the main session once the C++ backend is ready.