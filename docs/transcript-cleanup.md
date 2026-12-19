# Portable Transcript Cleanup

This document compares offline, local alternatives for replacing the macOS-only Swift Foundation Models bridge (`src/Cleanup.swift`) and defines Voxa's portable cleanup contract in [`voxa_core::cleanup`](../crates/voxa-core/src/cleanup.rs).

## Why replace the Swift bridge

`src/Cleanup.swift` depends on Apple's `FoundationModels` framework, which requires macOS 26+, Apple Intelligence availability, and the Swift toolchain. It cannot compile or run on Intel Macs, older macOS releases, Windows, or Linux.

Voxa's migration target requires:

1. **Zero Swift dependency** in shared workspace crates (`voxa-core` compiles in pure Rust across macOS, Windows, and Linux).
2. **Offline-first privacy** with no network calls during dictation and no transcript text in logs or diagnostics.
3. **Safe opt-out** so users who want raw transcription output can disable cleanup explicitly.
4. **Fail-open preservation** so missing models, backend errors, timeouts, cancellations, or hallucinated outputs always preserve the original transcript verbatim.

## Comparison of local offline alternatives

| Option | Platforms | Download size | Typical RAM | Typical latency (short dictation, ≤500 UTF-16) | Quality profile | Swift required? |
| --- | --- | --- | --- | --- | --- | --- |
| **Apple Foundation Models** (`src/Cleanup.swift`, legacy) | macOS 26+ Apple Silicon only | 0 MB (OS-managed) | OS-managed | ~250–900 ms (4 s polish / 6 s rewrite timeout) | High prose polish & short instruction rewrites; OS-gated availability | Yes |
| **Deterministic Rule-Based Rust** (`voxa_core::cleanup::RuleBasedCleanup`) | macOS, Windows, Linux | **0 MB** | <1 MB | **<1 ms** | Reliable punctuation spacing, sentence capitalization, filler & stutter removal; preserves numbers, URLs, emails, paths, code spans and protected terms verbatim; no free-form instruction rewriting | **No** |
| **SmolLM2-360M-Instruct** (GGUF `Q4_K_M`, llama.cpp / ONNX) | macOS, Windows, Linux (CPU / Metal / Vulkan) | ~260 MB | ~450–600 MB | ~80–250 ms (CPU) / ~30–80 ms (GPU) | Good basic punctuation and light cleanup; occasional instruction drift on complex rewrites | **No** |
| **Qwen2.5-0.5B-Instruct** (GGUF `Q4_K_M`, llama.cpp / ONNX) | macOS, Windows, Linux (CPU / Metal / Vulkan) | ~390–490 MB | ~650–900 MB | ~120–350 ms (CPU) / ~40–100 ms (GPU) | Strong multilingual punctuation, capitalization, and light cleanup; good balance of footprint and quality | **No** |
| **Llama-3.2-1B-Instruct** (GGUF `Q4_K_M`, llama.cpp / ONNX) | macOS, Windows, Linux (CPU / Metal / Vulkan) | ~770–810 MB | ~1.2–1.5 GB | ~250–700 ms (CPU) / ~60–150 ms (GPU) | Strong English polish and instruction following; noticeably heavier download and memory footprint | **No** |
| **Qwen2.5-1.5B-Instruct** (GGUF `Q4_K_M`, llama.cpp / ONNX) | macOS, Windows, Linux (CPU / Metal / Vulkan) | ~1.0–1.1 GB | ~1.6–2.0 GB | ~350–950 ms (CPU) / ~80–200 ms (GPU) | Best small-model rewrite accuracy and multilingual coverage, but exceeds ideal background RAM budget on 8 GB laptops | **No** |

## Recommended default and architecture

1. **Default (`CleanupMode::RuleBased`)**: Use the built-in pure-Rust `RuleBasedCleanup` backend. It requires **0 MB** of extra downloads, adds **<1 ms** of latency, works identically on every OS and CPU architecture, and never alters numbers, URLs, code spans, file paths, emails, or dictionary protected terms.
2. **Explicit safe opt-out (`CleanupMode::Off`)**: Users can disable cleanup entirely (`CleanupConfig::disabled()`). When `Off`, `TranscriptCleaner` never invokes any backend and returns the original transcript verbatim with `CleanupStatus::Disabled`.
3. **Optional local model (`CleanupMode::LocalModel`)**: When users opt into generative polish or custom instruction rewrites on cross-platform builds, plug a local small-LLM runtime (recommended first target: **Qwen2.5-0.5B-Instruct Q4_K_M** for balanced ~400 MB download and multilingual quality, or **SmolLM2-360M Q4_K_M** for low-RAM systems) behind `ModelCleanupBackend` + `ModelBackendAdapter`. Model downloads stay strictly in `voxa-models` outside dictation.

## Fail-safe fallback & privacy contract

Every invocation of `TranscriptCleaner` enforces these invariants:

- **Verbatim preservation on failure**: If `CleanupMode::LocalModel` is selected and the model is missing (`FallbackModelMissing`), unavailable (`FallbackUnavailable`), times out (`FallbackTimedOut`), is cancelled (`FallbackCancelled`), or errors (`FallbackFailed`), `CleanupOutcome::text()` returns the **exact original input**.
- **Output validation guardrails**: Candidate outputs are validated before acceptance:
  - Empty or whitespace-only output is rejected (`EmptyOutput`).
  - Forbidden control characters are rejected (`ControlCharacters`; `\n` is permitted only for `Rewrite`).
  - Over-expanded / hallucinated outputs exceeding safe UTF-16 bounds are rejected (`LengthExceeded`).
  - Assistant refusals or chatty preambles (`"I'm sorry"`, `"I cannot"`, `"Here is the"`, `"As an AI"`, etc.) are rejected (`RefusalOrPreamble`).
  - Numeric token sequences (signed amounts, currency symbols, Unicode digits, times, percentages) must match the input identically (`NumbersChanged`), sharing the same token grammar as `voxa_core::workflow`.
- **Privacy by construction**: `CleanupOutcome`, `CleanupRequest`, `CleanupTask`, `CleanupConfig`, and `CleanupDiagnostic` redact transcript text, custom instructions, and protected terms from all `Debug` and `Display` output.
