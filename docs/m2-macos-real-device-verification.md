# SimpleMail M2 signed macOS device verification

The test Mac runs macOS **27.2.1** (build **26B131**, arm64) with Xcode **27.2** (build **27B52**). The app and Swift probes target macOS **26.0**. The checkout started clean on **m2-mvp** at **4c54a0e222d6040b1d917197e5a8225bb2a64047**. Local changes are listed below.

| # | Check | Result |
|---|---|---|
| 1 | Universal Apple Development builds and strict CodeSign | **PASS after fix** |
| 2 | Signed app launch, main window, menu bar, crash check | **PASS** for launch, main-window creation, normal quit, and crash check. **BLOCKED** for closing the window and confirming MenuBarExtra residency. |
| 3 | Debug-to-Release signed Keychain persistence | **PASS** |
| 4 | Attachment quarantine and Quick Look | **PASS after fix** for quarantine. **PARTIAL** for Quick Look item loading and delegate/data-source cleanup. Foreground controller selection and panel hiding remain unverified. |
| 5 | Real Translation.framework | **PARTIAL**. Both `.supported` pairs returned the typed `LanguagePackMissing` error through UniFFI. The Mac had no predownloaded packs for either pair, leaving the `.installed` translation path unverified. |
| 6 | Real SIGKILL during Recall against GreenMail | **PASS** |
| 7 | WebKit CSP, CID, translation/restore, compose | **PASS** |

## 1. Signed universal builds

- Discovered the Apple Development team with `security find-certificate -c 'Apple Development' -p | openssl x509 -noout -subject`. The OU and both signed bundle TeamIdentifiers were `JVPSV9AASN`.
- `cargo xtask build-apple` rebuilt the XCFramework in **4.353 s**. `lipo -archs` on its macOS static library returned `x86_64 arm64`.
- Built both configurations, setting `configuration` to Debug and then Release and passing the discovered team.

```sh
xcodebuild -project apple/SimpleMail/SimpleMail.xcodeproj -scheme SimpleMail \
  -configuration "$configuration" -destination 'generic/platform=macOS' \
  -derivedDataPath apple/DerivedData ARCHS='arm64 x86_64' \
  ONLY_ACTIVE_ARCH=NO DEVELOPMENT_TEAM="$team" build
```

- Both builds returned `** BUILD SUCCEEDED **` after the signing review. Debug took **9.853 s** and Release took **3.791 s**. `codesign --verify --deep --strict` passed and `lipo -archs` returned `x86_64 arm64` for both. `plutil -extract` on both built Info.plists showed `LSFileQuarantineEnabled=true`, `LSMinimumSystemVersion=26.0`, and both exported types, `dev.wangjx.SimpleMail.message-selection` and `dev.wangjx.SimpleMail.favorite-folder`.
- Debug retains `com.apple.security.get-task-allow=true` for Xcode and LLDB attachment. `CODE_SIGN_INJECT_BASE_ENTITLEMENTS[config=Release] = NO` keeps Release limited to exactly `com.apple.security.app-sandbox`, `com.apple.security.network.client`, and `com.apple.security.files.user-selected.read-write`. `codesign -d --entitlements -` confirmed both sets. The updated regression rejected the previous Debug bundle with the entitlement missing and passed on both rebuilt bundles. This recheck verified the signatures without a live debugger attachment.

## 2. Signed app launch and lifecycle

- In the original device run, ran `open -n "$app" --args -ApplePersistenceIgnoreState YES` for both builds and matched each PID to the executable path. `CGWindowListCopyWindowInfo` showed a layer-0 window titled **SimpleMail**, **942 × 784**. Debug (PID **9209**) showed the window by **2 s** and quit by **4 s**. Release (PID **9320**) showed the window by **3 s** and quit by **5 s**.
- `NSRunningApplication.terminate()` returned true for both. Both PIDs exited. The pre-run and post-run searches found **zero SimpleMail crash reports**.
- `CGSessionCopyCurrentDictionary` showed **`CGSSessionScreenIsLocked=1`**, with `loginwindow` (PID **431**) in the foreground. Accessibility could not act on the app window. A targeted CGEvent over the close control left the original window visible. The last-window close and MenuBarExtra checks require an unlocked foreground session.

