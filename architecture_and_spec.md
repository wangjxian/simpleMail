# SimpleMail 完整技术方案与 UI 交互细化规范（施工蓝图）

> **修订说明（2026-12-08，评审后）**：macOS 先行，iPhone 与跨设备同步推后；同步范围收窄为「仅邮箱账号配置」；Gmail 保持 REST API；新邮件通知（macOS 系统通知 + 自建 Bark 推到 iPhone）进入 MVP；补齐基础数据表，以及推迟/存档、离线队列、译文回填、代理层的实现细节；验收标准改为可测量指标。
>
> **2026-12-10** 更新 M3 收尾和 M4 规划。含 QQ 推迟修复的本地提交 `01e901e` 已通过 M3 真机验收，作为 M4 开发基线。M4 采用免费 Personal Team 真机安装和 iCloud Drive 加密文件同步。

> **最终锁定边界**
> - **使用定位**：个人自用（零商业中转服务器、无 Google CASA 审核包袱）
> - **平台与技术栈**：**macOS 先行（macOS 26+）**，M4 增加 iPhone 自用版（Rust Core `Tokio` + 原生 SwiftUI `Swift 6` via Mozilla `UniFFI`）
> - **邮箱接入**：**「直连」**（10 个预置服务商 + 其他 IMAP，按账户选代理）+ **「OAuth2 授权」**（**仅 Google**：Gmail / Google Workspace，在应用设置中配置 OAuth 客户端，**走 Gmail REST API**）
> - **翻译设计**：引擎与参数统一收口在「设置 → 翻译」（默认 Apple 端侧离线免费 + BYOK DeepL / OpenAI 兼容 LLM / Ollama）；列表不预译、阅读区不双语对照、写信不做复杂翻译，**仅在邮件详情内保留一个「🌐 翻译 / 查看原文」按需按钮**
> - **写信设计**：标准常规富文本写信（macOS 默认内嵌第三栏并支持弹出独立窗口；iPhone 的 Sheet + 最小化草稿条随 M4 一起做）
> - **签名**：macOS 与 M4 iPhone 自用版均采用免费 Personal Team 开发证书签名
> - **通知**：macOS 系统通知 + 自建 Bark 推送到 iPhone（MVP 阶段 iPhone 不需要安装 SimpleMail）
> - **M4 同步**只同步邮箱账号配置。Mac 和 iPhone 各自授权访问同一个 iCloud Drive 目录，应用在其中读写加密文件 `vault.smvault`（见 2.2.9）。

---

## 第一部分：UI / UX 交互细化规范

### 1.1 窗口与跨端导航架构

| 平台 | 视图结构 | 窗口与多任务能力 |
| :--- | :--- | :--- |
| **macOS（M1–M3）** | `NavigationSplitView` 三栏自适应：<br>- 栏 1（侧边栏）：`190–240 pt`，可折叠<br>- 栏 2（列表）：`260–340 pt`，可拖宽<br>- 栏 3（阅读/写信）：弹性 `≥ 460 pt` | - **内嵌写信 / 独立窗口**：点击「✎ 新邮件」默认在栏 3 打开写信；点右上角 `↗` 弹出为独立 `WindowGroup`，支持同时打开多封草稿<br>- **设置窗口**：原生 `Settings` Scene（`⌘,` 或侧边栏左下角 `⚙️ 设置`）<br>- **菜单栏常驻**：关闭主窗口后退入菜单栏图标，继续收信与发送新邮件通知（Gmail 轮询和 IMAP IDLE 都要求 App 在运行） |
| **iPhone（M4）** | `NavigationSplitView` 在 iPhone 上自动折叠为「邮箱 → 列表 → 详情」三层（不做自定义抽屉，避免与系统返回手势冲突） | - **草稿最小化**：写信 Sheet 下拉收起自动保存草稿，在列表底部形成细条随时点开续写 |

---

### 1.2 第一栏：完整可折叠文件夹树交互

严格对齐参考截图结构，采用线性 SF Symbols 图标、圆角毛玻璃胶囊选中态与右侧纯蓝色数字计数：

![侧边栏结构参考](docs/images/uploaded_media_1796712571345.png)

1. **目录结构**：
   - **`> 收藏夹`**（可折叠，默认收起；支持右键任意目录固定或取消固定，支持拖拽排序）
   - **`v 所有账户`**（可折叠，固定 8 项聚合目录）：`收件箱`、`草稿`、`发件箱`、`存档`、`已发送邮件`、`已推迟`、`已删除邮件`、`垃圾邮件`
     - `存档` 只汇总已启用存档的账户；`已推迟` 汇总本地推迟记录（规则见 2.2.5）
   - **`v <各独立账户>`**（如 `wangjx202304...`、`esllovewjx@iclo...`、QQ、163，折叠状态持久化到本地）：默认展示该账户的常用标准目录（收件箱、草稿、发件箱、存档、已发送邮件、已删除邮件、垃圾邮件）；其余远端目录（如 Gmail `已加星标`/`重要` 及自定义文件夹）收口在账户头右键菜单的「其他文件夹」中，选中时在账户列表底部临时显示当前所选目录
   - **底部固定区**：固定高度 `⚙️ 设置` 按钮（不随上方目录树滚走）
2. **上下文菜单与快捷交互**：
   - **文件夹右键**：`固定到收藏夹`、`全部标为已读`、`立即同步`；垃圾邮件/已删除邮件增加 `清空此文件夹`（二次确认）。
   - **账户头右键**：`其他文件夹`（存在非标准目录时显示，点击切换并展开）、`立即同步该账户`、`新建文件夹`、`编辑账户`、`暂停/恢复同步`。
   - **拖拽整理**：可从第二栏拖拽 1 封或多封邮件到**同一账户**的任意文件夹，完成移动或归档。跨账户拖拽在 MVP 中不支持，悬停在其他账户的文件夹上时显示禁止光标。
   - **异常状态提示**：账户 OAuth 失效（refresh token 被撤销、修改密码等）或代理不可达时，账户名右侧显示极简橙色小圆点，点击直接弹出「重新授权」或「检查代理/测试连接」。

---

### 1.3 第二栏：纯净邮件列表交互

- **顶部栏**：`重点 / 其他` 分段胶囊 + 筛选菜单（`全部` / `未读` / `星标` / `带附件`）。不做列表预译，视觉干净轻量。
- **日期分组与条目内容**：按 `今天`、`昨天`、`本周`、`本月`、`更早` 分组；每行包含圆形彩色字母头像、未读蓝点、发件人、时间（多封会话时附带低调数字角标如 `3`）、原始主题、两行摘要、附件/星标微标。
- **快捷交互**：
  - **macOS 悬停操作**：鼠标移至列表行，右侧平滑浮现 4 个图标按钮（`标为已读/未读`、`星标`、`归档`、`删除`），时间自动淡出。禁用存档的账户不显示 `归档` 按钮。
  - **macOS 批量多选**：支持 `⌘+点击` 与 `⇧+点击` 多选，第三栏自动切换为简洁的「已选择 N 封邮件」批量操作卡片（批量归档 / 删除 / 移动 / 标为已读）。
  - **iPhone 滑动手势（M4）**：短左滑显 `归档` + `删除`（深滑直接归档）；短右滑显 `未读` + `推迟`，伴随轻触感反馈。
