# Voxa

Offline-first desktop dictation built with Rust, GPUI, Parakeet, and Whisper.

Hold a shortcut, speak, release it, and your words appear once where you were typing—locally, with zero cloud speech services.

![Voxa dashboard](docs/images/voxa-dashboard.jpg)

- **Private by default**: Speech recognition runs locally on your machine. Transcripts, audio, and clipboard contents stay out of routine logs and diagnostics.
- **Destination-safe delivery**: Automatic paste rechecks focus and protected/password fields immediately before pasting, stages text locally (never synced over Universal Clipboard), and restores your previous clipboard while preserving newer copies.
- **Reliable cancellation**: Pressing `Esc` discards the active session immediately so late results never paste.

## Run

### Prerequisites (macOS)

- Rust toolchain (`rustup` / `cargo`)
- Xcode Command Line Tools (no Swift toolchain required)
- CMake (on `PATH`, or installed into `.tools/cmake/data/bin` via `python3 -m pip install --target .tools cmake`)

### Build & launch

```sh
VOXA_SIGNING_IDENTITY=- ./build.sh --locked
open target/debug/Voxa.app
```

- **Stable permissions across rebuilds**: Ad-hoc signing (`-`) changes the app signature on every build, which can invalidate macOS Microphone/Accessibility grants. For repeated local testing, find a certificate with `security find-identity -v -p codesigning` and save its 40-character hash in `.voxa-signing-identity`, then run `./build.sh --locked`.
- **Cross-build Intel macOS**: `VOXA_SIGNING_IDENTITY=- ./build.sh --locked --target x86_64-apple-darwin`
- **Opt-in GPUI dashboard prototype**: `cargo run --locked -p voxa-gpui-prototype`

Each built bundle contains the desktop app (`Contents/MacOS/voxa`), the isolated speech worker (`Contents/Helpers/voxa-speech`), and the bundled Core ML cleanup tagger (`Contents/Resources/cleanup-v3`).

## Daily use

| Shortcut | Action |
| --- | --- |
| `Fn` (Globe) | Hold to talk, release to paste |
| `Control + Shift + Return` | Toggle hands-free recording |
| `Esc` | Cancel recording and discard audio |
| `Control + Shift + V` | Replay / paste the last completed dictation |

1. Open **Voxa → Settings** (`⌘,`) from the menu bar and enable **Microphone** (plus **Accessibility** for automatic paste).
2. Close the dashboard anytime—Voxa keeps running in the menu bar.
3. Rebind shortcuts or switch between **Hold**, **Tap**, and **Double-tap** under **Shortcuts** (`⌘5`).

### Models & languages

Open **Models** (`⌘6`) to manage local weights stored in `~/Library/Application Support/Voxa/models/` (verified by size and SHA-256):

| Model | Download | Behavior |
| --- | ---: | --- |
| **Parakeet Unified English** (default) | ~731 MB | English streaming dictation with optional live previews |
| **Whisper Base** | ~148 MB | Multilingual batch dictation |
| **Whisper Small** | ~488 MB | Higher-accuracy multilingual batch dictation |

You can also import a trusted local 16 kHz Parakeet/Whisper GGUF model, configure automatic idle unloading, or transcribe local audio files.

### Modes, cleanup & privacy

- **Output modes**: `Clean` (default), `Developer`, `Literal`, `Casual`, `Professional`, `Notes`, and `Prompt`—configurable globally, per app, or per browser hostname.
- **Vocabulary & workflows**: Custom **Dictionary** spellings, exact **Snippets**, ordered **Workflow** steps, pure-Rust rule-based cleanup (`voxa-core::cleanup`), and optional local TypeScript transforms (Node 26+, disabled by default).
- **Recording helpers**: Optional live preview overlay, audio ducking / Music & TV pause during dictation (automatically restored on stop, cancel, or error), and microphone input testing.
- **History**: Off by default. When enabled, transcripts stay local with configurable entry-count and day-based retention limits. Protected fields never log history or display previews.

### Meetings & local integrations

