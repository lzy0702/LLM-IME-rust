# LLM IME portable package ({{VERSION}})

This package contains the TSF frontend, the C++ backend (`llm_ime_backend.exe`), web admin, dictionaries, the OpenVINO 2026.5.1 runtime, and the model set described below. No repository checkout, Node.js, or separate runtime install is required.

{{VERSION}} ships as a model matrix built from one commit: `mnn` (MNN-Pocket-0.3B-Instruct Q4_1 only), `cpm5` (MiniCPM5-1B Q4_K_M only), and `dual` (both). Matrix packages carry no PDB files and no CUDA runtime; the binary has cpu/igpu devices (the CUDA device is not compiled in, and the NPU runtime is excluded — an `npu` request maps to cpu). The CPU baseline is AVX2 with runtime ISA dispatch — no AVX-512/AMX requirement; target Intel CPU/iGPU.

<!-- BUNDLED-MODELS -->

## Install

For manual installation:

1. Extract `llm-ime-{{VERSION}}-x64-<set>.7z` to a directory.
2. Open a PowerShell 7 terminal in that directory. The default scope needs no administrator.
3. Run:

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

The default scope is **CurrentUser**: the target is `%LOCALAPPDATA%\Programs\llm-ime` and no UAC prompt appears. An interactive terminal offers "install for the current user / for all users"; `-NonInteractive` (or redirected stdin) selects CurrentUser without prompting. `-Scope AllUsers` keeps the machine-wide install (target `%ProgramFiles%\llm-ime`). When the terminal is not elevated, `install.ps1` re-launches itself elevated through a UAC prompt: the child pins `-Scope AllUsers` (it never re-asks), carries the resolved `-InstallDir` plus `-LockedFileAction`/`-SkipPrecompile`/`-NonInteractive`, keeps its window open until Enter so the result stays visible, and the caller exits with the child's exit code; declining the prompt exits non-zero with a message. CurrentUser never elevates. An already-elevated terminal installs directly, and `install-sfx.ps1` re-launches itself elevated for AllUsers the same way. To use another directory:

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -InstallDir "D:\Apps\llm-ime"
```

`install.ps1` executes by default; `-DryRun` prints the plan and changes nothing (exit 0). `-Execute` is still accepted as a compatibility no-op for older callers. The installer registers LLM IME for the current user (per-user COM/TSF registration plus the current-user keyboard profile; the default IME is not switched) and starts the backend with the packaged model; an unelevated CurrentUser install launches it directly, an elevated install de-elevates it through a temporary scheduled task as before. `-LockedFileAction` decides what happens when the old `LlmIme.dll` or backend files are still held by running processes: `Prompt` (default — an interactive terminal asks kill/schedule/abort, a non-interactive one aborts), `KillProcesses` (stops the backend and kills the detected holders; system-critical processes are never killed), `ScheduleAfterReboot` (leaves them running, renames the old files aside and schedules their deletion after sign-out/reboot), `Abort` (changes nothing, exit 1). Overwrite installs use the same logic: locked old files are renamed aside before the new ones land, so the tree is never left half-new/half-old. `-SkipPrecompile` skips the OpenVINO precompile pass.

## Uninstall

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\uninstall.ps1
```

Use the same `-InstallDir` when a custom directory was used; the scope is read from `install-state.json` inside the install directory. `uninstall.ps1` executes by default; `-DryRun` prints the removal plan and changes nothing. When the effective scope (`-Scope` or `install-state.json`) is AllUsers and the terminal is not elevated, `uninstall.ps1` likewise re-launches itself elevated through a UAC prompt — same child contract as `install.ps1`: window stays open until Enter, the caller exits with the child's exit code, and a declined prompt exits non-zero. Unregistration, the uninstall registry entry and program files are removed; user data under `%LOCALAPPDATA%\llm-ime` is preserved unless `-RemoveUserData` is given. Uninstall completes while the old IME is still loaded by other processes: the backend is stopped, the keyboard profile is disabled, TSF/COM is unregistered and the tree is deleted; files that stay locked follow `-LockedFileAction` exactly as during install (`KillProcesses` kills the detected holders, `ScheduleAfterReboot` deletes the remainders after sign-out/reboot, `Abort` fails with the remaining items listed). Repeating the uninstall is idempotent (exit 0 when nothing remains); a failure exits non-zero and lists every remainder.