- **推迟（Snooze）弹层**：点击推迟呼出 5 个预设选项：`今天晚些时候 (+3h)`、`明天上午 (09:00)`、`本周末 (周六 09:00)`、`下周一 (09:00)`、`自定义时间`。邮件移出收件箱进入「已推迟」，到点自动回到「收件箱」顶部、标为未读并发一条通知（实现见 2.2.5）。
- **全局搜索**：输入防抖 120ms 查本地 SQLite FTS5（jieba 预分词，见 2.2.10），支持过滤胶囊（`含附件`、`仅未读`、`当前账户`）；结果底部提供 `在服务器中继续搜索更早邮件`，触发远端 IMAP `SEARCH` / Gmail `q=`（部分国内服务器不支持中文 `SEARCH`，失败时给出提示）。

---

### 1.4 第三栏（阅读态）：会话、隐私与按需翻译状态机

- **会话流展示（Threading）**：多封往来邮件按时间正序垂直排列；历史已读邮件自动折叠成紧凑单行（发件人 + 首行摘要 + 时间），点击原地展开；最新一封默认完全展开。
- **邮件头交互**：
  - 点击发件人姓名/地址弹出微卡片：`复制邮箱`、`筛选此人所有邮件`、`加入重点白名单`、`阻止此发件人`。
  - 收件人/抄送超过 2 人时折叠为 `等 N 人 ▾`，点击展开完整地址列表。
  - 右上角固定 4 按钮：**`🌐 翻译`** | `回复` | `全部回复` | `转发`（iPhone 版放底部悬浮胶囊栏，M4）。
- **按需翻译 4 态状态机（零多余横幅、非双语对照）**：

```mermaid
stateDiagram-v2
    [*] --> Idle: 打开邮件 (默认纯原文)
    Idle --> Translating: 用户点击「🌐 翻译」
    Translating --> Translated: 翻译成功 (写入本地缓存并原地替换正文与主题)
    Translating --> Idle: 翻译失败 (顶部闪现柔和报错条 + 重试/去设置)
    Translated --> Idle: 用户点击「🌐 查看原文」(内存还原，无网络请求)
    Idle --> Translated: 再次点击「🌐 翻译」(命中本地缓存，无网络请求)
```

  - 翻译成功时，仅在译文主题下方展示一行极浅小字：`已译为简体中文 · Apple 本地翻译`（无操作栏堆砌）；再次点击 **`🌐 查看原文`** 即时还原。
  - 检测到正文已经是目标语言时，按钮置灰并提示「已是简体中文」。
- **隐私与深色模式**：
  - 检测到外链图片或 1×1 追踪器时，正文上方出现极简一行提示条：`🛡️ 已拦截远程图片与追踪像素 [显示图片] [始终信任此发件人]`。
  - 深色模式下对纯白背景邮件自动施加柔和暗色 CSS（保护图片与 Logo 不反色），并在邮件右上角「更多」提供 `以浅色纸张查看`。
- **附件交互**：附件卡片展示文件名、格式和大小。单击或选中后按 `Space` 会按需下载并用原生 **QuickLook** 预览。「另存为」打开保存对话框，默认定位到「下载」。已缓存的附件支持拖拽至桌面或 Finder（iOS 的 `QLPreviewController` 随 M4）。

---

### 1.5 第三栏（写信态）：常规原生富文本编辑交互

完全对齐你的写信参考图，默认内嵌在主窗口第三栏：

![写信界面参考](docs/images/uploaded_media_1796712225039.jpg)

- **顶部工具栏动态切换**：进入写信态时，顶部工具栏无缝切换为 **`➤ 发送`**、`🗑 放弃`、`📎 附加`、`✒️ 签名`、`⋯`。
- **邮件头字段**：
  - `从:` 下拉切换任意已绑定的邮箱（切换账户时自动替换对应签名）；右侧 `↗` 图标一键弹出独立写信窗口。
  - `到:` Token 胶囊输入框，基于本地历史通信录自动补全，粘贴多个邮箱按逗号/分号自动拆分为独立胶囊，格式错误标红提示；右侧快捷按钮点击展开 `抄送` 与 `密件抄送`。
  - `主题:` 单行输入 + 右侧 `重要性`（普通 / 高 / 低）。
- **富文本格式栏**：撤销/重做、字体与字号、字体颜色/荧光高亮、**B** *I* <u>U</u>、项目/编号列表、缩进、对齐、插入超链接。底层基于离线 `WKWebView` `contenteditable` 实现（同一套编辑器代码，M4 直接复用到 iOS），支持 `⌘V` 粘贴截图内联图片与拖拽附件。写信 WebView 使用与阅读区相同的 CSP（回复/转发时会引用原邮件 HTML）。
- **自动草稿**：
  - 停止输入 1.5 秒自动写入本地 `drafts`，右下角显示 `刚刚已保存草稿`，侧边栏「草稿」计数实时更新。
  - **离开写信界面或连续 60 秒无输入**时才同步到远端草稿箱。Gmail 用 `drafts.update` 原地更新；IMAP 没有"更新"操作，每次只能先 `APPEND` 新版本再删除旧版本，所以要控制频率，避免服务器草稿箱频繁变动、触发 QQ/163 限频。
- **Recall 延迟撤回**：
  - 点击 **`➤ 发送`** → 先把邮件构建成 MIME 原文并写入本地 `outbox`（持久化），然后关闭写信面板，底部出现倒计时撤回胶囊：`正在发送邮件 · 10s [ 撤回编辑 ] [ 立即发出 ]`（时长 5–30 秒，在设置中调整）。
  - 撤回：从 `outbox` 删除并原样恢复编辑。
  - 倒计时期间退出 App：下次启动时，已过撤回窗口的邮件直接发出。
  - 远端发送失败：保留在「发件箱」，并弹系统通知提示一键重试。

---

### 1.6 设置中心与「添加邮箱」弹窗完整交互

设置窗口固定 4 个标签页：**`📮 邮箱管理`**、`🌐 翻译设置`、`🔔 通知`、`🎛️ 常规与代理`（M4 做同步时再加 `☁️ 同步` 页）。

#### A. 邮箱管理与「添加邮箱」弹窗（直连 10 个预置服务商 + 其他 IMAP；OAuth2 仅 Google）

![添加邮箱-直连模式](docs/images/uploaded_media_0_1796713016293.jpg)

![添加邮箱-OAuth2模式](docs/images/uploaded_media_1_1796713016293.png)

