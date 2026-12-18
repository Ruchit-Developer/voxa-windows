"""Check the standalone executables. Expected binaries are already built."""
import pathlib, re, subprocess

root = pathlib.Path(__file__).resolve().parents[1]
debug = root / "target/debug"
unsupported = "voxa-speech: unsupported invocation\nusage: voxa-speech [--version]\n"

def version(manifest):
    return re.search(r'^version = "([^"]+)"', (root / manifest).read_text(), re.M).group(1)

def check(name, args, code, out, err):
    result = subprocess.run([debug / name, *args], capture_output=True, text=True, timeout=10)
    actual = (result.returncode, result.stdout, result.stderr)
    assert actual == (code, out, err), f"{name} {args}: {actual!r}"

check("voxa", ["--version"], 0, f"voxa {version('Cargo.toml')}\n", "")
check("voxa-speech", ["--version"], 0, f"voxa-speech {version('crates/voxa-speech/Cargo.toml')}\n", "")
check("voxa-speech", ["--protocol"], 2, "", unsupported)
check("voxa-speech", ["--version", "extra"], 2, "", unsupported)
# No arguments starts the worker protocol on stdin/stdout. Empty stdin is a
# clean parent disconnect with no output and a successful exit.
result = subprocess.run([debug / "voxa-speech"], input="", capture_output=True, text=True, timeout=10)
assert (result.returncode, result.stdout, result.stderr) == (0, "", ""), result
print("executables: ok")
