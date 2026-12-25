#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../../.."
root=$PWD
web=$root/gpui-poc/bench/web
shadow=$root/gpui-poc/target/web-bench
export CARGO_TARGET_DIR=$root/src-tauri/target
mkdir -p "$shadow/src"

# Match Kernel's release dependency graph to reuse its compiled artifacts, but
# keep the binary, app identifier, bundled frontend and entry point isolated.
sed -e 's/^name = "kernel"$/name = "kernel-web-bench"/' \
    -e '/^\[lib\]/,/^crate-type =/d' src-tauri/Cargo.toml > "$shadow/Cargo.toml"
sed 's/^name = "kernel"$/name = "kernel-web-bench"/' src-tauri/Cargo.lock > "$shadow/Cargo.lock"
cp src-tauri/build.rs "$shadow/"
cp "$web/main.rs" "$shadow/src/main.rs"
mkdir -p "$shadow/icons"
cp src-tauri/icons/icon.png "$shadow/icons/"
cat > "$shadow/tauri.conf.json" <<'JSON'
{
  "productName": "Kernel WebKit benchmark",
  "identifier": "com.danielkov.kernel.webbench",
  "build": {"frontendDist": "dist"},
  "app": {"windows": [{"title":"Kernel WebKit benchmark", "width":1190, "height":820,
    "alwaysOnTop":true, "center":true, "titleBarStyle":"Overlay", "hiddenTitle":true}]},
  "bundle": {"active":false,"icon":["icons/icon.png"]}
}
JSON
"$root/node_modules/.bin/vite" build "$web" --config "$root/vite.config.ts" \
    --outDir "$shadow/dist" --emptyOutDir --logLevel error
(cd "$shadow" && cargo build --release --locked --features tauri/custom-protocol --quiet)
echo "$CARGO_TARGET_DIR/release/kernel-web-bench"
