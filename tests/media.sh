#!/bin/bash
set -eu
cd "$(dirname "$0")/.."
mkdir -p target
clang -fobjc-arc -fblocks tests/media.m -framework Cocoa -framework Carbon -framework CoreAudio -o target/media-test
target/media-test
clang -fobjc-arc -fblocks tests/ducking.m -framework Cocoa -framework Carbon -o target/ducking-test
target/ducking-test
