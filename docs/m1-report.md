# SimpleMail M1 验收报告

M1 实现位于 `m1-skeleton`。Google Cloud 创建 **iOS 类型**客户端时使用 Bundle ID **`dev.wangjx.SimpleMail`**。工程中的配置定义在 [Build.xcconfig](../apple/SimpleMail/App/Build.xcconfig)。生成产物位于 `apple/Packages/SimpleMailCore`。

## 1. 本地构建与测试

本机 macOS 27.2.1、Xcode 27.2（27B52）、Rust 1.94.0。下列命令从仓库根目录运行。

| 命令 | 结果 |
| --- | --- |
| `cargo xtask build-apple` | 构建 UniFFI Swift 绑定及 macOS XCFramework，归档同时包含 arm64、x86_64。 |
| 下方 `xcodebuild` 命令，分别使用 `Debug` 和 `Release` | Swift 6 严格并发构建及 Apple Development 签名均通过。实开窗口确认 SwiftUI 经 async UniFFI 读取 10 个预置服务商，菜单同时有「其他 IMAP」。两个架构的部署目标均为 macOS 26.0。 |
| `cargo fmt --manifest-path rust/Cargo.toml --all --check` | 通过。 |
| `cargo clippy --manifest-path rust/Cargo.toml --locked --workspace --all-targets -- -D warnings` | 通过。 |
| `cargo test --manifest-path rust/Cargo.toml --locked --workspace` | 5 项通过，包括直连、SOCKS5 远端 DNS、HTTP CONNECT Basic Auth、网易 ID 时序、预置表。1 项容器测试另跑。 |
| `./rust/test-greenmail.sh` | Docker 29.8.2 / GreenMail 2.1.17 通过。验证带证书校验的 IMAP 与 SMTP STARTTLS、SMTP 登录、文件夹、51 封中取最近 50 封、自发自收两次且每个 Message-ID 在 Sent 中各有 1 份。 |
| [iCloud STARTTLS 探针](spikes/02-smtp-proxy-starttls.md) | 直连和两类代理均通过真实 iCloud SMTP STARTTLS。 |

签名构建命令中的 `TEAM_ID` 使用本机证书所属团队，可以通过在 Xcode 选择自己的 Personal Team 完成相同配置。

```sh
xcodebuild -project apple/SimpleMail/SimpleMail.xcodeproj -scheme SimpleMail \
  -configuration Debug -destination 'generic/platform=macOS' \
  -derivedDataPath apple/DerivedData ARCHS='arm64 x86_64' ONLY_ACTIVE_ARCH=NO \
  DEVELOPMENT_TEAM="$TEAM_ID" build
codesign --verify --strict apple/DerivedData/Build/Products/Debug/SimpleMail.app
```

修复过程中的失败输出节选如下。

```text
dlopen(...libserde_derive...dylib): ... (mis-aligned LINKEDIT string pool, ...)
lipo: -verify_arch requires exactly one input file
ld: warning: object file (...libSimpleMailCoreFFI.a...) was built for newer 'macOS' version (27.2) than being linked (26.0)
error: expression pattern of type 'CFString' cannot match values of type 'String'
Error: "SMTP authentication rejected (535); check SMTP access and your app password"
```

构建脚本将部署目标约束在 Xcode App 和 ring 的目标 C 编译参数上，宿主 proc-macro 使用 Rust 工具链默认值。归档改用 `lipo -archs` 核对。Swift 系统代理以实际的 String 值匹配 CFNetwork 常量。GreenMail 用户改用完整邮箱登录后，认证测试通过。

## 2. 真实账户验证

2026-12-08 使用本机 `.env.local` 的真实账户配置依次执行三条命令，每个账户各自发一封给自己。

| 账户 | 路由 | 文件夹 | INBOX 邮件头 | 发信与已发送 |
| --- | --- | ---: | ---: | --- |
| QQ | 直连 | 7 | 15 | SMTP 已接受。只读回查确认收件箱和已发送各有 1 份本轮测试信。自动冒烟在补存步骤报错，退出码 1。 |
| 网易 163 | 直连 | 9 | 50 | 通过。真实账户使用网易 `ID` 登录路径，按 Message-ID 核对到 1 份已发送副本。退出码 0。 |
| iCloud | SOCKS5 | 8 | 50 | 通过。经 SMTP 587 STARTTLS 完成认证和发信，按 Message-ID 核对到 1 份已发送副本。退出码 0。 |

