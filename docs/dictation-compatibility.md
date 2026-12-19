# Dictation destination compatibility matrix

Issue [#104](https://github.com/codeworksh/voxa/issues/104) / I08.

## Scope and verification method

This matrix records expected text, focus behavior, blocked-delivery fallback and known limitations for dictation delivery across native editors, browsers, Electron editors and terminals.

The executable checks run the production macOS delivery policy in [`src/mac.m`](../src/mac.m) — destination capture/recheck, protected-field detection, clipboard staging/restoration, exact one-shot `Command + V` posting, browser host checks and preview suppression — against in-memory Accessibility and pasteboard profiles representing each destination category. The harness intercepts system pasteboard access, Accessibility reads and Quartz key events, so it does not touch the user's real clipboard, preferences or open documents.

Run from the repository root:

```sh
bash tests/delivery.sh
cargo test --locked -p voxa-core --test protection --test transcript_workflow --test recovery
cargo test --locked -p voxa-platform --test insertion
```

### Test environment

- Host: macOS 26.5.1 (25F80), arm64, Apple M4 Pro.
- Toolchain: `rustc 1.98.1`, Apple clang 21.0.0 (clang-2100.1.1.101).
- Base revision: `d30de10`.
- Production delivery harness: `tests/delivery.m` compiled by `tests/delivery.sh`.
- Installed reference applications on the host (used to define destination identifiers and expected field/window shapes; live GUI interaction was not automated — see [Untested environments](#untested-environments-and-limitations)):
  - Native editor: TextEdit 1.20 (`com.apple.TextEdit`).
  - Browsers: Safari 26.5 (`com.apple.Safari`), Google Chrome 159.0.8154.110 (`com.google.Chrome`), Brave Browser 159.1.101.66 (`com.brave.Browser`).
  - Electron editors: Visual Studio Code 1.151.0 (`com.microsoft.VSCode`), Cursor 3.35.4 (`com.todesktop.230313mzl4w4u92`), ChatGPT/Codex 26.1215.22330 (`com.openai.codex`), Claude 2.42304.0 (`com.anthropic.claudefordesktop`).
  - Terminals: Terminal 2.15 (`com.apple.Terminal`), Ghostty 1.4.0 (`com.mitchellh.ghostty`), Warp 0.2026.12.16.08.18.00 (`dev.warp.Warp-Stable`).

### Payloads

- **S (single line):** `The quick brown fox jumps over the lazy dog.`
- **M (Unicode and multiline):** `héllo\n世界\n— Voilà`
- A blocked automatic delivery writes nothing to the document and leaves the previous clipboard untouched. Explicit manual copy (`Copy last dictation` / `Copy` / Copy only) places the payload on the normal clipboard once.

## Compatibility matrix

| Test | Destination / bundle | Exact environment profile | Expected text | Focus behavior | Fallback | Verification result | Known limitations |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Native editor, normal paste | TextEdit 1.20 (`com.apple.TextEdit`) | Accessibility focused field + focused window; cached rich clipboard (`Old copy`, HTML) | S inserted exactly once; rich clipboard restored after destination read | Same app/window/field allowed; one Quartz `Command + V` down/up pair; focus rechecked before staging and immediately before key post | If focus changed, no paste; transcript stays in Voxa for explicit Replay/Copy (`Focus changed · Use replay`) | Passed in `Destination compatibility checks` | Real TextEdit paste timing and rich-text interpretation are not exercised in the automated profile. |
| Native editor, focus change | TextEdit 1.20 (`com.apple.TextEdit`) | Process id changes after `remember`; or focused field changes in the same window | None inserted | Detection rejects with `Changed`; zero key events; clipboard unchanged | Manual Replay/Copy; focus is captured again only when the user starts replay/dictation | Passed | Detection is identity-based; apps that reuse the same AX field element across different visual fields can evade field-level detection. |
| Native editor, protected field | TextEdit 1.20 (`com.apple.TextEdit`) | Focused field reports `AXSecureTextFieldSubrole` (password field) | None inserted | `Protected`; no clipboard staging; previews suppressed (`preview_allowed == false`) even with live transcription enabled | Explicit manual copy only; never automatic paste or automatic clipboard write | Passed | Protected AX subroles depend on the editor exposing them correctly. |
| Browser, normal paste with website rule | Safari 26.5 (`com.apple.Safari`) | Focused web field + window; document URL `https://docs.example.com/editor`; website rule for `docs.example.com` | S inserted exactly once; rich clipboard restored | Host and mode (`Notes`) captured at recording start; one normal paste | Changed host/field -> manual Replay/Copy | Passed | Browser content must expose focused element and document/WebArea URL; canvas or cross-origin editors may not. |
| Browser, normal paste with website rule | Google Chrome 159.0.8154.110 (`com.google.Chrome`) | Same as Safari profile | S inserted exactly once; rich clipboard restored | Same host/field recheck and single paste | Same | Passed | Web apps can ignore synthetic `Command + V`, require a user gesture, or update asynchronously; clipboard restoration timing still uses the observed-read grace period. |
| Browser, normal paste with website rule | Brave Browser 159.1.101.66 (`com.brave.Browser`) | Same as Safari profile | S inserted exactly once; rich clipboard restored | Same host/field recheck and single paste | Same | Passed | Same as Chrome; additional browser extensions/paste blocking are untested. |
| Browser, navigation change | Safari / Chrome / Brave profiles | Document URL changes to `https://other.example.com/editor` after `remember` | None inserted | `Changed` when a website rule is active; zero new key events; clipboard unchanged | Manual Replay/Copy | Passed | Host checks apply only to listed browsers and only when website rules exist; apps that hide document URLs fall back to app/default mode with no host block. |
| Browser, protected web field | Safari / Chrome / Brave profiles | Focused field reports secure text field subrole | None inserted | `Protected`; no staging; clipboard unchanged | Explicit manual copy only | Passed | Web password inputs may report different AX roles across browser versions; secure keyboard entry is also honored when exposed by macOS. |
| Electron editor, normal paste | Visual Studio Code 1.151.0 (`com.microsoft.VSCode`) | Field + window profile | M inserted exactly once, Unicode/newlines preserved; rich clipboard restored | Same field/window required; one paste | Field change or process change -> manual Replay/Copy | Passed | AX selection/range APIs vary by Electron app; smart spacing, selection commands and editor-context features require those attributes and are skipped safely otherwise. |
| Electron editor, normal paste | Cursor 3.35.4 (`com.todesktop.230313mzl4w4u92`) | Field + window profile | M inserted exactly once; rich clipboard restored | Same field/window required; one paste | Same | Passed | Same as VS Code; Chromium/Electron webview updates may expose focus differently by version. |
| Electron editor, normal paste | ChatGPT/Codex 26.1215.22330 (`com.openai.codex`) | Field + window profile | M inserted exactly once; rich clipboard restored | Same field/window required; one paste | Same | Passed | Composer may transform or submit text depending on app state; Voxa never sends Return. |
| Electron editor, normal paste | Claude 2.42304.0 (`com.anthropic.claudefordesktop`) | Field + window profile | M inserted exactly once; rich clipboard restored | Same field/window required; one paste | Same | Passed | Same as other Electron editors; live app paste interception untested. |
| Electron editor, window-only | Visual Studio Code profile with no focused field element | Focused window only (`focusedField = nil`); window changes after `remember` | M inserted exactly once; rich clipboard restored | Delivery allowed while window/process unchanged; changing window/process blocks (`Changed`); changing fields inside the same window is not observable | Manual Replay/Copy after detected window change | Passed | Window-only editors cannot distinguish a different field in the same window and cannot inspect a secure field subrole. |
| Electron editor, secure keyboard entry | Visual Studio Code window-only profile | `IsSecureEventInputEnabled()` true | None inserted | `Protected`; previews suppressed; no clipboard staging | Explicit manual copy only | Passed | Requires the app/OS to report secure keyboard input; some Electron apps may neither enable it nor expose a field subrole. |
| Terminal, normal paste | Terminal 2.15 (`com.apple.Terminal`) | Field + window profile | M inserted exactly once with no appended Return; rich clipboard restored | Same field/window/process required; one paste | Focus/process change -> manual Replay/Copy | Passed | Multiline paste interpretation follows the shell's bracketed-paste settings; Voxa does not execute or append a newline. Rich formatting is reduced to plain text by the terminal. |
| Terminal, secure keyboard entry | Terminal 2.15 (`com.apple.Terminal`) | `IsSecureEventInputEnabled()` true | None inserted | `Protected`; previews suppressed; no clipboard staging; clipboard unchanged | Explicit manual copy only | Passed | The user must turn off Secure Keyboard Entry (or use explicit Copy) for automatic paste. |
| Terminal, normal paste | Ghostty 1.4.0 (`com.mitchellh.ghostty`) | Field + window profile; focus change and secure keyboard entry scenarios | M inserted exactly once; focus change returns `Changed`; secure input returns `Protected` | Same as Terminal | Manual Replay/Copy | Passed | Terminal-specific keyboard modes, alternate screens and bracketed paste are untested live. |
| Terminal, normal paste | Warp 0.2026.12.16.08.18.00 (`dev.warp.Warp-Stable`) | Field + window profile; focus change and secure keyboard entry scenarios | M inserted exactly once; focus change returns `Changed`; secure input returns `Protected` | Same as Terminal | Manual Replay/Copy | Passed | Warp UI internals and app-specific shortcuts may intercept paste differently; untested live. |
| Unverifiable destination | `unknown.editor` profile | No focused field and no focused window exposed | None inserted | `Changed`; zero key events; no clipboard staging; existing clipboard preserved | Explicit manual copy fallback works and writes normal clipboard (`board.options` non-local) | Passed | Apps exposing neither focused element nor window require manual copy/replay; Voxa fails closed rather than guessing a destination. |
| Preview suppression on dangerous destinations | Native secure field / terminal secure input profiles | `livePreview` enabled; destination reports protected state | No preview displayed | `preview_allowed == false` before and during recording; final blocked or manual fallback | Manual fallback after final | Passed | Preview policy is fail-closed for protected/geometry-unverifiable targets in the portable core; legacy macOS checks protected state. |
| Delivery protection and core workflow | Portable core workflow | Protected, changed and unknown destination fixtures; duplicate/late/stale finals; blocked delivery | Final text preserved for explicit fallback, never auto-pasted twice | Previews cleared; protection latches for the session; clipboard staging and insertion skipped when blocked | Explicit manual copy | Passed: `voxa-core` protection (7), transcript workflow (14), recovery (8), `voxa-platform` insertion (13) | Platform adapters beyond the macOS Quartz gesture and simulated Windows/Linux key sequences are untested on hardware. |
| Recovery after failed dictation | Portable core recovery with retained audio | Worker failure/retry simulated with mock backend; protected and changed destinations during retry | One accepted final only; retry previews renumbered; late results rejected | Destination rechecked before retry previews/final; protected or changed target blocks automatic delivery with cleanup | Manual fallback; cancellation/late results never paste | Passed: `voxa-core --test recovery` (8 tests) | Process-termination worker recovery on real OS processes is covered in the speech worker suite; this task did not exercise a live microphone or real app during retry. |

## Untested environments and limitations

- **Live GUI interaction with installed applications was not automated.** This runner has `AXIsProcessTrusted() == false` (no Assistive Accessibility permission), so the checks use the production `src/mac.m` delivery code with deterministic Accessibility/pasteboard/Quartz profiles rather than typing into real TextEdit, browser, Electron, or terminal windows. Real app paste timing, rich-text handling, browser synthetic paste acceptance, Electron renderer behavior, terminal bracketed paste, and OS permission prompts remain manual checks.
- **Other macOS architectures:** Intel macOS was not run; only arm64 macOS 26.5.1 was verified.
- **Other platforms:** Windows 10/11 (`SendInput`), Linux X11 (XTest) and Wayland (RemoteDesktop portal) destination applications were not exercised on hardware. Their insertion contracts are covered only by portable mock/simulation tests. Linux and Windows builds were not executed for this task.
- **Other destination applications:** Firefox, Edge, Arc, Google Docs and other canvas-based web editors, Slack, Discord, native IDEs not listed, terminal multiplexers inside a terminal, and custom password managers were not tested. Their field/window exposure and paste handling may differ.
- **Window-only Electron editors:** When an editor exposes only a window and no focused field, a different field inside that same window cannot be distinguished, and a secure password field subrole cannot be inspected; only secure keyboard entry or explicit manual copy blocks delivery.
- **Terminal semantics:** Voxa pastes text but never presses Return; shells may interpret multiline bracketed paste or execute a line if the terminal/application submits it. Terminal line editing, auto-completion and shell-side paste transformations are outside Voxa's control.
- **Recovery and clipboard restoration during real app input:** recovery unit tests verify one final/one delivery and retained-audio cleanup, but a real destination app's delayed paste consumption and clipboard-manager interaction during worker restart were not exercised live.
- **Physical microphone/audio capture:** this validation uses exact payload strings through the delivery path; it does not claim live microphone capture or model accuracy.
