#!/usr/bin/env bash
# Export INT4 (group-size=128, ratio=0.8) and INT8 OpenVINO IR for
# MiniCPM5-1B from the pinned local base snapshot:
#   <ROOT>/model == openbmb/MiniCPM5-1B @ ac83f813ba7da263c51a9f3ec37c2072597e54af
# (verified by verify_base_and_fp16.py / logs/model-manifest.json).
#
# Runs sequentially with the prep venv (Python 3.12.2; optimum-intel 2.4.0,
# openvino 2026.5.1, transformers 5.15.0, torch 2.15.0, nncf 3.5.0).
# Existing outputs are skipped unless FORCE=1. After each export, a
# sha256sum manifest is written to <ROOT>/logs/ov-<NAME>-manifest-sha256.txt.
#
# Usage: bash export_int4_int8.sh [ROOT]    (FORCE=1 to re-export)
set -euo pipefail

ROOT="${1:-/f/KimiCode/Config/LLM-IME/model-prep/MiniCPM5-1B}"
CLI="$ROOT/venv/Scripts/optimum-cli.exe"
export HF_HOME="$ROOT/.hf-home"
# nncf/rich progress bars emit non-GBK characters; force UTF-8 stdio.
export PYTHONUTF8=1

run_export() {
  local name="$1"; shift
  local out="$ROOT/ov/$name"
  local log="$ROOT/logs/export-$name.log"
  if [ -d "$out" ] && [ -f "$out/openvino_model.bin" ] && [ "${FORCE:-0}" != "1" ]; then
    echo "$name export already present at $out (FORCE=1 to re-run)"
    return 0
  fi
  echo "== export $name: optimum-cli export openvino --model $ROOT/model --task text-generation-with-past $* $out"
  "$CLI" export openvino \
    --model "$ROOT/model" \
    --task text-generation-with-past \
    "$@" \
    "$out" 2>&1 | tee "$log"
  ( cd "$out" && find . -type f -print0 | sort -z | xargs -0 sha256sum -b ) \
    > "$ROOT/logs/ov-$name-manifest-sha256.txt"
  echo "manifest -> $ROOT/logs/ov-$name-manifest-sha256.txt"
}

run_export INT4 --weight-format int4 --group-size 128 --ratio 0.8
run_export INT8 --weight-format int8

echo "ALL EXPORTS DONE"