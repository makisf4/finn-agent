#!/bin/bash
# Builds a self-contained app and distributable archives without Xcode projects.
set -euo pipefail
cd "$(dirname "$0")/.."
arch="${FINN_BUILD_ARCH:-$(uname -m)}"
signing_identity="${FINN_SIGNING_IDENTITY:--}"
notary_profile="${FINN_NOTARY_PROFILE:-}"
public=false
app_only=false
model_files=false
features=()
package_channel="${FINN_PACKAGE_CHANNEL:-}"
if [[ -n "$package_channel" ]] && [[ ! "$package_channel" =~ ^[A-Za-z0-9_-]+$ ]]; then
    echo "FINN_PACKAGE_CHANNEL must be a simple folder name." >&2
    exit 2
fi
dist_dir="$PWD/dist"
if [[ -n "$package_channel" ]]; then dist_dir="$dist_dir/$package_channel"; fi
for argument in "$@"; do
    case "$argument" in
        --public) public=true ;;
        --model-files) model_files=true ;;
        --app-only) app_only=true ;;
        --universal) arch=universal ;;
        --arm64) arch=arm64 ;;
        --intel) arch=x86_64 ;;
        *) echo "Usage: scripts/build-macos.sh [--arm64|--intel|--universal] [--public] [--app-only] [--model-files]" >&2; exit 2 ;;
    esac
done
if $model_files; then
    $app_only || { echo "Use --model-files with --app-only" >&2; exit 2; }
    features=(--no-default-features --features model-files)
    test -x "$HOME/Library/Application Support/FinnFileRuntime-v1/bin/python3.12" || {
        echo "Run scripts/setup-file-runtime.sh first" >&2
        exit 1
    }
fi
if $app_only && $public; then
    echo "--app-only is for local installations." >&2
    exit 2
fi
if $public && { [[ "$signing_identity" == "-" ]] || [[ -z "$notary_profile" ]]; }; then
    echo "Public builds require FINN_SIGNING_IDENTITY (Developer ID Application) and FINN_NOTARY_PROFILE." >&2
    exit 2
fi
case "$arch" in
    arm64) architectures=(arm64) ;;
    x86_64) architectures=(x86_64) ;;
    universal) architectures=(arm64 x86_64) ;;
    *) echo "Unsupported architecture: $arch" >&2; exit 2 ;;
esac
mkdir -p target/macos-build "$dist_dir"
build_dir="$(mktemp -d "$PWD/target/macos-build/build-XXXXXXXX")"
app="$build_dir/Finn.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$app/Contents/Frameworks"
cp macos/Info.plist "$app/Contents/Info.plist"
cp LICENSE "$app/Contents/Resources/LICENSE.txt"
cp macos/Help.html "$app/Contents/Resources/Help.html"
if $model_files; then
    cp runtime/Help.html "$app/Contents/Resources/Help.html"
    python3 scripts/collect-rust-licenses.py --model-files "$app/Contents/Resources/THIRD-PARTY-NOTICES.txt"
else
    python3 scripts/collect-rust-licenses.py "$app/Contents/Resources/THIRD-PARTY-NOTICES.txt"
fi
printf 'APPL????' > "$app/Contents/PkgInfo"

for architecture in "${architectures[@]}"; do
    if [[ "$architecture" == arm64 ]]; then rust_target=aarch64-apple-darwin; else rust_target=x86_64-apple-darwin; fi
    if ! rustup target list --installed | /usr/bin/grep -qx "$rust_target"; then
        echo "Install the build target first: rustup target add $rust_target" >&2
        exit 2
    fi
    cargo_target_dir="${CARGO_TARGET_DIR:-$PWD/target}"
    if $app_only && [[ "$architecture" == "$(uname -m)" ]]; then
        CARGO_PROFILE_RELEASE_STRIP="${CARGO_PROFILE_RELEASE_STRIP:-none}" \
            MACOSX_DEPLOYMENT_TARGET=13.0 cargo build --release --locked ${features[@]+"${features[@]}"}
        cp "$cargo_target_dir/release/finn" "$build_dir/engine-$architecture"
    else
        MACOSX_DEPLOYMENT_TARGET=13.0 cargo build --release --locked ${features[@]+"${features[@]}"} --target "$rust_target"
        cp "$cargo_target_dir/$rust_target/release/finn" "$build_dir/engine-$architecture"
    fi
    xcrun swiftc -swift-version 5 -O -parse-as-library -target "$architecture-apple-macosx13.0" \
        -module-cache-path "$build_dir/swift-cache" \
        -framework SwiftUI -framework AppKit -framework Security \
        macos/FinnApp.swift -o "$build_dir/app-$architecture"
