# MiniCPM5-1B model prep — M2 record

Prep root (`<ROOT>`): the clone-local `model-prep/MiniCPM5-1B` directory (weights and
logs stay there, never in git). All timestamps Beijing time (UTC+8).

## Pinned inputs

| Item | Value |
| --- | --- |
| Base repo | `openbmb/MiniCPM5-1B` |
| Base revision | `ac83f813ba7da263c51a9f3ec37c2072597e54af` |
| GGUF repo | `openbmb/MiniCPM5-1B-GGUF` (official openbmb; HarmenWessels builds not used) |
| GGUF revision | `5385560dd3e232bcc3577fd9442c332cad2facbd` |
| Q4_K_M pinned SHA256 | `81b64d05a23b17b34c475f42b3e72fbde62d4b92cc34541f7a8031d0752deafa` |
| Python env | `<ROOT>/venv` — Python 3.12.2 |
| Key packages | optimum-intel==2.4.0, openvino==2026.5.1, transformers==5.15.0, torch==2.15.0, nncf==3.5.0 (full freeze: `records/pip-freeze.txt`) |

## Task 1 — reuse & verification of existing base + FP16

`scripts/model-prep/verify_base_and_fp16.py` recomputes every hash without redownload or
reconversion:

- `<ROOT>/model` (11 files) vs `<ROOT>/logs/model-manifest.json` — size + sha256 all OK
  (safetensors LFS oid `7ab8fd86563125929be78aeec8cb3969c7ed2ead3be1ab9d3ec0a9fa69c8660d`).
- `<ROOT>/ov/FP16` (11 files) vs `<ROOT>/logs/ov-fp16-manifest-sha256.txt` — sha256 all OK.
- Result: `ALL CHECKS PASSED`; report `<ROOT>/logs/verify-base-fp16.json`,
  copy at `records/verify-base-fp16.json`.

## Task 2 — GGUF Q4_K_M + Q8_0

`scripts/model-prep/download_gguf.py` downloads from the pinned GGUF revision into
`<ROOT>/gguf` with `HF_HOME=<ROOT>/.hf-home` (existing F-drive cache):

| File | Size (bytes) | SHA256 | Verified against |
| --- | --- | --- | --- |
| `MiniCPM5-1B-Q4_K_M.gguf` | 688,065,920 | `81b64d05a23b17b34c475f42b3e72fbde62d4b92cc34541f7a8031d0752deafa` | mission pin — match |
| `MiniCPM5-1B-Q8_0.gguf` | 1,153,529,216 | `0dc7638539067268774c275a14a6ec9c7e01f7eeb2cff606c8590361fa527e4c` | LFS pointer oid @ pinned rev — match |

Downloaded 2026-12-13 ~03:38 (Beijing). `ALL CHECKS PASSED`.

Manifest: `<ROOT>/logs/gguf-manifest.json`, copy at `records/gguf-manifest.json`.

## Task 3 — reproducible export commands

FP16 (recovered command; already exported, script skips unless `FORCE=1`):

```bash
<ROOT>/venv/Scripts/optimum-cli.exe export openvino \
  --model <ROOT>/model \
  --task text-generation-with-past \
  --weight-format fp16 \
  <ROOT>/ov/FP16
```

Recorded as `scripts/model-prep/export_fp16.sh`. `<ROOT>/model` is the verified snapshot of
`openbmb/MiniCPM5-1B@ac83f813ba7da263c51a9f3ec37c2072597e54af`.

INT4 + INT8 (`scripts/model-prep/export_int4_int8.sh`, sequential, skips existing outputs):

```bash
<ROOT>/venv/Scripts/optimum-cli.exe export openvino \
  --model <ROOT>/model --task text-generation-with-past \
  --weight-format int4 --group-size 128 --ratio 0.8 \
  <ROOT>/ov/INT4

<ROOT>/venv/Scripts/optimum-cli.exe export openvino \
  --model <ROOT>/model --task text-generation-with-past \
  --weight-format int8 \
  <ROOT>/ov/INT8
```

Both ran 2026-12-13 03:41–03:42 (Beijing) in ~48 s total, exit 0, `ALL EXPORTS DONE`.
NNCF bitwidth reports: INT4 → int4_asym group-128 on 79% / int8_asym on 21% of
ratio-defining params (consistent with ratio=0.8); INT8 → int8_asym per-channel 100%.

Known environment issue: the first INT4 attempt died with `UnicodeEncodeError: 'gbk' codec`
inside rich progress rendering (nncf emits `•`); fixed by `export PYTHONUTF8=1` in both
export scripts. No model-state impact — re-run completed cleanly.

| Output | `openvino_model.bin` size | Files |
| --- | --- | --- |
| `<ROOT>/ov/INT4` | 822,497,136 | 12 (incl. `openvino_config.json` quantization metadata) |
| `<ROOT>/ov/INT8` | 1,082,711,584 | 12 (incl. `openvino_config.json`) |
| `<ROOT>/ov/FP16` (reference) | 2,161,266,080 | 11 (no `openvino_config.json`) |

## Task 4 — outputs, manifests

| Artifact | Path | Manifest (copy in `records/`) |
| --- | --- | --- |
| Base snapshot | `<ROOT>/model` | `model-manifest.json` |
| FP16 IR | `<ROOT>/ov/FP16` | `ov-fp16-manifest-sha256.txt` |
| GGUF Q4_K_M / Q8_0 | `<ROOT>/gguf/*.gguf` | `gguf-manifest.json` |
| INT4 IR | `<ROOT>/ov/INT4` | `ov-int4-manifest-sha256.txt` |
| INT8 IR | `<ROOT>/ov/INT8` | `ov-int8-manifest-sha256.txt` |

## Task 5 — scope notes

- No inference benchmarks were run (per mission).
- - venv package pins re-checked live on 2026-12-13: nncf 3.5.0, openvino 2026.5.1,
  optimum-intel 2.4.0, optimum 2.3.1, torch 2.15.0, transformers 5.15.0 — all match.
- No incomplete conversions: FP16 (pre-existing, re-verified), INT4, INT8 all present with
  full file sets and sha256 manifests.
- IR integrity: `ov.Core().read_model()` succeeds on all three
  (`ov/{FP16,INT4,INT8}/openvino_model.xml`); identical input signatures
  (`input_ids`, `attention_mask`, `position_ids`, `beam_idx`). No inference was run.
- GGUF repo also offers `MiniCPM5-1B-F16.gguf` (2,166,551,936 bytes) — not requested,
  not downloaded.