- **Meetings (`⌘J`)**: Record microphone and optional Mac system audio, with optional local 4-speaker diarization (Sortformer v2.1) and local summarization.
- **CLI**: Run headless tools via `Voxa.app/Contents/MacOS/voxa --help` (`cleanup`, `summarize`, `transcribe`, `meeting`).
- **Local HTTP API**: `voxa serve [--audio-dir DIR]` listens on a private `0600` Unix socket (`~/.voxa/api.sock`) with no network port.
- **MCP**: `voxa mcp [--audio-dir DIR]` exposes local stdio JSON-RPC tools (`cleanup`, `summarize`, and—only when `--audio-dir` is explicitly shared—`transcribe` and `meeting`).

### Optional data migration (macOS)

To migrate legacy macOS `sh.codework.voxa` preferences into versioned per-user files under `~/Library/Application Support/Voxa` (with atomic backup and rollback):

```sh
python3 tools/migrate.py migrate
python3 tools/migrate.py rollback
```

## Implementation

Voxa is organized as a Rust Cargo workspace transitioning from a macOS AppKit host to a cross-platform GPUI desktop app backed by an isolated speech worker process:

| Crate / Area | Responsibility |
| --- | --- |
| `crates/voxa-core` | Platform-independent session state machine, triggers, previews, destination protection, recovery, workflow/cleanup, meetings, and CLI/HTTP/MCP router |
| `crates/voxa-audio` | Microphone capture contracts, device selection, 16 kHz PCM normalization, metering, VAD, audio import, and bounded temporary retention |
| `crates/voxa-models` | Offline-verifying model catalog, SHA-256 checksum verification, atomic installation, and safe removal |
| `crates/voxa-speech-*` & `crates/voxa-speech` | Versioned binary-PCM IPC protocol, framed pipe transport, multiplexed client/supervisor, and standalone `voxa-speech` worker (Parakeet & Whisper, GPU + CPU fallback) |
| `crates/voxa-platform*` | Cross-platform capability probes, permissions, paths, shortcuts, clipboard, paste gestures, playback ducking, and media pause adapters (macOS, Windows, Linux) |
| `crates/voxa-gpui-prototype` | Opt-in GPUI desktop dashboard, overlay indicator, accessibility metadata, and snapshot bridge |
| `src/` (root `voxa` package) | Current macOS desktop app bundle entry point and AppKit integration |

### Further documentation

- [Architecture & crate dependency rules](docs/architecture.md)
- [Feature parity, privacy & data migration audit](docs/parity-privacy-migration-audit.md)
- [Dictation destination compatibility matrix](docs/dictation-compatibility.md)
- [Portable transcript cleanup](docs/transcript-cleanup.md)
- [GPUI keyboard navigation & accessibility](docs/gpui-accessibility.md)
- [Physical hardware validation](docs/hardware-validation.md)
- [Worker fault recovery](docs/worker-fault-recovery.md), [Long-recording stress](docs/long-recording-stress.md), and [Device/sleep recovery](docs/device-sleep-recovery.md)
- [macOS signing](docs/macos-signing.md), [Windows packaging](docs/windows-packaging.md), [Linux packaging](docs/linux-packaging.md), and [Release automation](docs/release-automation.md)

## Verification

Run checks from the repository root:

```sh
# Formatting, lint, dependency boundaries, and full workspace tests
bash tests/quality.sh

# Packaging, signing, and retired-Swift checks (after ./build.sh --locked)
python3 tests/packaging.py target/debug/Voxa.app
python3 tests/macos_signing.py target/debug/Voxa.app
python3 tests/legacy_retirement.py --binary target/debug/Voxa.app/Contents/MacOS/voxa

# Migration, parity/privacy audit, and macOS delivery/media/dashboard suites
python3 tests/migration.py
python3 tests/parity_privacy_migration_audit.py
bash tests/delivery.sh
bash tests/media.sh
bash tests/dashboard.sh
```

### Universal Clipboard check

To manually verify Universal Clipboard privacy between two Apple devices signed into the same Apple Account: copy text on the Mac, dictate into a normal field, and confirm the dictated text does not sync to the second device while the Mac's prior clipboard is restored. Explicit **Copy last dictation** remains shareable as expected.
