# Cross-Platform GPU Inference and Backend Selection

Voxa runs speech inference inside the isolated worker process via `voxa-speech-engine` and `transcribe-cpp` (`0.6.x` / GGML). GPU acceleration is completely decoupled from GPUI desktop rendering: a working GPUI renderer says nothing about speech acceleration, and CPU inference remains a first-class, always-available fallback on every supported OS.

## Supported Engine, OS, and Accelerator Matrix

Both **Parakeet** (streaming English) and **Whisper** (multilingual batch) execute on `transcribe.cpp` / GGML and share the same validated OS backend preference order defined in [`crates/voxa-speech-engine/src/backend.rs`](../crates/voxa-speech-engine/src/backend.rs).

| OS | Priority | Accelerator | `ComputeBackend` | Minimum Driver / Runtime | Passive Runtime Library Check | Cargo Features (`voxa-speech-engine`) |
| --- | --- | --- | --- | --- | --- | --- |
| **macOS** (Apple Silicon & Intel) | 1 | Apple Metal | `ComputeBackend::Metal` | macOS 13.0+ / Metal 3 (`3.0`) | `/System/Library/Frameworks/Metal.framework` | `parakeet-metal`, `whisper-metal` |
| **macOS** | Fallback | CPU | `ComputeBackend::Cpu` | Always available | None | `parakeet`, `whisper` |
| **Windows** (x86\_64) | 1 | NVIDIA CUDA | `ComputeBackend::Cuda` | CUDA Driver `12.0`+ (NVIDIA R525+) | `%SystemRoot%\System32\nvcuda.dll` | `parakeet-cuda`, `whisper-cuda` |
| **Windows** (x86\_64) | 2 | Vulkan | `ComputeBackend::Vulkan` | Vulkan `1.2`+ (16-bit storage) | `%SystemRoot%\System32\vulkan-1.dll` | `parakeet-vulkan`, `whisper-vulkan` |
| **Windows** (x86\_64) | Fallback | CPU | `ComputeBackend::Cpu` | Always available | None | `parakeet`, `whisper` |
| **Linux** (x86\_64 & aarch64) | 1 | NVIDIA CUDA | `ComputeBackend::Cuda` | CUDA Driver `12.0`+ (NVIDIA R525+) | `libcuda.so.1` / `libcuda.so` | `parakeet-cuda`, `whisper-cuda` |
| **Linux** (x86\_64) | 2 | AMD ROCm / HIP | `ComputeBackend::Rocm` | ROCm / HIP `6.0`+ | `libamdhip64.so.6` / `libamdhip64.so` | `parakeet-rocm`, `whisper-rocm` |
| **Linux** (x86\_64 & aarch64) | 3 | Vulkan | `ComputeBackend::Vulkan` | Vulkan `1.2`+ (16-bit storage) | `libvulkan.so.1` / `libvulkan.so` | `parakeet-vulkan`, `whisper-vulkan` |
| **Linux** | Fallback | CPU | `ComputeBackend::Cpu` | Always available | None | `parakeet`, `whisper` |

### Unsupported Combinations

- **DirectML**: Not exposed by `transcribe-cpp 0.6.0` / GGML; Windows GPU inference uses **CUDA** (NVIDIA) and **Vulkan** (NVIDIA, AMD, Intel).
- **ROCm on Windows**: Not part of Voxa's validated matrix; AMD GPUs on Windows use **Vulkan** with CPU fallback.
- **CUDA / Vulkan / ROCm on macOS**: Not supported; macOS uses **Metal** with CPU fallback.
- **Metal on Windows / Linux**: Not supported.

## Backend Selection and CPU Fallback Policy

Native engines (`ParakeetEngine` and `WhisperEngine`) load verified local models through `native::load_with_fallback`, backed by `select_backend_plan` in [`crates/voxa-speech-engine/src/backend.rs`](../crates/voxa-speech-engine/src/backend.rs):

1. **Strict CPU opt-out (`BackendPreference::Cpu`)**:
   - Returns `[ComputeBackend::Cpu]` immediately.
   - Never invokes `GpuRuntimeProbe::probe`, `transcribe_cpp::init_backends_default()`, `backend_available()`, or `devices()`.
2. **CPU-only builds**:
   - When no GPU Cargo feature (`*-metal`, `*-cuda`, `*-vulkan`, `*-rocm`) is compiled in, every OS GPU entry is recorded as `RuntimeProbeStatus::NotCompiled` without probing the host, and only strict CPU is attempted.
