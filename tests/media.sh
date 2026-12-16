#!/bin/bash
set -eu
cd "$(dirname "$0")/.."
mkdir -p target
clang -fobjc-arc -fblocks tests/media.m -framework Cocoa -framework Carbon -o target/media-test
target/media-test