## 3. Keychain

- Built native Swift probes with `xcrun swiftc` in `-Onone` and `-O` against the Debug and Release UniFFI products and exact `KeychainStore.swift`. Signed with `codesign --options runtime --entitlements apple/SimpleMail/App/SimpleMail.entitlements` and the installed Apple Development identity. Both used `dev.wangjx.SimpleMail`, passed strict verification, and had identical designated requirements from `codesign -d -r-`.
- Ran the signed binaries directly with a UUID-suffixed key. `SecKeychainSetUserInteractionAllowed(false)` succeeded in all three runs. Debug added the non-synchronizable item (**49 ms**). Release read the expected value, deleted it, and confirmed a nil lookup (**17 ms**). A separate Debug process confirmed absence (**5 ms**). Zero interactive authorization was required.

## 4. Quarantine and Quick Look

- Built `apple/tests/QuarantineProbe.swift` with `QuarantineHelper.swift` using `xcrun swiftc -parse-as-library -target arm64-apple-macosx26.0`. Copied the built Info.plist into the test bundle, set its executable and name, kept `dev.wangjx.SimpleMail` and `LSFileQuarantineEnabled=YES`, and signed using the same certificate and entitlements. Created `quarantine-untagged.txt` from the parent process in a fresh app-container test directory. Ran each probe with `open -n -W "$app" --args "$fixture"`.
- Baseline returned `无法为附件设置隔离属性（1）` (**EPERM**, **0.532 s**). In an independent signed probe, direct `setxattr` returned EPERM with zero flags, `XATTR_CREATE`, and `XATTR_NOFOLLOW`. The fixed helper sets Foundation quarantine metadata on untagged regular files and rechecks the xattr. The signed regression preserved `0086;6b18028b;QuarantineProbe;` byte-for-byte and added `0081;6b18028b;QuarantineProbe;C89A17E8-0B53-48BA-8862-BC079B091E45` to the untagged attachment with no EPERM (**0.460 s**). [Foundation quarantine properties](https://developer.apple.com/documentation/foundation/urlresourcevalues/quarantineproperties), [Launch Services email attachment type](https://developer.apple.com/documentation/coreservices/klsquarantinetypeemailattachment)
- Ran the exact `QuickLookPreview.swift` and `PreviewResponder` in a signed `NSHostingView` probe via `open -n -W`. The locked console kept the window inactive and non-key. The real panel appeared but `currentController` stayed nil. Calling the production `beginPreviewPanelControl` in the probe loaded **one item** with the expected file URL. Removing the actual responder from its superview made its window nil and cleared the panel delegate and data source. `isVisible` remained true, so the full assertion timed out in **4.462 s**. No crash occurred. Foreground controller ownership and expected panel hiding need the unlocked run.

## 5. Translation.framework

- A signed Swift sandbox probe compiled the exact `AppleTranslationBridge.swift` against the Release UniFFI product and opened a fixture database. It queried `LanguageAvailability().status(from:to:)` and invoked both the bridge and `SimpleMailEngine.testTranslation`.
- **en → zh-Hans:** `.supported`. Both entry points propagated `MailError.LanguagePackMissing(en, zh-Hans)`.
- **zh-Hans → en:** `.supported`. Both entry points propagated `MailError.LanguagePackMissing(zh-Hans, en)`.
- Both checks completed in **0.146 s**. The production Settings handler receives that error and sets its `.translationTask` configuration. The probe verified that error path through UniFFI. It did not initiate download or exercise the `.installed` branch, so there is no real translated output or cache result.

## 6. SIGKILL against GreenMail

- Ran `docker run` with `greenmail/standalone:2.1.17`, random **127.0.0.1** ports for SMTP and IMAP STARTTLS, a temporary test CA, and an `example.test` mailbox. Compiled a temporary Rust child with `cargo test --offline --locked -p simplemail-proto --lib --no-run` using the production `OutboxRunner` and `ImapProvider` and the repository’s test CA hook. Both child invocations used the same SQLite file and cache directory.
- Child 1 (PID **98086**) enqueued a message with a 5-second Recall window. The parent called `os.kill(pid, signal.SIGKILL)` (the same OS operation as `kill -9`). The exit code was **-9** at epoch **1796735214.208**, **4.792 s** before `send_after=1796735219`. Startup, enqueue, and kill took **1.007 s**. An independent SQLite read showed **`waiting`**, **`send_after-created_at=5`**. Independent IMAP counts were **INBOX 0 / Sent 0**.
- Child 2 (PID **98519**) started **0.022 s** after the deadline and sent automatically in **5.926 s**. Independent IMAP STARTTLS selected each folder and matched the Message-ID. **INBOX: 1 total, 1 match. Sent: 1 total, 1 match.** SQLite showed **`state='sent', last_error=NULL`**. The queued MIME file was removed.

## 7. WebKit, CID, translation, and compose

- Seeded the MIME fixture via local GreenMail IMAP APPEND, sanitized it with Rust, and loaded the file-backed cache via a signed Swift probe using the exact `MailWebView` and `RichComposeWebView` sources. A Python HTTP tracker listened on **127.0.0.1:50568**. `curl --noproxy '*'` generated one control request and one accepted connection. Both counters remained one after the probe, giving **zero additional HTTP requests or connections**.
- The sanitized markup contained an HTTPS loopback tracker and a `sm-cid://` image with a 64-character digest. The tracker’s `naturalWidth` was **0**. Inserting a separate HTTP tracker URL produced WebKit’s `securitypolicyviolation` event for **`img-src`** and no connection. The production scheme handler loaded a real PNG with natural dimensions **3 × 2**.
- The production JavaScript bridge changed `[data-sm-blk="0"]` to **花园里开满了鲜花。** with zero injected links or images. Clearing the translated blocks restored the exact original HTML, including the bold node.
- Compose blocked the loaded HTTP image. A WKWebView DOM paste event containing HTML and plain text yielded plain text only. The rich editor rejected a `javascript:` createLink command, and activating a preloaded JavaScript URL did not execute it. The full probe took **0.618 s**.

## Source changes and gates

| File | Change |
|---|---|
| `apple/SimpleMail/App/Build.xcconfig` | Disabled base entitlement injection for Release and preserved Debug’s debugger entitlement. |
| `apple/SimpleMail/Platform/QuarantineHelper.swift` | Used Foundation for missing quarantine metadata and retained the no-follow xattr check. |
| `apple/test-signed-entitlements.py` | Checks strict bundle signatures and the exact entitlement set for each configuration. |
| `apple/tests/QuarantineProbe.swift` | Exercises tag preservation and setting an untagged attachment in a signed sandbox. |

| Gate | Result |
|---|---|
| `cargo fmt --check` from `rust/` | PASS, 0.314 s |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` from `rust/` | PASS, 0.337 s |
| `cargo test --locked --workspace` from `rust/` | PASS, 84 passed and 7 live tests ignored in the normal suite, 13.519 s |
| `./rust/test-greenmail.sh` | PASS, all 7 live tests, 14.996 s |
| `cargo xtask build-apple` | PASS, 4.353 s |
| Signed universal Debug / Release `xcodebuild` | PASS, 9.853 s / 3.791 s |
| `python3 apple/test-signed-entitlements.py apple/DerivedData/Build/Products/{Debug,Release}/SimpleMail.app` | PASS on both final bundles |
| Signed quarantine regression | Baseline reproduced EPERM, fixed probe passed |
| `git diff --check` | PASS |

## Cleanup

The unsandboxed and sandboxed app-support database paths were absent before testing. The app-container preferences were preserved. Final checks found no SimpleMail or probe process, tracker listener, GreenMail container, test directory, test SQLite database, or probe Keychain item. The requested signed app products and refreshed XCFramework remain in the existing build directories.

`.env.local` was never accessed. The smoke example was never run. No real email account or external notification server was contacted. Nothing was committed or pushed.

