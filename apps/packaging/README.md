# LLM IME portable package ({{VERSION}})

This package contains the Rust TSF frontend (`LlmIme.dll`), the Rust backend (`llm_ime_backend.exe`), the web admin UI, dictionaries, the `llama.cpp` Option A runtime (`ggml-cpu`, `ggml-vulkan`, `ggml-cuda`), app-local VC++ CRT DLLs, and the model set described below. No repository checkout, Node.js, OpenVINO, or separate runtime install is required (system CUDA runtime is used unless `-BundleCudaRuntime` was passed during packaging).

{{VERSION}} ships as a model matrix built from one commit: `mnn` (MNN-Pocket-0.3B-Instruct Q4_1 only), `cpm5` (MiniCPM5-1B Q4_K_M only), and `dual` (both). Matrix packages carry no PDB files and no OpenVINO/TBB runtime; the CPU baseline is AVX2 with runtime ISA dispatch.

<!-- BUNDLED-MODELS -->

## Install

For manual installation:

1. Extract `llm-ime-{{VERSION}}-x64-<set>.7z` to a directory.
2. Open a PowerShell 7 terminal in that directory. The default scope needs no administrator.
3. Run:

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

The default scope is **CurrentUser**: the target is `%LOCALAPPDATA%\Programs\llm-ime` and no UAC prompt appears. An interactive terminal offers "install for the current user / for all users"; `-NonInteractive` (or redirected stdin) selects CurrentUser without prompting. `-Scope AllUsers` keeps the machine-wide install (target `%ProgramFiles%\llm-ime`). When the terminal is not elevated, `install.ps1` re-launches itself elevated through a UAC prompt: the child pins `-Scope AllUsers` (it never re-asks), carries the resolved `-InstallDir` plus `-LockedFileAction`/`-NonInteractive`, keeps its window open until Enter so the result stays visible, and the caller exits with the child's exit code; declining the prompt exits non-zero with a message. CurrentUser never elevates. An already-elevated terminal installs directly, and `install-sfx.ps1` re-launches itself elevated for AllUsers the same way. To use another directory:

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -InstallDir "D:\Apps\llm-ime"
```

`install.ps1` executes by default; `-DryRun` prints the plan and changes nothing (exit 0). `-Execute` is still accepted as a compatibility no-op for older callers. The installer registers LLM IME for the current user (per-user COM/TSF registration plus the current-user keyboard profile; the default IME is not switched) and starts the backend with the packaged model; an unelevated CurrentUser install launches it directly, an elevated install de-elevates it through a temporary scheduled task as before. `-LockedFileAction` decides what happens when the old `LlmIme.dll` or backend files are still held by running processes: `Prompt` (default — an interactive terminal asks kill/schedule/abort, a non-interactive one aborts), `KillProcesses` (stops the backend and kills the detected holders; system-critical processes are never killed), `ScheduleAfterReboot` (leaves them running, renames the old files aside and schedules their deletion after sign-out/reboot), `Abort` (changes nothing, exit 1). Overwrite installs use the same logic: locked old files are renamed aside before the new ones land, so the tree is never left half-new/half-old.

## Uninstall

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\uninstall.ps1
```

Use the same `-InstallDir` when a custom directory was used; the scope is read from `install-state.json` inside the install directory. `uninstall.ps1` executes by default; `-DryRun` prints the removal plan and changes nothing. When the effective scope (`-Scope` or `install-state.json`) is AllUsers and the terminal is not elevated, `uninstall.ps1` likewise re-launches itself elevated through a UAC prompt — same child contract as `install.ps1`: window stays open until Enter, the caller exits with the child's exit code, and a declined prompt exits non-zero. Unregistration, the uninstall registry entry and program files are removed; user data under `%LOCALAPPDATA%\llm-ime` is preserved unless `-RemoveUserData` is given. Uninstall completes while the old IME is still loaded by other processes: the backend is stopped, the keyboard profile is disabled, TSF/COM is unregistered and the tree is deleted; files that stay locked follow `-LockedFileAction` exactly as during install. Repeating the uninstall is idempotent (exit 0 when nothing remains); a failure exits non-zero and lists every remainder.

## Devices (Option A)

The default is `cpu` (or `auto`, which picks a supported GPU when available and falls back to CPU). Edit `backend\backend-launch.env` before starting the backend:

- `LLM_IME_DEVICE=cpu`: CPU backend (`ggml-cpu`, AVX2 baseline).
- `LLM_IME_DEVICE=igpu`: integrated or discrete GPU through Vulkan (`ggml-vulkan`).
- `LLM_IME_DEVICE=dgpu`: NVIDIA discrete GPU through CUDA (`ggml-cuda`; `cuda` is an alias).
- `LLM_IME_DEVICE=npu`: not supported in Option A packages (falls back to CPU).

The device can also be selected on the admin page (`/admin`, "推理设备"). The choice is persisted to `backend-launch.env` inside the session data directory (`%LOCALAPPDATA%\llm-ime\sessions\<SessionId>`), which overrides the package-level `backend\backend-launch.env`, and takes effect after the backend restarts ("应用并重启后端" on the same page).

## Model selection & context settings

`backend\model-default.txt` names the default model file under `backend\model`. The launcher (`start-backend-hidden.vbs`) resolves it into `LLM_IME_MODEL`; to run a different bundled (or replaced) model, put an `LLM_IME_MODEL=<full path to a .gguf>` line into `backend\backend-launch.env` (package level) or into the per-session `backend-launch.env` in the data directory — then restart the backend.

Dictionaries live in `backend\assets` (dict/pinyin/charset) and the admin page in `backend\web`; the launcher exports `LLM_IME_ASSETS` and `LLM_IME_WEB_DIST` accordingly. The admin page exposes both editable **context length** (`contextSize`: 1024–8192, default 4096) and editable **context slot count** (`contextSlots`: 1–8, default 4) for multi-slot focus context and Mode-D trie rescoring; the backend keeps the 25% / 512-token user retention policy with hysteresis when trimming context.

`backend\backend-launch.env` defaults to `PORT=40001`. Ports are bound exclusively (`SO_EXCLUSIVEADDRUSE`), so a second backend cannot share a listening port; the server retries subsequent ports if the port is occupied. Discovery is written only after the port is bound and the pure `LIM2` named pipe is listening, to the session data directory under `%LOCALAPPDATA%\llm-ime\sessions\<SessionId>\runtime\server.json`.

`LLM_IME_DATA_DIR` and `LLM_IME_PIPE` are set by the installer for the current Windows session. No repository path is used.

## Verify

- Health endpoint: `GET /api/ime/health`.
- Candidate endpoint: `POST /api/ime/candidates` with JSON `{"sessionId":"verify","keys":"nihao"}` after creating a session with `POST /api/ime/session` using `{"sessionId":"verify"}`.
- Web admin: open the URL in `runtime\server.json`, then append `/admin`.

Use `frontend\scripts\register.ps1` and `unregister.ps1` only for frontend-only maintenance. The top-level portable install and uninstall scripts handle the complete package.