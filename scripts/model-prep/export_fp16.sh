#!/usr/bin/env bash
# Reproducible record of the recovered FP16 optimum-cli export for
# MiniCPM5-1B. The export already exists under <ROOT>/ov/FP16 (verified by
# verify_base_and_fp16.py); this script re-runs it only when FORCE=1.
#
# Original recovered command (run from <ROOT>, Python 3.12 venv):
#   venv/Scripts/optimum-cli.exe export openvino \
#     --model <ROOT>/model \
#     --task text-generation-with-past \
#     --weight-format fp16 \
#     <ROOT>/ov/FP16
#
# Usage: bash export_fp16.sh [ROOT]     (FORCE=1 to re-export)
set -euo pipefail

ROOT="${1:-/f/KimiCode/Config/LLM-IME/model-prep/MiniCPM5-1B}"
OUT="$ROOT/ov/FP16"
LOG="$ROOT/logs/export-fp16.log"

if [ -d "$OUT" ] && [ -f "$OUT/openvino_model.bin" ] && [ "${FORCE:-0}" != "1" ]; then
  echo "FP16 export already present at $OUT (FORCE=1 to re-run)"
  exit 0
fi

export HF_HOME="$ROOT/.hf-home"
# nncf/rich progress bars emit non-GBK characters; force UTF-8 stdio.
export PYTHONUTF8=1
"$ROOT/venv/Scripts/optimum-cli.exe" export openvino \
  --model "$ROOT/model" \
  --task text-generation-with-past \
  --weight-format fp16 \
  "$OUT" 2>&1 | tee "$LOG"