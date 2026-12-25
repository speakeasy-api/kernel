#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ ${1:-} == --device ]]; then
    if [[ $# != 2 || -z ${2:-} ]]; then
        echo "Usage: $0 --device <device UDID>" >&2
        exit 2
    fi
    : "${APPLE_DEVELOPMENT_TEAM:?Set your Apple development team ID}"
    command -v xcodegen >/dev/null || { echo 'Install XcodeGen: brew install xcodegen' >&2; exit 1; }
    device=$2
    target=aarch64-apple-ios
else
    device=${1:-booted}
    target=aarch64-apple-ios-sim
fi

bundle_id=$(plutil -extract CFBundleIdentifier raw ios/Info.plist)
export IPHONEOS_DEPLOYMENT_TARGET=15.0
cargo build --locked --target "$target"
binary="${CARGO_TARGET_DIR:-target}/$target/debug/kernel-gpui"
icons=(../src-tauri/icons/ios/AppIcon-60x60@{2,3}x.png)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
if [[ $target == aarch64-apple-ios-sim ]]; then
    app="$stage/Kernel.app"
    mkdir "$app"
    cp "$binary" ios/Info.plist "${icons[@]}" "$app/"
    codesign --force --sign - "$app"
    xcrun simctl install "$device" "$app"
    xcrun simctl launch --terminate-running-process "$device" "$bundle_id"
else
    mkdir "$stage/Icons"
    cp "${icons[@]}" "$stage/Icons/"
    cp "$binary" ios/Info.plist packaging/ios.yml "$stage/"
    cd "$stage"
    # Personal teams may need their own app ID. Only modify the staged device build.
    if [[ -n ${KERNEL_IOS_BUNDLE_ID:-} ]]; then
        bundle_id="$KERNEL_IOS_BUNDLE_ID"
        plutil -replace CFBundleIdentifier -string "$bundle_id" Info.plist
    fi
    plutil -replace CFBundleDisplayName -string 'Kernel Native' Info.plist
    xcodegen generate --spec ios.yml
    xcodebuild -project Kernel.xcodeproj -scheme Kernel -configuration Debug \
        -destination "platform=iOS,id=$device" -derivedDataPath DerivedData \
        -allowProvisioningUpdates DEVELOPMENT_TEAM="$APPLE_DEVELOPMENT_TEAM" \
        PRODUCT_BUNDLE_IDENTIFIER="$bundle_id" build
    xcrun devicectl device install app --device "$device" DerivedData/Build/Products/Debug-iphoneos/Kernel.app
    xcrun devicectl device process launch --device "$device" --terminate-existing "$bundle_id"
fi
