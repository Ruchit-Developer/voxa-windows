# Voxa Tear models

Run on macOS with Xcode, Rust, CMake, npm and Bun on PATH. From this directory run
`npm ci` once, then `npm test -- --runs 50`. The build compiles the debug CLI for the MCP summary model and the native
functions through the delivery test harness. The models run serial
actions against in-memory rules and selections, without accessing the
microphone, user preferences or clipboard.

Replay the original text regressions (now passing) after building with `bash build.sh`.

```sh
npx tear test dictionary.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAACAAAAAC-dh1Q --twice
npx tear test snippets.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAACAAAAAC-dh1Q --twice
npx tear test edits.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMCAAADAAAAAAAAAwAAAAB3cNt5 --twice
```

The first two traces both select the first rule once. The third applies
camel case twice to the same selection.

## Additional bug reproductions

The summary model starts a fresh local MCP process per trial. The spelling
models check candidate selection only. They make no changes to preferences.
The Fn model supplies synthetic timestamps to the native key sampler.

```sh
npx tear test summary.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAMEAAAAAItGLWY --twice
npx tear test learning.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAIEAAAAAGR2Rn8 --twice
npx tear test addresses.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAIDAAAAAMwASDs --twice
npx tear test taps.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAIDAAAAAMwASDs --twice
```

## Audio, numeric values and time zones

The audio model drives the native meeting buffer with synthetic samples.
The Swift models pass candidate strings to the production validators without
calling Apple Intelligence. The punctuation model calls Clean mode directly.
The time-zone model needs the same local cleanup-v3 resources as
`tests/tagger.sh`. Build the debug app first. The test build stages a fresh
CLI beside a link to those resources, leaving the app bundle untouched.

After `bash build.sh`, run the audio check and replay the four findings.

```sh
npx tear test audio.tear.ts --runs 200
npx tear test rewrite.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAIDAAAAAMwASDs --twice
npx tear test polish.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAECAAAAAMCt7E0 --twice
npx tear test punctuation.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAEDAAAAAPi8g-E --twice
npx tear test timezone.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAIDAAAAAMwASDs --twice
```

## Delivery and settings

The replay and replacement tests use the delivery harness's simulated
Accessibility responses, clipboard and event sink. The replay test repeats
the native calls made by the Rust delivery path at the same caret. The
settings tests use process-local registered defaults and synthetic URLs.
No changes are saved to Voxa preferences.

After `bash build.sh`, replay these traces from this directory.

```sh
npx tear test replay.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMCAAABAAAAAAABAgAAAADCsnes --twice
npx tear test precedence.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAIDAAAAAMwASDs --twice
npx tear test websites.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAMEAAAAAItGLWY --twice
npx tear test replace.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAIDAAAAAMwASDs --twice
```

## CLI and audio tools

The quick checks use a fresh CLI or local MCP session. An empty audio fixture
and an isolated home directory let the options test detect model loading
before argument validation. From this directory, after `bash build.sh`, run

```sh
npx tear test discovery.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAIDAAAAAMwASDs --twice
npx tear test audio-options.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test cli-text.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAECAAAAAMCt7E0 --twice
```

The separate meeting test uses the synthetic `target/meeting-test/a.wav`
from `tests/meeting.sh`, Parakeet and Sortformer. It adds six seconds of
silence and checks the first turn against the known speech onset with a
one-second tolerance. It runs separately because it loads both models.

```sh
bash ../tear-audio/test.sh --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAACAAAAAC-dh1Q --twice
```

## Cancellation and retention

These quick models drive AppKit controls with simulated worker callbacks
and sample Fn with synthetic timestamps. The retention model checks count
and age limits together using very old and future dates, leaving the exact
expiration boundary untested. Run these minimized cases after building.

