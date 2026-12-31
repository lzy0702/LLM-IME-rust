#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

LLAMA_COMMIT="1579b02545274244eb159d204218d8dfab37baf0"
LLAMA_REPO_URL="${LLAMA_REPO_URL:-https://github.com/ggml-org/llama.cpp.git}"

TOOLS_DIR="$REPO_ROOT/.tools"
SRC_DIR="$TOOLS_DIR/llama-cpp-master"
BUILD_DIR="$TOOLS_DIR/llama-cpp-metal-build"
BUILT_COMMIT_FILE="$BUILD_DIR/.built-commit"

if [[ -f "$BUILT_COMMIT_FILE" ]] \
  && [[ "$(tr -d '[:space:]' < "$BUILT_COMMIT_FILE")" == "$LLAMA_COMMIT" ]] \
  && [[ -e "$BUILD_DIR/bin/libllama.dylib" ]] \
  && [[ -e "$BUILD_DIR/bin/libggml-metal.dylib" ]]; then
  echo "[build-llama-mac] cache hit for $LLAMA_COMMIT at $BUILD_DIR; skipping rebuild."
  exit 0
fi

mkdir -p "$TOOLS_DIR"

if [[ ! -d "$SRC_DIR/.git" ]]; then
  echo "[build-llama-mac] cloning llama.cpp into $SRC_DIR ..."
  git clone --filter=blob:none --no-checkout "$LLAMA_REPO_URL" "$SRC_DIR"
fi

CURRENT_HEAD="$(git -C "$SRC_DIR" rev-parse HEAD 2>/dev/null || true)"
if [[ "$CURRENT_HEAD" != "$LLAMA_COMMIT" ]]; then
  echo "[build-llama-mac] checking out pinned commit $LLAMA_COMMIT ..."
  if ! git -C "$SRC_DIR" cat-file -e "${LLAMA_COMMIT}^{commit}" 2>/dev/null; then
    git -C "$SRC_DIR" fetch --depth=1 origin "$LLAMA_COMMIT"
  fi
  git -C "$SRC_DIR" checkout --detach "$LLAMA_COMMIT"
fi

GENERATOR_ARGS=()
if command -v ninja >/dev/null 2>&1; then
  GENERATOR_ARGS=(-G Ninja)
fi

JOBS="$(sysctl -n hw.ncpu 2>/dev/null || nproc 2>/dev/null || echo 4)"

echo "[build-llama-mac] configuring CMake in $BUILD_DIR ..."
cmake -S "$SRC_DIR" -B "$BUILD_DIR" ${GENERATOR_ARGS[@]+"${GENERATOR_ARGS[@]}"} \
  -DBUILD_SHARED_LIBS=ON \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_OSX_ARCHITECTURES=arm64 \
  -DCMAKE_OSX_DEPLOYMENT_TARGET=14.0 \
  -DCMAKE_INSTALL_RPATH="@loader_path" \
  -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON \
  -DGGML_BACKEND_DL=OFF \
  -DGGML_METAL=ON \
  -DGGML_METAL_EMBED_LIBRARY=ON \
  -DGGML_BLAS=ON \
  -DGGML_ACCELERATE=ON \
  -DGGML_OPENMP=OFF \
  -DGGML_NATIVE=OFF \
  -DGGML_VULKAN=OFF \
  -DGGML_CUDA=OFF \
  -DGGML_OPENVINO=OFF \
  -DLLAMA_BUILD_TESTS=OFF \
  -DLLAMA_BUILD_EXAMPLES=OFF \
  -DLLAMA_BUILD_SERVER=OFF \
  -DLLAMA_BUILD_COMMON=OFF \
  -DLLAMA_BUILD_TOOLS=OFF \
  -DLLAMA_BUILD_APP=OFF \
  -DLLAMA_OPENSSL=OFF

echo "[build-llama-mac] building with $JOBS jobs ..."
cmake --build "$BUILD_DIR" --config Release --parallel "$JOBS"

if [[ ! -e "$BUILD_DIR/bin/libllama.dylib" ]] || [[ ! -e "$BUILD_DIR/bin/libggml-metal.dylib" ]]; then
  echo "[build-llama-mac] error: expected libllama.dylib and libggml-metal.dylib in $BUILD_DIR/bin" >&2
  exit 1
fi

printf '%s\n' "$LLAMA_COMMIT" > "$BUILT_COMMIT_FILE"
echo "[build-llama-mac] built $LLAMA_COMMIT successfully."
