# Copilot Instructions for LLM-IME-rust

## Project Overview

A local-LLM-powered Chinese Pinyin IME engine rewritten in **Rust** (edition 2024). Runs GGUF models
locally through the Rust backend (`apps/backend-rs` + `llama.cpp` Option A: CPU / Vulkan iGPU /
CUDA dGPU) and scores candidates using real-time LLM probability and Mode-D trie rescoring with
multi-slot focus context. Ships a Web Dashboard (React + Vite) and a native Windows TSF frontend
(`apps/ime-rs`). The legacy C++ implementations (`apps/ime/`, `apps/backend-cpp/`) are preserved
read-only as reference baselines.

## Repository Structure

Root Cargo workspace + pnpm monorepo managed by Turbo:

- `crates/llm-ime-proto/` — `#![forbid(unsafe_code)]` pure `LIM2` + `postcard` wire protocol, shared
  settings (`BackendSettings`, `FrontendSettings`), `ModelCatalog`, and discovery types.
- `crates/llm-ime-fe-core/` — `#![forbid(unsafe_code)]` pure UTF-8 key state machine, symbol / `u` /
  `v` special inputs, candidate layout geometry, and sanitization policy.
- `crates/llm-ime-win/` — Windows TSF/COM service library (14 interfaces, Direct2D/DirectWrite
  candidate window, UIA tree, full-duplex overlapped `LIM2` pipe client, Electron/Chromium caret
  tracking).
- `crates/llm-ime-be-core/` — pure-Rust linguistic backend core (pinyin DP, mixed zh/en DP,
  shuangpin, dict/char/model indices, user lexicon v2, charset conversion, Mode-D trie rescorer,
  multi-slot context trimming).
- `crates/llm-ime-llama/` — minimal C FFI bindings to pinned `llama.cpp` with two-phase device
  initialization (Option A: CPU / Vulkan / CUDA; Metal on `feat/macos-arm64`).
- `apps/ime-rs/` — thin `cdylib` shell producing `LlmIme.dll` (uses `LlmIme.def` and `global_asm!`
  forwarding thunks for `DllMain` so only the 4 COM entry points are exported).
- `apps/backend-rs/` — `llm_ime_backend.exe`: pure `LIM2` named-pipe server + embedded Axum 0.8
  HTTP admin API (17+ routes with 5-stage loopback/Host/Origin/Bearer guard) + static Web UI.
- `apps/web/` — Dashboard frontend (React 19 + Vite + TanStack Router + Tailwind CSS v4).
- `apps/server/` — shared runtime data assets (`assets/dict`, `assets/pinyin`, `assets/charset`).
- `apps/packaging/` — Windows portable installer/uninstaller scripts and packaging `README.md`.
- `apps/ime/`, `apps/backend-cpp/` — preserved C++ reference implementations (do not edit for Rust tasks).
- `packages/ui/` — shared shadcn/ui component library.
- `scripts/` — Rust build scripts (`build-ime-rs.ps1`, `build-llama-rs.ps1`, `build-backend-rs.ps1`,
  `build-release-matrix.ps1`), dictionary/model scripts, and `scripts/bench/` benchmark suite.

## Commands

```bash
# Install JS dependencies
pnpm install

# Rust tests (portable / CI-parity without prebuilt llama.lib)
cargo test --workspace --exclude llm-ime-llama --exclude llm-ime-backend
cargo test -p llm-ime-llama --no-default-features
cargo test -p llm-ime-backend --no-default-features

# Web dashboard
pnpm run web:build            # tsc + vite build -> apps/web/dist/
pnpm run web:dev              # Vite dev server on :5173, proxies /api to discovery port
pnpm run typecheck            # Turbo typecheck
pnpm run lint                 # ESLint via Turbo
pnpm run format               # Prettier

# Windows native Rust builds (PowerShell 7)
pnpm run ime:build            # scripts/build-ime-rs.ps1 (x64|x86|ARM64)
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/build-llama-rs.ps1 -Variant vulkan-cuda
pnpm run backend:build        # scripts/build-backend-rs.ps1 -Variant vulkan-cuda
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/build-release-matrix.ps1

# Benchmark self-test
node --test scripts/bench/analyze-bench.test.mjs
```

