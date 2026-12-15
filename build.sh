#!/bin/bash
set -eu
cd "$(dirname "$0")"
export PATH="$PWD/.tools/cmake/data/bin:$PATH"
# Share one local signing identity across profiles, even after cargo clean.
identity_file=.voxa-signing-identity
identity=${VOXA_SIGNING_IDENTITY:-}
if [[ -z "$identity" && -f "$identity_file" ]]; then
    identity=$(cat "$identity_file")
fi
if [[ -z "$identity" ]]; then
    echo "Choose a signing certificate with security find-identity -v -p codesigning." >&2
    echo "Save its 40-character hash in $identity_file or set VOXA_SIGNING_IDENTITY." >&2
    exit 1
fi
if [[ "$identity" != - && ! "$identity" =~ ^[[:xdigit:]]{40}$ ]]; then
    echo "Expected a 40-character signing certificate hash." >&2
    exit 1
fi
cargo build "$@"
profile=debug
if [[ " $* " == *" --release "* ]]; then profile=release; fi
app="target/$profile/Voxa.app"
# Sign separately so a locked keychain or expired certificate leaves the app intact.
stage=$(mktemp -d "target/$profile/.voxa.XXXXXX")
trap 'rm -rf "$stage"' EXIT
bundle="$stage/Voxa.app"
mkdir -p "$bundle/Contents/MacOS"
cp Info.plist "$bundle/Contents/"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $(date +%s)" "$bundle/Contents/Info.plist"
bash cleanup-model.sh "$bundle/Contents/Resources/cleanup-v3"
cp "target/$profile/voxa" "$bundle/Contents/MacOS/voxa"
codesign --force --sign "$identity" "$bundle"
codesign --verify --strict "$bundle"
if [[ "$identity" == - ]]; then
    echo "Ad hoc signing can invalidate macOS privacy grants on rebuild." >&2
fi
if [[ -e "$app" ]]; then mv "$app" "$stage/previous.app"; fi
mv "$bundle" "$app"
echo "$PWD/$app"
