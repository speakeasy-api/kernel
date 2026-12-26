#!/bin/bash
# Save service-free demo scenes as PNG. Nothing appears on screen, so this also
# works while the screen is locked. Only ever stops processes it started.
set -euo pipefail
cd "$(dirname "$0")/.."

usage() {
    cat >&2 <<'USAGE'
Usage: scripts/demo-shots.sh [options] <scene>...|all
  --theme light|dark|both   Theme to capture (default: both)
  --size WxH                Window size (default: 1280x820)
  --text small|large|larger Text size
  --keys "KEYS"             Keystrokes to press first, e.g. "tab enter click:40,90"
  --tag NAME                Added to the file names
  --out DIR                 Output directory (default: target/demo)
  --ios                     Use a separate, temporary iPhone simulator
List scenes with: cargo run -p kernel -- --demo list
USAGE
    exit 2
}

themes="light dark" out=target/demo tag="" ios=0 scenes=() extra=()
while [[ $# -gt 0 ]]; do
    case $1 in
        --theme) [[ $# -ge 2 ]] || usage
            case $2 in both) themes="light dark" ;; light|dark) themes=$2 ;; *) usage ;; esac; shift 2 ;;
        --size|--text|--keys) [[ $# -ge 2 ]] || usage; extra+=("$1" "$2"); shift 2 ;;
        --tag) [[ $# -ge 2 ]] || usage; tag=-$2; shift 2 ;;
        --out) [[ $# -ge 2 ]] || usage; out=$2; shift 2 ;;
        --ios) ios=1; shift ;;
        -*) usage ;;
        *) scenes+=("$1"); shift ;;
    esac
done
[[ ${#scenes[@]} -gt 0 ]] || usage
mkdir -p "$out"

work=$(cd "$(mktemp -d)" && pwd -P)
pid="" device=""
cleanup() {
    [[ -z $pid ]] || kill "$pid" 2>/dev/null || true
    [[ -z $device ]] || { xcrun simctl shutdown "$device"; xcrun simctl delete "$device"; } >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap cleanup EXIT
target=${CARGO_TARGET_DIR:-target}

# A build without demo mode ignores --demo and opens the real app on real data.
# Never run a binary before finding the marker that demo.rs embeds in it, which
# names the checkout it was built from.
check() {
    grep -aqF "kernel-demo:$PWD/crates/kernel" "$1" || {
        echo "$1 was not built from this checkout with demo mode." >&2
        exit 1
    }
}

if [[ $ios == 1 ]]; then
    IPHONEOS_DEPLOYMENT_TARGET=15.0 cargo build -p kernel --locked --target aarch64-apple-ios-sim
    app="$work/Kernel.app"
    mkdir "$app"
    install -m 755 "$target/aarch64-apple-ios-sim/debug/kernel" "$app/kernel"
    check "$app/kernel"
    [[ ${scenes[0]} != all ]] || scenes=($(sed -n '/^const SCENES/,/^];/s/^ *(\{0,1\}"\([a-z-]*\)",.*/\1/p' crates/kernel/src/demo.rs))
    cp crates/kernel/ios/Info.plist assets/icons/ios/AppIcon-60x60@{2,3}x.png "$app/"
    codesign --force --sign - "$app" 2>/dev/null
    bundle=$(plutil -extract CFBundleIdentifier raw "$app/Info.plist")
    # Never reuse a simulator: it may be running someone's real app.
    type=$(xcrun simctl list devicetypes | sed -n 's/^iPhone.*(\(com.apple.*iPhone-1[0-9]-Pro\))[[:space:]]*$/\1/p' | tail -1)
    device=$(xcrun simctl create "Kernel demo $$" "$type")
    xcrun simctl boot "$device"
    xcrun simctl bootstatus "$device" >/dev/null
    xcrun simctl install "$device" "$app"
    for scene in "${scenes[@]}"; do
        for theme in $themes; do
            xcrun simctl launch --terminate-running-process "$device" "$bundle" --demo "$scene" --theme "$theme" \
                ${extra[@]+"${extra[@]}"} >/dev/null
            sleep 6
            xcrun simctl io "$device" screenshot "$out/ios-$scene$tag-$theme.png" >/dev/null 2>&1
            echo "$out/ios-$scene$tag-$theme.png"
        done
    done
    exit
fi

cargo build -p kernel --locked --features shot
# Another build may replace the binary while scenes are being captured.
cp "$target/debug/kernel" "$work/kernel"
check "$work/kernel"

# The demo needs none of this. Denying it means a mistake cannot reach real data.
launcher=(env)
if [[ $(uname) == Darwin ]]; then
    cat > "$work/demo.sb" <<PROFILE
(version 1)
(allow default)
(deny network*)
(deny process-exec*)
(allow process-exec* (literal "$work/kernel"))
(deny file-write* (subpath "$HOME"))
(deny file-read* file-write* (subpath "$HOME/Library/Keychains"))
(deny file-read* file-write* (subpath "$HOME/Library/Application Support/com.inlucent.kernel"))
(deny file-read* file-write* (subpath "$HOME/Library/Application Support/com.danielkov.kernel"))
(deny mach-lookup (global-name "com.apple.SecurityServer") (global-name "com.apple.securityd.xpc"))
(deny mach-lookup (global-name "com.apple.pasteboard.1"))
PROFILE
    launcher=(sandbox-exec -f "$work/demo.sb")
fi

if [[ ${scenes[0]} == all ]]; then
    scenes=()
    while read -r scene _; do scenes+=("$scene"); done < <("${launcher[@]}" "$work/kernel" --demo list)
fi

failed=0
for scene in "${scenes[@]}"; do
    for theme in $themes; do
        shot="$out/$scene$tag-$theme.png"
        # Scratch storage lives in TMPDIR, so cleanup covers a killed scene too.
        TMPDIR="$work" "${launcher[@]}" "$work/kernel" --demo "$scene" --theme "$theme" \
            --shot "$work/shot.png" ${extra[@]+"${extra[@]}"} > "$work/log" 2>&1 &
        pid=$!
        for _ in $(seq 300); do
            kill -0 "$pid" 2>/dev/null || break
            sleep 0.1
        done
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
        pid=""
        if grep -q SAVED "$work/log"; then
            mv "$work/shot.png" "$shot"
            echo "$shot"
        else
            echo "Could not capture $scene ($theme):" >&2
            cat "$work/log" >&2
            failed=1
        fi
    done
done
exit $failed