```sh
npx tear test import-cancel.tear.ts --replay tpbt1_VFBCVAEBAxkeFdZKI4UCAAACAAAAAAAAAQAAAAApkfNk --twice
npx tear test meeting-errors.tear.ts --replay tpbt1_VFBCVAEBAxkeFdZKI4UCAAACAAAAAAAAAQAAAAApkfNk --twice
npx tear test meeting-stop.tear.ts --replay tpbt1_VFBCVAEBAxkeFdZKI4UDAAACAAAAAAAAAQAAAAAAAAEAAAAAe8utwQ --twice
npx tear test hold.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAIGAAAAABRUmSc --twice
```

## Caret insertion

The five caret models use the delivery harness's in-memory Accessibility
field. Each action supplies fresh text on both sides of an empty selection
and runs contextualText followed by insertionText. No model state is stored.
The baseline covers ordinary words, existing spaces, parentheses and a file
name. The four additional models check a new line after a heading, a dotted
abbreviation, a quoted phrase and an accented lowercase continuation.

Each replay selects the second example in its own file.

```sh
npx tear test caret-abbreviation.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAEDAAAAAPi8g-E --twice
npx tear test caret-lines.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAEDAAAAAPi8g-E --twice
npx tear test caret-quotes.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAEDAAAAAPi8g-E --twice
npx tear test caret-unicode.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAEDAAAAAPi8g-E --twice
```

## Coverage by behavior

Each name refers to a .tear.ts file. This inventory tracks scenarios,
without measuring line or branch coverage.

| Area | Models |
| --- | --- |
| Rules and editing | dictionary, snippets, replay, edits, replace |
| Cleanup and validation | punctuation, polish, rewrite |
| Output styles | styles, style-address, style-notes, style-prompt, style-question |
| Spoken corrections and lists | speech, speech-quantity, speech-restart, speech-list-values, speech-ordinals |
| Learning and settings | addresses, learning, precedence, websites, retention |
| Fn gestures | hold, taps |
| Custom shortcuts | shortcut-bindings, shortcut-menu, shortcut-alias, shortcut-types, shortcut-queue, shortcut-repeat |
| Import and integrations | import-cancel, audio-options, discovery, cli-text |
| Meetings | audio, meeting-errors, meeting-stop, summary, timezone, ../tear-audio/meeting-start |
| Caret insertion | caret, caret-lines, caret-quotes, caret-abbreviation, caret-unicode |
| Clipboard and paste delivery | clipboard, clipboard-concurrent, clipboard-focus, clipboard-host, clipboard-modifier, clipboard-secure, clipboard-selection, clipboard-unreadable |
| Capture and model controls | lifecycle-capture, lifecycle-input, lifecycle-warm, lifecycle-model |
| Saved settings and workflows | settings-language, settings-mode, settings-template |
| Activity and dashboard | activity, history-search, navigation, dashboard-import |
| Meeting completion and export | meeting-completion, meeting-export |
| Advanced selection edits | advanced, advanced-insert, advanced-list |
| Visible identifiers | vocab, vocab-address, vocab-window, vocab-caret |
| Meeting summary extraction | minutes, minutes-address, minutes-cues |
| Updates and integration controls | restart, copy-config |
| Spoken symbols, quotes and breaks | spoken, spoken-amount, spoken-boundaries, spoken-break, spoken-lines, spoken-quote |
| Spoken spelling commands | learn-command, learn-letters, learn-literal |

## Custom keyboard shortcuts

The shortcut-bindings and shortcut-menu models check the stored triplets,
menu labels and Carbon key/modifier pairs. The alias and types models
supply malformed preferences directly to validBindings. The repeat and
queue models inject Carbon events into keyEvent and count actions sent
to the delivery harness. Each action is independent. These tests neither
register system shortcuts nor write settings.

```sh
npx tear test shortcut-alias.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test shortcut-types.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test shortcut-queue.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAIEAAAAAGR2Rn8 --twice
npx tear test shortcut-repeat.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAcJAAAAACSAwJw --twice
```

## Output styles

Each action sends one string to the native styledText pass. The baseline
checks the documented examples for all four styles. The other cases check
embedded addresses, indented lists, ordinary uses of prompt keywords and
decimal quantities in direct questions. The inputs represent text after
transcription and any optional rewrite. No model state or inference is needed.

