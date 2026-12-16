#!/bin/bash
set -eu
cd "$(dirname "$0")/.."
mkdir -p target
export PATH="$PWD/.tools/cmake/data/bin:$PATH"
say -o target/dictation.aiff 'The quick brown fox jumps over the lazy dog.'
afconvert target/dictation.aiff target/dictation.wav -d LEI16@16000 -f WAVE -c 1
say -o target/name.aiff 'Please send the notes to Siobhan before lunch.'
afconvert target/name.aiff target/name.wav -d LEI16@16000 -f WAVE -c 1
python3 - <<'PYTHON'
import wave, pathlib
for name in ("dictation","name"):
    with wave.open(f"target/{name}.wav") as f:
        pathlib.Path(f"target/{name}.pcm").write_bytes(f.readframes(f.getnframes()))
PYTHON
cargo test --offline --locked local_dictation_fixture -- --ignored --nocapture
