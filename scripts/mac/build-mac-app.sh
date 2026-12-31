#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

MODEL_PATH=""
CREATE_DMG=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --model)
      if [[ $# -lt 2 ]]; then
        echo "[build-mac-app] error: --model requires a path" >&2
        exit 1
      fi
      MODEL_PATH="$2"
      shift 2
      ;;
    --dmg)
      CREATE_DMG=1
      shift
      ;;
    -h|--help)
      echo "usage: bash scripts/mac/build-mac-app.sh [--model <path.gguf>] [--dmg]"
      exit 0
      ;;
    *)
      echo "[build-mac-app] error: unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

validate_gguf() {
  local path="$1"
  if [[ ! -f "$path" ]]; then
    echo "[build-mac-app] error: model file not found: $path" >&2
    return 1
  fi
  local size
  size="$(wc -c < "$path" | tr -d ' ')"
  if [[ "$size" -lt 64 ]]; then
    echo "[build-mac-app] error: model file too small ($size bytes): $path" >&2
    return 1
  fi
  local magic
  magic="$(python3 -c 'import sys; f=open(sys.argv[1],"rb"); print(f.read(4).decode("latin1"))' "$path")"
  if [[ "$magic" != "GGUF" ]]; then
    echo "[build-mac-app] error: invalid GGUF magic in $path" >&2
    return 1
  fi
}

scan_diag_markers() {
  local target_file="$1"
  python3 - "$target_file" <<'PY'
import sys

markers = [
    "LLM_IME_LATENCY_DUMP",
    "LLM IME latency",
    "latency chain",
    "latency dump",
    "LLM_IME_CANCEL_TRACE",
    "LLM_IME_CANCEL_EPOCH",
    "cancel: type=",
    "DumpNow",
    "LLM_IME_TEST_MODEL",
    "latency_trace",
]

path = sys.argv[1]
with open(path, "rb") as f:
    data = f.read()

latin1 = data.decode("latin1")
utf16le = data.decode("utf-16le", errors="ignore")

hits = [m for m in markers if (m in latin1) or (m in utf16le)]
if hits:
    sys.stderr.write(f"[build-mac-app] diag marker hit in {path}: {', '.join(hits)}\n")
    sys.exit(1)
PY
}

check_otool_whitelist() {
  local bin="$1"
  local bad
  bad="$(otool -L "$bin" | tail -n +2 | awk '{print $1}' | grep -vE '^(@loader_path/|/System/Library/|/usr/lib/)' || true)"
  if [[ -n "$bad" ]]; then
    echo "[build-mac-app] error: disallowed library dependency in $bin:" >&2
    echo "$bad" >&2
    exit 1
  fi
}

if [[ -n "$MODEL_PATH" ]]; then
  validate_gguf "$MODEL_PATH"
fi

# 1. Web UI dist
if [[ ! -f "$REPO_ROOT/apps/web/dist/index.html" ]]; then
  echo "[build-mac-app] running pnpm run web:build ..."
  (cd "$REPO_ROOT" && pnpm run web:build)
fi
if [[ ! -f "$REPO_ROOT/apps/web/dist/index.html" ]]; then
  echo "[build-mac-app] error: apps/web/dist/index.html missing after build" >&2
  exit 1
fi

# 2. Rust build
LLAMA_BUILD_DIR="${LLM_IME_LLAMA_BUILD_DIR:-$REPO_ROOT/.tools/llama-cpp-metal-build}"
if [[ ! -d "$LLAMA_BUILD_DIR/bin" ]]; then
  echo "[build-mac-app] error: llama build dir missing: $LLAMA_BUILD_DIR/bin (run scripts/mac/build-llama-mac.sh first)" >&2
  exit 1
fi

echo "[build-mac-app] building Rust targets for aarch64-apple-darwin ..."
LLM_IME_LLAMA_BUILD_DIR="$LLAMA_BUILD_DIR" \
  cargo build --release --target aarch64-apple-darwin -p llm-ime-mac -p llm-ime-backend

BACKEND_BIN="$REPO_ROOT/target/aarch64-apple-darwin/release/llm_ime_backend"
MAC_LIB="$REPO_ROOT/target/aarch64-apple-darwin/release/libllm_ime_mac.a"

echo "[build-mac-app] scanning release artifacts for diagnostic markers ..."
scan_diag_markers "$BACKEND_BIN"
scan_diag_markers "$MAC_LIB"

