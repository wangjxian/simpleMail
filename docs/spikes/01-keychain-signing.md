# 钥匙串与 Personal Team 签名

工程使用 Xcode 自动签名、`Apple Development` 和固定 Bundle ID `dev.wangjx.SimpleMail`。在 App 的本机钥匙串中按 Bundle ID 和用途区分账户授权码与 refresh token。访问本机通用密码条目，不设置 `kSecAttrSynchronizable`。

## 本机结果

使用本机已有的 Apple Development 证书对 Debug 和 Release 分别构建签名。两份 App 均通过 `codesign --verify --strict`，可执行文件 SHA-256 不同，指定要求 SHA-256 相同。在 Debug 窗口写入临时值并读回，退出后启动重新编译的 Release，凭据栏留空，再次看到「已从本机钥匙串读取授权码」，未出现授权弹窗。临时条目已清理。工程不写入 Team ID，供其他设备选择自己的 Personal Team。

## 复验步骤

1. 在仓库根目录执行 `cargo xtask build-apple`，打开 `apple/SimpleMail/SimpleMail.xcodeproj`。
2. 在 Xcode Settings → Accounts 登录个人 Apple ID。为 SimpleMail target 的 Signing & Capabilities 选择同一个 Personal Team，并确认签名证书为 Apple Development。通过 Xcode Run 启动 App。
3. 在直连模式输入一个测试邮箱地址，例如 `m1-keychain@example.test`，再输入任意临时测试值。点「存入钥匙串」，然后点「验证钥匙串读取」。界面只显示读取结果。
4. 彻底退出 App。用 Xcode Clean Build Folder 后重新构建和运行，也可以先修改一个可见调试文字，确保可执行文件变化。重新输入同一个测试邮箱地址，授权码留空，点「验证钥匙串读取」。预期读取成功且无新授权弹窗。
5. 在同一窗口点「移除钥匙串授权码」，确认移除这条临时记录。

后续开发保持 Bundle ID、签名团队和开发证书的指定要求稳定。更换团队或改用临时签名时，需重新验证钥匙串访问。
