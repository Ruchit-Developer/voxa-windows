#!/bin/bash
# Prepare an offline bundle. Only compile the pinned, verified source package.
set -eu
dest=$1
mkdir -p "$dest"
root=CleanupTaggerV3.mlpackage
verify() {
    (cd "$1" && shasum -a 256 -c - <<'SUMS'
257880bae3920c19d96a77b5e81ed3024762b5f26c0d88775b7bc529e80b4d3c  runtime.json
688b8465db1b50e35d32988347ece2923244b57f4f00db0dffde1b51940ffcbe  tokenizer.json
d137bf614895cc2dc7f4301262bda4224e7d58fc2f3e01e2a40f2e2dd549d79f  CleanupTaggerV3.mlpackage/Manifest.json
5ef3cb44d2fa255e54448d52aa3592d284682381a573d55ac44cf37a247e3080  CleanupTaggerV3.mlpackage/Data/com.apple.CoreML/model.mlmodel
6da0249a9b495091686f5276652b0dc691174e1017f5b2419bc3e761cd981beb  CleanupTaggerV3.mlpackage/Data/com.apple.CoreML/weights/weight.bin
SUMS
    )
}
src=target/cleanup-v3
hex="$HOME/Library/Application Support/hex/models/cleanup-v3"
if ! verify "$src" >/dev/null 2>&1; then
    if verify "$hex" >/dev/null 2>&1; then
        src=$hex
    else
        tmp=$(mktemp -d target/tagger.XXXXXX)
        trap 'rm -rf "$tmp"' EXIT
        curl -q -fsSL --proto '=https' --proto-redir '=https' --retry 2 --max-time 180 \
            https://github.com/anomalyco/hex/releases/download/model-cleanup-tagger-3/HexCleanupTagger-3-macos.zip -o "$tmp/model.zip"
        echo "7fe0c6d2d0330ad0ed7ceaf82c518cef4c04b12b28dfd12490a7dca9cdc1f603  $tmp/model.zip" | shasum -a 256 -c -
        unzip -q "$tmp/model.zip" -d "$tmp"
        verify "$tmp/cleanup-v3"
        mkdir -p "$src"
        cp -R "$tmp/cleanup-v3/." "$src/"
    fi
fi
verify "$src"
cp "$src/runtime.json" "$src/tokenizer.json" "$dest/"
cp -R licenses "$dest/"
xcrun coremlcompiler compile "$src/$root" "$dest"
