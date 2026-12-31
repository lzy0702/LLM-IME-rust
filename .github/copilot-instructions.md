# Copilot Instructions for llm-ime

## Project Overview

A local-LLM-powered Chinese Pinyin IME engine. Runs GGUF models locally through the C++ backend
(llama.cpp + OpenVINO/CUDA) and scores candidates by real-time LLM probability rather than N-gram
word frequency. Ships a Web Dashboard (React + Vite) and a native Windows TSF frontend.

## Repository Structure

pnpm monorepo managed by Turbo, plus an independently built native backend and TSF frontend:

- `apps/backend-cpp/` — **the only backend**. C++20 / CMake, llama.cpp + OpenVINO (iGPU/NPU) and
  CUDA (dGPU) in one binary. Owns the LIM1 named-pipe protocol and the embedded HTTP admin API.
- `apps/server/` — the **shared data assets** the C++ backend reads at runtime (`assets/dict`,
  `assets/pinyin`, `assets/charset`). No inference code and no TypeScript contract lives here.
- `apps/web/` — Dashboard frontend (React 19 + Vite + TanStack Router)
- `apps/ime/` — Native Windows TSF frontend (C++20 + CMake)
- `packages/ui/` — Shared shadcn/ui component library (Tailwind CSS v4)
- `scripts/` — build, packaging, model download and energy-measurement helpers

## Commands

```bash
# Install dependencies
pnpm install

# Backend (C++): build and start
pwsh -File apps/backend-cpp/build.ps1 -Variant all        # openvino | cuda | all
pwsh -File apps/backend-cpp/start.ps1 -Device igpu -Background   # cpu|igpu|npu|dgpu|cuda|auto

# Web dashboard
pnpm run web:build       # tsc + vite build -> apps/web/dist/
pnpm run web:dev         # Vite dev server on :5173, proxies /api to the running backend

# Native Windows frontend (VS2022/VS2026 + MSBuild + CTest)
pnpm run ime:build

# Type checking
pnpm run typecheck       # all packages via Turbo
pnpm --filter web run typecheck

# Lint / format
pnpm run lint            # ESLint via Turbo
pnpm run format          # Prettier for all TS/TSX files
```

Before submitting, ensure `pnpm run web:build` passes. For backend changes run
`pwsh -File apps/backend-cpp/build.ps1` and the CTest suite; for native frontend changes run
`pnpm run ime:build`.

## Architecture

### Single-process C++ backend

LLM inference and the HTTP admin API run in the same `llm_ime_backend.exe` process. IME frontends
use the `\\.\pipe\llm_ime` named pipe; there is no separate algorithm daemon. The same process also
serves the built web dashboard as static files (`LLM_IME_WEB_DIST`, default `apps/web/dist`).

### Admin-page type sharing (critical pattern)

The API contract is a hand-written set of types in `apps/web/src/lib/api-types.ts`, and the client
is a thin `fetch` wrapper in `apps/web/src/lib/api.ts` (shared JSON parsing plus `{ error }`
extraction). There is no Hono/zod dependency: `hono` only survives transitively through the
`shadcn` dev tooling and never reaches the bundle.

**Adding a new API endpoint** — follow this 4-step flow in order:
1. `apps/web/src/lib/api-types.ts` — add request/response types
2. `apps/backend-cpp/src/http_api.cpp` — implement the route
3. `apps/web/src/lib/api.ts` — add the typed client call

### Backend layering (C++)

```
Backend            apps/backend-cpp/src/backend.cpp   sessions, commit history, pipe/HTTP dispatch
  ├─ Candidates    src/candidates.cpp                 candidate generation and scoring
  ├─ Dict          src/dict.cpp                       unigram-cost sentence segmentation
  ├─ CharIndex     src/char_index.cpp                 per-character reading index
  ├─ English       src/english.cpp                    English lexicon for mixed input
  ├─ MixedInput    src/mixed_input.cpp                zh/en boundary DP
  └─ Charset       src/charset.cpp                    OpenCC-equivalent t2s/s2t tables
```

- Serialization is handled by `msgpack.cpp` / `protocol.cpp`; the pipe server lives in
  `pipe_server.cpp` and the HTTP API in `http_api.cpp`.
- **Session isolation**: the Web Dashboard uses the hardcoded `"web-default"` session, IME clients
  get unique `sessionId`s. Switching sessions restores that session's commit history.
- **Context trimming**: the backend auto-trims the LLM context near the model's window limit.
- **Device selection**: `cpu` / `igpu` / `npu` / `dgpu`; `auto` picks iGPU. OpenVINO graph caches are
  persisted so restarts skip recompilation.

### Frontend routing

TanStack Router is configured **code-based** (not file-based) in `apps/web/src/router.tsx`. All
routes are registered there explicitly. The path alias `@/` maps to `apps/web/src/`.

## Key Conventions

### Commit messages
Use Conventional Commits: `feat:`, `fix:`, `refactor:`, `chore:`, `docs:`, etc.

### Environment variables
All config is read from `.env` or system env vars; system env vars take priority. Supported vars:

| Variable | Default | Purpose |
|---|---|---|
| `LLM_IME_MODEL_PATH` | deploy-root `models/MNN-Pocket-0.3B-GGUF/` | GGUF model file path |
| `LLM_IME_DEVICE` | (auto) | Inference device: `cpu` / `igpu` / `npu` / `dgpu` |
| `LLM_IME_PORT` / `PORT` | `40001` | Admin API start port (auto-advances when taken) |
| `LLM_IME_HOST` / `HOST` | `127.0.0.1` | Bind address |
| `LLM_IME_SHARED_SECRET` | (empty) | Bearer token for `/api/ime/*` |
| `LLM_IME_SESSION_TTL_MS` | `900000` | IME session idle timeout (ms) |
| `LLM_IME_ASSETS` | `apps/server/assets` | Data assets directory |
| `LLM_IME_WEB_DIST` | `apps/web/dist` | Admin-page static files |
| `LLM_IME_OV_CACHE` | `<data dir>/ov-cache` | OpenVINO compiled-graph cache |

### Data assets
`apps/server/assets/` is read by the C++ backend at runtime:
`dict/ms_dict.tsv`, `dict/en_words.txt`, `pinyin/8105.dict.yaml`, `pinyin/41448.dict.yaml`,
`charset/t2s.tsv`, `charset/s2t.tsv`. The Microsoft-derived dictionary files
(`dict/ms_words.txt`, `dict/ms_lex_words.txt`, `dict/ms_dict.tsv`) are NOT committed; regenerate
them locally with `scripts/extract-ms-*.mjs` and `scripts/gen-dict.mjs` (needs the local
Microsoft Pinyin data files on Windows, plus `pinyin-pro` and `opencc-js` from the `apps/server`
workspace). The `charset/*.tsv` tables are generated by `scripts/gen-charset-map.mjs` (OpenCC)
and are committed.

### UI components
New shared components go in `packages/ui/src/`. Per-app components go in `apps/web/src/components/`.
The UI package uses shadcn/ui conventions (`components.json` present).