1. **邮箱管理主页**：列表展示所有已接入邮箱（账户/显示名、连接方式、所选代理、同步状态、操作：`编辑` / `同步` / `移除`），右上角 **`+ 添加邮箱`**。
2. **「添加邮箱」弹窗顶部二选一**：
   - **`直连`**：
     - 服务商网格：10 个预置（`QQ 邮箱`、`网易 163 邮箱`、`网易 126 邮箱`、`Gmail`、`iCloud 邮件`、`腾讯企业邮`、`网易 yeah.net`、`阿里个人邮箱`、`阿里企业邮`、`网易企业邮`）+ `其他 IMAP`。
     - 表单：动态获取授权码引导语 + `邮箱地址` / `授权码(显隐)` / `显示名称` / `发件人名称` / `代理选择`；点「其他 IMAP」展开 IMAP/SMTP 主机、端口、加密方式（`SSL/TLS` 或 `STARTTLS`）。
     - 左下 **`🔌 测试连接`**：分项展示 `IMAP ✓ xx ms`、`SMTP ✓ xx ms` 或精确排错文案。
     - **同一邮箱地址只能接入一次**：直连里的 Gmail 使用应用专用密码，走 IMAP/SMTP；如果这个地址已经通过 OAuth2 接入（或反过来），提示「该邮箱已存在」并跳转到编辑。
   - **`OAuth2 授权`（仅 Google 账号）**：
     - 单张清晰的 **Google 账号** 卡片（Gmail 与 Google Workspace）。
     - `登录并授权` 与 `重新授权` 使用「设置 → 常规与代理」保存的 Google OAuth Client ID，并自动推导回调地址。已有账户继续使用上次授权时绑定的 Client ID 刷新令牌。代理按账户选择。
     - 授权范围：`https://mail.google.com/`。「清空已删除/垃圾邮件」需要永久删除权限，`gmail.modify` 不够。

#### B. 翻译设置 / 通知 / 常规与代理
- **翻译设置**：目标语言下拉、三选一引擎卡片（**Apple 端侧本地离线 [默认]** / **DeepL API** / **OpenAI 兼容 LLM，含本地 Ollama**）、动态参数表单（API Key 存本机钥匙串）、`同时翻译邮件主题` 开关、可选折叠「自定义提示词」、`清空译文缓存` 与 **`测试翻译`** 按钮（选 Apple 引擎时会同时检查语言包，未下载则触发系统下载面板，见 2.2.4）。
- **通知**：
  - **系统通知**：启用开关、按账户勾选、仅推送重点邮件、免打扰时段。
  - **自建 Bark**：启用开关、Bark Server URL、Device Key、推送模式（HTTPS 标准推送或与 Bark App 一致的加密模式）、推送内容（默认只含发件人与主题），以及 **`发送测试推送`**。
- **常规与代理**：
  - 网络代理配置列表：新增/编辑/测试 HTTP 或 SOCKS5 代理（如 `127.0.0.1:7890`）。代理属于本机设置，以后做同步也不同步。
  - Google OAuth Client ID（iOS 类型客户端 ID，自动推导回调地址，供 Google 账户登录/重新授权使用）。
  - 发信 Recall 延迟时间（5–30 秒）。
  - 远程追踪拦截与信任发件人白名单。
  - 外观与本地缓存上限。

#### C. 首次启动引导（Onboarding）
- 全新安装（没有本地账户）时居中展示极简欢迎卡，只有一个入口 **`添加第一个邮箱`** → 直接唤起「添加邮箱」弹窗。
- 「从 iCloud Drive 恢复账号」入口随 M4 的同步功能一起加。

### 1.7 macOS 全套键盘快捷键
| 快捷键 | 功能 | 快捷键 | 功能 |
| :--- | :--- | :--- | :--- |
| `J` / `K` 或 `↓` / `↑` | 下一封 / 上一封邮件 | `T` | 点击当前邮件「翻译 / 查看原文」 |
| `⌘N` / `C` | 新建邮件 | `⌘↵` | 写信态立即触发发送 |
| `R` / `A` / `F` | 回复 / 全部回复 / 转发 | `E` / `⌫` | 归档 / 删除 |
| `U` / `S` / `H` | 标为未读 / 星标 / 推迟 Snooze | `⌘F` / `/` | 聚焦全局搜索 |
| `⌘,` | 打开设置中心 | `Space` | QuickLook 预览选中附件 |

- **单键快捷键**（`J/K/C/R/A/F/E/U/S/H/T`、`/`、`⌫`）只在邮件列表或阅读区有焦点时生效；焦点在搜索框、写信页、地址输入框等可编辑区域时一律失效。用 SwiftUI `onKeyPress` 挂在列表/阅读区的焦点范围内实现，不注册为全局菜单快捷键。
- **`⌘` 组合键**（`⌘N`、`⌘↵`、`⌘F`、`⌘,`）走菜单命令，全局有效。

---

## 第二部分：底层工程与架构细化方案

### 2.1 Cargo Workspace 与 Apple 工程结构

```text
SimpleMail/
├── rust/
│   ├── Cargo.toml                  # Workspace 定义与统一依赖版本
│   ├── xtask/                      # 自动化构建：编译 macOS (arm64 + x86_64) -> XCFramework + Swift 绑定；iOS 切片在 M4 加入
│   └── crates/
│       ├── simplemail-core/        # 领域模型、账户协调器、离线操作队列、Recall/Snooze 调度、重点分流、新邮件检测
│       ├── simplemail-proto/       # MailProvider trait、ProxyTransport、IMAP(含 RFC 2971 ID/IDLE)、SMTP、Gmail REST API、Google OAuth2 PKCE（换取/刷新 token）、10 个服务商 Profile
│       ├── simplemail-mime/        # mail-parser、encoding_rs+chardetng(GB18030)、ammonia 安全净化、追踪器检测、lol_html 语义块切分
│       ├── simplemail-store/       # SQLite WAL、Schema 迁移、jieba-rs 预分词 + FTS5、附件磁盘 LRU
│       ├── simplemail-translate/   # TranslationRouter、按引擎的分段/占位符策略、Apple 回调桥接、DeepL/OpenAI 兼容并发翻译、安全回填、本地缓存
│       ├── simplemail-notify/      # Bark HTTP 推送器（加密推送）+ 过滤规则 + 去重
│       ├── simplemail-ffi/         # UniFFI 导出层（SimpleMailEngine + MailEventListener + AppleLocalTranslator + SystemProxyResolver）
│       ├── simplemail-vault/       # （M4）账号配置加密文件格式与合并逻辑
│       └── simplemail-pushd/       # （M4 之后，可选）Linux 守护进程：24×7 监控 + Bark 推送
└── apple/
    ├── Packages/SimpleMailCore/    # 本地 Swift Package（承载 XCFramework + UniFFI Swift 绑定）
    └── SimpleMail/                 # Xcode 工程，先只建 macOS target（macOS 26+，Swift 6）；iOS target 在 M4 加入
        ├── App/                    # App 入口、MenuBarExtra、Settings Scene、通知点击处理
        ├── State/                  # @Observable AppStore、AccountStore、ComposeStore、SettingsStore
        ├── Platform/               # KeychainStore（本机钥匙串）、AppleTranslationBridge、OAuthSession(ASWebAuthenticationSession)、SystemProxyBridge、NotificationBridge(UNUserNotificationCenter)
        ├── Components/             # MailWebView (阅读沙箱+原位译文切换)、RichComposeWebView (离线富文本编辑器)、QuickLookPreview
        └── Views/macOS/            # 三栏主视图、完整侧边栏树、列表、阅读与内嵌写信、设置窗口
```