```sh
npx tear test style-address.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test style-notes.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAEDAAAAAPi8g-E --twice
npx tear test style-prompt.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test style-question.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
```

## Spoken corrections and lists

The speech models call prepareOutput in Clean mode with one English transcript
per action. They check the text before tagging and final punctuation, without
recording audio or tracking state between actions. The baseline covers fillers,
inline corrections, restarts, numbered lists and bullets. Each replay selects
the first example in its own file.

```sh
npx tear test speech-quantity.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test speech-restart.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test speech-list-values.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test speech-ordinals.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
```

## Delivery, capture, settings and dashboard replays

The clipboard tests inject changes into an in-memory pasteboard and intercept
Command+V. They check rich text restoration, preservation of newer copies,
unreadable snapshots and destination checks after writing. Each case finishes
its own delayed callback. The capture tests simulate Audio Queue calls and
exercise model controls without downloading models. Settings and activity use
in-memory values. Navigation covers nine pages, and export checks the notes
text before any save dialog. Each action is independent.

```sh
npx tear test clipboard-concurrent.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAACAAAAAC-dh1Q --twice
npx tear test clipboard-focus.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAACAAAAAC-dh1Q --twice
npx tear test clipboard-host.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAACAAAAAC-dh1Q --twice
npx tear test clipboard-modifier.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAACAAAAAC-dh1Q --twice
npx tear test clipboard-secure.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAACAAAAAC-dh1Q --twice
npx tear test clipboard-selection.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAACAAAAAC-dh1Q --twice
npx tear test clipboard-unreadable.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAACAAAAAC-dh1Q --twice
npx tear test lifecycle-input.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAIDAAAAAMwASDs --twice
npx tear test lifecycle-warm.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAIDAAAAAMwASDs --twice
npx tear test settings-language.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAMEAAAAAItGLWY --twice
npx tear test settings-mode.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAEEAAAAAFDKjaU --twice
npx tear test settings-template.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAIDAAAAAMwASDs --twice
npx tear test dashboard-import.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAECAAAAAMCt7E0 --twice
npx tear test meeting-completion.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAEDAAAAAPi8g-E --twice
```

## Selection edits, visible identifiers, meeting summaries and controls

The selection models exercise the native edit functions. Numeric commas
stay inside single-line list items. Use a space after a comma to separate
numeric items. Visible vocabulary uses a synthetic Accessibility field,
a 4,096-unit read limit and a 64-term cap. The summary models use the
local MCP process. The controls check restart eligibility and simulated
clipboard failure without relaunching the app or using the system clipboard.
All actions supply independent inputs.

```sh
npx tear test advanced-insert.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test advanced-list.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test vocab-address.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test vocab-window.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test vocab-window.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAEDAAAAAPi8g-E --twice
npx tear test vocab-caret.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test minutes-address.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test minutes-cues.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test restart.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAAEAAAAAL_65rw --twice
npx tear test copy-config.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAACAAAAAC-dh1Q --twice
```

## Spoken symbols and formatting commands

The Rust bridge applies the production symbol and formatting passes in
English before model inference. Each action supplies one transcript.
The baseline checks ordinary commands. The regressions cover leading
decimal points, numbers inside quotes, compound words, identifiers and
commands split across existing line breaks.

```sh
npx tear test spoken-amount.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test spoken-boundaries.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAAGAAAAAM_YOeQ --twice
npx tear test spoken-break.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test spoken-lines.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test spoken-quote.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
```

## Spoken spelling commands

These models run prepare_text on a learn command and apply the resulting
rules to a second phrase. Each action starts with its own in-memory settings.
The cases cover replacement, invalid commands, punctuation, accented letters
and literal leading dots.

```sh
npx tear test learn-letters.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
npx tear test learn-literal.tear.ts --replay tpbt1_VFBCVAEBsxiADk5zZUMBAAADAAAAABeM6Pg --twice
```
