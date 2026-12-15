#!/bin/bash
set -eu
cd "$(dirname "$0")/.."
mkdir -p target/meeting-test
dir=target/meeting-test
say -v Samantha -o "$dir/a.aiff" "We decided to move the design review to Monday morning. The team needs more time to finish the slides."
say -v Daniel -o "$dir/b.aiff" "I will send the revised agenda to everyone this afternoon. Please check the deadline and reply by Friday."
for speaker in a b; do afconvert "$dir/$speaker.aiff" "$dir/$speaker.wav" -d LEI16@16000 -f WAVE -c 1; done
python3 - "$dir" <<'PY'
import wave,sys,pathlib
root=pathlib.Path(sys.argv[1])
with wave.open(str(root/'meeting.wav'),'wb') as dest:
    dest.setparams((1,2,16000,0,'NONE','not compressed'))
    for voice in 'abab':
        with wave.open(str(root/(voice+'.wav'))) as f:
            dest.writeframes(f.readframes(f.getnframes())+bytes(24000))
PY
target/debug/Voxa.app/Contents/MacOS/voxa meeting "$dir/meeting.wav" >"$dir/result.json" 2>"$dir/session.log"
cat "$dir/result.json"
python3 - "$dir/result.json" <<'PY'
import json, sys
report=json.load(open(sys.argv[1]))
assert [t['speaker'] for t in report['turns']]==[1,2,1,2]
assert 'Decisions' in report['summary'] and 'Follow-ups' in report['summary']
assert report['turns'][-1]['start_ms']>15000
PY