### 2.2 核心机制落地细化

#### 1. 乐观 UI + 离线操作队列（`pending_ops`）
- 用户执行「标为已读/未读、星标、归档、移动、删除（移到已删除）、推迟」时，Rust Core 立即更新本地 SQLite，并通过 `MailEventListener` 通知 SwiftUI 刷新界面，同时向 `pending_ops` 追加一条持久化指令。
- **定位方式**：队列记录本地邮件行 id（`messages.id`），执行时再查它当前在服务器上的位置（IMAP：文件夹 + `UIDVALIDITY` + UID；Gmail：message id）。IMAP 移动后 UID 会变：优先用 `MOVE` + `UIDPLUS` 返回的 `COPYUID` 更新新 UID；服务器不支持 `UIDPLUS` 时，把这封邮件标记为"待重新定位"，下一轮同步按 Message-ID 找回。
- **执行顺序**：同一封邮件的操作严格按入队顺序串行执行，前一条没有成功，后面的就不执行；不同邮件之间可以并发（受连接数上限约束）。入队时合并同一封邮件上尚未执行的相反操作（如已读→未读直接抵消）。
- **失败处理**：
  - 网络错误按指数退避重试；断网时保留队列，网络恢复后自动补发。
  - 永久错误（如邮件已被其他客户端删除）：丢弃失败的这条 → 从服务器重新拉这封邮件的标志和位置 → 在这个状态上重放它剩下的排队操作 → 弹柔和 Toast 提示。
- 「清空此文件夹」不进队列：二次确认后直接执行并显示进度，服务器完成后再删除本地数据。

#### 2. 增量同步与连接池保护
- **Gmail（REST API v1）**：
  - **标签即文件夹**：`INBOX` / `SENT` / `DRAFT` / `SPAM` / `TRASH` / `STARRED` / `IMPORTANT` 和用户标签都映射为 `folders`。同一封邮件带多个标签时只存一行 `messages`，通过 `message_folders` 关联，统一视图按邮件去重计数。`UNREAD` / `STARRED` 同时反映到 `is_read` / `is_starred` 列。
  - **「存档」视图**：Gmail 没有存档标签，用 `q=` 查询「不在收件箱、已发送、草稿、垃圾邮件、已删除中」的邮件。
  - **首次同步**：每个标签拉最近 200 封元数据（`messages.list` + batch `messages.get format=metadata`），并记录 `historyId`。
  - **增量同步**：调用 `users.history.list`；`historyId` 失效（404）时回退为窗口重新同步。
  - **轮询**：Gmail 没有 IDLE。App 运行（含菜单栏常驻）期间每 60 秒轮询一次 `history.list`（间隔可调），这也是 Gmail 新邮件通知的来源。
  - **操作映射**：
    - 已读 / 星标：增删 `UNREAD` / `STARRED` 标签；
    - 归档：去掉 `INBOX`；
    - 删除：`messages.trash`；
    - 发信：`messages.send`（Gmail 自动存入已发送，不需要再存）；
    - 草稿：`drafts.create` / `drafts.update`；
    - 会话：直接用 `threadId`；
    - 远端搜索：`q=`。
- **IMAP**：
  - 网易系（163 / 126 / yeah.net / 网易企业邮）登录后、`SELECT` 任何文件夹前，发送 RFC 2971 `ID ("name" "SimpleMail" "version" "1.0" "vendor" "SimpleMail")`，规避 `NO SELECT Unsafe Login`。
  - 支持 `CONDSTORE`（`HIGHESTMODSEQ`）时走增量 Flags 同步；否则比较 `UIDVALIDITY` 与 `UIDNEXT` 拉新 UID，并校验最近 200 封的标志。
  - 每个账户的 `INBOX` 维护一条 `IMAP IDLE` 长连接：**每 9 分钟**发送 `DONE` 后重新进入 IDLE，并开启 TCP keepalive，防止 NAT 和代理的空闲超时把连接断掉。
  - **连接数上限**：QQ 邮箱与腾讯企业邮每账户最多 2 条（1 条 IDLE + 1 条工作连接，其余任务排队），其他默认 3 条。
- **「已发送」防重**：不在 `ProviderProfile` 里写死服务器会不会自动保存。每个账户第一次发信后，等几秒在「已发送」文件夹里执行 `UID SEARCH HEADER Message-ID <id>`：
  - 找到了：服务器会自动保存，记 `accounts.sent_autosave = 1`；
  - 没找到：`APPEND` 一份，并记 `0`。
  - 之后都按记录的结果处理。Gmail 不需要探测。

#### 3. 按账户网络代理透传（`ProxyTransport`）
- **连接与加密分层**：协议层统一用 `connect_stream(host, port, proxy_config)` 得到一条明文连接，加密在上一层按账户配置处理：
  - `TlsMode::Implicit`（993 / 465）：连上后立即做 `tokio_rustls` 握手；
  - `TlsMode::StartTls`（如 iCloud SMTP 587）：先明文完成协议问候，发送 `STARTTLS` 后再升级为 TLS。
- **代理类型**：
  - `Direct`：`TcpStream`
  - `Socks5`：`tokio_socks`。**目标地址传域名，由代理解析**（相当于 socks5h），避免本地 DNS 污染导致 Gmail 解析失败
  - `HttpConnect`：建立 HTTP `CONNECT` 隧道（支持 Basic Auth）
  - `System`：通过 UniFFI 回调 Swift 的 `CFNetworkCopySystemProxySettings()` 读取系统代理，再复用上面的隧道建连；系统配置的是 PAC 自动代理时，测试连接提示「不支持 PAC，请改用显式代理」
- **SMTP 库待 M1 验证**：`async-imap` 可以直接接受自建的连接流；`lettre` 能否接入自建流（走代理 + STARTTLS）目前没有确认。M1 先做验证，不行就换一个接受任意 `AsyncRead + AsyncWrite` 连接的 SMTP 库。
- **HTTP 客户端**：Gmail REST API、OAuth token 换取、DeepL、LLM、Bark 共用同一份 `ProxyConfig` 生成 `reqwest::Client`（SOCKS5 用 `socks5h://`），实现 **Gmail 走 Clash 代理、QQ/163/Bark 走直连** 的分流。
- **代理是本机设置**：代理配置和每个账户选的代理都不同步（Mac 上的 `127.0.0.1:7890` 在 iPhone 上并不存在）。