## Architecture

### Single-process Rust backend (`llm_ime_backend.exe`)

Inference, multi-slot KV pool management, pure `LIM2` IPC (`\\.\pipe\llm_ime_s0`), and the embedded
Axum HTTP admin API run in a single process. The backend binds an exclusive loopback port
(`SO_EXCLUSIVEADDRUSE`, starting at `40001`), writes `runtime/server.json` atomically after both
HTTP and pipe listeners are ready, and serves `apps/web/dist` (or `LLM_IME_WEB_DIST`).

### Admin-page API contract

API types live in `apps/web/src/lib/api-types.ts`, and the client wrapper lives in
`apps/web/src/lib/api.ts`. To add an endpoint:
1. `apps/web/src/lib/api-types.ts` — add request/response types.
2. `apps/backend-rs/src/http/routes_admin.rs` or `routes_ime.rs`, plus register in `apps/backend-rs/src/http/mod.rs`.
3. `apps/web/src/lib/api.ts` — add the typed client method.

### Context slots & trimming

- Unified KV pool reserves `0..S-1` persistent focus slots (`contextSlots`, range `1–8`, default `4`)
  and `S..31` transient Mode-D trie branches.
- `contextSize` (`1024–8192`, default `4096`) and `contextSlots` are both editable on Web `/admin`
  and take effect after backend restart.
- When context reaches 90% of `n_ctx - 64`, the backend retains the full system prompt plus the most
  recent user tokens (target `max(budget/4, prompt+512)` capped with hysteresis).

### Frontend routing

TanStack Router is configured code-based in `apps/web/src/router.tsx`. Path alias `@/` maps to
`apps/web/src/`.

## Key Conventions

- **Commit messages**: Conventional Commits (`feat:`, `fix:`, `refactor:`, `chore:`, `docs:`, etc.).
- **PowerShell scripts**: Pure ASCII only (PS 5.1 reads BOM-less UTF-8 as GBK).
- **No diagnostic markers**: Release binaries must pass the 0-hit diagnostic marker scan.
- **Data assets**: Microsoft-derived dictionary files (`dict/ms_words.txt`, `dict/ms_lex_words.txt`,
  `dict/ms_dict.tsv`) are NOT committed; regenerate locally with `scripts/extract-ms-*.mjs` and
  `scripts/gen-dict.mjs`.
- **UI components**: Shared components in `packages/ui/src/`; app-specific in `apps/web/src/components/`.

### Key Environment Variables

| Variable | Default | Purpose |
|---|---|---|
| `LLM_IME_MODEL` / `LLM_IME_MODEL_PATH` | bundled / catalog default | GGUF model file path |
| `LLM_IME_DEVICE` | `auto` | `auto` / `cpu` / `igpu` (Vulkan) / `dgpu` (CUDA) |
| `LLM_IME_CTX` / `LLM_IME_CONTEXT_SIZE` | `4096` | KV context size (`1024–8192`) |
| `LLM_IME_SLOTS` | `4` | Persistent focus context slots (`1–8`) |
| `LLM_IME_PIPE` | `\\.\pipe\llm_ime_s0` | Pure `LIM2` named pipe (or UDS path on Unix) |
| `PORT` / `LLM_IME_PORT` | `40001` | HTTP admin start port |
| `HOST` / `LLM_IME_HOST` | `127.0.0.1` | Loopback bind address |
| `LLM_IME_DATA_DIR` | `%LOCALAPPDATA%\llm-ime` | Settings, discovery, user words |
| `LLM_IME_ASSETS` | `<exe>/assets` or `apps/server/assets` | Data assets directory |
| `LLM_IME_WEB_DIST` | `<exe>/web` or `apps/web/dist` | Admin UI static directory |
| `LLM_IME_SHARED_SECRET` | (empty) | Optional Bearer token for `/api/ime/*` |
| `LLM_IME_SESSION_TTL_MS` | `900000` | IME session idle timeout (ms) |
| `LLM_IME_LLAMA_BUILD_DIR` | auto-detected under `.tools/` | Prebuilt `llama.cpp` directory |
