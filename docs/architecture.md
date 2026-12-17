# Voxa architecture and crate dependencies

This is the migration target for [#37](https://github.com/codeworksh/voxa/issues/37). The [current implementation](../README.md#implementation) runs inference on a Rust thread in the macOS app. The crate names below describe intended responsibilities. Introduce them as each implementation moves into the workspace.

The workspace currently includes `voxa-core` and a minimal `voxa-speech` binary that only handles `--version` and rejects other invocations. Speech IPC and the protocol and engine crates have not landed yet. `voxa-core` holds the platform-independent `AppState` for recording, worker readiness, model selection and typed errors, with monotonic nonreusable session IDs and stale-result rejection. It has no command/event layer yet.

## Runtime flow

Arrows show messages and data. The desktop app owns a dictation from the first shortcut to delivery.

```text
┌────────────────────────── voxa process ──────────────────────────┐
│ GPUI ── commands ──► Application core ◄── shortcuts ─┐           │
│      ◄─ snapshots ──       │                         │           │
│                            ├── delivery ──► Platform services    │
│                            │                                     │
│                            ├── capture ───► Audio service        │
│                            │                 │ buffered audio    │
│                            │                 ▼                   │
│                            └── requests ──► Speech client        │
│                      ◄── results/errors ─── and supervisor       │
└─────────────────────────────────────────────┬─────▲──────────────┘
                        framed requests + PCM │     │ events
                                              ▼     │
┌────────────────────── voxa-speech process ───────────────────────┐
│ Protocol handler and model runtime · Whisper / Parakeet          │
└──────────────────────────────────────────────────────────────────┘
```

- **Inside the app**, typed Rust commands and events connect services. GPUI renders snapshots. The core decides when to capture, cancel, retry and deliver. The CLI, local HTTP API and MCP can invoke the same workflows.
- **Across processes**, the supervisor starts the child and negotiates a protocol version. Use framed control messages and binary PCM on stdin, framed replies on stdout and redacted diagnostics on stderr. A request ID identifies one attempt within a recording session.
- **At the OS boundary**, Rust adapters report capabilities for macOS, Windows and Linux. Keep permission handling, shortcut registration, clipboard operations and text insertion behind interfaces the core can exercise with fakes.

## Why capture stays in the app

A native inference crash can take down every thread in its process. With a separate worker, the app keeps the microphone, input meter and buffered audio while it restarts the model. This costs a process launch and audio transfer. Keep the microphone callback independent of pipe writes and model speed. Use a bounded queue and surface overflow rather than pasting a truncated transcript.

For example, if the worker dies after the user releases the shortcut, the supervisor can restart it and replay retained audio under a fresh request ID, within a retry limit. Discard stale replies. Only the active session's final result may cause delivery, once, after rechecking the destination. Partial results are for display only.

Cancellation invalidates outstanding requests and clears retry audio. Release retry data after success or expiry, independently of any history the user opted to keep. If the audio is unavailable, report the failure. This design does not guarantee recovery after the main app exits.

## Cargo dependency rules

Here `A → B` means A may import B. The table lists allowed direct dependencies between Voxa crates. The binaries wire concrete implementations to interfaces. A runtime reply never requires a reverse Cargo dependency.

| Crate | May depend on |
| --- | --- |
| `voxa` (desktop binary) | `voxa-ui`, `voxa-core`, `voxa-audio`, `voxa-speech-client`, `voxa-platform` and the selected OS adapter |
| `voxa-ui` | `voxa-core` for commands and snapshots |
| `voxa-core` | `voxa-platform` for platform contracts |
| `voxa-platform-macos`, `voxa-platform-windows`, `voxa-platform-linux` | `voxa-platform` |
| `voxa-audio` | `voxa-core`, `voxa-platform` |
| `voxa-speech-client` | `voxa-core`, `voxa-speech-protocol` |
| `voxa-speech` (worker binary) | `voxa-speech-protocol`, `voxa-speech-engine` |
| `voxa-speech-engine` | None. Keep inference backends on the worker side. |
| `voxa-platform`, `voxa-speech-protocol` | None. Keep platform contracts and wire types independent. |

The core defines the audio and transcription interfaces and the audio chunk type. The desktop binary connects the audio producer to the speech client through a bounded channel. The client translates between core types and wire messages. The worker translates between wire messages and engine types. This keeps GPUI, native SDKs and inference libraries out of the shared contracts.

## Build targets

The root `voxa` package is the legacy macOS desktop. Its `build.rs` compiles the Objective-C and Swift bridges and links the macOS SDK frameworks only when Cargo's target OS is macOS. Other targets skip those steps, including cross-compilation to Linux or Windows, so shared crates remain checkable without Xcode.

Workspace crate dependencies and their shared versions live in `[workspace.dependencies]`. Workspace members stay an explicit list so new crates are added deliberately. Packages inherit entries with `workspace = true`; target-specific native dependencies stay in their target tables.

The legacy package exposes optional inference features:

- `inference-metal` is the default and restores the upstream `transcribe-cpp/metal` feature, preserving the existing macOS Metal build.
- `inference-cpu` enables `transcribe-cpp` without `metal`. Upstream always compiles its CPU path, so there is no upstream CPU feature to forward.
- `inference` only enables the optional dependency. Building without default features and without `inference-cpu` omits speech inference from the legacy package.

CPU-only inference is a dependency and build path, not a validated runtime mode. It omits Metal kernels and is expected to be slower with higher preview and finalization latency. The legacy desktop, build script and app bundle remain macOS-only; non-macOS builds are limited to shared crates, and Windows/Linux speech runtime behavior is untested.

From the repository root:

- On Linux or Windows: `cargo check --locked -p voxa-core`
- On macOS: `VOXA_SIGNING_IDENTITY=- ./build.sh --locked` for the app bundle
- Dependency and feature checks: `python3 tests/dependencies.py`
- Default and CPU-only graphs on macOS: `cargo tree --locked -p voxa --target aarch64-apple-darwin -e features` and `cargo tree --locked -p voxa --target aarch64-apple-darwin --no-default-features --features inference-cpu -e features`

Cross-compiling the desktop between macOS architectures uses the local macOS SDK. Cross-compiling to another OS does not produce a supported desktop app.

## Dependency review checklist

- [ ] For each new workspace dependency, identify the importing crate and check the row above. Include optional features and target-specific dependencies. Document the reason for any new boundary.
- [ ] Reject `voxa-core → voxa-ui`. To display a worker failure, publish a typed error in a core snapshot and let GPUI choose the message. The core should still build without a window system.
- [ ] Check transitive dependencies too. After the split, run `cargo tree -p voxa -e normal` and `cargo tree -p voxa-speech -e normal` for each affected target. Keep inference libraries out of the desktop tree and GPUI and microphone capture out of the worker tree.
- [ ] Trace cancellation and worker failure back to the session owner. Verify that neither a late reply nor a retry can cause a second paste.
- [ ] In the PR, record the checks run, results, and any platforms, devices or models left untested. Distinguish the current single-package baseline from checks that need the new workspace.
