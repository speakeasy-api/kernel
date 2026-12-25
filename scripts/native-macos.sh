#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."

case ${1:-build} in
    build|run) ;;
    *) echo "Usage: $0 [build|run]" >&2; exit 2 ;;
esac

if [[ -z "${KERNEL_NATIVE_BINARY:-}" ]]; then
    cargo build --release --locked --manifest-path gpui-poc/Cargo.toml
    binary="${CARGO_TARGET_DIR:-gpui-poc/target}/release/kernel-gpui"
else
    binary=$KERNEL_NATIVE_BINARY
fi

out=target/native
mkdir -p "$out"
stage=$(mktemp -d "$out/.build.XXXXXX")
trap 'rm -rf "$stage"' EXIT
app="$stage/Kernel Native.app"
contents="$app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
install -m 755 "$binary" "$contents/MacOS/kernel-gpui"
cp src-tauri/icons/icon.icns "$contents/Resources/"
cp gpui-poc/packaging/Info.plist "$contents/Info.plist"
plutil -lint "$contents/Info.plist"

identity=${APPLE_SIGNING_IDENTITY:-}
if [[ -z "$identity" ]]; then
    identity=$(plutil -extract bundle.macOS.signingIdentity raw src-tauri/tauri.macos.conf.json)
    if ! security find-identity -v -p codesigning | grep -F "\"$identity\"" >/dev/null; then
        echo "Kernel signing identity unavailable; signing for local use only." >&2
        identity=-
    fi
fi
codesign --force --options runtime --sign "$identity" "$app"
codesign --verify --deep --strict "$app"

bundle="$out/Kernel Native.app"
if [[ -e "$bundle" ]]; then
    mv "$bundle" "$stage/previous.app"
fi
mv "$app" "$bundle"
echo "$bundle"
if [[ ${1:-build} == run ]]; then
    open "$bundle"
fi
