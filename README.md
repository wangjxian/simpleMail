# SimpleMail

一个个人自用的原生 macOS 邮件客户端：Rust 写核心，SwiftUI 写界面，两者通过 [UniFFI](https://github.com/mozilla/uniffi-rs) 连接。不依赖任何中转服务器，邮箱直连服务商；Gmail 走 OAuth2 + Gmail REST API。

> [M3 macOS 真机验收](docs/m3-report.md)以包含 QQ 推迟修复的 `01e901e` 为基线。详见[分阶段验收清单](architecture_and_spec.md#24-分阶段工程验收清单)。M4 新增 iPhone 客户端和 Mac、iPhone 的加密账号备份。免费 Personal Team 签名和 iCloud Drive 双向备份恢复已在实体 iPhone 上验证，云端恢复验收使用合成账号。真实邮箱的 iPhone 收发仍待复验。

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
- **新邮件通知**：Mac 和 iPhone 可在「设置 → 通知」启用本机提醒。另可配置 [iPhone APNs 远程通知](push/README.md)，需自建转发服务并由 Mac 或独立监测程序收信。首次同步不推送历史邮件，重启不重复推送。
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
│       ├── simplemail-notify/       # 通知过滤、去重与 APNs 事件转发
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

### 默认邮件、分享与小组件

两端注册 `mailto:`。在主窗口选择发件邮箱后才新建草稿，沿用原来的草稿同步规则，发送仍须在写信界面确认。支持收件人、to、cc、bcc、subject 和纯文本 body。未知字段、重复字段、换行注入及超过 64 KiB 的链接会被拒绝。iPhone 已有弹窗时先完成当前操作。没有账号时可先添加，链接只在本次运行中保留。[Mac 默认阅读器](https://support.apple.com/guide/mail/change-general-settings-cpmlprefgen/mac)由用户在邮件设置中选择。[iOS 默认邮件](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.developer.mail-client)还要求 Apple 批准受管权限和用户主动选择。

标准工程默认不嵌入扩展。GitHub 的 macOS 分发构建会单独生成包含两个扩展的工程。具备相应配置时，在仓库根目录运行以下命令生成独立工程。两个参数可以单独使用。原工程、版本或权限变动后重新生成。

```sh
python3 -B apple/prepare-integrations.py --extensions --mail-client
```

- 打开 `apple/SimpleMail/SimpleMailIntegrations.xcodeproj`，使用原 scheme 和 CloudKit、APNs 开关。`--mail-client` 只给 iOS 主程序增加受管权限。`--extensions` 在两端嵌入 Share 和 Unread 两个扩展，Bundle ID 在各自主程序 ID 后加 `.Share`、`.Unread`。主程序需要两个[已授权的 App Group](https://developer.apple.com/documentation/xcode/accessing-app-group-containers)，各扩展只用对应的 `group.dev.wangjx.SimpleMail.share` 或 `group.dev.wangjx.SimpleMail.unread`。为各目标单独匹配签名和描述文件。生成脚本不会申请权限或修改系统设置。
- 系统分享中选择 SimpleMail，保存后手动打开主程序，选择发件邮箱或取消。待导入内容保留在本机共享容器中直至处理。最多 8 个附件，合计 8 MiB，支持 JPEG、PNG、GIF、HEIC/HEIF、PDF、UTF-8 TXT 和 CSV，正文限 64 KiB。失败可重试。小组件只读取当前账号或统一收件箱的未读数，轻点打开写信，刷新时间由 [WidgetKit](https://developer.apple.com/documentation/widgetkit/keeping-a-widget-up-to-date) 决定。
- 准备好双端绑定后可执行 `bash apple/test-integrations.sh`，使用临时数据库、合成附件及本地替身验证导入、重启和未读数。标准 `release.py` 默认只接受原工程产物，macOS 公证可显式选择 `--extensions`。扩展版的签名、系统入口和真机行为需要单独验收。

### 可选的 iCloud 账号配置同步

默认构建和 Personal Team 继续使用本机邮箱及加密备份。支持 CloudKit 的构建可在 Mac 的「设置 → 邮箱管理 → iCloud 同步」和 iPhone 的「设置 → iCloud 同步」分别打开开关。同一 iCloud 账号下，启动、回到前台、网络恢复、账号变化及「立即同步 / 重试」都会触发合并。关闭后保留原数据，重新开启会比较停用期间的本机变化。首次开启需要联网确认身份。退出或切换 iCloud 后停止同步，原资料库只允许原 iCloud 账号重新开启。

- 以规范化邮箱地址去重。首次合并取并集，同地址采用已有云端名称和颜色。只同步地址、服务商、登录方式、自定义 IMAP/SMTP 参数、显示名、发件人名和颜色。签名正文、Google 客户端 ID、凭据、邮件、附件、代理、通知、翻译及暂停状态均不进入配置。连接不同时可对照本机和云端的服务商、登录方式、端口及加密方式。已有邮箱不会自动改用云端服务器。自定义主机只填 DNS 名或 IP，IPv6 不加方括号，端口单独填写。旧版本中无效的本机服务器设置会单独隔离，其他账号仍可同步。请在邮箱设置中修正后再导出备份。
- 新配置保存在同步页等待本机授权。Google 需选择同一邮箱，自定义服务器请先核对地址。可另行开启 iCloud 钥匙串，逐个共享预置直连邮箱的授权码。在对端选择「用共享授权码添加」，邮箱初始暂停，检查代理后从 Mac 侧栏菜单或 iPhone 邮箱设置恢复同步。共享不会覆盖本机或已有共享凭据。更新前请先移除共享副本。**删除同步配置或停用开关不会清除钥匙串副本**。曾同步过该连接的设备可以从「已删除或变更的连接」撤销旧副本。只有能确认原副本标记的撤销操作才会在联网后自动重试，重试前会核对原 iCloud 账号。钥匙串锁定且无法确认目标时，须解锁后重新确认。旧副本没有标记时请到邮箱服务商处停用旧授权码。停用时暂停处理，重新开启同步和钥匙串后继续。替换后的新副本需单独确认。缺少授权码或钥匙串不可用时改用本机授权。
- 配置按每个地址的删除代次、修订号、设备 UUID 依次比较。远端删除只移除同步关系，保留本机邮件和凭据，需主动「重新共享配置」才能再次发布。没有后台推送，离线变更在网络恢复或重启后重试。单份配置最多 800,000 字节、2,048 条（含删除标记），超限或云端数据异常时停止写入。
- 双端都需以付费团队签名，使用同一应用标识前缀、同一环境及容器 `iCloud.dev.wangjx.SimpleMail`，并具备 `<前缀>.dev.wangjx.SimpleMail.shared` 访问组。默认本机组仍列在首位。Xcode 传 `SIMPLEMAIL_CLOUD=YES`，若前缀不同于团队 ID 则另传 `SM_APP_PREFIX`。Debug 默认 Development，Release 默认 Production。手动使用 `apple/release.py` 时设置 `SIMPLEMAIL_CLOUD=YES`、`IOS_APP_ID_PREFIX`，Mac 另需 `MAC_CLOUD_PROFILE`，开发签名模式选 Development。原 CI 保持本机模式。签名前需另行配置描述文件及 CloudKit schema，生产环境需部署 `MailAccounts` 的加密 Bytes 字段 `configuration`。
- [私有数据库](https://developer.apple.com/documentation/cloudkit/ckcontainer/privateclouddatabase)使用每用户独立的自定义区和一条[加密记录](https://developer.apple.com/documentation/cloudkit/encrypting-user-data)，按[变更标记条件写入](https://developer.apple.com/documentation/cloudkit/ckmodifyrecordsoperation/recordsavepolicy/ifserverrecordunchanged)，冲突后重新读取合并。授权码另用[同步钥匙串](https://developer.apple.com/documentation/security/ksecattrsynchronizable)。重新生成双端 UniFFI 绑定后，可用 `bash apple/test-account-sync.sh` 运行隔离探针。

### 加密备份邮箱账号

在 Mac 的「设置 → 邮箱管理」或 iPhone 的「邮箱和文件夹 → 邮箱设置」打开「账号备份」。显示恢复密钥并单独保存，然后在系统选择器中选 iCloud Drive 或其他目录。每次导出会创建一个新的 `.smvault` 文件。文件出现在另一台设备后，可从同一入口或首次启动页选择加密文件，再输入原设备上的恢复密钥。

备份包含邮箱设置、IMAP/SMTP 授权码或 Gmail 刷新令牌及其绑定的客户端 ID。已存在的邮箱会跳过，恢复结果会列出新增和保留的数量。成功恢复的账号会开始同步。服务商要求重新授权时，可在「邮箱设置」处理。邮件、草稿、附件、代理、通知和翻译等设备配置保存在原设备。

备份格式 v1 最大为 4 MiB。文件头为 8 字节标识 `SMVAULT\0`、1 字节版本号、16 字节随机盐、12 字节随机 nonce，随后是密文和 16 字节认证标签。CryptoKit 使用 HKDF-SHA256 从 App 生成的 256 位随机恢复密钥派生 AES-256-GCM 密钥，文件头也参与认证。该格式接受 App 生成的高熵恢复密钥。请选择系统文件选择器中实际可用的文件，iCloud Drive 负责文件传输。

## Codex 通过本地 CLI 操作邮件

使用包含「Agent 接入」设置的 macOS 版 SimpleMail。先按上文构建并运行 App，再从仓库根目录安装 CLI 和 Codex Skill。下面的命令适用于首次安装，确保 `~/.local/bin` 在 PATH 中。

```sh
cargo install --locked --path rust/crates/simplemail-cli --root "$HOME/.local"
mkdir -p "${CODEX_HOME:-$HOME/.codex}/skills/simplemail"
cp -n skills/simplemail/SKILL.md "${CODEX_HOME:-$HOME/.codex}/skills/simplemail/"
```

在「设置 → Agent 接入」开启本机 CLI，勾选邮箱，按需开放附件、写草稿、整理邮件或移到废纸篓。关闭接口或退出 App 会清空授权。App 可留在菜单栏。新建 Codex 会话，用 `$simplemail 总结工作邮箱最近的未读邮件` 调用。

**授权范围是当前 macOS 用户。** App 和 CLI 通过沙盒容器中的 Unix Socket 通信，检查双方的用户 ID。同一用户下的其他本地进程也能使用已开放的权限。读取包括已有草稿和发件箱。草稿可能同步到服务器。CLI 不接触钥匙串，不启动第二套同步引擎。

```sh
simplemail accounts
# 将下方的 ID 替换成 accounts 返回的邮箱 id
account='ID'
simplemail list --account "$account" --unread --limit 10
simplemail search '会议' --account "$account"
simplemail read 123 --account "$account"
printf '%s' '收到，谢谢。' | simplemail reply 123 --account "$account" --body-file -
simplemail draft send 456 --account "$account"
simplemail --help
```

输出为 JSON。read 不标记已读，正文最多 64,000 字符，附件下载上限 25 MiB。reply 只创建草稿，draft send 打开撰写窗口，返回 `awaiting_user` 后仍需手动发送。整理操作返回 `applied_locally` 表示本地已更新，服务端同步可能尚未完成。写入超时先回查，创建草稿不会自动去重。

隔离联调可在完成 Debug 构建后运行 `cargo build --manifest-path rust/Cargo.toml -p simplemail-cli` 和 `python3 apple/tests/agent-smoke.py apple/DerivedData/Build/Products/Debug`（按实际构建路径调整）。测试使用临时签名的独立沙盒、暂停同步的合成邮箱与真实 CLI。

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

两端共用 [Version.xcconfig](apple/SimpleMail/App/Version.xcconfig)。在这里维护三段营销版本，每轮新包执行一次 `python3 apple/release.py next-build` 递增构建号，同轮 Mac 和 iOS 使用同一份文件。本地候选为 `0.1.2 (3)`，构建号尚未核对后台。首次交付前核对已发布的最高构建号，确保新值更大。脚本不查询后台，也不允许 Xcode 导出时自动改号。参考 Apple 的[版本号](https://developer.apple.com/documentation/bundleresources/information-property-list/cfbundleshortversionstring)和[构建号](https://developer.apple.com/documentation/bundleresources/information-property-list/cfbundleversion)要求。

### 手动签名与交付

保留上面的 Xcode Personal Team 和无签名编译路径。使用付费团队时先准备本机证书、私钥及现有描述文件，按目标重建 Rust 绑定。通过受保护的进程环境指定本次 `APPLE_TEAM_ID`，无需改工程。运行 `python3 apple/release.py 模式 --output 新目录`，脚本不自动更新描述文件。离线自测用 `python3 -B apple/test-release.py`。

| 模式 | 前置配置与结果 |
| --- | --- |
| `mac-build` | Apple Development，生成未公证的通用 DMG、ZIP 和 SHA256SUMS.txt，仅供开发验证 |
| `ios-development` | Apple Development 和 `IOS_DEVELOPMENT_PROFILE`，生成真机开发签名的 App |
| `mac-notarize` | Developer ID Application 和本机已配置的 `APPLE_NOTARY_PROFILE` 名称。**会提交 Apple 公证**。校验 Hardened Runtime、安全时间戳及沙箱权限，装订 App 后重打 ZIP，另签名并公证 DMG。两次均需 Accepted、装订验证与 Gatekeeper 通过才输出包和校验和。[Apple 公证流程](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow) |
| `ios-export` | Apple Distribution、匹配显式 App ID 的 [App Store Connect 描述文件](https://developer.apple.com/help/account/provisioning-profiles/create-an-app-store-provisioning-profile)名称或 UUID `IOS_DISTRIBUTION_PROFILE`。生成本地 xcarchive 和 IPA，复核签名与版本，不上传 |
| `testflight` | 同上，另需已存在的应用记录、具备上传权限的团队 API 密钥、`ASC_KEY_ID`、`ASC_ISSUER_ID` 及指向仓库外受保护目录的 `API_PRIVATE_KEYS_DIR`（内含 `AuthKey_<ID>.p8`）。**会用 Xcode 27.2 的 altool 上传已验证的 IPA 并等待处理**。上传命令明确传入预检的密钥文件路径。失败时先核对[后台构建状态](https://developer.apple.com/help/app-store-connect/manage-builds/upload-builds)，测试员分配和审核另行确认 |

两个 iOS 签名模式和 TestFlight 都须单独指定已核对的 `IOS_APP_ID_PREFIX`，不从 Team ID 推算。不要将签名材料、导出包或凭据写入仓库。

iOS 请重新执行 `cargo xtask build-apple --ios`。iOS 使用系统 SQLite，其他平台维持原先的内置 SQLite。内置 SQLite 用 `statfs` 判断文件系统和锁策略，无法据此声明磁盘空间用途。[隐私清单](apple/SimpleMail/App/PrivacyInfo.xcprivacy)按 [Apple 用途分类](https://developer.apple.com/documentation/bundleresources/app-privacy-configuration/nsprivacyaccessedapitypes/nsprivacyaccessedapitype)列出容器内缓存时间与文件元数据（C617.1）、用户选取文件的大小检查（3B52.1）及应用私有偏好（CA92.1）。归档与解包后的 IPA 均要匹配该清单。实际数据收集披露需在交付前单独确认。

### GitHub macOS 打包

在 [Actions](https://github.com/wangjxian/simpleMail/actions/workflows/release-macos.yml) 选择 **Build and Package macOS App → Run workflow → main**。手动运行只生成公证后的 DMG、ZIP 和 SHA256SUMS.txt，保留 30 天，不创建标签或 Release。公开仓库的 Actions 产物可由有读取权限的登录用户下载。不要重跑旧标签上的历史工作流，旧逻辑可能覆盖历史资产。

正式发布时，在已验证的提交上推送与 [Version.xcconfig](apple/SimpleMail/App/Version.xcconfig) 一致的新标签 `vX.Y.Z`。分支推送、手动运行、移动或删除标签均不会走新流程的发布步骤。构建前和发布前检查标签和同名 Release，包括不带 v 的别名。发布任务仅下载本次构建的指定产物，验证摘要、版本、提交和标签，拒绝覆盖已有 Release。若创建 Release 后上传失败，先检查远端草稿和已有资产。

两条路径都使用 Developer ID Application、Production CloudKit、分享扩展和未读小组件。执行 Rust 检查、发布测试和通用构建，再签名、逐架构验权、提交 Apple 公证，分别为 App 和 DMG 装订并检查 Gatekeeper。任何一步失败都不会发布，也不回退到开发签名。公证所用 App Store Connect 团队密钥至少需要 Developer 角色，团队密钥按角色授权，保存在专用环境。

在仓库设置创建 `macos-distribution` 环境，限制为 `main` 分支和版本标签。仅在该环境配置以下 Actions Secrets，不要把签名文件或私钥加入 Git。

| 名称 | 内容 |
| --- | --- |
| `APPLE_DEVELOPER_ID_P12_BASE64`、`APPLE_DEVELOPER_ID_PASSWORD` | 仅含对应签名身份的加密 P12 的 Base64 及其导出密码 |
| `APPLE_DISTRIBUTION_TEAM_ID` | 团队 ID，本项目三个 App ID 的前缀与团队 ID 相同 |
| `MAC_CLOUD_PROFILE_BASE64`、`MAC_SHARE_PROFILE_BASE64`、`MAC_UNREAD_PROFILE_BASE64` | 主程序、Share、Unread 各自的 Developer ID 描述文件的 Base64 |
| `ASC_PRIVATE_KEY_BASE64`、`ASC_KEY_ID`、`ASC_ISSUER_ID` | App Store Connect 团队 API 私钥文件的 Base64、Key ID 和 Issuer ID |

工作流使用 GitHub 托管的临时 Mac。签名时才加载私钥，公证身份保存在本次运行专用的临时钥匙串里，上传构建产物前清理签名材料。对能修改 main、创建发布标签或变更环境策略的人员严格限权。其他仓库和 fork 必须自行配置签名身份。

在本地构建同款公证包时，先运行 `cargo xtask build-apple`。除公证凭据和团队 ID 外，设置 `SIMPLEMAIL_CLOUD=YES`、`IOS_APP_ID_PREFIX` 和三个已安装描述文件的名称或 UUID（`MAC_CLOUD_PROFILE`、`MAC_SHARE_PROFILE`、`MAC_UNREAD_PROFILE`）。执行 `python3 -B apple/release.py mac-notarize --extensions --output 新目录` 会生成独立的 SimpleMailDistribution.xcodeproj 并上传至 Apple 公证，不会创建 GitHub Release。

### 切换与回退

Mac 保持 `dev.wangjx.SimpleMail`，iOS 保持 `dev.wangjx.SimpleMail.ios`。本机钥匙串服务名取 Bundle ID，默认构建未指定共享组。iOS 更换[应用标识前缀](https://developer.apple.com/library/archive/technotes/tn2311/)可能失去原默认组访问权。标准 Mac 构建保留沙箱、网络客户端和用户所选文件读写权限，不使用 App Group。换团队或证书类型后，签名指定要求可能变化，钥匙串授权和[原沙箱容器访问](https://developer.apple.com/documentation/security/accessing-files-from-the-macos-app-sandbox)需复验。切换前保留原签名包及可恢复备份，在隔离设备上对照签名、访问组、容器和升级结果。遇到不一致即停止覆盖，撤销本次环境配置，恢复原团队和构建路径，不删除容器或钥匙串条目。

## 文档

- [architecture_and_spec.md](architecture_and_spec.md)：完整技术方案、UI 交互规范、数据表与分阶段验收标准
- [docs/m1-report.md](docs/m1-report.md)、[docs/m2-report.md](docs/m2-report.md)、[docs/m2.5-report.md](docs/m2.5-report.md)：各里程碑验收报告
- [docs/m2-macos-real-device-verification.md](docs/m2-macos-real-device-verification.md)：真机签名与沙箱验证记录
- [docs/spikes/](docs/spikes/)：钥匙串签名、SMTP 代理 + STARTTLS、Apple 翻译、Gmail refresh token 四项技术验证
