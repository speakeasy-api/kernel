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
  --keys "KEYS"             Keystrokes to press first, e.g. "tab tab enter"
  --ios                     Use a separate, temporary iPhone simulator
Set KERNEL_DEMO_BINARY to skip the build. List scenes with: kernel --demo list
USAGE
    exit 2
}

themes="light dark" size="" keys="" out=target/demo ios=0 scenes=()
while [[ $# -gt 0 ]]; do
    case $1 in
        --theme) [[ $# -ge 2 ]] || usage
            case $2 in both) themes="light dark" ;; light|dark) themes=$2 ;; *) usage ;; esac; shift 2 ;;
        --size) [[ $# -ge 2 ]] || usage; size=$2; shift 2 ;;
        --keys) [[ $# -ge 2 ]] || usage; keys=$2; shift 2 ;;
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

# A build without demo mode ignores --demo and opens the real app on real data.
# Never run a binary before finding the marker that demo.rs embeds in it.
if [[ -n ${KERNEL_DEMO_BINARY:-} ]]; then
    cp "$KERNEL_DEMO_BINARY" "$work/kernel"
    grep -aq "kernel-demo:" "$work/kernel" || { echo "That binary has no demo mode." >&2; exit 1; }
else
    # With a shared target directory, another checkout can replace the binary
    # between the build and the copy, and cargo can reuse its result. Touch the
    # crate to rebuild it. The marker names the checkout the binary came from.
    for attempt in 1 2 3 4 5; do
        touch crates/*/src/*.rs
        cargo build -p kernel --locked
        cp "${CARGO_TARGET_DIR:-target}/debug/kernel" "$work/kernel"
        if grep -aqF "kernel-demo:$PWD/crates/kernel" "$work/kernel"; then break; fi
        [[ $attempt -lt 5 ]] || { echo "Another checkout keeps replacing the build." >&2; exit 1; }
    done
fi

# The demo needs none of this. Denying it means a mistake cannot reach real data.
launcher=(env)
if [[ $(uname) == Darwin ]]; then
    real=$(cd "$work" && pwd -P)
    cat > "$work/demo.sb" <<PROFILE
(version 1)
(allow default)
(deny network*)
(deny process-exec*)
(allow process-exec* (literal "$real/kernel"))
(deny file-write* (subpath "$HOME"))
(deny file-read* file-write* (subpath "$HOME/Library/Keychains"))
(deny file-read* file-write* (subpath "$HOME/Library/Application Support/com.danielkov.kernel"))
(deny mach-lookup (global-name "com.apple.SecurityServer") (global-name "com.apple.securityd.xpc"))
PROFILE
    launcher=(sandbox-exec -f "$real/demo.sb")
fi

if [[ ${scenes[0]} == all ]]; then
    scenes=()
    while read -r scene _; do scenes+=("$scene"); done < <("${launcher[@]}" "$work/kernel" --demo list)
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
            xcrun simctl launch --terminate-running-process "$device" "$bundle" --demo "$scene" --theme "$theme" \
                ${keys:+--keys "$keys"} >/dev/null
            sleep 8
            xcrun simctl io "$device" screenshot "$out/ios-$scene-$theme.png" >/dev/null 2>&1
            echo "$out/ios-$scene-$theme.png"
        done
    done
    exit
fi

[[ $(uname) == Darwin ]] || { echo "Window capture needs macOS." >&2; exit 1; }
if ioreg -n Root -d1 -a | grep -A1 CGSSessionScreenIsLocked | grep -q true; then
    echo "The screen is locked, so windows cannot be captured." >&2
    exit 1
fi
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
        TMPDIR="$work" "${launcher[@]}" "$work/kernel" --demo "$scene" --theme "$theme" --background \
            ${size:+--size "$size"} ${keys:+--keys "$keys"} > "$work/log" 2>&1 &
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
