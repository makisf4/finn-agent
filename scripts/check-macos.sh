#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
cargo build --locked
out="${CARGO_TARGET_DIR:-target}"
python3 scripts/check-desktop-protocol.py "$out/debug/finn"
python3 scripts/check-desktop-resume.py "$out/debug/finn"

swift=(xcrun swiftc -swift-version 5 -parse-as-library -target "$(uname -m)-apple-macosx13.0" -framework SwiftUI -framework AppKit -framework Security)
"${swift[@]}" macos/FinnApp.swift -o "$out/Finn-desktop-check"
"${swift[@]}" -D FINN_CORE_TESTS macos/FinnApp.swift macos/ProtocolTests.swift -o "$out/finn-native-tests"
"$out/finn-native-tests"
bash -n scripts/build-macos.sh
python3 -m unittest scripts/test_check_linux_package.py scripts/test_check_windows_package.py
