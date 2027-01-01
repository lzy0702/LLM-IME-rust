# 3-Layer Zero-Intrusion E2E Keystroke Latency & Energy Benchmark Runbook

This runbook documents how to run the benchmark suite in `scripts/bench/` on a local Windows machine to compare:

| Group | Frontend (`LlmIme.dll`) | Backend (`llm_ime_backend.exe`) | Protocol | Devices |
| --- | --- | --- | --- | --- |
| **C++ baseline** | `apps/ime` | `apps/backend-cpp` | `lim1` | `cpu`, `igpu` (OpenVINO), `dgpu` (CUDA) |
| **Phase 1 mixed** *(historical, removed in Stage 2.5)* | `apps/ime-rs` | `apps/backend-cpp` | `lim1` | `cpu` |
| **Phase 2 pure Rust** | `apps/ime-rs` | `apps/backend-rs` | `lim2` | `cpu`, `igpu` (Vulkan), `dgpu` (CUDA/Vulkan) |

All three layers are strictly **black-box** and require **zero** modifications to Release binaries.

---

## 1. Prerequisites

- **PowerShell 7 (`pwsh`)** and **Node.js 22+**.
- **HWiNFO64** (recommended for accurate `CPU Package Power` + `dGPU Power` readings):
  - Enable **Shared Memory Support** (`SensorsSM=1` in `HWiNFO64.INI`).
  - Leave HWiNFO64 sensors window running during energy runs.
  - Reading `Global\HWiNFO_SENS_SM2` is read-only and requires no elevation in the benchmark script.
  - If HWiNFO64 is unavailable, `measure-keystroke-energy.ps1` automatically falls back to `nvidia-smi` (dGPU only) or Windows EMI counters and records the source in `sensorSource`.
- **Machine state for energy measurements**:
  - Plug in AC power, close background browsers/builds/updaters.
  - Use a consistent Windows power plan (automatically recorded via `powercfg /getactivescheme`).

---

## 2. Build Release Binaries

Build the target variant on Windows before running benchmarks (do not add any diagnostic flags):

```powershell
# Phase 2 pure LIM2 Rust stack (Option A: CPU + Vulkan + CUDA)
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/build-release-matrix.ps1
```

Start the backend under test on an isolated pipe (e.g. `\\.\pipe\llm_ime_bench`) and confirm it is ready.

---

## 3. Layer 1: End-to-End Black-Box Keystroke Latency

Measures in-process QPC timing against an unmodified Release `LlmIme.dll` hosted inside a minimal Win32 `EDIT` control:
- `t_preedit`: `SendInput` -> `EN_CHANGE`
- `t_candidate_ready`: `SendInput` -> `EVENT_OBJECT_IME_CHANGE` / `EVENT_OBJECT_IME_SHOW`
- `t_presented` (optional `-MeasureDwmPresent`): includes `DwmFlush()`
- `t_commit`: `SendInput(Space)` -> `EVENT_OBJECT_IME_HIDE` / text update
- `t_burst_tail`: last key of a `70ms` burst -> final candidate update

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/bench/measure-e2e-latency.ps1 `
  -Keys "nihao" `
  -Rounds 10 `
  -IntervalMs 150 `
  -BurstIntervalMs 70 `
  -MeasureDwmPresent `
  -Label "phase2-cpu"
```

Outputs JSON to `.tools/bench/phase2-cpu-<timestamp>.json`.

---

## 4. Layer 2: Incremental Keystroke Pipe Benchmark

Drives the deterministic 3-slice corpus (`scripts/bench/corpus-keystrokes.json`: `daily_cn`, `jianpin`, `mixed_en`) over a **single persistent connection**.

### Phase 2 Rust backend (`--protocol lim2`)
```powershell
node scripts/bench/keystroke-pipe-bench.mjs `
  --pipe \\.\pipe\llm_ime_bench `
  --protocol lim2 `
  --scenario burst-70ms `
  --ctx-depth ctx-warm-512 `
  --rounds 3 `
  --out .tools/bench/pipe-phase2-burst.json
