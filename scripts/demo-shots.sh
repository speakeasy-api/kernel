#!/bin/bash
# Capture service-free demo scenes to PNG. Only ever stops processes it started.
set -euo pipefail
cd "$(dirname "$0")/.."

usage() {
    cat >&2 <<'USAGE'
Usage: scripts/demo-shots.sh [options] <scene>...|all
  --theme light|dark|both   Theme to capture (default: both)
  --size WxH                Window size (default: 1280x820)
  --out DIR                 Output directory (default: target/demo)
  --ios                     Use a separate, temporary iPhone simulator
Set KERNEL_DEMO_BINARY to skip the build. List scenes with: kernel --demo list
USAGE
    exit 2
}

themes="light dark" size="" out=target/demo ios=0 scenes=()
while [[ $# -gt 0 ]]; do
    case $1 in
        --theme) [[ $# -ge 2 ]] || usage
            case $2 in both) themes="light dark" ;; light|dark) themes=$2 ;; *) usage ;; esac; shift 2 ;;
        --size) [[ $# -ge 2 ]] || usage; size=$2; shift 2 ;;
        --out) [[ $# -ge 2 ]] || usage; out=$2; shift 2 ;;
        --ios) ios=1; shift ;;
        -*) usage ;;
        *) scenes+=("$1"); shift ;;
    esac
done
[[ ${#scenes[@]} -gt 0 ]] || usage
mkdir -p "$out"

work=$(mktemp -d)
pid="" device=""
cleanup() {
    [[ -z $pid ]] || kill "$pid" 2>/dev/null || true
    [[ -z $device ]] || { xcrun simctl shutdown "$device"; xcrun simctl delete "$device"; } >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap cleanup EXIT

desktop=${KERNEL_DEMO_BINARY:-}
if [[ -z $desktop ]]; then
    cargo build -p kernel --locked
    desktop=${CARGO_TARGET_DIR:-target}/debug/kernel
fi
# Another build may replace the binary while scenes are being captured.
cp "$desktop" "$work/kernel"
if [[ ${scenes[0]} == all ]]; then
    scenes=()
    while read -r scene _; do scenes+=("$scene"); done < <("$work/kernel" --demo list)
fi

if [[ $ios == 1 ]]; then
    target=aarch64-apple-ios-sim
    IPHONEOS_DEPLOYMENT_TARGET=15.0 cargo build -p kernel --locked --target $target
    app="$work/Kernel.app"
    mkdir "$app"
    install -m 755 "${CARGO_TARGET_DIR:-target}/$target/debug/kernel" "$app/kernel"
    cp crates/kernel/ios/Info.plist assets/icons/ios/AppIcon-60x60@{2,3}x.png "$app/"
    codesign --force --sign - "$app" 2>/dev/null
    bundle=$(plutil -extract CFBundleIdentifier raw "$app/Info.plist")
    # Never reuse a booted simulator: it may be running someone's real app.
    type=$(xcrun simctl list devicetypes | sed -n 's/^iPhone.*(\(com.apple.*iPhone-1[0-9]-Pro\))[[:space:]]*$/\1/p' | tail -1)
    device=$(xcrun simctl create "Kernel demo $$" "$type")
    xcrun simctl boot "$device"
    xcrun simctl bootstatus "$device" >/dev/null
    xcrun simctl install "$device" "$app"
    for scene in "${scenes[@]}"; do
        for theme in $themes; do
            xcrun simctl launch --terminate-running-process "$device" "$bundle" --demo "$scene" --theme "$theme" >/dev/null
            sleep 8
            xcrun simctl io "$device" screenshot "$out/ios-$scene-$theme.png" >/dev/null 2>&1
            echo "$out/ios-$scene-$theme.png"
        done
    done
    exit
fi

[[ $(uname) == Darwin ]] || { echo "Window capture needs macOS." >&2; exit 1; }
cat > "$work/window.swift" <<'SWIFT'
import CoreGraphics
let pid = Int(CommandLine.arguments[1])!
let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as! [[String: Any]]
for window in windows where window[kCGWindowOwnerPID as String] as? Int == pid
    && window[kCGWindowName as String] as? String == "Kernel" {
    print(window[kCGWindowNumber as String]!)
    break
}
SWIFT
swiftc -o "$work/window" "$work/window.swift"

failed=0
for scene in "${scenes[@]}"; do
    for theme in $themes; do
        shot="$out/$scene-$theme.png"
        # Scratch storage lives in TMPDIR, so cleanup covers a killed scene too.
        TMPDIR="$work" "$work/kernel" --demo "$scene" --theme "$theme" --background \
            ${size:+--size "$size"} > "$work/log" 2>&1 &
        pid=$!
        for _ in $(seq 100); do
            if grep -q READY "$work/log" || ! kill -0 "$pid" 2>/dev/null; then break; fi
            sleep 0.1
        done
        # Let dialogs, layout and syntax highlighting settle.
        sleep 1.5
        window=$("$work/window" "$pid")
        if [[ -n $window ]] && grep -q READY "$work/log" && screencapture -x -o -l "$window" "$shot"; then
            echo "$shot"
        else
            echo "Could not capture $scene ($theme):" >&2
            cat "$work/log" >&2
            failed=1
        fi
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
        pid=""
    done
done
exit $failed
