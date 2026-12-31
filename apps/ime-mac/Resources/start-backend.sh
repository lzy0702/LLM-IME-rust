#!/bin/sh
set -eu

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
CONTENTS_DIR="$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)"
HELPERS_DIR="$CONTENTS_DIR/Helpers"
DATA_DIR="${LLM_IME_DATA_DIR:-$HOME/Library/Application Support/llm-ime}"

unset LLM_IME_MODEL LLM_IME_MODEL_PATH LLM_IME_DEVICE LLM_IME_BACKEND LLM_IME_CTX LLM_IME_CONTEXT_SIZE LLM_IME_SLOTS LLM_IME_PRECOMPILE

ENV_FILE="$DATA_DIR/backend-launch.env"
if [ -f "$ENV_FILE" ]; then
    while IFS= read -r line || [ -n "$line" ]; do
        line="$(printf '%s' "$line" | tr -d '\r')"
        case "$line" in
            ''|'#'*)
                continue
                ;;
            *=*)
                key="${line%%=*}"
                val="${line#*=}"
                case "$key" in
                    [A-Za-z_]*)
                        case "$key" in
                            *[!A-Za-z0-9_]*)
                                continue
                                ;;
                        esac
                        export "$key=$val"
                        ;;
                esac
                ;;
        esac
    done < "$ENV_FILE"
fi

RUNTIME_DIR="$DATA_DIR/runtime"
mkdir -p "$RUNTIME_DIR"

LOG="$RUNTIME_DIR/backend.log"
if [ -f "$LOG" ]; then
    LOG_SIZE="$(wc -c < "$LOG" | tr -d ' ')"
    if [ "$LOG_SIZE" -gt 5242880 ]; then
        mv -f "$LOG" "$LOG.prev"
    fi
fi

exec "$HELPERS_DIR/llm_ime_backend" >>"$LOG" 2>&1
