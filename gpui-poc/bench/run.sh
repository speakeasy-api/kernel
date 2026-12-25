#!/bin/bash
# Run on an unlocked Mac with Kernel's web dependencies installed. The native
# benchmark windows stay above other windows so macOS won't suspend rendering.
set -euo pipefail
cd "$(dirname "$0")/../.."
python3 gpui-poc/bench/fixture.py
cargo build --release --locked --manifest-path gpui-poc/Cargo.toml
web=$(gpui-poc/bench/web/build.sh | tail -1)
python3 gpui-poc/bench/measure.py "$web" "$@"