#### 4. HTML 安全沙箱与按需翻译
- **MIME & 清洗 (`simplemail-mime`)**：
  - `mail-parser` 解析，`encoding_rs` / `chardetng` 对老旧国内邮件自动做 `GB18030` 乱码修复；
  - `ammonia` 白名单清除危险标签与脚本；
  - 内联图片改写为自定义协议 `sm-cid://<content_id>`，由 `WKURLSchemeHandler` 直接从本地缓存返回，杜绝本地文件泄露；
  - `text/plain` 邮件先转成按段落分块的 HTML。
- **CSP 硬拦截追踪像素**：默认策略 `default-src 'none'; img-src sm-cid: data:; style-src 'unsafe-inline';`，直接在 WebKit 底层阻断外链追踪请求；用户点击「显示图片」后切换为允许 `https:` 重载。写信 WebView 使用同样的策略。
- **按需翻译流程**：
  1. **分块**：预处理时用 `lol_html` 给可见文本块标记 `data-sm-blk="N"`；块内的 `<a>` / `<b>` / `<i>` / `<code>` 等内联标签替换为 `<t0>…</t0>` 占位符，原标签及其全部属性（包括 `href`）存在一张映射表里。
  2. **语言检测**：先用 `whatlang` 检测正文语言；当选用 Apple 引擎且 `whatlang` 无法确定语言时，回退到 Apple `NLLanguageRecognizer`（`detect_source_language`）。源语言与目标语言相同时不翻译。Apple 引擎需要明确的源语言，就用这里的结果。
  3. **按引擎送译**：
     - **Apple 本地翻译**：只接受纯文本。按内联标签边界切成片段分别翻译，再按原顺序拼回（短片段语境略差，换来链接仍可点击）。
     - **DeepL**：使用 `tag_handling=xml`，`<tN>` 标签由 DeepL 原样保留。
     - **OpenAI 兼容 LLM（含 Ollama）**：提示词要求原样保留 `<tN>` 标签。返回后校验标签集合和嵌套是否与输入一致，不一致的块退回为纯文本译文（去掉内联格式）。
  4. **安全回填**：译文一律当作不可信内容（邮件正文可能对 LLM 做提示注入，诱导它输出钓鱼链接或追踪图片）。
     - Rust 侧把译文按纯文本转义，再用映射表里的**原始标签和属性**包回去，属性绝不从译文里取；
     - 拼好的片段再过一遍 `ammonia`，然后才注入 `WKWebView` 替换对应块的内容；
     - JS 内存保留原块快照，用于切回原文。
  5. **缓存**：键为 `本地邮件 id + 正文哈希 + 目标语言 + 引擎标识（引擎 + 模型 + 提示词版本）`，换了模型或提示词不会命中旧译文。
- **Apple Translation 接入**：
  - 用 `TranslationSession(installedSource:target:)` 直接创建会话，不依赖 SwiftUI 的 `.translationTask`，方便从 Rust 回调调用。这是最低版本定为 macOS 26 的原因之一，M1 在 Xcode 里核对这个初始化方法的最低系统版本。
  - 语言包没有安装时，直接创建会话会失败：设置页的「测试翻译」用 `.translationTask` 触发系统的下载面板；阅读区翻译失败时提示「请先在 设置 → 翻译 下载语言包」。

