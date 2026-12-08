# Apple Translation 初始化方法的最低版本

`TranslationSession(installedSource:target:)` 的最低 macOS 版本是 **26.0**。含 `preferredStrategy:` 的三参数重载从 26.4 开始。

本机 Xcode 27.2（27B52），SDK 路径由 `xcrun --sdk macosx --show-sdk-path` 返回。以下内容出自 SDK 内 `System/Library/Frameworks/Translation.framework/Modules/Translation.swiftmodule/arm64e-apple-macos.swiftinterface` 第 186–189 行。x86_64 接口文件相同行号的声明一致。

```swift
  @available(iOS 26.0, macOS 26.0, *)
  convenience public init(installedSource source: Foundation::Locale.Foundation::Language, target: Foundation::Locale.Foundation::Language?)
  @available(iOS 26.4, macOS 26.4, *)
  convenience public init(installedSource source: Foundation::Locale.Foundation::Language, target: Foundation::Locale.Foundation::Language?, preferredStrategy: Translation::TranslationSession.Translation::Strategy)
```

后续可在 macOS 26.0 上选两参数方法，对新重载保留可用性判断。
