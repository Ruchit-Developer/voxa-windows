# Regression baseline for completed dictation issues

Date: 2026-12-17. Scope: [#2](https://github.com/codeworksh/voxa/issues/2),
[#3](https://github.com/codeworksh/voxa/issues/3),
[#5](https://github.com/codeworksh/voxa/issues/5),
[#6](https://github.com/codeworksh/voxa/issues/6),
[#7](https://github.com/codeworksh/voxa/issues/7),
[#8](https://github.com/codeworksh/voxa/issues/8),
[#9](https://github.com/codeworksh/voxa/issues/9),
[#10](https://github.com/codeworksh/voxa/issues/10),
[#11](https://github.com/codeworksh/voxa/issues/11), and
[#13](https://github.com/codeworksh/voxa/issues/13).

## Environment and verified baseline results

The baseline results below were independently verified on a clean `git archive` of `main` at
`1c926fc`: arm64 macOS 26.5.1, `rustc 1.98.1`, Node `/opt/homebrew/bin/node` `v26.12.1`, and local
Parakeet Unified English, Whisper Base/Small, Sortformer and cleanup fixtures. Run commands from the
repository root. All listed commands passed:

| Area | Command | Result |
| --- | --- | --- |
| Build | `VOXA_SIGNING_IDENTITY=- ./build.sh --locked` | Passed |
| Rust tests | `cargo test --locked` | Passed: 80 passed, 3 ignored |
| Dictation fixtures | `bash tests/dictation.sh` | Passed, including 1 ignored fixture run |
| TypeScript bridge | `cargo test --locked typescript -- --ignored` | Passed: both tests |
| Smoke preview | `VOXA_SMOKE_PREVIEW=1 ./smoke.sh` | Passed |
| Media, delivery, dashboard, tagger, import | `bash tests/media.sh`; `bash tests/delivery.sh`; `bash tests/dashboard.sh`; `bash tests/tagger.sh`; `bash tests/import.sh` | All passed |
| Meetings and integrations | `bash tests/meeting.sh`; then `python3 tests/integrations.py` | Passed |
| Live meeting fixture | `VOXA_TEST_LIVE_MEETING=1 cargo test --locked live_meeting_fixture` | Passed |
| Cleanup tests | `swiftc -module-cache-path target/swift-tests src/Cleanup.swift tests/CleanupTests.swift -o target/cleanup-test && target/cleanup-test` | Passed |

## Issue matrix (clean `main` baseline)

| Issue | Expected behavior | Verified baseline subset | Remaining manual scenarios |
| --- | --- | --- | --- |
| #2 Custom GGUF models | Reject unsafe files without changing them or switching models; restore or forget saved selection | Passed (Rust, dashboard) | Real picker with valid/invalid GGUF, file hash/mtime, reopen/relaunch |
| #3 Saved spellings | Pass only saved spellings, cap at 64 terms/64 UTF-16 units, deduplicate, dictionary before learned | Passed (dictation, tagger); limit assertions only in new branch delivery checks (below) | Live accuracy with each model and long/over-cap terms |
| #5 Long dictation | Preserve every frame, bound chunks/queue, reject overflow, cancel without delivery | Passed (Rust, dictation, import) | Live microphone long dictation, pauses, Escape/focus cancel, load overflow |
| #6 Language cleanup | Local Clean rules for es/fr/de/hi, Literal passthrough, language-aware decode and import | Passed (delivery, import with Spanish detection only) | Live Spanish/French/German/Hindi dictation in both modes; other-language import detection |
| #7 Media pause/resume | Pause/resume only a verified playing player, respect user changes and denial | Passed (simulated media harness) | Real Music/TV, Automation prompts, track/position changes, quit |
| #8 Ducking | Lower/restore only owned volume, preserve manual/device changes, restore on termination | Passed (simulated Core Audio harness) | Real speakers/headphones, manual slider, device switch, mute, quit |
| #9 Universal Clipboard privacy | Automatic paste/restore writes stay current-host-only; explicit Copy remains shareable; block unsafe delivery | Passed (`tests/delivery.sh` simulated clipboard/focus checks) | Two-device [README universal clipboard check](../README.md#universal-clipboard-check); real protected fields/permissions |
| #10 Clipboard restoration | Restore rich clipboard, preserve newer copies, handle deadlines/fallback, one Command+V | Passed (`tests/delivery.sh` simulated clipboard/focus checks) | Real rich clipboard, new copies during/after paste, replay restore, clipboard managers |
| #11 TypeScript step | Enforce limits, run trusted scripts with Node permission limits and deadline, disable/gate by default, fall back safely | Passed (Rust, ignored TypeScript, dashboard) | Real dashboard Test output and dictation; editor limits; disable/remove Node |
| #13 Workflow order/toggles | Preserve default order, normalize unknown/duplicates, store order/toggles, execute enabled steps in order | Passed (baseline dashboard checks); new branch workflow assertions below | Real dashboard reorder/toggle, save/reopen/relaunch, modal editor, workflow removal |

## Cross-cutting surfaces (clean `main` baseline)

| Surface | Expected behavior and verified subset | Remaining manual scenarios |
| --- | --- | --- |
| Shortcuts | Passed (`tests/delivery.sh` shortcut simulation, `tests/dashboard.sh` controls): binding validation, Fn/tap/chord cancellation, replay and conflicts | Live hold-to-talk, hands-free, replay, Escape, custom shortcuts, Fn/Globe recommendation and chord isolation |
| Data | Passed (`tests/delivery.sh`, `tests/dashboard.sh`): rules/snippets precedence, mode/workflow safety, history opt-in/retention, vocabulary and settings | Disposable preferences/history: audio not saved, opt-in/retention limits, persistence after relaunch, no personal data in artifacts |
| Delivery | Passed (`tests/delivery.sh` simulated clipboard/focus checks): destination recheck, protected fields, modifiers, rich restore, newer copies, replay, copy-only, permission denial | Real TextEdit replay with `--sample-transcript`, password field, focus switch, cancellation, manual replay and clipboard-managed editors |
| Meetings | Passed (`tests/meeting.sh`, `tests/integrations.py`, `live_meeting_fixture`, Rust and dashboard checks): turns, summary, mixing, controls and Sortformer fixture; export unverified | Real microphone/system-audio meeting, capture-failure fallback, four-speaker labels, rename, export, notes and interruption messaging |
| Integrations | Passed (`python3 tests/integrations.py`, Rust checks): CLI/MCP/HTTP paths, tool exposure/errors, private HTTP socket, request validation | Disposable-`HOME` README examples, socket permissions, no network listener, audio-dir restriction, safe MCP config, update/restart on trusted build |

## Branch-specific follow-up and limits

- The baseline above refers only to the clean `main` archive at `1c926fc`. Tear tests were not run
  and are not credited anywhere in this baseline.
- Reviewer independently ran `bash tests/delivery.sh` on this branch: all new vocabulary, workflow and
  clipboard assertions passed after fixes. These cover #3 vocabulary limits and #13 workflow/script
  gating, plus strengthened #9/#10 clipboard assertions; they are separate from the baseline results.
- No physical devices, real microphone, two-device clipboard sharing, real paste/keyboard events, real
  media apps/output hardware, or unexercised subchecks are claimed as passed. Only `tests/delivery.sh`
  simulation is credited for clipboard, focus and shortcut behavior; all other harnesses are
  simulated as noted above.
- Automated harnesses intercept pasteboard, AX, Apple Events and Core Audio; manual coverage remains
  for OS permissions, hardware, physical input, Universal Clipboard across devices, meeting export
  and live models.