QQ 只读回查按本轮时间、自发自收地址、测试主题和正文匹配。收件箱和已发送中的测试信共享同一个服务器返回的 Message-ID，与 SMTP 提交的 Message-ID 不同。QQ 的 `UID SEARCH HEADER Message-ID` 按提交的 ID 和服务端返回的 ID 都查到 0，后者带或不带尖括号结果一致。当前客户端因此误走 APPEND 并报错；该错误发生在发送 APPEND 邮件内容之前。本轮未重复发信。

```text
Error: "SMTP accepted <本机 Message-ID>, but Sent verification failed: could not append mail to mailbox"
```

真实账户冒烟使用以下命令。首次配置时，把 [示例配置](../.env.example) 复制到 Git 忽略的 `.env.local`，设为 `0600`，再填入本机专用密码。

```sh
cd rust
cargo run --locked -p simplemail-proto --example smoke -- --account qq
cargo run --locked -p simplemail-proto --example smoke -- --account 163
cargo run --locked -p simplemail-proto --example smoke -- --account icloud
```

Gmail REST 仍待真实账户验证。按 [Google Cloud 配置和授权步骤](spikes/04-gmail-refresh-token.md) 完成 macOS 系统会话授权，在 SOCKS5 路由下测试连接、列出标签、拉取最近 50 封邮件头并自发一封，核对已发送中的 1 份回执。

## 3. 技术验证与后续选型

| 项目 | 结论 |
| --- | --- |
| 钥匙串 | 本机 Apple Development 签名从 Debug 重编到 Release，读回同一测试条目且未弹框。见 [钥匙串验证](spikes/01-keychain-signing.md)。 |
| SMTP 代理 | SOCKS5 和 HTTP CONNECT 均完成真实 iCloud STARTTLS，继续用 lettre。见 [SMTP 验证](spikes/02-smtp-proxy-starttls.md)。 |
| Apple 翻译 | 双参数初始化方法从 macOS 26.0 可用。见 [本机 SDK 声明](spikes/03-apple-translation.md)。 |
| Gmail refresh token | 调试界面记录授权时间和最近一次成功刷新时间。真实授权后间隔超过 168 小时复验。见 [Gmail 验证步骤](spikes/04-gmail-refresh-token.md)。 |

## 4. 偏差记录与未决项

- Rust 使用 `base64` 做标准编码、`futures-util` 消费 async-imap 的流并限制 Gmail 并发、`webpki-roots` 提供 TLS 根证书。这三项只提供基础设施，邮件协议仍使用方案点名的库。XCFramework 和 Swift 绑定由命令生成，Git 跟踪 Package 定义、生成器和锁文件。
- 系统代理通过 CFNetwork 针对目标主机解析路由，显式 PAC 或自动代理发现均报错。当前测试覆盖自建代理协议和真实 SMTP 隧道，系统 PAC 分支未切换本机网络配置做实机复现。

- M1 调试窗口处理一个活动账户。连接上限由按地址共享的信号量控制，QQ 和腾讯企业邮为 2，其余为 3。工作连接按操作创建，Sent 自动保存探测结果在应用进程内复用。完整的 IDLE、增量同步与离线状态保留到后续里程碑。
- 首次 IMAP 发信后最多观察约 5 秒再决定是否 APPEND。QQ 实测中服务端返回的 Message-ID 与提交时不同，且服务端按这两个 ID 搜索均无命中，当前自动防重需修正。SMTP 结果不明或 Sent 回读失败时，界面返回提交的 Message-ID 供核对。
- Gmail M1 日常请求读取每个标签最近 50 封元数据，用最多 8 个并发的单条 `messages.get`。2.2.2 的 200 封批量初始化、historyId 回退及相关测试随增量同步实现。
- 断线时的退避、移动、UIDPLUS、IDLE 等覆盖等待对应业务功能。GreenMail 此次覆盖 M1 的协议和发送路径。
- Google 授权浏览器使用系统网络路径。其余 token 和 Gmail API 请求使用本窗口选择的代理。真实 Google 回调、Gmail REST 冒烟和第 7 天刷新仍需实际验证。
