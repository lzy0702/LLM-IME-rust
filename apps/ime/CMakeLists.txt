cmake_minimum_required(VERSION 3.24)

project(llm_ime_frontend VERSION 0.9.2 LANGUAGES CXX RC)

if(NOT WIN32 OR NOT MSVC)
  message(FATAL_ERROR "LLM IME requires MSVC on Windows")
endif()

set(LLM_IME_ARCH "x64" CACHE STRING "Target architecture")
set_property(CACHE LLM_IME_ARCH PROPERTY STRINGS x64 x86 ARM64)
if(NOT LLM_IME_ARCH MATCHES "^(x64|x86|ARM64)$")
  message(FATAL_ERROR "LLM_IME_ARCH must be x64, x86, or ARM64")
endif()
if(LLM_IME_ARCH STREQUAL "x86" AND NOT CMAKE_SIZEOF_VOID_P EQUAL 4)
  message(FATAL_ERROR "x86 requires a 32-bit MSVC generator")
endif()
if(NOT LLM_IME_ARCH STREQUAL "x86" AND NOT CMAKE_SIZEOF_VOID_P EQUAL 8)
  message(FATAL_ERROR "${LLM_IME_ARCH} requires a 64-bit MSVC generator")
endif()

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded$<$<CONFIG:Debug>:Debug>")

add_library(llm_ime_core STATIC
  src/backend_launcher.cpp
  src/backend_worker.cpp
  src/candidate_accessibility.cpp
  src/candidate_layout.cpp
  src/candidate_ui_element.cpp
  src/candidate_position.cpp
  src/candidate_window.cpp
  src/composition_controller.cpp
  src/diagnostics.cpp
  src/display_attribute.cpp
  src/globals.cpp
  src/input_state.cpp
  src/language_bar.cpp
  src/msgpack.cpp
  src/pipe_client.cpp
  src/protocol.cpp
  src/registration.cpp
  src/runtime_paths.cpp
  src/security_utils.cpp
  src/settings.cpp
  src/settings_client.cpp
  src/settings_watcher.cpp
  src/special_input.cpp
  src/symbol_table.cpp
)

target_include_directories(llm_ime_core
  PUBLIC
    ${CMAKE_CURRENT_SOURCE_DIR}/include
)

target_compile_definitions(llm_ime_core
  PUBLIC
    UNICODE
    _UNICODE
    WIN32_LEAN_AND_MEAN
    NOMINMAX
)

target_compile_options(llm_ime_core PRIVATE /W4 /WX /permissive- /utf-8 /EHsc)

target_link_libraries(llm_ime_core
  PUBLIC
    advapi32
    d2d1
    dwrite
    ole32
    shell32
    user32
    uuid
    winhttp
    uiautomationcore
)

add_library(LlmIme SHARED
  LlmIme.def
  src/class_factory.cpp
  src/dllmain.cpp
  src/text_service.cpp
  src/version.rc
)

target_link_libraries(LlmIme PRIVATE llm_ime_core)
target_compile_options(LlmIme PRIVATE /W4 /WX /permissive- /utf-8 /EHsc)
set_target_properties(LlmIme PROPERTIES
  OUTPUT_NAME "LlmIme"
  PREFIX ""
)

