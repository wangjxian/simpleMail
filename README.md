# SimpleMail

一个个人自用的原生 macOS 邮件客户端：Rust 写核心，SwiftUI 写界面，两者通过 [UniFFI](https://github.com/mozilla/uniffi-rs) 连接。不依赖任何中转服务器，邮箱直连服务商；Gmail 走 OAuth2 + Gmail REST API。

> M3 macOS 真机验收基线为 `01e901e`。M4 新增 iPhone 客户端和 Mac、iPhone 的加密账号备份。免费 Personal Team 签名和 iCloud Drive 双向备份恢复已在实体 iPhone 上验证，云端恢复验收使用合成账号。真实邮箱的 iPhone 收发仍待复验。

## 功能

- **邮箱接入**
  - 直连：预置 QQ 邮箱、网易 163 / 126 / yeah.net / 企业邮、Gmail（应用专用密码）、iCloud、腾讯企业邮、阿里个人 / 企业邮等 10 个服务商，另支持自定义 IMAP/SMTP（SSL/TLS 或 STARTTLS）
  - OAuth2：仅 Google（Gmail / Google Workspace），使用自己在设置里配置的 OAuth Client ID
  - 网易系登录后自动发送 RFC 2971 `ID`，规避 `Unsafe Login`
- **按账户代理**：直连、SOCKS5（域名交给代理解析）、HTTP CONNECT、系统代理，可以 Gmail 走代理、国内邮箱走直连
- **三栏界面**：可折叠的侧边栏目录树（聚合「所有账户」+ 各账户）、按日期分组的邮件列表（悬停操作、多选批量操作）、阅读区
- **阅读安全**：`ammonia` 净化 HTML，WebKit CSP 默认拦截远程图片与追踪像素，内联图片走 `sm-cid://` 本地协议；GB18030 等老编码自动修复；附件支持 QuickLook 预览
- **写信**：基于 `WKWebView` 的富文本编辑器，可内嵌在第三栏或弹出独立窗口；本地自动保存草稿，远端草稿每分钟最多上传一次；发送前有 5–30 秒的撤回倒计时，强退 App 后重启仍只发一次
- **离线操作队列**：标记已读、星标、移动、删除等操作先更新本地，再排队写回服务器，断网恢复后自动补发
- **同步**：IMAP 支持 `CONDSTORE` 增量与 `IDLE` 推送；Gmail 用 `history.list` 增量 + 定时轮询
- **按需翻译**：只在邮件详情里提供一个「翻译 / 查看原文」按钮。引擎可选 Apple 端侧离线翻译（默认）、DeepL、OpenAI 兼容接口（含本地 Ollama）。译文按不可信内容回填，不会引入原文没有的链接或图片；译文带本地缓存，断网也能切换
- **新邮件通知**：macOS 系统通知 + 自建 [Bark](https://github.com/Finb/Bark) 加密推送到 iPhone；首次同步不推送历史邮件，重启不重复推送
- **菜单栏常驻**：关闭主窗口后留在菜单栏继续收信
- **凭据**：授权码、refresh token、API Key 只存本机钥匙串

## 技术栈与目录结构

| 层 | 技术 |
| --- | --- |
| 核心 | Rust（edition 2024）、Tokio、`async-imap`、`lettre`、`reqwest`、`rusqlite`（SQLite WAL）、`mail-parser`、`ammonia`、`lol_html` |
| 桥接 | UniFFI 0.33，生成通用（arm64 + x86_64）XCFramework 和 Swift 绑定 |
| 界面 | SwiftUI、Swift 6 严格并发、macOS 26+，App Sandbox |

```text
SimpleMail/
├── rust/
│   ├── xtask/                       # cargo xtask build-apple：编译 XCFramework + 生成 Swift 绑定
│   └── crates/
│       ├── simplemail-core/         # 领域模型、SQLite 存储、离线队列、草稿、发件箱、同步调度
│       ├── simplemail-proto/        # IMAP / SMTP / Gmail REST、代理传输层、OAuth2、服务商预置
│       ├── simplemail-mime/         # MIME 解析、编码修复、HTML 净化、翻译分块
│       ├── simplemail-translate/    # 翻译路由（Apple / DeepL / OpenAI 兼容）与缓存
│       ├── simplemail-notify/       # 通知过滤、去重与 Bark 推送
│       └── simplemail-ffi/          # UniFFI 导出层
├── apple/
│   ├── Packages/SimpleMailCore/     # 承载 XCFramework 与生成的 Swift 绑定
│   └── SimpleMail/                  # Xcode 工程（App / State / Platform / Components / Views）
└── docs/                            # 各里程碑验收报告与技术验证记录
```

## 从源码构建

### 环境要求

- macOS 26 或更高，Xcode（需带 macOS 26 SDK）
- Rust stable（支持 edition 2024），`xtask` 会自动添加 `aarch64-apple-darwin` 和 `x86_64-apple-darwin` 目标
- Docker（仅运行 GreenMail 集成测试时需要）

### 步骤

1. 编译 Rust 核心并生成 Swift 绑定（在仓库根目录执行）：

   ```sh
   cargo xtask build-apple
   ```

   产物写入 `apple/Packages/SimpleMailCore/`（`SimpleMailCoreFFI.xcframework` 和 `SimpleMailCore.swift`），两者都已被 `.gitignore` 忽略，Rust 代码改动后需要重新执行。

2. 用 Xcode 打开 `apple/SimpleMail/SimpleMail.xcodeproj`，在 Signing 里选自己的 Team（免费的 Personal Team 即可），运行 `SimpleMail` scheme。

   > 请使用 Apple Development 证书签名，不要用「Sign to Run Locally」（ad-hoc）。ad-hoc 签名每次重新编译都会变化，钥匙串会反复弹出授权框。

   只想验证能否编译时，也可以跳过签名：

   ```sh
   xcodebuild -project apple/SimpleMail/SimpleMail.xcodeproj -scheme SimpleMail \
     -configuration Debug -destination 'generic/platform=macOS' \
     CODE_SIGNING_ALLOWED=NO build
   ```

3. 首次启动后点「添加第一个邮箱」。添加 Gmail OAuth 账户前，需要先在「设置 → 常规与代理」填入自己的 Google OAuth Client ID（iOS 类型）。

### iPhone 工程

最低版本为 iOS 18.0。共用的 OAuth 回调用到 iOS 17.4 的 `ASWebAuthenticationSession.Callback` 以及 iOS 18.0 的 `Synchronization.Mutex`。在带 iOS SDK 的 Xcode 环境中运行以下命令。

```sh
cargo xtask build-apple --ios
xcodebuild -project apple/SimpleMail/SimpleMail.xcodeproj -scheme SimpleMail-iOS \
  -destination 'generic/platform=iOS Simulator' CODE_SIGNING_ALLOWED=NO build
```

`--ios` 生成同一套 UniFFI Swift 绑定，以及 macOS、iPhone arm64 和 iOS 模拟器 arm64/x86_64 切片。默认 `build-apple` 仍生成 macOS 产物。需要再次构建 iOS 时运行带 `--ios` 的命令。

在 Xcode 选择 `SimpleMail-iOS` scheme 并运行。真机使用 iOS target 的 **Signing & Capabilities** 中的自动签名和 **Personal Team**。连接并解锁 iPhone，按系统提示信任这台 Mac 并启用开发者模式。

在 iPhone 点「添加邮箱」。IMAP/SMTP 邮箱使用服务商授权码或应用专用密码，Gmail 使用为 `dev.wangjx.SimpleMail.ios` 注册的 Google iOS OAuth 客户端 ID，在系统登录窗口完成授权。添加后会自动开始首次同步，也可下拉手动同步。各邮箱会分别显示同步状态。打开邮件详情后可以回复。编辑中的邮件会保存到本地，断网或重启后可从「草稿箱」继续编辑。发件箱会显示排队和发送失败，发送成功后会有应用内提示。

收件箱可切换「重点」和「其他」，同账号的邮件按会话聚合。在详情的「会话」菜单可打开历史邮件。「这封邮件」菜单只操作当前阅读的邮件。

长按收件箱中的列表行可标为已读或未读、移动到同账号文件夹、归档或移到废纸篓。会话行操作涵盖该会话在当前收件箱中的成员。操作提示表示已加入本地同步队列。首次归档时，如果账号没有存档文件夹，可选择创建 `Archive` 或为该账号禁用归档。

点放大镜打开「搜索邮件」，输入关键词后可按邮箱、仅未读或含附件筛选。需要查找较早的邮件时，轻点「在服务器中继续搜索」。收件箱会话行和搜索结果均可右滑切换已读状态、左滑归档或移到废纸篓，搜索结果按单封操作。启用归档时，完整左滑执行归档。

邮件详情显示附件名称和大小。轻点附件后按需下载，并在系统 Quick Look 中预览。已缓存的附件可以离线预览。

### 加密备份邮箱账号

在 Mac 的「设置 → 邮箱管理」或 iPhone 的「邮箱和文件夹 → 邮箱设置」打开「账号备份」。显示恢复密钥并单独保存，然后在系统选择器中选 iCloud Drive 或其他目录。每次导出会创建一个新的 `.smvault` 文件。文件出现在另一台设备后，可从同一入口或首次启动页选择加密文件，再输入原设备上的恢复密钥。

备份包含邮箱设置、IMAP/SMTP 授权码或 Gmail 刷新令牌及其绑定的客户端 ID。已存在的邮箱会跳过，恢复结果会列出新增和保留的数量。成功恢复的账号会开始同步。服务商要求重新授权时，可在「邮箱设置」处理。邮件、草稿、附件、代理、通知和翻译等设备配置保存在原设备。

备份格式 v1 最大为 4 MiB。文件头为 8 字节标识 `SMVAULT\0`、1 字节版本号、16 字节随机盐、12 字节随机 nonce，随后是密文和 16 字节认证标签。CryptoKit 使用 HKDF-SHA256 从 App 生成的 256 位随机恢复密钥派生 AES-256-GCM 密钥，文件头也参与认证。该格式接受 App 生成的高熵恢复密钥。请选择系统文件选择器中实际可用的文件，iCloud Drive 负责文件传输。

## 测试

```sh
# 格式、Clippy、单元与集成测试（与 CI 一致）
cargo fmt --manifest-path rust/Cargo.toml --all --check
cargo clippy --manifest-path rust/Cargo.toml --locked --workspace --all-targets -- -D warnings
cargo test --manifest-path rust/Cargo.toml --locked --workspace

# 基于 GreenMail 容器的真实 IMAP/SMTP 测试（需要 Docker，脚本会自动清理容器和临时证书）
./rust/test-greenmail.sh
```

真实服务商冒烟测试：复制 `.env.example` 为 `.env.local` 并 `chmod 600`，填入邮箱和授权码后运行：

```sh
cargo run --manifest-path rust/Cargo.toml -p simplemail-proto --example smoke -- --account qq   # 或 163 / icloud
```

> 注意：冒烟测试会用该账户真实发出一封测试邮件。`.env.local` 已被 `.gitignore` 忽略，不要提交。

## 打包与发版

[`.github/workflows/release-macos.yml`](.github/workflows/release-macos.yml) 在 `xcode-27` runner 上使用 Xcode 27.2，跑完测试后构建签名的通用 Release 版本，并打包成 DMG、ZIP 和 `SHA256SUMS.txt`：

- 推送 `v*` 标签：构建并发布到 GitHub Releases
- 手动触发（workflow_dispatch）：可指定版本号、是否发布、是否跑测试

需要在仓库 Secrets 中配置 `APPLE_CERT_P12_BASE64`、`APPLE_CERT_PASSWORD`、`APPLE_TEAM_ID`。产物使用 Apple Development 证书签名，未经 Apple 公证，在其他 Mac 上首次打开可能被 Gatekeeper 拦截。

## 文档

- [architecture_and_spec.md](architecture_and_spec.md)：完整技术方案、UI 交互规范、数据表与分阶段验收标准
- [docs/m1-report.md](docs/m1-report.md)、[docs/m2-report.md](docs/m2-report.md)、[docs/m2.5-report.md](docs/m2.5-report.md)：各里程碑验收报告
- [docs/m2-macos-real-device-verification.md](docs/m2-macos-real-device-verification.md)：真机签名与沙箱验证记录
- [docs/spikes/](docs/spikes/)：钥匙串签名、SMTP 代理 + STARTTLS、Apple 翻译、Gmail refresh token 四项技术验证
