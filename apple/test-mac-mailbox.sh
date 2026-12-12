#!/bin/bash
# After cargo xtask build-apple, run the macOS store with a disposable offline mailbox.
set -euo pipefail
cd "$(dirname "$0")/.."
scratch=$(mktemp -d)
scratch=$(cd "$scratch" && pwd -P)
trap 'rm -rf "$scratch"' EXIT
core=apple/Packages/SimpleMailCore
archive=$core/SimpleMailCoreFFI.xcframework/macos-arm64_x86_64
flags=(-j 6 -swift-version 6 -warnings-as-errors -target "$(uname -m)-apple-macosx26.0" -I "$archive/Headers" -parse-as-library)
xcrun swiftc "${flags[@]}" -emit-module -emit-object -module-name SimpleMailCore \
    "$core/Sources/SimpleMailCore/SimpleMailCore.swift" -o "$scratch/SimpleMailCore.o" \
    -emit-module-path "$scratch/SimpleMailCore.swiftmodule"
sed '/^@main$/d' apple/SimpleMail/App/SimpleMailApp.swift > "$scratch/App.swift"
xcrun swiftc "${flags[@]}" -whole-module-optimization -I "$scratch" "$scratch/App.swift" apple/tests/MacMailboxProbe.swift \
    apple/SimpleMail/{State,Components,Platform,Views/macOS,Views/macOS/Settings}/*.swift \
    "$scratch/SimpleMailCore.o" "$archive/libSimpleMailCoreFFI.a" -o "$scratch/check"
"$scratch/check" "$scratch"