include(CTest)
if(BUILD_TESTING)
  add_executable(LlmImeSmoke tests/smoke.cpp)
  target_link_libraries(LlmImeSmoke PRIVATE llm_ime_core shlwapi)
  target_compile_options(LlmImeSmoke PRIVATE /W4 /WX /permissive- /utf-8 /EHsc)
  add_test(NAME llm_ime_foundation_smoke
    COMMAND LlmImeSmoke $<TARGET_FILE:LlmIme>)

  add_executable(LlmImeCoreTests tests/core_tests.cpp)
  target_link_libraries(LlmImeCoreTests PRIVATE llm_ime_core)
  target_compile_options(LlmImeCoreTests PRIVATE /W4 /WX /permissive- /utf-8 /EHsc)
  add_test(NAME llm_ime_core_tests COMMAND LlmImeCoreTests)
  set_tests_properties(llm_ime_core_tests PROPERTIES TIMEOUT 60)

  add_executable(LlmImeCompositionTests tests/composition_tests.cpp)
  target_link_libraries(LlmImeCompositionTests PRIVATE llm_ime_core)
  target_compile_options(LlmImeCompositionTests PRIVATE /W4 /WX /permissive- /utf-8 /EHsc)
  add_test(NAME llm_ime_composition_tests COMMAND LlmImeCompositionTests)

  add_executable(LlmImeTextServiceTests
    tests/text_service_tests.cpp
    src/text_service.cpp
  )
  target_link_libraries(LlmImeTextServiceTests PRIVATE llm_ime_core)
  target_compile_options(LlmImeTextServiceTests PRIVATE /W4 /WX /permissive- /utf-8 /EHsc)
  add_test(NAME llm_ime_text_service_tests COMMAND LlmImeTextServiceTests)
  set_tests_properties(llm_ime_text_service_tests PROPERTIES TIMEOUT 30)

  add_executable(LlmImeCandidateWindowTests tests/candidate_window_tests.cpp)
  target_link_libraries(LlmImeCandidateWindowTests PRIVATE llm_ime_core ws2_32)
  target_compile_options(LlmImeCandidateWindowTests PRIVATE /W4 /WX /permissive- /utf-8 /EHsc)
  add_test(NAME llm_ime_candidate_window_tests COMMAND LlmImeCandidateWindowTests)
  set_tests_properties(llm_ime_candidate_window_tests PROPERTIES TIMEOUT 30)

  add_executable(LlmImeProtocolStressTests tests/protocol_stress_tests.cpp)
  target_link_libraries(LlmImeProtocolStressTests PRIVATE llm_ime_core)
  target_compile_options(LlmImeProtocolStressTests PRIVATE /W4 /WX /permissive- /utf-8 /EHsc)
  add_test(NAME llm_ime_protocol_stress_tests COMMAND LlmImeProtocolStressTests)
  set_tests_properties(llm_ime_protocol_stress_tests PROPERTIES TIMEOUT 45)

  add_executable(LlmImeProductTests tests/product_tests.cpp)
  target_link_libraries(LlmImeProductTests PRIVATE llm_ime_core ws2_32)
  target_compile_options(LlmImeProductTests PRIVATE /W4 /WX /permissive- /utf-8 /EHsc)
  add_test(NAME llm_ime_product_tests COMMAND LlmImeProductTests)
  set_tests_properties(llm_ime_product_tests PROPERTIES TIMEOUT 30)

  add_executable(LlmImeCompatibilityTests tests/compatibility_tests.cpp)
  target_link_libraries(LlmImeCompatibilityTests PRIVATE llm_ime_core)
  target_compile_options(LlmImeCompatibilityTests PRIVATE /W4 /WX /permissive- /utf-8 /EHsc)
  add_test(NAME llm_ime_compatibility_tests COMMAND LlmImeCompatibilityTests)
  set_tests_properties(llm_ime_compatibility_tests PROPERTIES TIMEOUT 30)

  find_program(POWERSHELL_EXECUTABLE pwsh.exe REQUIRED)

  add_executable(LlmImeStabilityTests tests/stability_tests.cpp)
  target_link_libraries(LlmImeStabilityTests PRIVATE llm_ime_core psapi)
  target_compile_options(LlmImeStabilityTests PRIVATE /W4 /WX /permissive- /utf-8 /EHsc)
  add_test(NAME llm_ime_stability_tests COMMAND LlmImeStabilityTests)
  set_tests_properties(llm_ime_stability_tests PROPERTIES TIMEOUT 90)

  foreach(test_name IN ITEMS
      llm_ime_foundation_smoke
      llm_ime_core_tests
      llm_ime_candidate_window_tests
      llm_ime_protocol_stress_tests
      llm_ime_product_tests
      llm_ime_stability_tests
      llm_ime_text_service_tests)
    set_tests_properties(${test_name} PROPERTIES
      ENVIRONMENT "LLM_IME_DATA_DIR=${CMAKE_CURRENT_BINARY_DIR}/test-runtime/${test_name}")
  endforeach()

  add_test(NAME llm_ime_upgrade_matrix
    COMMAND ${POWERSHELL_EXECUTABLE} -NoProfile -ExecutionPolicy Bypass
      -File ${CMAKE_CURRENT_SOURCE_DIR}/tests/upgrade_matrix.ps1
      -DllPath $<TARGET_FILE:LlmIme>
      -WorkDir ${CMAKE_CURRENT_BINARY_DIR}/upgrade-matrix-test)

  add_test(NAME llm_ime_install_scripts
    COMMAND ${POWERSHELL_EXECUTABLE} -NoProfile -ExecutionPolicy Bypass
      -File ${CMAKE_CURRENT_SOURCE_DIR}/tests/install_scripts.ps1
      -DllPath $<TARGET_FILE:LlmIme>
      -WorkDir ${CMAKE_CURRENT_BINARY_DIR}/install-script-test)

  # M25 installer user-scope / locked-file regression (package install/uninstall/sfx).
  add_test(NAME llm_ime_installer_user_scope
    COMMAND ${POWERSHELL_EXECUTABLE} -NoProfile -ExecutionPolicy Bypass
      -File ${CMAKE_CURRENT_SOURCE_DIR}/tests/installer_user_scope.ps1
      -DllPath $<TARGET_FILE:LlmIme>
      -WorkDir ${CMAKE_CURRENT_BINARY_DIR}/installer-user-scope-test)

  # M21 gui-tail-spike-fix: backend cancellation regression. The backend
  # sources are pulled in as an EXCLUDE_FROM_ALL subproject (built on demand
  # through the link dependency); the backend's own CMakeLists is M15-owned.
  add_subdirectory("${CMAKE_CURRENT_SOURCE_DIR}/../backend-cpp"
                   "${CMAKE_CURRENT_BINARY_DIR}/backend-cpp" EXCLUDE_FROM_ALL)

  add_executable(LlmImeCancellationTests tests/cancellation_tests.cpp)
  # R1 rework: the backend runs as the real product exe (spawned by the test,
  # exclusive pipe + HTTP), so the test TU carries only ime-tree headers - no
  # second llm_ime::Candidate layout, no in-process Backend/dict heap surface.
  add_dependencies(LlmImeCancellationTests llm_ime_backend)
  # M36: the backend subproject's add_test registers ime_replay_gate in this
  # tree's ctest, but EXCLUDE_FROM_ALL keeps it out of the default build, so
  # the test reported Not Run (M35 finding). Build it through the cancellation
  # target - already ALL and already dependency-linked to llm_ime_backend -
  # rather than dropping EXCLUDE_FROM_ALL for the whole subproject, which
  # would pull every backend test executable into the default build.
  add_dependencies(LlmImeCancellationTests ime_replay_gate)
  if(TARGET ime_http_api_guard_test)
    # A8: same EXCLUDE_FROM_ALL pattern as ime_replay_gate above, or the guard
    # test registers in this tree's ctest without ever being built (Not Run).
    add_dependencies(LlmImeCancellationTests ime_http_api_guard_test)
  endif()
  if(TARGET ime_pipe_server_test)
    # B5: same EXCLUDE_FROM_ALL pattern as ime_replay_gate above, or the pipe
    # test registers in this tree's ctest without ever being built (Not Run).
    add_dependencies(LlmImeCancellationTests ime_pipe_server_test)
  endif()
  target_link_libraries(LlmImeCancellationTests PRIVATE llm_ime_core
                        ws2_32 dbghelp psapi)
  target_compile_options(LlmImeCancellationTests PRIVATE /W4 /WX /permissive- /utf-8 /EHsc)
  add_test(NAME llm_ime_cancellation_tests COMMAND LlmImeCancellationTests)
  # 8-step suite (R3): observed 38.66s idle vs >300s under loaded machines
  # (three TIMEOUT-300 runs on 2026-12-15); 600s keeps headroom without
  # masking a real hang (per-step backend spawns are seconds-scale).
  set_tests_properties(llm_ime_cancellation_tests PROPERTIES TIMEOUT 600)
  # Model-gated real-stack test: empty LLM_IME_TEST_MODEL skips it. The backend
  # exe path is injected so the test spawns the exact build under test.
  set(LLM_IME_TEST_MODEL "" CACHE FILEPATH
      "Model gguf for the cancellation regression (empty = skip)")
  set(LLM_IME_TEST_ASSETS "" CACHE PATH
      "Assets dir for the cancellation regression (empty = PF default)")
  set_tests_properties(llm_ime_cancellation_tests PROPERTIES
    ENVIRONMENT "LLM_IME_TEST_MODEL=${LLM_IME_TEST_MODEL};LLM_IME_TEST_ASSETS=${LLM_IME_TEST_ASSETS};LLM_IME_TEST_BACKEND_EXE=$<TARGET_FILE:llm_ime_backend>")
endif()
