#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."

case ${1:-build} in
    build|run|install) ;;
    *) echo "Usage: $0 [build|run|install]" >&2; exit 2 ;;
esac

if [[ -z "${KERNEL_NATIVE_BINARY:-}" ]]; then
    cargo build --release --locked -p kernel
    binary="${CARGO_TARGET_DIR:-target}/release/kernel"
else
    binary=$KERNEL_NATIVE_BINARY
fi

out=target/native
mkdir -p "$out"
stage=$(mktemp -d "$out/.build.XXXXXX")
trap 'rm -rf "$stage"' EXIT
app="$stage/Kernel.app"
contents="$app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
install -m 755 "$binary" "$contents/MacOS/kernel"
cp assets/icons/icon.icns "$contents/Resources/"
cp crates/kernel/packaging/Info.plist "$contents/Info.plist"
plutil -lint "$contents/Info.plist"

identity=${APPLE_SIGNING_IDENTITY:-}
if [[ -z "$identity" ]]; then
    identity="Developer ID Application: Inlucent Limited (TAMRUK8SL6)"
    if ! security find-identity -v -p codesigning | grep -F "\"$identity\"" >/dev/null; then
        echo "Kernel signing identity unavailable; signing for local use only." >&2
        identity=-
    fi
fi
codesign --force --options runtime --sign "$identity" "$app"
codesign --verify --deep --strict "$app"

bundle="$out/Kernel.app"
if [[ -e "$bundle" ]]; then
    mv "$bundle" "$stage/previous.app"
fi
mv "$app" "$bundle"
case ${1:-build} in
    install) python3 scripts/install-macos.py ;;
    run) open "$bundle" ;;
    build) echo "$bundle" ;;
esac
