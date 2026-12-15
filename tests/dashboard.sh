#!/bin/bash
set -eu
cd "$(dirname "$0")/.."
mkdir -p target
clang -fobjc-arc -fblocks tests/dashboard.m -framework ScreenCaptureKit -framework CoreMedia -framework CoreAudio -framework ServiceManagement -framework Cocoa -framework Carbon \
  -framework AVFoundation -framework AudioToolbox -framework ApplicationServices \
  -o target/dashboard-test
target/dashboard-test
