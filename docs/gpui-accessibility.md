# GPUI keyboard navigation, focus and accessibility

Issue [#93](https://github.com/codeworksh/voxa/issues/93) / G07.

## Scope

This document describes the keyboard navigation model, visible focus tokens, explicit accessibility metadata and current screen-reader limitations of the opt-in GPUI desktop prototype (`crates/voxa-gpui-prototype`).

The legacy macOS AppKit dashboard (`src/dashboard.h`) remains the default application UI until the GPUI surface reaches accessibility parity.

## Logical tab order and pointer-free navigation

Every primary view and interactive control in `voxa-gpui-prototype` is operable without a pointer:

1. **Logical tab order (`Tab` / `Shift+Tab`)**:
   - **Sidebar navigation** (`voxa-sidebar`): uses roving tabindex so the sidebar occupies one tab stop on the active/focused section instead of requiring 13 tab presses to enter the page.
   - **Active page controls** (`voxa-content`): draft toggle rows (`Mute playback`, `Reduce volume`, `Sound cues`, `Launch at login`) or the `ComponentDemo` gallery controls (`Save`, `Cancel`, `Display name`, `Email`, `Live transcription`, `Speech model`, `Language`) in visual reading order.
   - **Core action bar** (`voxa-actions`): `Start`, `Stop`, `Cancel`, `Live transcription`, `Whisper base`, `Load model`, `Unload 5 min`.
   - **Inactive controls skipped**: disabled and busy controls (including `Stop` and `Cancel` while idle, and all disabled/busy demo controls) set `tab_stop(false)` and do not track focus, so `Tab` and `Shift+Tab` skip them automatically.
2. **Primary navigation shortcuts**:
   - `F6`: toggle focus between the sidebar navigation landmark and the active page content (restoring each page's last focused control).
   - `Up` / `Down` / `Home` / `End` (while focused in the sidebar): move focus across sections.
   - `Enter` / `Space` / `Right` (while focused in the sidebar): activate the focused section and move focus into its content.
   - `⌘[` / `⌘]`: cycle to the previous or next section (wrapping cleanly between Home and Components).
   - Direct section shortcuts: `⌘1`–`⌘0`, `⌘J` (Meetings), `⌘,` (Settings), `⌘⇧C` (Components), `⌘W` (Close window), `⌘Q` (Quit).
3. **Control activation**:
   - `Button` and `Toggle` (and dashboard draft rows): `Space` or `Enter` on non-held key down.
   - `TextField`: single-line typing, `Backspace`, `Delete`, `Left`, `Right`, `Home`, `End`; `Tab` and `Shift+Tab` pass through to move focus out of the field.
   - `Select`: `Space` or `Enter` toggles open/closed; `Up`, `Down`, `Home`, `End` select options when expanded; `Escape` collapses.

## Visible focus styling

Focus rings are defined centrally in [`theme.rs`](../crates/voxa-gpui-prototype/src/theme.rs) via `FocusTokens` (`ring_width: 2.0`, `ring_offset: 1.5`) and rendered with zero-blur `BoxShadow` rings so layout bounds never shift when focus moves:

- Standard controls (`Button` secondary/destructive, `TextField`, `Toggle`, `Select`, sidebar tabs, draft toggle rows) paint a 2 px `palette.border_focus` outer ring plus focus border color.
- Primary accent buttons (`ButtonVariant::Primary`) paint a two-layer focus ring (a `palette.canvas` separation ring plus a `palette.border_focus` outer ring and `palette.text_on_accent` border) so focus remains clearly distinguishable in both light and dark appearances even where `palette.accent == palette.border_focus`.
- Invalid controls keep `palette.danger` on their inner border while adding the `palette.border_focus` outer ring so focus and validation states remain simultaneously visible.
- Automated contrast checks in `theme.rs` verify `palette.border_focus` meets >= 3.0:1 contrast against `canvas`, `surface`, `sidebar` and `sidebar_selected` in both light and dark palettes.

## Accessible names, roles and states

[`a11y.rs`](../crates/voxa-gpui-prototype/src/a11y.rs) defines `AccessibilityNode`, `AccessibleRole` (`Navigation`, `Main`, `Region`, `Tab`, `Button`, `TextField`, `Switch`, `ComboBox`, `Option`, `Alert`, `Status`) and `AccessibleState` (`focusable`, `disabled`, `busy`, `invalid`, `checked`, `expanded`, `selected`).

- `Button`, `TextField`, `Toggle`, `Select` and `ValidationMessage` derive non-empty accessible names from their visible labels/placeholders and accept explicit `.accessible_name(...)` and `.accessible_description(...)` overrides.
- `Dashboard::accessible_nodes` and `ComponentDemo::accessible_nodes` expose the full landmark and control snapshot for automated validation (`validate_nodes`).
- Privacy: accessible names and descriptions come only from labels, placeholders, shortcut hints and validation messages—never from typed text, transcripts or clipboard contents.

## Screen-reader limitations

**GPUI 0.2.2 does not expose a native platform accessibility tree.** All views are rendered directly to GPU surfaces without `NSAccessibility`, Windows UI Automation or Linux AT-SPI / AccessKit nodes.

| Platform | Screen reader | Current behavior in `voxa-gpui-prototype` | Status |
| --- | --- | --- | --- |
| macOS (arm64) | VoiceOver | VoiceOver sees the application window and title, and keyboard navigation (`Tab`, `Shift+Tab`, `F6`, arrows, `⌘` shortcuts) works inside the window, but VoiceOver cannot traverse or announce individual GPUI controls, roles, accessible names, live states (`checked`, `expanded`, `disabled`, `invalid`) or validation alerts. | Verified against GPUI 0.2.2 source; live VoiceOver session not automated |
| macOS (Intel) | VoiceOver | Same GPUI 0.2.2 limitation expected. | Untested |
| Windows 10/11 | NVDA / Narrator / JAWS | GPUI 0.2.2 does not expose a UI Automation tree; `voxa-gpui-prototype` currently compiles GPUI targets only on `target_os = "macos"`. | Untested |
| Linux (X11 / Wayland) | Orca (AT-SPI) | GPUI 0.2.2 does not expose an AT-SPI / AccessKit tree; `voxa-gpui-prototype` currently compiles GPUI targets only on `target_os = "macos"`. | Untested |

**Migration path:** Keeping `AccessibilityNode`, roles, names, descriptions and live states structured in `a11y.rs` allows a future GPUI release with native accessibility tree hooks (or an AccessKit / `NSAccessibility` bridge) to publish the existing metadata directly without redesigning controls or views. Until then, users relying on screen readers should continue using the default AppKit dashboard.

## Verification

Run from the repository root on macOS:

```sh
cargo test --locked -p voxa-gpui-prototype
cargo fmt --all -- --check
cargo clippy --locked -p voxa-gpui-prototype --all-targets --all-features -- -D warnings
python3 tests/dependencies.py
```
