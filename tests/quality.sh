#!/bin/bash
set -eu
cd "$(dirname "$0")/.."
export PATH="$PWD/.tools/cmake/data/bin:$PATH"

cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
python3 tests/dependencies.py
cargo test --locked --workspace