# 3. Assemble app bundle
DIST_ROOT="$REPO_ROOT/dist"
DIST_DIR="$DIST_ROOT/LlmIme-arm64"
APP="$DIST_DIR/LlmIme.app"

rm -rf "$DIST_DIR"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Helpers" "$APP/Contents/Resources/assets" "$APP/Contents/Resources/web"

cp "$REPO_ROOT/apps/ime-mac/Info.plist" "$APP/Contents/Info.plist"
cp -R "$REPO_ROOT/apps/ime-mac/Resources/en.lproj" "$APP/Contents/Resources/"
cp -R "$REPO_ROOT/apps/ime-mac/Resources/zh-Hans.lproj" "$APP/Contents/Resources/"
cp "$REPO_ROOT/apps/ime-mac/Resources/start-backend.sh" "$APP/Contents/Resources/start-backend.sh"
chmod +x "$APP/Contents/Resources/start-backend.sh"

for opt_asset in LlmIme.icns menu_icon.png; do
  if [[ -f "$REPO_ROOT/apps/ime-mac/Resources/$opt_asset" ]]; then
    cp "$REPO_ROOT/apps/ime-mac/Resources/$opt_asset" "$APP/Contents/Resources/$opt_asset"
  fi
done
if [[ ! -f "$APP/Contents/Resources/LlmIme.icns" ]]; then
  plutil -remove tsInputMethodIconFileKey "$APP/Contents/Info.plist"
fi

# Copy web dist and server assets (never modify repo's apps/server/assets!)
cp -R "$REPO_ROOT/apps/web/dist/." "$APP/Contents/Resources/web/"
cp -R "$REPO_ROOT/apps/server/assets/." "$APP/Contents/Resources/assets/"

echo "[build-mac-app] generating staged ms_dict.tsv ..."
node "$REPO_ROOT/scripts/mac/gen-dict-mac.mjs" "$APP/Contents/Resources/assets/dict"
DICT_LINES="$(wc -l < "$APP/Contents/Resources/assets/dict/ms_dict.tsv" | tr -d ' ')"
if [[ "$DICT_LINES" -le 200000 ]]; then
  echo "[build-mac-app] error: ms_dict.tsv has only $DICT_LINES lines (expected > 200000)" >&2
  exit 1
fi
echo "[build-mac-app] staged ms_dict.tsv has $DICT_LINES lines."

