#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SRC_APP="$SCRIPT_DIR/LlmIme.app"
DEST_DIR="$HOME/Library/Input Methods"
DEST_APP="$DEST_DIR/LlmIme.app"
DATA_DIR="$HOME/Library/Application Support/llm-ime"
RUNTIME_DIR="$DATA_DIR/runtime"
MODELS_DIR="$DATA_DIR/models"

MODEL_ARG=""
DOWNLOAD_MODEL=0
DEFAULT_MODEL_FILE="Qwen3-0.6B-IQ4_XS.gguf"
DEFAULT_MODEL_URL="https://www.modelscope.cn/api/v1/models/unsloth/Qwen3-0.6B-GGUF/repo?Revision=master&FilePath=${DEFAULT_MODEL_FILE}"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --model)
      if [[ $# -lt 2 ]]; then
        echo "错误：--model 需要指定 .gguf 文件路径" >&2
        exit 1
      fi
      MODEL_ARG="$2"
      shift 2
      ;;
    --download-model)
      DOWNLOAD_MODEL=1
      shift
      ;;
    -h|--help)
      echo "用法: bash install-mac.sh [--model <path.gguf>] [--download-model]"
      exit 0
      ;;
    *)
      echo "错误：未知参数: $1" >&2
      exit 1
      ;;
  esac
done

ARCH="$(uname -m)"
if [[ "$ARCH" != "arm64" ]]; then
  echo "错误：LLM-IME 仅支持 Apple Silicon (arm64)，当前架构为 $ARCH。" >&2
  exit 1
fi

MAC_VER="$(sw_vers -productVersion)"
MAC_MAJOR="${MAC_VER%%.*}"
if [[ "$MAC_MAJOR" -lt 14 ]]; then
  echo "错误：LLM-IME 需要 macOS 14.0 或更高版本，当前版本为 $MAC_VER。" >&2
  exit 1
fi

if [[ ! -d "$SRC_APP" ]]; then
  echo "错误：未找到 $SRC_APP，请确保在解压后的安装包目录内运行 install-mac.sh。" >&2
  exit 1
fi

is_valid_gguf() {
  local f="$1"
  [[ -f "$f" ]] || return 1
  local sz
  sz="$(wc -c < "$f" | tr -d ' ')"
  [[ "$sz" -ge 64 ]] || return 1
  local magic
  magic="$(LC_ALL=C head -c 4 "$f" 2>/dev/null || true)"
  [[ "$magic" == "GGUF" ]]
}

