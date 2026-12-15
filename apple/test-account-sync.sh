#!/bin/bash
# Synthetic mailboxes only. Deny network access even for validation and credential failure cases.
set -euo pipefail
cd "$(dirname "$0")/.."
scratch=$(mktemp -d)
scratch=$(cd "$scratch" && pwd -P)
trap 'rm -rf "$scratch"' EXIT
export HOME="$scratch" CFFIXED_USER_HOME="$scratch"
core=apple/Packages/SimpleMailCore
archive=$core/SimpleMailCoreFFI.xcframework/macos-arm64_x86_64
flags=(-swift-version 6 -warnings-as-errors -target "$(uname -m)-apple-macosx26.0" -I "$archive/Headers" -parse-as-library)
xcrun swiftc "${flags[@]}" -emit-module -emit-object -module-name SimpleMailCore \
    "$core/Sources/SimpleMailCore/SimpleMailCore.swift" -o "$scratch/SimpleMailCore.o" \
    -emit-module-path "$scratch/SimpleMailCore.swiftmodule"
xcrun swiftc "${flags[@]}" -I "$scratch" apple/tests/AccountSyncProbe.swift \
    apple/SimpleMail/Platform/{CloudAccounts,MailInput,KeychainStore,RemotePush,AccountBackup}.swift \
    apple/SimpleMail/State/AccountSync.swift "$scratch/SimpleMailCore.o" "$archive/libSimpleMailCoreFFI.a" -o "$scratch/check"
/usr/bin/sandbox-exec -p "(version 1)(allow default)(deny network*)" "$scratch/check" "$scratch"
