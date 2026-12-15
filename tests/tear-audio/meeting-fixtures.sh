#!/bin/bash
set -eu
cd "$(dirname "$0")/../.."
dir=target/tear-audio
mkdir -p "$dir/Voxa.app/Contents/MacOS"
cp target/debug/voxa "$dir/Voxa.app/Contents/MacOS/voxa"
python3 - <<'PY'
import wave
with wave.open("target/meeting-test/a.wav") as source:
    assert source.getparams()[:3] == (1, 2, 16000)
    speech = source.readframes(source.getnframes())
    for silence in (0, 6):
        with wave.open(f"target/tear-audio/start-{silence}.wav", "wb") as dest:
            dest.setparams(source.getparams())
            dest.writeframes(bytes(32000 * silence) + speech)
PY