has_valid_model_in_dir() {
  local dir="$1"
  [[ -d "$dir" ]] || return 1
  local f
  shopt -s nullglob
  for f in "$dir"/*.gguf; do
    if is_valid_gguf "$f"; then
      shopt -u nullglob
      return 0
    fi
  done
  shopt -u nullglob
  return 1
}

echo "[1/6] 正在停止旧版进程..."
pkill -x LlmIme 2>/dev/null || true
pkill -x llm_ime_backend 2>/dev/null || true
sleep 0.5

echo "[2/6] 正在暂存应用包并校验签名..."
mkdir -p "$DEST_DIR" "$RUNTIME_DIR" "$MODELS_DIR"
STAGE_APP="$DEST_DIR/.LlmIme.app.staging.$$"
BACKUP_APP="$DEST_DIR/.LlmIme.app.backup.$$"
rm -rf "$STAGE_APP" "$BACKUP_APP"
trap 'rm -rf "$STAGE_APP"' EXIT

/usr/bin/ditto --norsrc "$SRC_APP" "$STAGE_APP"
/usr/bin/xattr -cr "$STAGE_APP"
chmod +x "$STAGE_APP/Contents/MacOS/LlmIme"
chmod +x "$STAGE_APP/Contents/Helpers/llm_ime_backend"
chmod +x "$STAGE_APP/Contents/Resources/start-backend.sh"

if ! /usr/bin/codesign --verify --deep --strict "$STAGE_APP" 2>/dev/null; then
  if xcode-select -p >/dev/null 2>&1; then
    echo "签名校验未通过，检测到 Command Line Tools，正在由内向外重新签名..."
    shopt -s nullglob
    for f in "$STAGE_APP/Contents/Helpers/"*.dylib "$STAGE_APP/Contents/Helpers/"*.so; do
      if [ -f "$f" ] && [ ! -L "$f" ]; then
        /usr/bin/codesign --force --sign - "$f"
      fi
    done
    shopt -u nullglob
    /usr/bin/codesign --force --sign - "$STAGE_APP/Contents/Helpers/llm_ime_backend"
    /usr/bin/codesign --force --sign - "$STAGE_APP"
    /usr/bin/codesign --verify --deep --strict "$STAGE_APP"
  else
    echo "错误：应用签名校验失败，且未安装 Command Line Tools，请重新下载完整安装包。" >&2
    exit 1
  fi
fi

echo "[3/6] 正在原子替换 $DEST_APP ..."
if [[ -e "$DEST_APP" ]]; then
  mv "$DEST_APP" "$BACKUP_APP"
fi
if mv "$STAGE_APP" "$DEST_APP"; then
  rm -rf "$BACKUP_APP"
else
  if [[ -e "$BACKUP_APP" ]]; then
    mv "$BACKUP_APP" "$DEST_APP"
  fi
  echo "错误：无法安装到 $DEST_APP。" >&2
  exit 1
fi

echo "[4/6] 正在写入运行时启动配置..."
PREFERRED_SOCK="$RUNTIME_DIR/lim2.sock"
SOCK_BYTES="$(LC_ALL=C printf '%s' "$PREFERRED_SOCK" | wc -c | tr -d ' ')"
if [[ "$SOCK_BYTES" -le 100 ]]; then
  SOCK_PATH="$PREFERRED_SOCK"
else
  SOCK_PATH="/tmp/llm-ime-$(id -u)/lim2.sock"
fi

cat > "$RUNTIME_DIR/backend-launch.txt" <<EOF
$DEST_APP/Contents/Resources/start-backend.sh
$DEST_APP/Contents/Helpers
# llm-ime-installer
$DATA_DIR
$SOCK_PATH
EOF

if [[ -f "$SCRIPT_DIR/uninstall-mac.sh" ]]; then
  cp "$SCRIPT_DIR/uninstall-mac.sh" "$DATA_DIR/uninstall-mac.sh"
  chmod +x "$DATA_DIR/uninstall-mac.sh"
fi

echo "[5/6] 正在检查本地 GGUF 模型..."
MODEL_READY=0

if [[ -n "$MODEL_ARG" ]]; then
  if ! is_valid_gguf "$MODEL_ARG"; then
    echo "错误：指定的模型文件无效或缺失 GGUF 魔数: $MODEL_ARG" >&2
    exit 1
  fi
  cp "$MODEL_ARG" "$MODELS_DIR/$(basename "$MODEL_ARG")"
  MODEL_READY=1
  echo "已导入模型：$MODELS_DIR/$(basename "$MODEL_ARG")"
elif has_valid_model_in_dir "$MODELS_DIR"; then
  MODEL_READY=1
  echo "已检测到现有模型目录：$MODELS_DIR"
elif has_valid_model_in_dir "$DEST_APP/Contents/Resources/model"; then
  MODEL_READY=1
  echo "已检测到应用内置模型。"
elif has_valid_model_in_dir "$SCRIPT_DIR"; then
  shopt -s nullglob
  for f in "$SCRIPT_DIR"/*.gguf; do
    if is_valid_gguf "$f"; then
      cp "$f" "$MODELS_DIR/$(basename "$f")"
      echo "已从安装包目录复制模型：$MODELS_DIR/$(basename "$f")"
      MODEL_READY=1
      break
    fi
  done
  shopt -u nullglob
fi

download_default_model() {
  local dest="$MODELS_DIR/$DEFAULT_MODEL_FILE"
  local tmp="${dest}.partial"
  echo "正在从 ModelScope 下载 $DEFAULT_MODEL_FILE ..."
  rm -f "$tmp"
  if curl -fL --progress-bar "$DEFAULT_MODEL_URL" -o "$tmp" && is_valid_gguf "$tmp"; then
    mv "$tmp" "$dest"
    echo "模型下载完成：$dest"
    return 0
  else
    rm -f "$tmp"
    echo "警告：模型下载失败或校验未通过。" >&2
    return 1
  fi
}

if [[ "$MODEL_READY" -eq 0 ]]; then
  if [[ "$DOWNLOAD_MODEL" -eq 1 ]]; then
    if download_default_model; then
      MODEL_READY=1
    fi
  elif [[ -t 0 ]]; then
    read -r -p "未检测到本地模型，是否现在下载 ${DEFAULT_MODEL_FILE}？[Y/n] " ans || ans="n"
    case "${ans:-Y}" in
      [Yy]*)
        if download_default_model; then
          MODEL_READY=1
        fi
        ;;
    esac
  fi
fi

if [[ "$MODEL_READY" -eq 0 ]]; then
  echo "提示：请将 .gguf 模型文件放入 $MODELS_DIR 后重启后台引擎。"
  command -v open >/dev/null 2>&1 && open "$MODELS_DIR" || true
fi

echo "[6/6] 正在向系统注册输入法..."
TIS_OUTPUT="$("$DEST_APP/Contents/MacOS/LlmIme" --register 2>&1 || true)"
echo "$TIS_OUTPUT"

echo ""
echo "============================================================"
echo "LLM-IME 安装完成！"
if [[ "$TIS_OUTPUT" == *"TIS_VISIBLE=1"* ]]; then
  echo "输入法已在系统中注册可见。如未出现在右上角菜单栏，请按以下路径确认："
else
  echo "请在系统设置中手动添加 LLM-IME（macOS 14 Sonoma / macOS 15 Sequoia）："
fi
echo "  1. 打开 系统设置 → 键盘 → 文字输入 → 输入法 → 编辑..."
echo "  2. 点击左下角 + 号，在 简体中文 下选择 LLM-IME → 添加"
echo "  3. 在右上角输入法菜单中切换到 LLM-IME 即可开始使用"
echo "============================================================"