# 4. Compile Swift IMK shell
echo "[build-mac-app] compiling Swift InputMethodKit shell ..."
swiftc -sdk "$(xcrun --sdk macosx --show-sdk-path)" -O -swift-version 5 -target arm64-apple-macosx14.0 -module-name LlmIme -import-objc-header "$REPO_ROOT/crates/llm-ime-mac/include/llm_ime_mac.h" "$REPO_ROOT"/apps/ime-mac/Sources/*.swift "$REPO_ROOT/target/aarch64-apple-darwin/release/libllm_ime_mac.a" -framework Cocoa -framework InputMethodKit -framework Carbon -o "$APP/Contents/MacOS/LlmIme"
chmod +x "$APP/Contents/MacOS/LlmIme"

# 5. Stage backend binary + Metal/llama dylibs (preserving versioned files & symlinks)
cp -a "$BACKEND_BIN" "$APP/Contents/Helpers/llm_ime_backend"
chmod +x "$APP/Contents/Helpers/llm_ime_backend"

shopt -s nullglob
LLAMA_DYLIBS=("$LLAMA_BUILD_DIR/bin/"libllama*.dylib "$LLAMA_BUILD_DIR/bin/"libggml*.dylib)
shopt -u nullglob
if [[ "${#LLAMA_DYLIBS[@]}" -eq 0 ]]; then
  echo "[build-mac-app] error: no libllama*.dylib or libggml*.dylib found in $LLAMA_BUILD_DIR/bin" >&2
  exit 1
fi
cp -a "${LLAMA_DYLIBS[@]}" "$APP/Contents/Helpers/"
if [[ ! -e "$APP/Contents/Helpers/libllama.dylib" ]] || [[ ! -e "$APP/Contents/Helpers/libggml-metal.dylib" ]]; then
  echo "[build-mac-app] error: missing libllama.dylib or libggml-metal.dylib in $APP/Contents/Helpers after staging" >&2
  exit 1
fi

# Normalize LC_ID_DYLIB (-id) and @rpath references (-change) on real files only (never symlinks!)
shopt -s nullglob
for f in "$APP/Contents/Helpers/"*.dylib; do
  if [ -f "$f" ] && [ ! -L "$f" ]; then
    install_name_tool -id "@loader_path/$(basename "$f")" "$f"
    while IFS= read -r dep; do
      [[ -z "$dep" ]] && continue
      install_name_tool -change "$dep" "@loader_path/$(basename "$dep")" "$f"
    done < <(otool -L "$f" | tail -n +2 | awk '{print $1}' | grep '^@rpath/' || true)
  fi
done
shopt -u nullglob

while IFS= read -r dep; do
  [[ -z "$dep" ]] && continue
  install_name_tool -change "$dep" "@loader_path/$(basename "$dep")" "$APP/Contents/Helpers/llm_ime_backend"
done < <(otool -L "$APP/Contents/Helpers/llm_ime_backend" | tail -n +2 | awk '{print $1}' | grep '^@rpath/' || true)

# 6. Copy optional model BEFORE signing
if [[ -n "$MODEL_PATH" ]]; then
  echo "[build-mac-app] bundling model before signing: $MODEL_PATH"
  mkdir -p "$APP/Contents/Resources/model"
  MODEL_NAME="$(basename "$MODEL_PATH")"
  cp "$MODEL_PATH" "$APP/Contents/Resources/model/$MODEL_NAME"
  printf '%s\n' "$MODEL_NAME" > "$APP/Contents/Resources/model/model-default.txt"
fi

# 7. Verify otool -L whitelist on all non-symlink Mach-O files
echo "[build-mac-app] verifying otool -L dependency whitelist ..."
check_otool_whitelist "$APP/Contents/MacOS/LlmIme"
check_otool_whitelist "$APP/Contents/Helpers/llm_ime_backend"
test -e "$APP/Contents/Helpers/libllama.dylib"
test -e "$APP/Contents/Helpers/libggml-metal.dylib"
CHECKED_DYLIBS=0
shopt -s nullglob
for f in "$APP/Contents/Helpers/"*.dylib; do
  if [ -f "$f" ] && [ ! -L "$f" ]; then
    check_otool_whitelist "$f"
    CHECKED_DYLIBS=$((CHECKED_DYLIBS + 1))
  fi
done
shopt -u nullglob
if [[ "$CHECKED_DYLIBS" -eq 0 ]]; then
  echo "[build-mac-app] error: zero real .dylib files checked in $APP/Contents/Helpers" >&2
  exit 1
fi

# 8. Strip xattrs & sign explicitly inside-out (no --deep on signing!)
echo "[build-mac-app] stripping xattrs and signing inside-out ..."
xattr -cr "$APP"

shopt -s nullglob
for f in "$APP/Contents/Helpers/"*.dylib "$APP/Contents/Helpers/"*.so; do
  if [ -f "$f" ] && [ ! -L "$f" ]; then
    codesign --force --sign - "$f"
  fi
done
shopt -u nullglob

codesign --force --sign - "$APP/Contents/Helpers/llm_ime_backend"
codesign --force --sign - "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"

# 9. Stage installer docs & create distributable archives
cp "$SCRIPT_DIR/install-mac.sh" "$DIST_DIR/install-mac.sh"
cp "$SCRIPT_DIR/uninstall-mac.sh" "$DIST_DIR/uninstall-mac.sh"
chmod +x "$DIST_DIR/install-mac.sh" "$DIST_DIR/uninstall-mac.sh"
if [[ -f "$REPO_ROOT/apps/ime-mac/README-MAC.md" ]]; then
  cp "$REPO_ROOT/apps/ime-mac/README-MAC.md" "$DIST_DIR/README-MAC.md"
fi

ZIP_PATH="$DIST_ROOT/LlmIme-arm64.zip"
rm -f "$ZIP_PATH"
ditto -c -k --norsrc --keepParent "$DIST_DIR" "$ZIP_PATH"

ARCHIVE_LIST=("$ZIP_PATH")
if [[ "$CREATE_DMG" -eq 1 ]]; then
  DMG_PATH="$DIST_ROOT/LlmIme-arm64.dmg"
  rm -f "$DMG_PATH"
  hdiutil create -volname "LLM-IME" -srcfolder "$DIST_DIR" -ov -format UDZO "$DMG_PATH"
  ARCHIVE_LIST+=("$DMG_PATH")
fi

(cd "$DIST_ROOT" && shasum -a 256 "${ARCHIVE_LIST[@]##*/}" > SHA256SUMS.txt)
echo "[build-mac-app] packaged artifacts in $DIST_ROOT:"
cat "$DIST_ROOT/SHA256SUMS.txt"
