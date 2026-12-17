#!/bin/bash
set -eu
cd "$(dirname "$0")/.."
mkdir -p target
clang -fobjc-arc -fblocks tests/delivery.m -framework ScreenCaptureKit -framework CoreMedia -framework CoreAudio -framework ServiceManagement -framework Cocoa -framework Carbon \
  -framework AVFoundation -framework AudioToolbox -framework ApplicationServices \
  -o target/delivery-test
target/delivery-test
clang -fobjc-arc -fblocks tests/pasteboard.m -framework Cocoa -o target/pasteboard-test
target/pasteboard-test
