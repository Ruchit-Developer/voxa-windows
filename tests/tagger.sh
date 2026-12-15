#!/bin/bash
set -eu
cd "$(dirname "$0")/.."
python3 - <<'PY'
import subprocess
cases = {
    "hello comma how are you question mark": "hello, how are you?",
    "user underscore name": "user_name",
    "pay five hundred rupees": "pay ₹500",
    "meet on march twenty first twenty twenty six": "meet on march 21, 2026",
    "two hundred fifty milliseconds": "250 milliseconds",
    "forty two": "42",
    "send it to john at example dot com": "send it to john@example.com",
}
samples = [
    "hello how are you",
    "we should um ship it tomorrow",
    "I think we should go to Paris no wait London",
    "please do not delete the 42 files",
    "send it to john@example.com",
    " ".join(["We are testing the local model."] * 112),
    *cases,
]
result = subprocess.run(["target/debug/Voxa.app/Contents/MacOS/voxa","--test-tagger"],
                        input="\n".join(samples)+"\n",text=True,capture_output=True)
assert result.returncode==0, result.stderr
lines = result.stdout.splitlines()
assert len(lines)==len(samples), lines
assert lines[0]=="Hello, how are you?", lines[0]
assert lines[1].lower().strip(".")=="we should ship it tomorrow", lines[1]
assert lines[2].lower().strip(".")=="i think we should go to london", lines[2]
assert "do not delete the 42 files" in lines[3], lines[3]
assert "john@example.com" in lines[4], lines[4]
assert lines[5]==samples[5], lines[5][:120]
for actual, expected in zip(lines[6:], cases.values()):
    assert actual.lower().rstrip(".")==expected, (actual, expected)
print("Bundled Core ML tagger checks passed")
PY
