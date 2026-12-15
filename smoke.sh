#!/bin/bash
set -eu
cd "$(dirname "$0")"
dir=$(mktemp -d)
trap 'rm -f "$dir"/sample.{aiff,wav,pcm}; rmdir "$dir"' EXIT
sentence="The quick brown fox jumps over the lazy dog."
say -o "$dir/sample.aiff" "$sentence"
afconvert "$dir/sample.aiff" "$dir/sample.wav" -d LEI16@16000 -f WAVE -c 1
python3 - "$dir" <<'PY'
import sys, wave, pathlib
path=pathlib.Path(sys.argv[1])
with wave.open(str(path/"sample.wav")) as f:
    assert f.getnframes()>0
    (path/"sample.pcm").write_bytes(f.readframes(f.getnframes()))
PY
target/debug/Voxa.app/Contents/MacOS/voxa "$dir/sample.pcm" | grep -Fxi "$sentence"