## Devices

The default is CPU. Edit `backend\backend-launch.env` before starting the backend:

- `LLM_IME_DEVICE=cpu`: CPU backend (ggml-cpu, AVX2 baseline).
- `LLM_IME_DEVICE=igpu`: Intel integrated GPU through OpenVINO (`GPU.0`).
- `LLM_IME_DEVICE=npu`: maps to cpu in these packages (the NPU runtime is not shipped); the backend's own log records the CPU device.

The device can also be selected on the admin page (`/admin`, "推理设备"). The choice is persisted to `backend-launch.env` inside the session data directory (`%LOCALAPPDATA%\llm-ime\sessions\<SessionId>`), which overrides the package-level `backend\backend-launch.env`, and takes effect after the backend restarts ("应用并重启后端" on the same page).

The OpenVINO runtime ships under `backend\openvino` (iGPU plugin plus TBB; the NPU plugin/compiler/loader/VM runtime and the TBB debug DLLs are excluded); the launcher prepends it to `PATH`.

## OpenVINO cache and precompile

The launcher sets `GGML_OPENVINO_CACHE_DIR` / `GGML_OPENVINO_COMPILED_MODEL_CACHE_DIR` to
`<data dir>\ov-cache` (`LLM_IME_OV_CACHE` overrides). `install.ps1` precompiles the iGPU
graph once (`LLM_IME_PRECOMPILE=1`), so the first real launch imports it instead of compiling.
Driver or OpenVINO updates invalidate the blobs automatically: the manifest checks the OpenVINO
build number and the importer falls back to a fresh compile when a blob is rejected.

## Model selection

`backend\model-default.txt` names the default model file under `backend\model`. The launcher
(`start-backend-hidden.vbs`) resolves it into `LLM_IME_MODEL`; `install.ps1` precompiles the
OpenVINO graphs for the same default. To run a different bundled (or replaced) model, put an
`LLM_IME_MODEL=<full path to a .gguf>` line into `backend\backend-launch.env` (package level) or
into the per-session `backend-launch.env` in the data directory — those files load after the
launcher default and win — then restart the backend.

Dictionaries live in `backend\assets` (dict/pinyin/charset) and the admin page in `backend\web`; the launcher exports `LLM_IME_ASSETS` and `LLM_IME_WEB_DIST` accordingly. The admin page exposes the context length setting (1024–8192, default 4096) and shows the context slot count read-only, fixed at 1 (the engine is single-sequence); the backend keeps the 25% user-token retention policy when trimming context.

`backend\backend-launch.env` defaults to `PORT=40001`. Ports are bound exclusively (`SO_EXCLUSIVEADDRUSE`), so a second backend cannot share a listening port; the server retries subsequent ports if the port is occupied. Discovery is written only after the port is bound and the named pipe is listening, to the session data directory under `%LOCALAPPDATA%\llm-ime\sessions\<SessionId>\runtime\server.json`.

`LLM_IME_DATA_DIR` and `LLM_IME_PIPE` are set by the installer for the current Windows session. No repository path is used.

## Verify

- Health endpoint: `GET /api/ime/health`.
- Candidate endpoint: `POST /api/ime/candidates` with JSON `{"sessionId":"verify","keys":"nihao"}` after creating a session with `POST /api/ime/session` using `{"sessionId":"verify"}`.
- Web admin: open the URL in `runtime\server.json`, then append `/admin`.

Use `frontend\scripts\register.ps1` and `unregister.ps1` only for frontend-only maintenance. The top-level portable install and uninstall scripts handle the complete package.