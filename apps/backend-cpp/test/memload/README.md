# Memory A/B harness (dependency-upgrade verification)

Scripts for the old-vs-new backend stack memory/latency comparison
(llama.cpp b80ec40 + OpenVINO 2026.4.1 vs llama.cpp v1.1.1 + OpenVINO 2026.5.1).
Large outputs (CSVs, logs, build trees) live outside the repo, under
`<verify-root>\memory-upgrade` by default.

| Script | Purpose |
|---|---|
| `build-stack.ps1` | Build llama.cpp `<Commit>` + backend into isolated trees (no writes under the read-only tool caches). |
| `run-memload.ps1` | Run one A/B load against one build: isolated backend instance + `mem_load.exe` pipe workload (phases A-E) + in-process engine workload (400 iterations), with a process-memory sampler. |
| `mem-sampler.ps1` | Standalone process sampler used by `run-memload.ps1`. `-IntervalMs` is the sleep between samples; each iteration also spends ~1 s in `Get-Counter`, so the measured gap is ~1.28 s median even at `-IntervalMs 250`. Analysis is timestamp-based, so the real gap does not bias slopes. |
| `run-existing-tests.ps1` | Run `ime_dict_test` / `ime_cand_test` / `ime_probe` / `ime_test_client` against an isolated instance of one build. |
| `compare.py` | Analyze two labels: per-phase latency/errors, memory slope/plateau, top-1 agreement, engine memory. Writes `compare-<old>-vs-<new>.md/.json`. Engine error counts come from real evidence (CSV `err` column, else the `engine-console-<label>.log` summary, else the `run-info-<label>.json` exit code) and are `null`/`(unknown)` when no evidence exists. Phase D's single idle-end marker is expanded back to the preceding phase's end so the idle gap is analysed. |
| `quick-stats.py` | Single-label version of the `compare.py` analysis. |
| `selftest-compare.py` | Synthetic-data self-test for the `compare.py` analysis (slope units, engine-error evidence chain, phase-D window). No backend needed; exit 0 = all checks pass. |

Workload driver: `../mem_load.cpp` (CMake target `mem_load`, built by
`apps/backend-cpp/build.ps1`). The live backend (`\\.\pipe\llm_ime_s1`) is never
touched; each run gets its own pipe, port, data dir and OpenVINO cache.

Typical sequence (Windows, pwsh 7):

```powershell
# 1. Build the new stack into isolated trees (v1.1.1 + OV 2026.5.1 defaults).
pwsh -File build-stack.ps1 -Tarball <pre-staged>\llama-1579b025....tar.gz

# 2. Per-label loads (old build, new build; cpu and igpu).
pwsh -File run-memload.ps1 -Label old-igpu  -Device igpu -BuildDir <old build>  -OvLibs <old ov libs>
pwsh -File run-memload.ps1 -Label old-cpu   -Device cpu  -BuildDir <old build>  -OvLibs <old ov libs>
pwsh -File run-memload.ps1 -Label new-igpu  -Device igpu -BuildDir <new build>  -OvLibs "<ov release dir>;<tbb dir>"
pwsh -File run-memload.ps1 -Label new-cpu   -Device cpu  -BuildDir <new build>  -OvLibs "<ov release dir>;<tbb dir>"

# 3. Existing backend tests against each build.
pwsh -File run-existing-tests.ps1 -Label old -BuildDir <old build> -OvLibs <old ov libs> -Device igpu
pwsh -File run-existing-tests.ps1 -Label new -BuildDir <new build> -OvLibs "<ov release dir>;<tbb dir>" -Device igpu

# 4. Analysis.
python compare.py <verify-root>\memory-upgrade old-igpu new-igpu
python compare.py <verify-root>\memory-upgrade old-cpu new-cpu
python quick-stats.py <verify-root>\memory-upgrade old-ship
```