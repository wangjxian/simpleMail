#!/bin/bash
# Synthetic only. Use the same captured event at the two transport boundaries.
set -euo pipefail
cd "$(dirname "$0")/.."
scratch=$(mktemp -d)
scratch=$(cd "$scratch" && pwd -P)
trap 'rm -rf "$scratch"' EXIT
SM_SYNTHETIC_PUSH_EVENT="$scratch/event.json" cargo test --offline --locked --manifest-path rust/Cargo.toml \
    -p simplemail-notify --lib private_push_pipeline
node push/test-relay.mjs "$scratch"
export HOME="$scratch" CFFIXED_USER_HOME="$scratch"
core=apple/Packages/SimpleMailCore
archive=$core/SimpleMailCoreFFI.xcframework/macos-arm64_x86_64
flags=(-swift-version 6 -warnings-as-errors -target "$(uname -m)-apple-macosx26.0" -I "$archive/Headers" -parse-as-library)
xcrun swiftc "${flags[@]}" -emit-module -emit-object -module-name SimpleMailCore \
    "$core/Sources/SimpleMailCore/SimpleMailCore.swift" -o "$scratch/SimpleMailCore.o" \
    -emit-module-path "$scratch/SimpleMailCore.swiftmodule"
# Compile the iPhone lifecycle on the host with in-process OS and HTTP substitutes.
sed '/^private final class NoPushRedirect:/,$d' apple/SimpleMail/Platform/RemotePush.swift | sed \
    -e '$d' -e '/^import UIKit$/d' -e '/^import UserNotifications$/d' \
    -e 's/#if os(iOS)/#if true/g' -e 's/#if os(macOS)/#if false/g' \
    -e 's/Bundle.main.object/ProbeBundle.object/g' -e 's/UserDefaults.standard/ProbeDefaults.standard/g' \
    -e 's/URLSession(configuration:/ProbeSession(configuration:/g' > "$scratch/RemotePush.swift"
xcrun swiftc "${flags[@]}" -I "$scratch" apple/tests/{PushProbe,PushLifecycle}.swift \
    "$scratch/RemotePush.swift" "$scratch/SimpleMailCore.o" "$archive/libSimpleMailCoreFFI.a" -o "$scratch/check"
/usr/bin/sandbox-exec -p "(version 1)(allow default)(deny network*)" "$scratch/check" "$scratch"