```

### Legacy C++ backend (`--protocol lim1`)
```powershell
node scripts/bench/keystroke-pipe-bench.mjs `
  --pipe \\.\pipe\llm_ime_bench `
  --protocol lim1 `
  --scenario burst-70ms `
  --ctx-depth ctx-warm-512 `
  --rounds 3 `
  --out .tools/bench/pipe-cpp-burst.json
```

Scenarios:
- `paced-150ms`: steady typing (~400 keys/min)
- `burst-70ms`: fast burst (~850 keys/min) sending in-band `CancelGeneration` on `lim2`
- `max-throughput`: zero-delay sequential queries to maximize power SNR

### macOS Apple Silicon (`feat/macos-arm64`, UDS `--protocol lim2`)
```bash
node scripts/bench/keystroke-pipe-bench.mjs \
  --pipe "$HOME/Library/Application Support/llm-ime/runtime/lim2.sock" \
  --protocol lim2 \
  --scenario burst-70ms \
  --rounds 3
```

---

## 5. Layer 3: Per-Keystroke Energy Benchmark (Option A Domains)

Uses strict 5-phase timing:
`pre-idle (10s) -> warmup (3s, excluded) -> measure (30s) -> cooldown (3s, excluded) -> post-idle (10s)`
with `50ms` (20 Hz) trapezoidal numerical integration and a **15% idle drift guard** (`noisy: true` if exceeded).

Non-overlapping Option A power domains:
- `cpu`: `net(CPU Package Power)`
- `igpu`: `net(CPU Package Power)` (`GT Cores Power` / `IGPU Power` recorded separately as `gt_crosscheck`, never summed)
- `dgpu`: `net(CPU Package Power) + net(dGPU Power)`

```powershell
# Backend pipe scope (high SNR for cpu / igpu / dgpu comparisons)
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/bench/measure-keystroke-energy.ps1 `
  -Devices cpu,igpu,dgpu `
  -Protocol lim2 `
  -Scope backend-pipe `
  -Scenario paced-150ms `
  -Pipe \\.\pipe\llm_ime_bench `
  -LabelPrefix "phase2" `
  -Repeats 3

# Full-stack E2E GUI scope (includes TSF + D2D + IPC overhead)
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/bench/measure-keystroke-energy.ps1 `
  -Devices cpu `
  -Protocol lim2 `
  -Scope e2e-gui `
  -Scenario paced-150ms `
  -LabelPrefix "phase2-gui" `
  -Repeats 3
```

Key metrics:
- `mJ/physical_key` = `1000 * E_net / physicalKeys`
- `mJ/completed_key` = `1000 * E_net / completedKeys`
- `J/char` = `E_net / chars` (comparable to historical `docs/backend-cpp.md` numbers)

---

## 6. Generating Comparison Reports

Combine any number of JSON run files into a single Markdown comparison table:

```powershell
node scripts/bench/analyze-bench.mjs `
  .tools/bench/cpp-*.json `
  .tools/bench/phase1-*.json `
  .tools/bench/phase2-*.json `
  --out .tools/bench/ab-report.md
```

Any run flagged `NOISY` exceeded the 15% idle drift guard and should be re-run when the machine is idle.

---

## 7. Self-Test (Linux or Windows)

```bash
node --test scripts/bench/analyze-bench.test.mjs
```

---

## 8. Published Benchmark Results

- **2027-01-01 — Phase 2 vs Phase 2B (`MiniCPM5-1B-Q4_K_M.gguf`, CPU / Vulkan iGPU / CUDA dGPU)**
  - Report: [`docs/benchmarks/2027-01-01-phase2-vs-phase2b-minicpm5.md`](../../docs/benchmarks/2027-01-01-phase2-vs-phase2b-minicpm5.md)
  - Sanitized summary JSON: [`docs/benchmarks/2027-01-01-phase2-vs-phase2b-minicpm5-summary.json`](../../docs/benchmarks/2027-01-01-phase2-vs-phase2b-minicpm5-summary.json)
