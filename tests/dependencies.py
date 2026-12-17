"""Check workspace dependency centralization and inference feature graphs."""
import copy
import pathlib
import subprocess
import tomllib

root = pathlib.Path(__file__).resolve().parents[1]
manifest = tomllib.loads((root / "Cargo.toml").read_text())

EXPLICIT_MEMBERS = ["crates/voxa-core", "crates/voxa-speech"]
SHARED = {
    "anyhow",
    "async-channel",
    "cc",
    "gpui",
    "httparse",
    "icu_normalizer",
    "raw-window-handle",
    "regex",
    "serde",
    "serde_json",
    "sha2",
    "transcribe-cpp",
    "voxa-core",
}
ROOT_DEPS = SHARED - {"cc", "gpui", "raw-window-handle", "transcribe-cpp"}
MACOS_DEPS = {"gpui", "raw-window-handle", "transcribe-cpp"}


def validate(data):
    workspace = data["workspace"]
    members = workspace["members"]
    assert members == EXPLICIT_MEMBERS, f"unexpected workspace members: {members!r}"
    assert all("*" not in member and "?" not in member and "[" not in member for member in members)
    assert workspace["default-members"] == ["."]
    assert workspace["resolver"] == "3"

    deps = workspace["dependencies"]
    assert set(deps) == SHARED, f"unexpected workspace dependencies: {sorted(set(deps) ^ SHARED)}"
    transcription = deps["transcribe-cpp"]
    assert transcription["version"] == "0.6"
    assert transcription["default-features"] is False
    assert "features" not in transcription
    assert deps["voxa-core"] == {"path": "crates/voxa-core"}
    assert deps["gpui"] == {"version": "0.2.2", "features": ["runtime_shaders"]}
    assert deps["icu_normalizer"] == {
        "version": "2",
        "default-features": False,
        "features": ["compiled_data"],
    }
    assert deps["serde"] == {"version": "1", "features": ["derive"]}

    package = data["package"]
    assert package["name"] == "voxa"
    for name in ROOT_DEPS:
        assert data["dependencies"].get(name) == {"workspace": True}, name

    macos = data["target"]['cfg(target_os = "macos")']["dependencies"]
    assert set(macos) == MACOS_DEPS, f"unexpected macOS dependencies: {sorted(macos)}"
    for name in MACOS_DEPS - {"transcribe-cpp"}:
        assert macos[name] == {"workspace": True}, name
    assert macos["transcribe-cpp"] == {"workspace": True, "optional": True}
    assert data["build-dependencies"] == {"cc": {"workspace": True}}

    features = data["features"]
    assert features["default"] == ["inference-metal"]
    assert features["inference"] == ["dep:transcribe-cpp"]
    assert features["inference-metal"] == ["inference", "transcribe-cpp/metal"]
    assert features["inference-cpu"] == ["inference"]
    assert "transcribe-cpp/metal" not in features["inference-cpu"]
    assert "inference-metal" not in features["inference-cpu"]


def reject(mutate):
    data = copy.deepcopy(manifest)
    mutate(data)
    try:
        validate(data)
    except AssertionError:
        return
    raise AssertionError("invalid manifest was accepted")


validate(manifest)

reject(lambda data: data["workspace"].update(members=["crates/*"]))
reject(lambda data: data["workspace"]["dependencies"]["transcribe-cpp"].update({"default-features": True}))
reject(lambda data: data["features"]["inference-cpu"].append("transcribe-cpp/metal"))
reject(lambda data: data["dependencies"].update(anyhow={"version": "1"}))
reject(lambda data: data["target"]['cfg(target_os = "macos")']["dependencies"].update(gpui={"version": "0.2.2"}))


def tree(*args):
    result = subprocess.run(
        ["cargo", "tree", "--locked", "--offline", *args],
        cwd=root,
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert result.returncode == 0, f"cargo tree {args}: {result.stderr}"
    return result.stdout


for crate in ("voxa-core", "voxa-speech"):
    output = tree("-p", crate, "-e", "normal", "--prefix", "none")
    assert output.split()[0] == crate
    assert len(output.strip().splitlines()) == 1, output

macos_default = tree(
    "-p", "voxa", "--target", "aarch64-apple-darwin", "-e", "normal,features", "--prefix", "none"
)
assert 'transcribe-cpp feature "metal"' in macos_default
for name in MACOS_DEPS:
    assert name in macos_default
for name in ("x11", "wayland", "windows-sys", "winapi", "cuda", "vulkan", "rocm"):
    assert name not in macos_default, f"unexpected {name} in default macOS graph"

macos_cpu = tree(
    "-p",
    "voxa",
    "--target",
    "aarch64-apple-darwin",
    "--no-default-features",
    "--features",
    "inference-cpu",
    "-e",
    "normal,features",
    "--prefix",
    "none",
)
assert "transcribe-cpp" in macos_cpu
assert 'transcribe-cpp feature "metal"' not in macos_cpu
assert 'voxa feature "inference-metal"' not in macos_cpu
for name in ("x11", "wayland", "windows-sys", "winapi", "cuda", "vulkan", "rocm"):
    assert name not in macos_cpu, f"unexpected {name} in CPU-only macOS graph"

for target in ("x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc"):
    output = tree(
        "-p",
        "voxa",
        "--target",
        target,
        "--no-default-features",
        "-e",
        "normal",
        "--prefix",
        "none",
    )
    for name in ("gpui", "raw-window-handle", "transcribe-cpp"):
        assert name not in output, f"unexpected {name} for {target}"

print("dependencies: ok")
