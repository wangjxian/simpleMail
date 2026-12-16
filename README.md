# SimpleMail

一个个人自用的原生 macOS 邮件客户端：Rust 写核心，SwiftUI 写界面，两者通过 [UniFFI](https://github.com/mozilla/uniffi-rs) 连接。不依赖任何中转服务器，邮箱直连服务商；Gmail 走 OAuth2 + Gmail REST API。

> M3 的会话聚合、重点/其他分流、推迟、存档和中文全文搜索已合入 `main`。含 QQ 推迟修复的本地提交 `01e901e` 已通过 macOS 真机验收，并作为 M4 的开发基线。M4 先做 iPhone 自用版，使用免费 Personal Team 签名，再通过 iCloud Drive 加密文件同步邮箱账号配置。详见 [M3 验收报告](docs/m3-report.md) 和 [M3 / M4 规划](architecture_and_spec.md#24-分阶段工程验收清单)。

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
