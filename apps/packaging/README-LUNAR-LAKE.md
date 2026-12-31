# LLM IME development kit (C++ backend)

Source and tooling for building and testing the **C++ IME backend** (`apps/backend-cpp`)
on Intel Core Ultra (Meteor / Lunar Lake) NPU and Intel Arc iGPU, plus NVIDIA dGPU.
This is not an installer and ships no prebuilt backend binary; build on the target machine.
The production backend is fully C++ (the former node backend is no longer shipped). Mixed
input, shuangpin and prompt user words are ported to C++ (commit `28da29c`).

## Layout and included content

- `llm-ime/`: tracked source from `apps/backend-cpp`, `apps/server` (assets / shared types),
  `apps/ime`, `apps/web`, `apps/packaging`, `scripts`, `docs`, `packages`, `rime`, plus the root
  build configuration. Includes the C++ build/run scripts, bench/probe/Suzu scripts, the
  HWiNFO energy harness (`scripts/energy-hwinfo`), and `scripts/quit-for-update.ps1`.
- `models/MNN-Pocket-0.3B-GGUF/`: the Q4_1 MNN Pocket GGUF model (about 184 MiB).
- `.tools/openvino-2026.4.1/`: the complete extracted OpenVINO 2026.4.1 toolkit, at the path
  expected by `scripts/npu-env.ps1` (iGPU / NPU runtime and plugins).
- `.tools/llama-cpp-master/`: the llama.cpp **source** used by the C++ backend
  (`apps/backend-cpp/build-llama.ps1`), without build output.
- `checksums.txt`: SHA-256 hashes for every file in this kit.

## Deliberately excluded content

- `.git`, `.env`, `node_modules`, repository `dist`, all `apps/backend-cpp/build*` and
  `apps/ime/build*` output, and other generated binaries. No prebuilt `LlmIme.dll`, backend
  exe, web dist, or llama.cpp libraries are included.
- Visual Studio, CMake, Ninja, vcpkg, and the CUDA toolkit. Install them on the target.
- Suzu models / vocabularies / datasets, Qwen models, and the Q8_0 MNN model.

## Target prerequisites

1. Windows x64. PowerShell 7 (`pwsh`) on PATH.
2. Visual Studio 2022 17.x (or VS2026) with **Desktop development with C++**, MSVC x64 tools,
   and a Windows 10/11 SDK. CMake and Ninja from the VS C++ components are used by `npu-env.ps1`.
3. The included OpenVINO toolkit is build `2026.4.1.22982.07f9c262b05`; do not mix its DLLs with
   another OpenVINO installation.
4. For dGPU: an NVIDIA CUDA toolkit (13.x). `scripts/cuda-env.ps1` selects the newest installed
   toolkit and pins VS2022 for CUDA releases that reject VS2026.
5. Latest Intel NPU and Intel Arc graphics drivers. OpenVINO's NPU guide recommends NPU driver
   **32.0.100.3104 or newer** when execution fails.

`LLM_IME_TOOLS_ROOT`, `INTEL_OPENVINO_DIR`, `LLM_IME_CUDA_ROOT`, and `VCPKG_ROOT` override the
default toolchain locations. Keep the archive's sibling `.tools` layout if overrides are not used.

## Build the backend

From the extracted `lunar-lake-dev` directory, in a PowerShell 7 terminal:

```powershell
chcp.com 65001
cd llm-ime
# 1) Build the llama.cpp libraries for the devices you want (source is in ..\.tools\llama-cpp-master).
pwsh -NoProfile -ExecutionPolicy Bypass -File apps/backend-cpp/build-llama.ps1 -Variant cuda-openvino
# 2) Build the IME backend against those libraries.
pwsh -NoProfile -ExecutionPolicy Bypass -File apps/backend-cpp/build.ps1 -Variant all
```

Variants: `openvino` (iGPU+NPU, `build/`), `cuda` (dGPU, `build-cuda/`), `all` (cpu+igpu+npu+dgpu
in one binary, `build-all/`). The `all` backend needs the `cuda-openvino` llama.cpp tree. Both
scripts dot-source `scripts/npu-env.ps1` (MSVC + OpenVINO + cmake/ninja); `build.ps1` also
dot-sources `scripts/cuda-env.ps1` for CUDA variants. See `docs/backend-cpp.md` for details.

## Run inference (isolated, no live session touched)

`apps/backend-cpp/start.ps1` starts the backend with an explicit device and an isolated pipe:

```powershell
$env:LLM_IME_DATA_DIR = "$PWD\.local\dev-igpu"
pwsh -NoProfile -ExecutionPolicy Bypass -File apps/backend-cpp/start.ps1 -Device igpu -Pipe llm_ime_dev_igpu -Variant all
```

`-Device cpu|igpu|npu|dgpu` (cpp default is igpu, the energy-efficient choice). The backend
serves HTTP on `PORT` (default 40001) and the LIM1 pipe. From another terminal:

```powershell
Invoke-RestMethod http://127.0.0.1:40001/api/ime/health
Invoke-RestMethod http://127.0.0.1:40001/api/candidates -Method Post -ContentType "application/json" -Body '{"keys":"nihao"}'
Invoke-RestMethod http://127.0.0.1:40001/api/candidates -Method Post -ContentType "application/json" -Body '{"keys":"powershellmingling"}'
```

`nihao` should yield 你好; `powershellmingling` should yield the mixed-input powershell命令.
Check the startup log for the selected device; a healthy HTTP response alone does not prove
NPU/iGPU execution. NPU probability output can be model- and driver-dependent (validate logits).

## Energy efficiency (HWiNFO, net J/char)

`scripts/energy-hwinfo/measure-energy-hwinfo.ps1` measures net joules per input character with
active-minus-idle background subtraction, reading HWiNFO shared memory (read-only, no admin to
read; HWiNFO itself needs elevation to start, `SensorsSM=1`). See `scripts/energy-hwinfo/README.md`.
Caliber: `cpu/igpu/npu = net(CPU Package)`, `dgpu = net(CPU Package) + net(GPU Power)`. NPU has no
separate watt sensor on this platform, so it is accounted under the CPU package.

## Benchmarks and evaluation

`bench.mjs`, `bench-context.mjs`, `bench-maxctx.mjs`, `bench-probs.mjs` and the probe scripts are
included; override hardcoded model paths with `BENCH_MODEL` or the script-specific env var, and
isolate `LLM_IME_DATA_DIR` / `LLM_IME_PIPE`. The `suzu-*.mjs` scripts and `patch-suzu-gguf.py` are
included but their models/datasets are not (`SUZU_MODEL`, `SUZU_VOCAB`, `SUZU_EVAL_DATA`,
`SUZU_EVAL_WORK`). The 370-item node-parity table and measured energy results are recorded in
`docs/backend-cpp.md`.