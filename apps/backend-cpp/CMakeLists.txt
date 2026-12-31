cmake_minimum_required(VERSION 3.24)
project(llm_ime_backend LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

if(NOT CMAKE_BUILD_TYPE)
  set(CMAKE_BUILD_TYPE Release)
endif()

if(MSVC)
  # Product CPU baseline: AVX2 is the minimum supported ISA (Intel/AMD). Higher ISA
  # levels only live in the separately built llama.cpp ggml-cpu variants, which are
  # selected at runtime, so this project's own targets stay at AVX2 and do not depend
  # on flags injected by an outer build script.
  add_compile_options(/arch:AVX2)
endif()

# Locate the deployment tree relative to this project (apps/backend-cpp).
get_filename_component(REPO_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/../.." ABSOLUTE)
get_filename_component(DEPLOY_ROOT "${REPO_ROOT}/.." ABSOLUTE)
# llama.cpp sources live under the repository .tools/ (gitignored) when developing;
# packaged/portable layouts keep them next to the repository instead.
set(_tools_in_repo "${REPO_ROOT}/.tools")
if(EXISTS "${_tools_in_repo}/llama-cpp-master/include/llama.h")
  set(_default_tools "${_tools_in_repo}")
else()
  set(_default_tools "${DEPLOY_ROOT}/.tools")
endif()
set(LLM_IME_TOOLS_ROOT "${_default_tools}" CACHE PATH "Tools root holding prebuilt llama.cpp + OpenVINO")
set(LLAMA_SRC "${LLM_IME_TOOLS_ROOT}/llama-cpp-master" CACHE PATH "llama.cpp source tree (headers)")
set(LLAMA_BUILD "${LLM_IME_TOOLS_ROOT}/llama-cpp-master-build" CACHE PATH "llama.cpp build tree (import libs + DLLs)")

if(NOT EXISTS "${LLAMA_SRC}/include/llama.h")
  message(FATAL_ERROR "llama.h not found under ${LLAMA_SRC}; set LLM_IME_TOOLS_ROOT")
endif()

# Inference backends are compile-time options. Each one links an additional ggml device
# library and stages its runtime DLL next to the executables.
#   LLM_IME_ENABLE_OPENVINO  iGPU (GPU.0) + NPU (AI Boost) through OpenVINO
#   LLM_IME_ENABLE_CUDA      NVIDIA dGPU through ggml-cuda
# Both may be ON at once (single binary with cpu/igpu/npu/dgpu), which needs a llama.cpp
# build configured with -DGGML_CUDA=ON -DGGML_OPENVINO=ON (apps/backend-cpp/build-llama.ps1).
option(LLM_IME_ENABLE_OPENVINO "Build the Intel iGPU/NPU inference backend (OpenVINO)" ON)
option(LLM_IME_ENABLE_CUDA "Build the NVIDIA dGPU inference backend (CUDA)" OFF)

if(NOT LLM_IME_ENABLE_OPENVINO AND NOT LLM_IME_ENABLE_CUDA)
  message(FATAL_ERROR "Enable at least one device backend (LLM_IME_ENABLE_OPENVINO / LLM_IME_ENABLE_CUDA)")
endif()

# llama.cpp backends come in two layouts, detected from the prebuilt tree:
#   static backends: import libraries (ggml-cpu.lib, ggml-openvino.lib, ...) are linked
#   GGML_BACKEND_DL: backend modules (ggml-cpu-<isa>.dll, ggml-openvino.dll, ...) are
#     loaded at runtime by ggml_backend_load_all() and no import libraries exist.
if(EXISTS "${LLAMA_BUILD}/ggml/src/ggml-cpu.lib")
  set(LLAMA_BACKEND_DL OFF)
else()
  set(LLAMA_BACKEND_DL ON)
endif()

set(LLAMA_IMPORT_LIBS
  "${LLAMA_BUILD}/src/llama.lib"
  "${LLAMA_BUILD}/ggml/src/ggml.lib"
  "${LLAMA_BUILD}/ggml/src/ggml-base.lib"
)
if(NOT LLAMA_BACKEND_DL)
  list(APPEND LLAMA_IMPORT_LIBS "${LLAMA_BUILD}/ggml/src/ggml-cpu.lib")
endif()
set(LLAMA_DEVICE_DLLS "")
if(LLM_IME_ENABLE_OPENVINO)
  if(NOT LLAMA_BACKEND_DL)
    list(APPEND LLAMA_IMPORT_LIBS "${LLAMA_BUILD}/ggml/src/ggml-openvino/ggml-openvino.lib")
  endif()
  list(APPEND LLAMA_DEVICE_DLLS "ggml-openvino.dll" "OpenCL.dll")
endif()
if(LLM_IME_ENABLE_CUDA)
  if(NOT LLAMA_BACKEND_DL)
    list(APPEND LLAMA_IMPORT_LIBS "${LLAMA_BUILD}/ggml/src/ggml-cuda/ggml-cuda.lib")
  endif()
  list(APPEND LLAMA_DEVICE_DLLS "ggml-cuda.dll")
endif()
foreach(lib ${LLAMA_IMPORT_LIBS})
  if(NOT EXISTS "${lib}")
    message(FATAL_ERROR "Import library missing: ${lib} (build llama.cpp into ${LLAMA_BUILD} first)")
  endif()
endforeach()

add_library(llama_prebuilt INTERFACE)
target_include_directories(llama_prebuilt INTERFACE
  "${LLAMA_SRC}/include"
  "${LLAMA_SRC}/ggml/include"
)
target_link_libraries(llama_prebuilt INTERFACE ${LLAMA_IMPORT_LIBS})

add_library(ime_core STATIC
  src/msgpack.cpp
  src/utf8.cpp
  src/device.cpp
  src/engine.cpp
  src/pinyin.cpp
  src/english.cpp
  src/mixed_input.cpp
  src/mixed_candidates.cpp
  src/dict.cpp
  src/char_index.cpp
  src/model_index.cpp
  src/candidates.cpp
  src/user_lexicon.cpp
  src/json.cpp
  src/protocol.cpp
  src/backend.cpp
  src/settings.cpp
  src/charset.cpp
  src/http_api.cpp
  src/pipe_server.cpp
)
target_include_directories(ime_core PUBLIC
  "${CMAKE_CURRENT_SOURCE_DIR}/include"
  "${CMAKE_CURRENT_SOURCE_DIR}/src"
  "${CMAKE_CURRENT_SOURCE_DIR}/third_party"
)
target_link_libraries(ime_core PUBLIC llama_prebuilt ws2_32)
if(LLM_IME_ENABLE_CUDA)
  target_compile_definitions(ime_core PUBLIC LLM_IME_ENABLE_CUDA=1)
endif()
if(LLM_IME_ENABLE_OPENVINO)
  target_compile_definitions(ime_core PUBLIC LLM_IME_ENABLE_OPENVINO=1)
endif()
if(MSVC)
  target_compile_options(ime_core PRIVATE /utf-8 /W3 /EHsc)
  target_compile_definitions(ime_core PRIVATE _CRT_SECURE_NO_WARNINGS NOMINMAX)
endif()

add_executable(llm_ime_backend src/main.cpp)
target_link_libraries(llm_ime_backend PRIVATE ime_core)

add_executable(ime_probe test/probe.cpp)
target_link_libraries(ime_probe PRIVATE ime_core)

add_executable(ime_test_client test/test_client.cpp)
target_link_libraries(ime_test_client PRIVATE ime_core)

add_executable(ime_dict_test test/dict_test.cpp)
target_link_libraries(ime_dict_test PRIVATE ime_core)

add_executable(ime_cand_test test/cand_test.cpp)
target_link_libraries(ime_cand_test PRIVATE ime_core)

# User lexicon v2 (prompt filter / freq stack / conditional n-gram, spec 2026-12-13).
add_executable(ime_user_words_test test/user_words_test.cpp)
target_link_libraries(ime_user_words_test PRIVATE ime_core psapi)

# Chat-template sizing regression for Engine::build_prompt (test/chat_template_test.cpp).
add_executable(ime_chat_template_test test/chat_template_test.cpp)
target_link_libraries(ime_chat_template_test PRIVATE ime_core)

# Settings/context regression tests (test/settings_test.cpp, test/context_test.cpp).
add_executable(ime_settings_test test/settings_test.cpp)
target_link_libraries(ime_settings_test PRIVATE ime_core)

add_executable(ime_context_test test/context_test.cpp)
target_link_libraries(ime_context_test PRIVATE ime_core)

# P1 loopback-only admin API + same-origin CORS guard (test/http_api_guard_test.cpp).
# Guarded on the file's presence so branches without it keep building.
if(EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/test/http_api_guard_test.cpp")
  add_executable(ime_http_api_guard_test test/http_api_guard_test.cpp)
  target_link_libraries(ime_http_api_guard_test PRIVATE ime_core)
endif()

# Repeatable memory/latency load driver for the dependency-upgrade A/B (see test/mem_load.cpp).
add_executable(mem_load test/mem_load.cpp)
target_link_libraries(mem_load PRIVATE ime_core psapi)

# M27 softmax phase bench + engine-level profile/equiv harnesses (test/softmax_bench.cpp,
# test/engine_softmax_profile.cpp). Model-gated modes take the model/assets via argv.
add_executable(ime_softmax_bench test/softmax_bench.cpp)
target_link_libraries(ime_softmax_bench PRIVATE ime_core)

add_executable(ime_engine_softmax_profile test/engine_softmax_profile.cpp)
target_link_libraries(ime_engine_softmax_profile PRIVATE ime_core)

if(MSVC)
  target_compile_options(ime_softmax_bench PRIVATE /utf-8 /W4 /WX /EHsc)
  target_compile_options(ime_engine_softmax_profile PRIVATE /utf-8 /W4 /WX /EHsc)
endif()

# M31 replay gate: committed-case regression over the candidate pipeline
# (test/replay/**). Dictionary level needs no model; model level activates only
# when LLM_IME_MODEL_PATH points at an existing GGUF (else it is skipped).
enable_testing()

add_executable(ime_replay_gate test/replay/replay_gate.cpp)
target_link_libraries(ime_replay_gate PRIVATE ime_core)
target_compile_definitions(ime_replay_gate PRIVATE
  LLM_IME_REPLAY_CASES="${CMAKE_CURRENT_SOURCE_DIR}/test/replay/cases.tsv"
  LLM_IME_REPLAY_BASELINE="${CMAKE_CURRENT_SOURCE_DIR}/test/replay/baseline.txt"
  LLM_IME_REPLAY_FIXTURE="${CMAKE_CURRENT_SOURCE_DIR}/test/replay/fixtures/user_words.json"
  LLM_IME_REPLAY_ASSETS="${REPO_ROOT}/apps/server/assets")

add_test(NAME ime_replay_gate COMMAND ime_replay_gate)
# P2-e: with LLM_IME_MODEL_PATH set the model level decodes 28 cases on CPU
# (>30s per request observed), so the timeout covers the model run, not the
# dict-only skip path.
set_tests_properties(ime_replay_gate PROPERTIES TIMEOUT 3600)

# B5 pipe-server hardening (test/pipe_server_test.cpp): an oversized LIM1 header
# drops only that connection, an at-cap frame still gets an answer, a mid-handler
# disconnect raises on_disconnect, and the server keeps serving throughout.
# advapi32 resolves the pipe security descriptor (InitializeSecurityDescriptor).
add_executable(ime_pipe_server_test test/pipe_server_test.cpp)
target_link_libraries(ime_pipe_server_test PRIVATE ime_core ws2_32 advapi32)
add_test(NAME ime_pipe_server_test COMMAND ime_pipe_server_test)
set_tests_properties(ime_pipe_server_test PROPERTIES TIMEOUT 120)

# P1 loopback/same-origin guard: helper checks plus a live StartHttpApi instance
# on a non-default port (46111+ scan), never the live 40001 backend.
if(TARGET ime_http_api_guard_test)
  add_test(NAME ime_http_api_guard_test COMMAND ime_http_api_guard_test)
  set_tests_properties(ime_http_api_guard_test PROPERTIES TIMEOUT 120)
endif()

# M36: the OpenVINO/TBB runtime is deliberately NOT staged next to the
# executables - an exe-dir openvino.dll copy shadows OV's plugin resolution
# (plugins sit next to the loaded frontend), leaving GPU.0 a CPU-only
# enumeration that GGML_ABORTs (M35 finding). Put the two toolkit runtime dirs
# on this test's PATH instead: the same dirs scripts/npu-env.ps1's
# setupvars.ps1 prepends. ENVIRONMENT_MODIFICATION (CMake >= 3.22) with
# path_list_prepend keeps the value semicolon-free per element; a plain
# ENVIRONMENT "PATH=a;b;c" splits at the semicolons (ctest keeps only the
# var=value elements) and a quoted value keeps the quote characters in PATH.
# Resolve the OpenVINO root the way scripts/npu-env.ps1 does:
# INTEL_OPENVINO_DIR (set by the toolkit's setupvars.ps1) wins; otherwise the
# versioned toolkit under LLM_IME_TOOLS_ROOT.
if(LLM_IME_ENABLE_OPENVINO)
  if(DEFINED ENV{INTEL_OPENVINO_DIR})
    set(OPENVINO_ROOT "$ENV{INTEL_OPENVINO_DIR}")
  else()
    set(OPENVINO_ROOT "${LLM_IME_TOOLS_ROOT}/openvino_toolkit_windows_2026.5.1.23908.ab249a03430_x86_64")
  endif()
  set(OPENVINO_RELEASE_BIN "${OPENVINO_ROOT}/runtime/bin/intel64/Release")
  set(OPENVINO_TBB_BIN "${OPENVINO_ROOT}/runtime/3rdparty/tbb/bin")
  foreach(_ov_dll "${OPENVINO_RELEASE_BIN}/openvino.dll" "${OPENVINO_TBB_BIN}/tbb12.dll")
    if(NOT EXISTS "${_ov_dll}")
      message(FATAL_ERROR
        "OpenVINO runtime DLL missing: ${_ov_dll} (OpenVINO root ${OPENVINO_ROOT}; "
        "set INTEL_OPENVINO_DIR or LLM_IME_TOOLS_ROOT as scripts/npu-env.ps1 does)")
    endif()
  endforeach()
  set_tests_properties(ime_replay_gate PROPERTIES
    ENVIRONMENT_MODIFICATION
    "PATH=path_list_prepend:${OPENVINO_RELEASE_BIN};PATH=path_list_prepend:${OPENVINO_TBB_BIN}")
endif()

# M33 test/mixed_input_test.cpp (SplitMixedInput camelCase unit tests, ime_core only);
# CMakeLists is M31-owned, so the target is guarded on the file's presence for branches
# that do not carry it.
if(EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/test/mixed_input_test.cpp")
  add_executable(ime_mixed_input_test test/mixed_input_test.cpp)
  target_link_libraries(ime_mixed_input_test PRIVATE ime_core)
endif()

# Stage the llama.cpp / ggml runtime DLLs next to the binaries so they load without
# the build bin/ on PATH. The OpenVINO/TBB runtime stays out of the exe dirs on
# purpose (M36: an exe-dir openvino.dll copy shadows OV plugin resolution, see the
# replay-gate ENVIRONMENT_MODIFICATION above) and resolves from the toolkit via
# PATH. CUDA runtime DLLs (cudart/cublas) come from the CUDA toolkit bin/ on PATH.
set(RUNTIME_DLL_DIR "${LLAMA_BUILD}/bin")
set(RUNTIME_DLL_FILES
  "${RUNTIME_DLL_DIR}/llama.dll"
  "${RUNTIME_DLL_DIR}/ggml.dll"
  "${RUNTIME_DLL_DIR}/ggml-base.dll"
)
if(LLAMA_BACKEND_DL)
  # One ggml-cpu-<isa>.dll per ISA feature set: ggml_backend_load_all() scores them
  # against the running CPU and loads the best one, so every variant ships.
  file(GLOB GGML_CPU_VARIANT_DLLS "${RUNTIME_DLL_DIR}/ggml-cpu-*.dll")
  if(NOT GGML_CPU_VARIANT_DLLS)
    message(FATAL_ERROR
      "ggml-cpu variant DLLs missing under ${RUNTIME_DLL_DIR}; build llama.cpp with "
      "-DGGML_BACKEND_DL=ON -DGGML_CPU_ALL_VARIANTS=ON (apps/backend-cpp/build-llama.ps1)")
  endif()
  list(APPEND RUNTIME_DLL_FILES ${GGML_CPU_VARIANT_DLLS})
else()
  list(APPEND RUNTIME_DLL_FILES "${RUNTIME_DLL_DIR}/ggml-cpu.dll")
endif()
foreach(dll ${LLAMA_DEVICE_DLLS})
  if(EXISTS "${RUNTIME_DLL_DIR}/${dll}")
    list(APPEND RUNTIME_DLL_FILES "${RUNTIME_DLL_DIR}/${dll}")
  elseif(dll STREQUAL "OpenCL.dll")
    # Official Khronos ICD loader: Windows ships one in System32, so a tree without a
    # local copy still resolves OpenCL for the OpenVINO GPU plugin.
    message(STATUS "OpenCL.dll not staged from ${RUNTIME_DLL_DIR}; using the system ICD loader")
  else()
    message(FATAL_ERROR "Runtime DLL missing: ${RUNTIME_DLL_DIR}/${dll}")
  endif()
endforeach()
set(RUNTIME_DLL_TARGETS
  llm_ime_backend ime_probe ime_test_client ime_dict_test ime_cand_test
  ime_user_words_test ime_chat_template_test ime_settings_test ime_context_test
  mem_load ime_softmax_bench ime_engine_softmax_profile ime_replay_gate
  ime_pipe_server_test)
if(TARGET ime_mixed_input_test)
  list(APPEND RUNTIME_DLL_TARGETS ime_mixed_input_test)
endif()
if(TARGET ime_http_api_guard_test)
  list(APPEND RUNTIME_DLL_TARGETS ime_http_api_guard_test)
endif()
foreach(tgt ${RUNTIME_DLL_TARGETS})
  add_custom_command(TARGET ${tgt} POST_BUILD
    COMMAND ${CMAKE_COMMAND} -E copy_if_different
      ${RUNTIME_DLL_FILES}
      "$<TARGET_FILE_DIR:${tgt}>"
    COMMENT "Staging llama.cpp runtime DLLs for ${tgt}"
  )
endforeach()