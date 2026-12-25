#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../../.."
cargo build --release --locked -p kernel
python3 crates/kernel/bench/measure.py "$@"