3. **Passive driver/runtime probing (`BackendPreference::Auto`)**:
   - Evaluates the OS matrix in priority order (`TargetOs::current()`).
   - Respects `TRANSCRIBE_BACKENDS` environment narrowing (for example `TRANSCRIBE_BACKENDS=cpu` marks all GPU backends `RuntimeProbeStatus::DisabledByEnv` before any GPU library is touched).
   - Checks standard runtime library paths passively in pure Rust (`#![forbid(unsafe_code)]`) so machines without compatible drivers never crash during probe.
   - Skips backends reporting `DriverMissing`, `DriverTooOld` (below the matrix's minimum version), or `NoCompatibleDevice` (`device_count == 0`).
4. **Device ranking and retry policy**:
   - For each eligible GPU backend that `transcribe_cpp::backend_available` confirms, registered devices matching that vendor kind (excluding `DeviceType::Cpu` and `DeviceType::Accel`) are ranked by: dedicated `DeviceType::Gpu` before `DeviceType::Igpu`/`Unknown`, then higher `memory_total`, then lower registry `index`.
   - `ComputeBackend::Cpu` is always appended as the final candidate.
   - Only `transcribe_cpp::ErrorKind::Backend` triggers a retry on the next device/backend or CPU. Model-file verification errors, corrupt weights, or capability mismatches fail immediately with `EngineError::ModelUnavailable` or `EngineError::UnsupportedModel` without retrying.

## Reference-Recording Benchmark Methodology

The deterministic benchmark harness lives in [`crates/voxa-speech-engine/tests/gpu_selection.rs`](../crates/voxa-speech-engine/tests/gpu_selection.rs):

- **Reference input**: A 5-second (`80,000` samples, `5,000 ms`) synthetic canonical 16 kHz mono signed 16-bit PCM recording generated deterministically in code (speech-band multi-harmonic bursts with short pauses). It contains no personal recordings or external audio fixtures.
- **Metrics**:
  - `wall_ms`: End-to-end `SpeechEngine::transcribe` wall-clock time in milliseconds.
  - `finalization_ms`: Engine-reported decoder finalization latency in milliseconds.
  - `rtf`: Real-time factor (`wall_ms / audio_ms`; values `< 1.0` are faster than real time).
- **Driver-absent fallback check**: Spawns a clean child process with `TRANSCRIBE_BACKENDS=cpu` and `BackendPreference::Auto` to verify that `active_backend()` resolves to `ComputeBackend::Cpu` without initializing any GPU driver.

### Running the Benchmark

```sh
# Deterministic matrix, probe, fallback, and mock-engine benchmark harness (no model files needed)
cargo test --locked -p voxa-speech-engine --test gpu_selection

# Real Whisper CPU vs GPU + driver-absent fallback benchmark (macOS Metal example)
VOXA_MODELS_DIR=/path/to/models cargo test --locked -p voxa-speech-engine \
  --features whisper-metal --test gpu_selection \
  benchmark_whisper_reference_recording_cpu_vs_gpu_and_driver_absent_fallback \
  -- --ignored --nocapture

# Real Parakeet CPU vs GPU + driver-absent fallback benchmark (Linux CUDA example)
VOXA_MODELS_DIR=/path/to/models cargo test --locked -p voxa-speech-engine \
  --features parakeet-cuda --test gpu_selection \
  benchmark_parakeet_reference_recording_cpu_vs_gpu_and_driver_absent_fallback \
  -- --ignored --nocapture
```

## Measured Baseline Results (2026-12-19)

Host: Apple Silicon macOS (`aarch64-apple-darwin`), debug Rust profile with Release CMake `transcribe-cpp 0.6.0` (`--features whisper-metal`), 5,000 ms synthetic reference recording.

| Model | Mode | Active Backend | `audio_ms` | `wall_ms` | `finalization_ms` | RTF | Notes |
| --- | --- | --- | ---: | ---: | ---: | ---: | --- |
| Whisper Base (`ggml-base.bin`) | `BackendPreference::Cpu` | `cpu` | 5000 | 2601 | 2601 | 0.5202 | Strict CPU baseline (no GPU init) |
| Whisper Base (`ggml-base.bin`) | `BackendPreference::Auto` (Metal init denied in sandbox) | `cpu` | 5000 | 2144 | 2144 | 0.4288 | `ggml_metal_init` returned `ErrorKind::Backend`; automatic fallback to strict CPU succeeded |
| Whisper Base (`ggml-base.bin`) | `BackendPreference::Auto` + `TRANSCRIBE_BACKENDS=cpu` | `cpu` | 5000 | 1810 | 1810 | 0.3620 | Driver-absent passive skip (`ggml_metal_init` never invoked) |
| Whisper Small (`ggml-small.bin`) | `BackendPreference::Cpu` | `cpu` | 5000 | 4177 | 4177 | 0.8354 | Strict CPU baseline (no GPU init) |
| Whisper Small (`ggml-small.bin`) | `BackendPreference::Auto` (Metal init denied in sandbox) | `cpu` | 5000 | 4603 | 4603 | 0.9206 | `ggml_metal_init` returned `ErrorKind::Backend`; automatic fallback to strict CPU succeeded |

## Verification Summary and Untested Hardware

### Verified on This Host

- `cargo test --locked -p voxa-speech-engine` — passed (3 unit, 8 contract, 8 GPU selection/benchmark harness tests).
- `cargo test --locked -p voxa-speech-engine --features whisper-metal,parakeet-metal` — passed (7 unit including `native::tests`, 8 contract, 8 GPU selection, 4 Parakeet, 4 Whisper; 2 ignored hardware benchmarks).
- `cargo clippy --locked -p voxa-speech-engine --all-targets -- -D warnings` (default and `--features whisper-metal,parakeet-metal`) — passed with zero warnings.
- `cargo check --locked -p voxa-speech-engine --target x86_64-pc-windows-msvc --all-targets` — passed (cross-target compilation verified).
- `cargo check --locked -p voxa-speech-engine --target x86_64-unknown-linux-gnu --all-targets` — passed (cross-target compilation verified).
- `cargo fmt --check` — passed.
- `python3 tests/dependencies.py` — passed (`dependencies: ok`).
- `benchmark_whisper_reference_recording_cpu_vs_gpu_and_driver_absent_fallback` — passed with verified local Whisper Base and Small weights, confirming both runtime `ErrorKind::Backend` fallback and passive `TRANSCRIBE_BACKENDS=cpu` fallback.

### Untested Platforms and Hardware

The following combinations are **not yet benchmarked on physical hardware** (selection logic and cross-target Rust compilation are verified, but native GPU CMake builds and driver execution require target hardware):

| Platform / Hardware | Status | Reason |
| --- | --- | --- |
| macOS Metal GPU hardware (unsandboxed) | Untested for this benchmark | Sandbox denies Metal IOKit device creation (exercised GPU-init-failure -> CPU fallback instead); run outside sandbox for Metal RTF vs CPU |
| Parakeet Unified English GGUF benchmark | Untested on this host | `parakeet-unified-en-0.6b-Q8_0.gguf` fixture not present in local `target/` |
| Windows x86\_64 + NVIDIA CUDA (`parakeet-cuda`, `whisper-cuda`) | Untested on hardware | Requires Windows host with CUDA 12.0+ toolkit and NVIDIA GPU |
| Windows x86\_64 + Vulkan (`parakeet-vulkan`, `whisper-vulkan`) | Untested on hardware | Requires Windows host with Vulkan 1.2+ SDK and GPU driver |
| Windows x86\_64 driverless / VM fallback | Untested on hardware | Selection and passive `SystemRuntimeProbe` tested via unit/integration tests; physical Windows VM check pending |
| Linux x86\_64 / aarch64 + NVIDIA CUDA (`parakeet-cuda`, `whisper-cuda`) | Untested on hardware | Requires Linux host with CUDA 12.0+ driver and NVIDIA GPU |
| Linux x86\_64 + AMD ROCm / HIP (`parakeet-rocm`, `whisper-rocm`) | Untested on hardware | Requires Linux host with ROCm 6.0+ runtime and AMD GPU |
| Linux x86\_64 / aarch64 + Vulkan (`parakeet-vulkan`, `whisper-vulkan`) | Untested on hardware | Requires Linux host with Vulkan 1.2+ ICD and GPU |
| Linux driverless / headless fallback | Untested on hardware | Selection and passive `SystemRuntimeProbe` tested via unit/integration tests; physical Linux headless check pending |
