#!/bin/bash
# Uses synthetic audio. No microphone, user preferences, or saved transcripts.
set -eu
cd "$(dirname "$0")/.."
app=target/debug/Voxa.app/Contents/MacOS/voxa
dir=$(mktemp -d)
trap 'rm -f "$dir"/{en.aiff,en.wav,long.wav,es.aiff,es.m4a,invalid.wav,errors}; rmdir "$dir"' EXIT
say -o "$dir/en.aiff" 'The quick brown fox jumps over the lazy dog.'
afconvert "$dir/en.aiff" "$dir/en.wav" -d LEI16@16000 -f WAVE -c 1
python3 - "$dir" <<'PY'
import wave,sys,pathlib
root=pathlib.Path(sys.argv[1])
with wave.open(str(root/"en.wav")) as source, wave.open(str(root/"long.wav"),"wb") as dest:
    dest.setparams(source.getparams())
    audio=source.readframes(source.getnframes())
    dest.writeframes(audio + bytes(60*16000*2) + audio)
PY
output=$("$app" --test-import 0 en "$dir/long.wav" 2>"$dir/errors")
printf '%s\n' "$output"
printf '%s' "$output" | python3 -c 'import sys; assert sys.stdin.read().split(" -> ")[0].lower().count("quick brown fox")==2'
printf 'invalid' > "$dir/invalid.wav"
if "$app" --test-import 0 en "$dir/invalid.wav" 2>"$dir/errors"; then exit 1; fi
grep -F 'Cannot decode this file' "$dir/errors"
if [[ -f target/ggml-base.bin ]]; then
    say -v 'Eddy (Spanish (Spain))' -o "$dir/es.aiff" 'Buenos días. Hoy vamos a visitar la ciudad de Madrid y después vamos a comer con nuestros amigos.'
    afconvert "$dir/es.aiff" "$dir/es.m4a" -f m4af -d aac
    "$app" --test-import 1 es "$dir/es.m4a" 2>"$dir/errors" | grep -Ei '^es .*Madrid'
    "$app" --test-import 1 auto "$dir/es.aiff" 2>"$dir/errors" | grep -Ei '^es .*Madrid'
    if [[ -f target/ggml-small.bin ]]; then
        "$app" --test-import 2 auto "$dir/es.aiff" 2>"$dir/errors" | grep -Ei '^es .*Madrid'
    fi
fi
