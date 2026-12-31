#!/usr/bin/env bash
set -euo pipefail

PURGE=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --purge)
      PURGE=1
      shift
      ;;
    -h|--help)
      echo "用法: bash uninstall-mac.sh [--purge]"
      exit 0
      ;;
    *)
      echo "错误：未知参数: $1" >&2
      exit 1
      ;;
  esac
done

DEST_APP="$HOME/Library/Input Methods/LlmIme.app"
DATA_DIR="$HOME/Library/Application Support/llm-ime"
TMP_SOCK_DIR="/tmp/llm-ime-$(id -u)"

echo "[1/4] 正在停止 LLM-IME 进程..."
pkill -x LlmIme 2>/dev/null || true
pkill -x llm_ime_backend 2>/dev/null || true
sleep 0.5

echo "[2/4] 正在注销输入法..."
if [[ -x "$DEST_APP/Contents/MacOS/LlmIme" ]]; then
  "$DEST_APP/Contents/MacOS/LlmIme" --unregister 2>/dev/null || true
fi

echo "[3/4] 正在移除应用包与临时 socket..."
rm -rf "$DEST_APP"
rm -f "$DATA_DIR/runtime/lim2.sock" "$DATA_DIR/runtime/lim2.lock" "$DATA_DIR/runtime/lim2.sock.lock"
rm -f "$TMP_SOCK_DIR/lim2.sock" "$TMP_SOCK_DIR/lim2.lock" "$TMP_SOCK_DIR/lim2.sock.lock"
rmdir "$TMP_SOCK_DIR" 2>/dev/null || true

if [[ "$PURGE" -eq 1 ]]; then
  echo "[4/4] --purge 已指定，正在删除用户数据与模型目录：$DATA_DIR"
  rm -rf "$DATA_DIR"
else
  echo "[4/4] 已保留用户词库与模型目录：$DATA_DIR（如需一并删除请加 --purge）"
fi

echo "LLM-IME 卸载完成。"