#### 5. 推迟（Snooze）、存档与跨账户移动
- **推迟**：IMAP 和 Gmail 都没有可用的原生推迟接口，统一用服务器上的文件夹实现，这样其他客户端（以及以后的 iPhone 版）也不会在收件箱里看到它：
  - **IMAP**：首次使用时 `CREATE "SimpleMail/Snoozed"`（分隔符按服务器的层级分隔符）；推迟 = 把邮件移到这个文件夹。
  - **Gmail**：创建用户标签 `SimpleMail/Snoozed`；推迟 = 去掉 `INBOX` 并加上这个标签。
  - **唤醒**：发起推迟的设备把唤醒时间存在本地 `snoozes` 表，并负责到期补处理。Mac 继续使用本地调度。iPhone 在前台处理到期推迟，退到后台后由系统决定刷新时机，下次回到前台补处理。两台设备都能看到服务器上的移出和回流，唤醒计划只保存在发起设备。 [Apple 后台任务说明](https://developer.apple.com/documentation/BackgroundTasks/choosing-background-strategies-for-your-app)
  - 「所有账户 → 已推迟」= 本地 `snoozes` 表的汇总。
- **存档**：
  - **Gmail**：去掉 `INBOX` 标签。
  - **IMAP**：按顺序查找存档文件夹：`SPECIAL-USE \Archive` → 名称匹配（`Archive` / `存档` / `归档`）→ 都没有时，第一次存档弹窗询问「为该账户创建 Archive 文件夹」或「此账户禁用存档」。
  - **禁用存档后**：该账户邮件不显示存档按钮，`E` 键无效，也不计入「所有账户 → 存档」。
- **跨账户移动**：MVP 不支持。

#### 6. 新邮件通知（macOS 系统通知 + Bark）
- **新邮件来源**：IMAP IDLE 推送的 `EXISTS`，以及 Gmail 每 60 秒一次的 `history.list`。只有账户首次同步完成（`accounts.initial_sync_done_at`）之后到达收件箱的邮件才通知，避免第一次同步刷屏。推迟到期的邮件同样通知。
- **过滤规则**：按账户开关、仅重点邮件、免打扰时段；已屏蔽的发件人不通知。
- **macOS 系统通知**：使用 `UNUserNotificationCenter` 本地通知（免费账号可用），按账户分组；点击通知打开 SimpleMail 并定位到这封邮件。
- **Bark 推送到 iPhone**：
  - MVP 阶段 iPhone 不需要安装 SimpleMail，由 Mac 直接调用自建 Bark 服务。
  - 默认只推「发件人 + 主题」，并使用 Bark 的加密推送（密钥和算法与 Bark App 内的设置一致）。选择 HTTPS 标准推送时，Bark 服务可读取通知内容。
  - **去重**：每封邮件推送后写 `messages.notified_at`，重启 App 或重新同步都不会重复推送。
  - **只有一个发送方**：MVP 只有 Mac 发送；以后加 `simplemail-pushd` 时，开启 pushd 就自动关闭 Mac 端的 Bark 转发。
  - **点击跳转**：通知 `url` 先留空。iPhone 版上线后改为 `simplemail://` 深链，用 `账户地址 + RFC Message-ID` 定位邮件（两台设备上的本地 id 不同）；iPhone 本地还没有这封邮件时，按 Message-ID 去服务器拉取（IMAP `SEARCH HEADER Message-ID` / Gmail `rfc822msgid:`）。
- **局限**：Mac 睡眠或关机时没有通知。需要 24×7 时再做 `simplemail-pushd`；它的凭据要从 Mac 导出一份专用配置文件，因为 Linux 上没法走 Gmail 的授权流程。

#### 7. 凭据与签名（免费 Personal Team）
- **凭据存储**：所有授权码、OAuth refresh token、API Key、Bark 密钥都存本机钥匙串（不设置 `kSecAttrSynchronizable`），SQLite 里只存引用。
- **macOS 签名**：用 Personal Team **开发证书**签名，不用 ad-hoc 的「Sign to Run Locally」。ad-hoc 签名每次重新编译都会变，钥匙串会反复弹授权框。M1 实测「重新编译后读取钥匙串不弹框」。
- **MVP 用到的能力都不需要付费账号**：App Sandbox（网络客户端、用户选择的文件）、本机钥匙串、本地通知、`ASWebAuthenticationSession`、Translation framework、MenuBarExtra。
- **iPhone（M4）**用免费 Personal Team 从 Xcode 安装到自用真机。描述文件 7 天过期，届时用同一 Team 和 Bundle ID 重新构建安装。每台设备最多同时安装 3 个此类 App。 [Apple 开发者账号说明](https://developer.apple.com/help/account/basics/about-your-developer-account)

#### 8. 重点 / 其他本地零成本分流规则
默认采用本地轻量规则（无 API 成本）：
1. 用户手动标记过「重点/其他」的发件人或域名 → 最高优先级；
2. 历史通信录中「用户曾回复/发过邮件」的联系人 → 归入 **重点**；
3. 含 `List-Unsubscribe` / `Precedence: bulk` 邮件头且非 VIP 白名单 → 归入 **其他**；
4. 其余默认归入 **重点**（右键任意邮件可一键「移至其他 / 移至重点」并记住发件人偏好）。

#### 9. M4 账号配置同步（免费 iCloud Drive 方案）
- **同步范围只有邮箱账号配置**：地址、显示名、发件人名、服务商与服务器参数、签名、颜色与排序，以及凭据（授权码 / OAuth refresh token）。Gmail 账户连同它的 Google Client ID 一起同步，因为 refresh token 和 Client ID 是绑定的。
- **设备与邮箱数据**：邮件和服务商草稿由各端从 IMAP / Gmail 同步，本地 SQLite 和附件缓存留在各设备。代理与账户代理选择、翻译引擎与 API Key、通知与 Bark、信任白名单、推迟计划和界面状态仍为本机设置。
- **首次配对**从有账号的一端启用同步，选择 iCloud Drive 目录并生成恢复密钥。另一端点「从 iCloud Drive 恢复账号」，选择同一目录并输入恢复密钥。恢复的凭据写入本机钥匙串。服务商要求重新授权时保留账号配置并提示重新登录。
- **待样机验证的读写方案**
  - **目录授权**由用户在系统文件选择器授予。每台设备保存自己的 Security-Scoped Bookmark，重启后尝试恢复访问，授权失效时请用户重新选择。选择目录可以在同一目录协调写入临时文件并替换 `vault.smvault`。 [Apple 目录访问说明](https://developer.apple.com/documentation/uikit/providing-access-to-directories)
  - **加密格式**：
    - 文件头：魔数、格式版本、Argon2id 参数（m=64 MiB / t=3 / p=1）、salt、nonce；
    - 正文：AES-256-GCM 密文，文件头作为附加认证数据（AAD），每次写入都使用新的随机 nonce；
    - 密钥：由 App 生成的高强度恢复密钥派生（分组显示给用户抄写），不让用户自己设口令；恢复密钥存本机钥匙串。
  - **合并**：每条账户记录带 `updated_at` 和 `device_id`；删除时留墓碑（tombstone）记录，否则另一台设备会把已删除的账户合回来。按记录取最新值，时间相同时用 `device_id` 决胜。
  - **冲突处理**：写之前先用 `NSFileCoordinator` 协调读取并合并，再原子替换。读取时把 `NSFileVersion.unresolvedConflictVersionsOfItem` 里的冲突版本也合进来，然后标记为已解决。
  - **同步时机**为进入前台和手动「立即同步」。文件未下载、目录无权访问、恢复密钥错误或解密失败时保留本地账号与远端文件，提示原因并允许重试。区分「本机已写入」和「另一端已读到」，跨端到达时间由 iCloud Drive 决定。
- **付费能力以后单独评估**。CloudKit、TestFlight、App Store 和自有 APNs 推送排在免费自用版之后，M4 期间继续由 Mac 发 Bark。 [Apple iOS 能力表](https://developer.apple.com/help/account/reference/supported-capabilities-ios/) · [Apple Developer Program](https://developer.apple.com/help/account/membership/programs-overview/)

#### 10. 中文全文搜索
- **写入**：在 Rust 里用 `jieba-rs` 对主题、发件人、正文分词，用空格连接后写入 FTS5（`unicode61` 分词器）；查询词同样先分词再查。
- **不采用的方案**：
  - 不在 SQLite 里注册自定义分词器：rusqlite 要走底层 `fts5_api`，实现麻烦；
  - 不用内置 `trigram` 分词器：它至少要 3 个字才能匹配，「发票」「会议」这类两字词搜不到。
- **远端补搜**：Gmail 用 `q=`；IMAP 用 `SEARCH CHARSET UTF-8`，部分服务器不支持中文搜索，失败时给出提示。

---

### 2.3 SQLite 基础数据表（Schema v1，完整版）

```sql
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

-- 代理（本机设置，不参与同步）
CREATE TABLE proxies (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,                 -- 'socks5'|'http'|'system'
    host TEXT,
    port INTEGER,
    username TEXT,
    keychain_ref TEXT                   -- 代理密码在钥匙串中的 key
);

CREATE TABLE accounts (
    id TEXT PRIMARY KEY,                -- UUID
    email TEXT NOT NULL UNIQUE,         -- 同一地址只能接入一次（直连与 OAuth 互斥）
    display_name TEXT NOT NULL DEFAULT '',
    sender_name TEXT NOT NULL DEFAULT '',
    provider_id TEXT NOT NULL,          -- 'qq'|'163'|'126'|'gmail'|'icloud'|...|'custom'
    transport TEXT NOT NULL,            -- 'imap'|'gmail_api'
    imap_host TEXT, imap_port INTEGER, imap_tls TEXT,   -- tls: 'implicit'|'starttls'
    smtp_host TEXT, smtp_port INTEGER, smtp_tls TEXT,
    oauth_client_id TEXT,               -- Gmail OAuth 账户授权时使用的 Client ID
    keychain_ref TEXT NOT NULL,         -- 授权码 / refresh token 在钥匙串中的 key
    proxy_id TEXT REFERENCES proxies(id) ON DELETE SET NULL,   -- 本机设置
    sent_autosave INTEGER,              -- NULL 未探测 | 1 服务器自动保存 | 0 需客户端 APPEND
    archive_mode TEXT NOT NULL DEFAULT 'auto',                 -- 'auto'|'folder'|'disabled'
    color_hex TEXT NOT NULL DEFAULT '',
    signature_html TEXT NOT NULL DEFAULT '',
    sort_order INTEGER NOT NULL DEFAULT 0,
    sync_paused INTEGER NOT NULL DEFAULT 0,
    gmail_history_id TEXT,
    initial_sync_done_at INTEGER,       -- 首次同步完成前不发新邮件通知
    updated_at INTEGER NOT NULL
);

-- IMAP 文件夹 / Gmail 标签
CREATE TABLE folders (
    id INTEGER PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    remote_name TEXT NOT NULL,          -- IMAP 文件夹全名 / Gmail label id
    display_name TEXT NOT NULL,
    role TEXT,                          -- 'inbox'|'drafts'|'sent'|'archive'|'trash'|'junk'|'starred'|'important'|'snoozed'|NULL
    uid_validity INTEGER,
    uid_next INTEGER,
    highest_modseq INTEGER,
    unread_count INTEGER NOT NULL DEFAULT 0,
    total_count INTEGER NOT NULL DEFAULT 0,
    is_favorite INTEGER NOT NULL DEFAULT 0,
    favorite_order INTEGER,
    UNIQUE (account_id, remote_name)
);

CREATE TABLE messages (
    id INTEGER PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    rfc_message_id TEXT,                -- RFC 5322 Message-ID，跨设备稳定定位用
    gmail_id TEXT,                      -- Gmail API message id
    thread_key TEXT NOT NULL,           -- Gmail threadId / IMAP 按 References + 主题归一化计算
    subject TEXT NOT NULL DEFAULT '',
    from_addr TEXT NOT NULL DEFAULT '',
    from_name TEXT NOT NULL DEFAULT '',
    to_json TEXT NOT NULL DEFAULT '[]',
    cc_json TEXT NOT NULL DEFAULT '[]',
    snippet TEXT NOT NULL DEFAULT '',
    received_at INTEGER NOT NULL,
    is_read INTEGER NOT NULL DEFAULT 0,
    is_starred INTEGER NOT NULL DEFAULT 0,
    has_attachments INTEGER NOT NULL DEFAULT 0,
    is_focused INTEGER NOT NULL DEFAULT 1,
    needs_relocate INTEGER NOT NULL DEFAULT 0,  -- 移动后拿不到新 UID，待按 Message-ID 找回
    body_path TEXT,                     -- 净化后正文的本地缓存文件，未下载为 NULL
    notified_at INTEGER,                -- 已发过通知（去重）
    UNIQUE (account_id, gmail_id)
);
CREATE INDEX idx_messages_thread ON messages(account_id, thread_key, received_at);
CREATE INDEX idx_messages_received ON messages(received_at DESC);
CREATE INDEX idx_messages_rfc_id ON messages(account_id, rfc_message_id);

-- 邮件所在位置：IMAP 一般一条；Gmail 每个标签一条
CREATE TABLE message_folders (
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    uid INTEGER,                        -- IMAP UID；Gmail 为 NULL
    PRIMARY KEY (message_id, folder_id)
);
CREATE UNIQUE INDEX idx_mf_uid ON message_folders(folder_id, uid) WHERE uid IS NOT NULL;

CREATE TABLE attachments (
    id INTEGER PRIMARY KEY,
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    part_id TEXT NOT NULL,              -- IMAP BODYSTRUCTURE 段号 / Gmail attachmentId
    content_id TEXT,                    -- 内联图片 cid
    filename TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    size INTEGER NOT NULL,
    local_path TEXT,                    -- 下载后才有；LRU 淘汰时置空
    last_access_at INTEGER
);

-- 离线写回操作队列（见 2.2.1）
CREATE TABLE pending_ops (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,  -- 本地行 id
    op_type TEXT NOT NULL,              -- 'mark_read'|'mark_unread'|'star'|'unstar'|'move'|'archive'|'trash'|'snooze'|'unsnooze'
    payload_json TEXT NOT NULL DEFAULT '{}',   -- 如 move: {"to_folder_id": 12}
    state TEXT NOT NULL DEFAULT 'queued',      -- 'queued'|'running'|'failed'
    retry_count INTEGER NOT NULL DEFAULT 0,
    next_retry_at INTEGER,
    last_error TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_ops_message ON pending_ops(message_id, id);

CREATE TABLE drafts (
    id INTEGER PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    to_json TEXT NOT NULL DEFAULT '[]',
    cc_json TEXT NOT NULL DEFAULT '[]',
    bcc_json TEXT NOT NULL DEFAULT '[]',
    subject TEXT NOT NULL DEFAULT '',
    body_html TEXT NOT NULL DEFAULT '',
    importance TEXT NOT NULL DEFAULT 'normal',  -- 'normal'|'high'|'low'
    in_reply_to TEXT,
    references_hdr TEXT,
    attachments_json TEXT NOT NULL DEFAULT '[]',
    remote_ref TEXT,                    -- Gmail draft id / IMAP 草稿箱中的 UID
    remote_synced_at INTEGER,
    updated_at INTEGER NOT NULL
);

-- 发件箱（Recall 倒计时与发送失败重试）
CREATE TABLE outbox (
    id INTEGER PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    draft_id INTEGER REFERENCES drafts(id) ON DELETE SET NULL,
    mime_path TEXT NOT NULL,            -- 已构建好的 RFC 5322 原文
    rfc_message_id TEXT NOT NULL,
    send_after INTEGER NOT NULL,        -- 撤回窗口截止时间
    state TEXT NOT NULL DEFAULT 'waiting',  -- 'waiting'|'sending'|'failed'|'sent'
    last_error TEXT,
    created_at INTEGER NOT NULL
);

-- 推迟（见 2.2.5）
CREATE TABLE snoozes (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    wake_at INTEGER NOT NULL,
    return_folder_id INTEGER REFERENCES folders(id) ON DELETE SET NULL
);
CREATE INDEX idx_snoozes_wake ON snoozes(wake_at);

-- 历史往来联系人：自动补全、重点分流、信任与屏蔽
CREATE TABLE contacts (
    email TEXT PRIMARY KEY,
    display_name TEXT NOT NULL DEFAULT '',
    has_replied INTEGER NOT NULL DEFAULT 0,
    focus_override INTEGER,             -- NULL 自动 | 1 强制重点 | 0 强制其他
    trust_remote_images INTEGER NOT NULL DEFAULT 0,
    is_blocked INTEGER NOT NULL DEFAULT 0,
    last_seen_at INTEGER NOT NULL
);

-- 译文缓存（见 2.2.4）
CREATE TABLE translation_cache (
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    content_hash TEXT NOT NULL,         -- 净化后正文 + 主题的哈希
    target_lang TEXT NOT NULL,
    engine_key TEXT NOT NULL,           -- 引擎 + 模型 + 提示词版本，如 'llm:<model>:p3'
    payload_json TEXT NOT NULL,         -- {"subject": "...", "blocks": {"0": "...", ...}}
    created_at INTEGER NOT NULL,
    PRIMARY KEY (message_id, content_hash, target_lang, engine_key)
);

-- 全文索引：写入前已用 jieba 分词并以空格连接；rowid = messages.id
CREATE VIRTUAL TABLE messages_fts USING fts5(
    subject, sender, body,
    content = '', contentless_delete = 1,
    tokenize = 'unicode61 remove_diacritics 2'
);

-- 其他本机设置（翻译引擎、通知、Bark、Recall 时长、Google Client ID 默认值等；密钥类只存钥匙串引用）
CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL
);
```

---

### 2.4 分阶段工程验收清单

| 阶段 | 核心产出 | 验收标准（可测量） |
| :--- | :--- | :--- |
| **M1：工程骨架与协议联通（macOS）** | Cargo Workspace + `xtask` 构建 macOS XCFramework + macOS App 工程；`ProxyTransport`（明文 / 隐式 TLS / STARTTLS）；10 个直连 Profile；Google OAuth2 + Gmail REST API；4 项技术验证 | 1. 一条命令编出 XCFramework，SwiftUI 成功调用一个 async 接口，并在 Swift 6 严格并发模式下编译通过<br>2. QQ、163（带 `ID`）、iCloud（SMTP 587 STARTTLS）、Gmail REST（走 SOCKS5 代理）四个账户各自能列出文件夹、拉取最近 50 封邮件头、发一封信，并且「已发送」里恰好出现 1 份<br>3. 4 项技术验证都有结论：① 重新编译后读钥匙串不弹框；② SMTP 库能走 SOCKS5 / HTTP CONNECT + STARTTLS；③ `TranslationSession(installedSource:target:)` 的最低系统版本；④ 同意屏幕「In production、未审核」下，refresh token 超过 7 天仍可用（M1 开始时授权，M2 期间检查） |
| **M2：macOS MVP** | 三栏 UI + 侧边栏树 + 列表 + 阅读（沙箱、CSP、追踪拦截、附件 QuickLook）；常规富文本写信（草稿、Recall、发件箱）；设置 4 页；离线操作队列；按需翻译（Apple / DeepL / LLM）+ 缓存；新邮件通知（系统通知 + Bark）+ 菜单栏常驻；键盘快捷键 | 1. 断网时标记已读、移动共 20 封，联网后 1 分钟内服务器状态与本地一致<br>2. Recall 倒计时内强制退出 App，重启后邮件发出且只发 1 次<br>3. 翻译过的邮件在断网后仍能切换翻译 / 原文<br>4. 翻译安全用例：正文含提示注入的邮件经 LLM 翻译后，没有出现原文之外的链接或图片<br>5. 持续编辑草稿时，远端草稿每分钟最多上传 1 次<br>6. IMAP 账户新邮件到达后 10 秒内出现系统通知和 Bark 推送，Gmail 在轮询间隔 + 10 秒内；重启 App 不重复推送；首次添加账户不推送历史邮件 |
| **M3：体验闭环** | 会话聚合、重点/其他分流、推迟、存档规则、FTS5 中文搜索 + 远端补搜、深色模式适配 | 1. 本地 1 万封邮件时，两字中文词搜索 < 30 ms（Apple Silicon Mac）<br>2. 推迟到点后 1 分钟内邮件回到收件箱、标为未读并通知；App 没运行时，下次启动立即补处理<br>3. 没有存档文件夹的账户第一次存档时按规则提示创建或禁用 |
| **M4：iPhone 自用版与账号同步** | iOS target 与 Rust / UniFFI 构建、iPhone 邮件工作流、iCloud Drive 加密账号文件、Bark 深链 | 免费 Personal Team 安装到 iPhone 真机，完成真实邮箱收发和 Mac / iPhone 双向账号配置同步。分步验收见下文。 |

#### M3 收尾（macOS）

实现已合入 `main`（`870d740`）。133 项自动化测试、GreenMail 9 / 9 和双架构构建通过。万封邮件的两字中文检索中位耗时为 1.34–1.87 ms。本地签名 DMG 已完成镜像与应用签名验证。 [M3 验收报告](docs/m3-report.md)

签名版在真实 Gmail 与 QQ IMAP 邮箱通过中文搜索与远端补搜、推迟到点、退出后重启补处理和 QQ 首次归档。Mac 通知和 Bark 手机送达已核实，重点/其他、发件人规则、会话和外观走查结果已记录。本地提交 `01e901e` 包含验收后的 QQ 修复，作为 M4 的 macOS 回归基线。远端 `main` 已包含 M3 功能，验收修复尚在本地分支。 [M3 验收报告](docs/m3-report.md)

#### M4 实施顺序与验收

| 阶段 | 交付 | 完成标准 |
| :--- | :--- | :--- |
| **M4.1 iPhone 工程** | 在现有 Xcode 工程增加 iOS target。为 Rust XCFramework 补齐 iPhone 真机与模拟器切片，复用 UniFFI 绑定并适配 iOS 钥匙串、OAuth 回调和 App 生命周期。 | 模拟器编译通过。用 Personal Team 在真机启动并调用 Rust 核心。macOS 双架构仍能构建。根据适配结果确定 iOS 最低版本。 |
| **M4.2 iPhone 邮件工作流** | 邮箱 → 列表 → 详情导航、重点/其他、会话和搜索、附件预览、滑动动作、写信 Sheet 与草稿恢复。沿用现有直连、Gmail REST 和阅读安全策略，优先跑通手机前台收发。 | 真实 IMAP 和 Gmail 账户均可添加、拉取、阅读、回复和发送。覆盖标记已读、移动、归档、删除，以及断网编辑草稿后重启恢复。 |
| **M4.3 免费账号同步** | 先在签名 Mac 和 iPhone 上用样例文件验证目录授权、重启后的读写和文件替换，再接入 2.2.9 的加密账号文件、恢复入口及同步状态。 | Mac 创建账号文件 → iPhone 恢复后实际收发 → iPhone 修改账号配置 → Mac 同步读到。重复导入不产生重复账号。覆盖离线修改合并、删除后旧记录不复活、恢复密钥错误、目录授权失效和文件未下载。 |
| **M4.4 自用验收** | 补齐 iPhone 推迟的前台补处理，验证 Mac → Bark → iPhone 邮件深链。后台刷新按系统调度，记录实测结果。记录免费签名到期后的重新安装步骤。 | 真机从 Bark 定位到正确邮件。iPhone 重签覆盖安装后验证账号、草稿和同步授权，记录需要重新授权的场景。完成 macOS M3 回归与两端真机验收。 |

### 2.5 测试策略
- **IMAP / SMTP 集成测试**：本地用容器跑 Dovecot + Postfix（或 GreenMail），覆盖 `CONDSTORE`、`MOVE` / `UIDPLUS`、`IDLE`；再准备一份关闭 `UIDPLUS` 的配置，测试移动后的重新定位。
- **Gmail REST**：本地 HTTP 模拟服务回放录制的响应，覆盖 `historyId` 404 回退、token 过期刷新、batch 部分失败。
- **MIME 样本库**：GB18030 / GBK / Big5 编码、畸形 MIME、超大附件、纯文本邮件，作为解析与净化的回归样本。
- **翻译回填**：标签丢失、嵌套错乱、提示注入（诱导输出 `<a href>`、`<img>`、`<script>`）三类用例，断言回填结果只包含原文里的标签和属性。
- **真实服务商冒烟清单**：每个里程碑结束前，手动跑一遍 QQ / 163 / iCloud / Gmail 的收发信、移动、删除。