done
if [[ "$arch" == universal ]]; then
    lipo -create "$build_dir/engine-arm64" "$build_dir/engine-x86_64" -output "$app/Contents/MacOS/finn-engine"
    lipo -create "$build_dir/app-arm64" "$build_dir/app-x86_64" -output "$app/Contents/MacOS/Finn"
else
    cp "$build_dir/engine-$arch" "$app/Contents/MacOS/finn-engine"
    cp "$build_dir/app-$arch" "$app/Contents/MacOS/Finn"
fi

xcrun swiftc -module-cache-path "$build_dir/swift-cache" macos/RenderIcon.swift -o "$build_dir/render-icon"
"$build_dir/render-icon" "$build_dir/icon.png"
mkdir -p "$build_dir/Finn.iconset"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$build_dir/icon.png" --out "$build_dir/Finn.iconset/icon_${size}x${size}.png" >/dev/null
    doubled=$((size * 2))
    sips -z "$doubled" "$doubled" "$build_dir/icon.png" --out "$build_dir/Finn.iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$build_dir/Finn.iconset" -o "$app/Contents/Resources/Finn.icns"
# Embed any Swift compatibility libraries required by the installed toolchain.
xcrun swift-stdlib-tool --copy --scan-executable "$app/Contents/MacOS/Finn" \
    --destination "$app/Contents/Frameworks" --platform macosx
if [[ "$signing_identity" == "-" ]]; then
    codesign --force --sign - "$app/Contents/MacOS/finn-engine"
    codesign --force --sign - "$app"
    distribution_status=local-testing-only
else
    for library in "$app/Contents/Frameworks/"*.dylib; do
        [[ -f "$library" ]] || continue
        codesign --force --timestamp --options runtime --sign "$signing_identity" "$library"
    done
    codesign --force --timestamp --options runtime --entitlements macos/Finn.entitlements \
        --sign "$signing_identity" "$app/Contents/MacOS/finn-engine"
    codesign --force --timestamp --options runtime --entitlements macos/Finn.entitlements \
        --sign "$signing_identity" "$app"
    distribution_status=signed-not-notarized
fi
codesign --verify --deep --strict --verbose=2 "$app"
if $app_only; then
    python3 scripts/check-macos-bundle.py "$app" --arch "$arch" --status "$distribution_status"
    # The caller owns the temporary build tree and installs this verified bundle.
    printf '%s\n' "$app"
    exit 0
fi
version=$(/usr/libexec/PlistBuddy -c 'Print FinnReleaseVersion' "$app/Contents/Info.plist")
suffix=""
if ! $public; then suffix=-local; fi
archive="$dist_dir/Finn-$version-macos-$arch$suffix.zip"
ditto -c -k --keepParent "$app" "$archive"
if $public; then
    xcrun notarytool submit "$archive" --keychain-profile "$notary_profile" --wait
    xcrun stapler staple "$app"
    xcrun stapler validate "$app"
    spctl --assess --type execute --verbose=2 "$app"
    ditto -c -k --keepParent "$app" "$archive"
    distribution_status=notarized
fi
# ditto merges directories. Move an earlier build aside so removed resources
# cannot be carried forward into the signed distribution bundle.
if [[ -e "$dist_dir/Finn.app" ]]; then
    mv "$dist_dir/Finn.app" "$build_dir/previous-Finn.app"
fi
ditto "$app" "$dist_dir/Finn.app"
mkdir -p "$build_dir/dmg"
ditto "$app" "$build_dir/dmg/Finn.app"
ln -s /Applications "$build_dir/dmg/Applications"
dmg="$dist_dir/Finn-$version-macos-$arch$suffix.dmg"
hdiutil create -volname Finn -srcfolder "$build_dir/dmg" -ov -format UDZO "$dmg"
if $public; then
    codesign --timestamp --sign "$signing_identity" "$dmg"
    xcrun notarytool submit "$dmg" --keychain-profile "$notary_profile" --wait
    xcrun stapler staple "$dmg"
    xcrun stapler validate "$dmg"
fi
python3 scripts/check-macos-bundle.py "$dist_dir/Finn.app" --arch "$arch" --status "$distribution_status"
shasum -a 256 "$archive" "$dmg" > "$dist_dir/SHA256SUMS.txt"
printf '\nApp: %s\nArchive: %s\nDisk image: %s\nDistribution: %s\n' "$dist_dir/Finn.app" "$archive" "$dmg" "$distribution_status"
