# CUDA add-on

Extract this archive into the parent directory of the `llm-ime-0.8.0-x64-full` base directory. Both archives use that same top-level directory name. Allow overwriting so the CUDA files merge into the base installation. The GUI SFX `llm-ime-0.8.0-x64-cuda.exe` only extracts the add-on; it does not run the base installer.

The add-on contains the native `@node-llama-cpp/win-x64-cuda` and `@node-llama-cpp/win-x64-cuda-ext` packages for x64 Windows with a supported NVIDIA dGPU and driver.

Set `backend\backend-launch.env` to:

```ini
LLM_IME_DEVICE=cuda
PORT=40001
```

`cuda` is an alias for the engine's `dgpu` backend. If CUDA initialization fails, stop the backend, set `LLM_IME_DEVICE=cpu`, and start it again. NPU is not supported by the current engine.
