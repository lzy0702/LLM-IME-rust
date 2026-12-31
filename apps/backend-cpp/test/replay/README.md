# M31 replay gate

Replay-based regression gate for candidate / user-lexicon changes: committed cases are
replayed through the backend candidate pipeline and scored before merge. Structure and
categories are borrowed from tyrchen/chime `benchmarks/voice_replay_gate_100.json`
(MIT OR Apache-2.0): per-case `must_contain` / `must_not_contain` sets, an
`anti_corruption` flag on redline probes, and separate reporting of Acc@1 over positive
cases and the redline false-trigger count. Case text is authored here, not copied;
voice-only chime categories (ASR, punctuation, polish, numeric ITN, entity guard) are
skipped — this gate covers the keyboard path only.

## Files

- `cases.tsv` — the case set (TSV, UTF-8, `#` comments). Columns:
  `id  keys  context  must_contain  must_not_contain  category  anti_corruption  profile`
  - `keys` — typed key stream (pinyin / jianpin / shuangpin / English literals).
  - `context` — committed tail before typing (`-` = empty); feeds the n-gram boost and
    the English-context detection, exactly like the live committed tail.
  - `must_contain` / `must_not_contain` — `;`-separated expected / forbidden candidate
    texts (`-` = empty).
  - `category` — `positive` (scored for Acc@1 / Hit@5) or `redline` (must-not-change
    probe; fires when a `must_not_contain` text lands in the top-5 window).
  - `anti_corruption` — `true` on redline probes.
  - `profile` — segmentation option set: `default` (backend Settings defaults:
    jianpin on, auto-correct on), `fuzzy` (z/zh, in/ing mergers on), `shuangpin`
    (Ziranma two-key mode on).
- `fixtures/user_words.json` — committed v2 user-lexicon fixture (confusion entries +
  n-gram pairs) used as the overlay. The fixture is the only learned-word source; the
  personal `%LOCALAPPDATA%\llm-ime` user-words.json is never read. settings.json IS
  read for the M33 camelCaseEnglish flag (CamelCaseEnglishEnabled via
  DefaultSettingsPath); the runner pins it off — explicit `false` at the dict-phase
  SplitMixedInput call plus `LLM_IME_DATA_DIR` pointed at an isolated temp dir (no
  settings.json) for the model phase's consult.
- `baseline.txt` — baseline result recorded from current main behaviour (`--record`).
- `replay_gate.cpp` — the runner (target `ime_replay_gate`, registered with CTest).

Case provenance: the `powershellmingling` / `zhongguorengongzhineng` key streams are
documented replay keys (docs/deployments/2026-12-15-gui-tail-spike-fix.md); the rest are
authored for the steered categories (homophones with context, polyphones/heteronyms,
hiatus xian/jie, fuzzy mergers, QWERTY motor slips, shuangpin, initial-letter
abbreviations, English code-switching) and checked against
`apps/server/assets/dict/ms_dict.tsv` (generated locally; not committed).

## Running

CTest (backend suite):

```
ctest --test-dir apps/backend-cpp/build -R ime_replay_gate --output-on-failure
```

Direct (assets dir is a compile-time default; argv overrides exist for debugging):

```
apps/backend-cpp/build/ime_replay_gate.exe            # gate check
apps/backend-cpp/build/ime_replay_gate.exe --record   # rewrite baseline.txt
```

## Modes

- Dictionary level (always): `Dict` + `CharIndex` + `EnglishLexicon` + fixture
  `UserLexicon`, replayed through `CandidateEngine::generate` / `BuildMixedCandidates`
  with the case context as tail, plus the English tail/refine steps and simplified
  charset conversion. No model, no network. `src/` is read-only for this mission, so
  the Backend orchestration (`generate_raw`/`generate_pure`/`generate_mixed`) is
  replicated in `replay_gate.cpp` — keep it in sync when `src/backend.cpp` changes.
- Model level: runs only when `LLM_IME_MODEL_PATH` points at an existing `.gguf` file;
  otherwise it prints a skip message and the dictionary-level gate decides. The model
  path drives a real `Backend` on the default session: per case `apply_settings` (profile
  flags), `reset` (prompt-only KV, cleared tail), `commit` of the case context, then
  `candidates` — no KV snapshots / session churn. Device follows `LLM_IME_DEVICE`
  (auto = energy-efficient default); the user-words file is an isolated temp dir that is
  removed at exit. The live backend and live data dir are never touched.
  Diagnostic knobs: `LLM_IME_REPLAY_DICT=0` skips the dictionary phase,
  `LLM_IME_REPLAY_RESET=0` skips the per-case reset, `LLM_IME_REPLAY_APPLY=0` skips
  per-case `apply_settings` (bisect/debug only). Per-model-case stderr traces
  (`model case <id> (profile=…)`, `trace: parsed N words`) stay as progress markers
  for long model runs; they are kept deliberately, not removed.

## Gate

`baseline.txt` records Acc@1 / Hit@5 / redline fires from current main. The runner exits
non-zero when dictionary-level Acc@1 falls below the baseline, or redline false triggers
rise above the baseline (baseline fires = 0 → any fire fails). When the model level ran,
its redline fires are gated the same way. Exit codes: 0 pass, 1 gate fail, 2 IO/usage.