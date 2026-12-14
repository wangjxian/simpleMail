# iPhone 与 Mac 功能对照

基线为本地 `main` 的 `7309a6f1dda2f0526b59843cba6fbadd39132d1b`。实现工作区为 `wangjxian/ios-mac-parity`。Mac 入口来自 `SimpleMailApp`、`SidebarView`、`MessageListView`、`MessageDetailView`、`ComposeView` 及四个设置页的调用代码。

| Mac 入口和行为 | 基线 iPhone | iPhone 交付与验收条件 | 本次证据 |
| --- | --- | --- | --- |
| 侧栏聚合收件箱、草稿、发件箱、存档、已发送、已推迟、废纸篓、垃圾邮件 | 菜单里已有收件箱、已发送、草稿和发件箱。其余缺失 | 邮箱首页显示八个聚合项。核对未读与草稿、发件箱、推迟总数口径 | 模拟器邮箱和 Mac 收件箱对照。Rust 未读去重及草稿、发件箱、推迟计数测试。 |
| 账户展开、真实文件夹与 Gmail 系统标签 | 可以切账户，文件夹仅映射收件箱和已发送 | 账户展开后进入具体文件夹，显示同一套名称和图标。核对两个账户的同名文件夹仍独立 | 模拟器进入 ParityProof 并固定收藏。两个 IMAP 账户均有各自的同名文件夹。 |
| 新建、同步、全部已读及清空垃圾文件夹 | 缺失 | 账户内新建，文件夹长按同步及全部已读，垃圾邮件与废纸篓清空有确认。核对服务端结果 | GreenMail 覆盖文件夹创建和移动。修正单账号文件夹菜单的确认框位置后，模拟器在废纸篓和垃圾邮件均验证关闭确认框保留原邮件，确认后列表为空。GreenMail 确认主账号两处均清空，第二账号的两份样本仍在。 |
| 收藏夹固定、取消固定和排序 | 缺失 | 文件夹长按固定。收藏夹支持排序和菜单上下移动。重启后次序一致 | 模拟器将 FavOmega 通过菜单上移，重启后仍在 FavAlpha 之前。SQLite 读回顺序 0、1。手势拖动排序待单独点验。 |
| 重点／其他、未读、星标和附件筛选 | 重点／其他已存在，其余缺失 | 邮件列表使用相同的 Rust 筛选和分页。核对混合标记和筛选后选择范围 | 筛选控件在模拟器收件箱可见。单封及批量星标均有 IMAP FLAGS 读回，其他筛选组合待逐项点验。 |
| 本地和按账户的服务器搜索 | 已有菜单入口、未读和附件筛选及分批加载 | 保留原搜索实现，首页和列表可直达。核对搜索结果仍按单封操作 | 模拟器本地搜索定位第二个 IMAP 账户的邮件。Rust GreenMail 和 Gmail Mock 核对远程查询与缓存。 |
| 会话列表、默认最早未读、详情单封 | 收件箱会话及详情切换已存在；其他文件夹及默认选中行为缺失 | 普通邮件文件夹分组，优先最早未读；详情使用同一 WebView 切换。核对列表操作只覆盖当前邮箱范围的会话成员 | 模拟器打开两封会话。Rust 测试核对收件箱会话操作不触及已发送副本。 |
| 邮件多选、批量标记、星标、移动、归档、废纸篓与推迟 | 移动、已读、归档和废纸篓只在少数列表入口可用 | 菜单进入多选，批量移动限同账户。列表滑动和长按、详情菜单各保持作用域 | 模拟器多选两封后分别标记已读、加星标及移动，再从目标文件夹读回。GreenMail 核对两封均带有已读和星标，同文件夹未选邮件、另一文件夹的同 Message-ID 副本、另一账号的同名文件夹邮件均未变化。 |
| 归档模式和缺失文件夹处理 | 已有创建归档或禁用确认，缺少设置入口 | 编辑账户可重新启用。批量归档按账户处理缺失文件夹，复用离线队列 | 保留 Rust 归档模式、缺失文件夹与 GreenMail 创建／移动测试。新的账户设置入口完成构建。 |
| 推迟预设、自定义时间、提前唤醒和到期回流 | 缺失 | 列表和单封详情菜单可推迟，已推迟邮箱可提前唤醒。Rust 调度负责到期回流 | 模拟器设置推迟并从已推迟列表提前唤醒。GreenMail 与 Rust 调度测试覆盖到期回流。 |
| 发件人卡片、收件人和抄送、查看发件人邮件、归类与屏蔽 | 只显示发件人姓名 | 详情发件人按钮打开完整邮件头，邮件菜单包含发件人筛选、复制地址、重点／其他、恢复规则和屏蔽 | 模拟器检查收件人与抄送读回。安全偏好与规则核心接口保留，规则菜单组合待点验。 |
| 回复、全部回复、转发与引用正文 | 已有纯文本回复 | 按 SwiftUI 入口调用同一写信页。保留回复头，在全部回复去除自己的邮箱及重复抄送，引用使用安全 HTML | 模拟器从单封详情发起全部回复并检查合成抄送。转发后显示「邮件已发送」，GreenMail 发件人 Sent 与收件人 INBOX 各收到一份，HTML 中保留原有粗体和引用块。普通回复单独发送待点验。 |
| 图片权限、追踪提示、重试和浅色纸张 | 已安全屏蔽并有文字指示 | 单封显示、信任／取消信任、全局权限、追踪数和重试通过同一读信 WebView。深色模式可切换纸张 | 模拟器对合成 HTTPS 图片显示已屏蔽。Rust MIME 安全测试覆盖隔离；信任与重试按钮待逐项点验。 |
| 附件快速查看、保存、在 Finder 中显示 | 已有 Quick Look | 附件面板可下载，Quick Look 支持的格式可预览，下载文件可存到系统文件或分享。缓存由应用管理 | 模拟器下载附件，确认快速查看、存到文件和分享入口。导出目的地和真实文件提供器待验。 |
| 原文、译文和引擎反馈 | 缺失 | 调用 Rust 翻译并在同一 WebView 切换原文、译文。iOS 18 使用系统 TranslationSession，语言包由系统批准下载 | 模拟器使用本机 LLM Mock 翻译主题、正文，再切换回原文。Apple 语言包下载等待实体机。 |
| 写信账户、收件人补全、抄送、密件抄送、重要性 | 已有发件人、简单收件人输入 | 原生字段支持多个地址、历史地址建议、抄送及密件抄送、重要性 | 模拟器选定 IMAP 和 Gmail 发件人，写信、草稿与全部回复入口已验。补全和重要性的服务端头由核心测试覆盖。 |
| 富文本、签名、粘贴图片、拖入附件 | 仅纯文本编辑。原有富文本保留至第一次编辑 | 共用 Mac 内容隔离和编辑命令。Files 导入复制附件，签名和已保存 HTML 保持可编辑 | 原生触控完成普通文本与新增粗体输入，从本地 Files 选入附件。GreenMail 独立读回两种格式和原始附件字节。转发富文本也已验，其他格式指令待逐项点验。 |
| 草稿自动保存、恢复、关闭和放弃 | 已有本地草稿保存、恢复 | 发送与关闭前读取编辑器最后版本。使用同一 Rust 草稿、HTML、附件格式和后台上传 | 模拟器关闭草稿并重启应用，读回粗体和附件后排队发送。Rust 回归测试移动实际沙箱目录后仍能读取草稿附件。 |
| 发件箱撤回、立即发送、重试、删除及状态 | 只有排队和失败状态 | 发件箱显示倒计时。待发送项可撤回，失败项可重试、恢复草稿或删除 | 模拟器验证撤回。Gmail Mock 第一次拒绝，重试接收一次。GreenMail 恢复草稿并发送后，发件人 Sent 与收件人 INBOX 各有一份邮件。 |
| 账户配置、授权、诊断、同步开关、移除与加密备份 | 已有添加、重授权和加密备份，其他缺失 | 编辑实际账号配置、端点、签名、颜色、归档和代理，显示 IMAP/SMTP 诊断。移除有本地数据说明和确认 | 模拟器账户页打开，Rust 账号恢复含回滚和跳过已有记录。Swift 备份文件通过加密往返及失败验证。 |
| 常规、网络代理及发件人权限 | 只在 OAuth 表单设置客户端 ID | 设置可保存撤回延迟、附件缓存、远程图片政策及 OAuth ID，管理／测试代理和撤销发件人权限 | 模拟器保存并重开默认显示远程图片设置及附件缓存上限，重开合成 HTTP 代理并读回名称、协议、主机和端口。SQLite 同步读回设置。代理联通、其他字段和权限编辑待逐项点验。 |
| 翻译设置 | 缺失 | 三种翻译引擎、语言、主题、服务配置、代理、测试和缓存清理 | 模拟器打开翻译设置；Rust 测试路由、缓存和 Mock 服务响应。 |
| 系统通知、免打扰、账户选择和 Bark | 通知桥随核心传入，未启用 delegate、路由与设置 | 显式保存后请求系统通知权限。点击进入正确账户的邮件或发件箱；Bark 密钥仍使用钥匙串 | 模拟器确认系统与 Bark 开关默认关闭。预置合成密钥后，iPhone 设置页发送一次测试推送，本机 Bark Mock 收到一次请求。实体机通知点击待验。 |
| 菜单栏同步、独立写信、键盘及拖放 | 手机上有写信 sheet 和下拉刷新 | 原生导航、写信 sheet、触控菜单、文件选择器与外接键盘的常用快捷键。iPhone 无 Mac 菜单栏、Finder 及并列独立应用窗口 | 模拟器横屏、返回、写信 sheet 和菜单操作通过。实体键盘及系统文件目的地待验。 |
| Mac 进程长期同步与通知点击 | 前台核心、切后台释放内存 | Core 继续由原生命周期管理。iOS Background App Refresh 由系统调度，提供后台短时同步。锁屏钥匙串和网络条件会影响执行 | 验证 BGAppRefresh 标识与配置进入 iPhone 构建。系统调度和锁屏途径需实体机验收。 |

## 视觉依据

共用 `MailTheme`、SF Symbols、文件夹名称、颜色、附件图标、发件人头像和设置反馈。iPhone 使用单列 `NavigationStack`、系统返回和原生列表操作。ui-ux-pro-max 的 SwiftUI 查询核对单列导航，App 查询核对 44 pt 目标与图标按钮名称，UX 查询核对减少动态效果。应用外观设置与系统浅深色共用 Mac 主题值。

## 验证范围

### 构建和自动化

- Xcode 27.2。iOS 模拟器 arm64／x86_64、iPhone arm64、macOS Release arm64／x86_64 构建通过，iPhone `MinimumOSVersion` 为 18.0。项目沿用自动签名和 Apple Development Personal Team 设置。
- Rust 工作区串行运行 143 项并全部通过，9 项 GreenMail 集成测试单独运行并全部通过。Gmail Mock 工作区测试覆盖授权恢复、标签回放、推迟、搜索、草稿及发送。Swift 同步反馈探针与加密备份文件探针通过。
- iPhone SE 第三代的 iOS 27.2 隔离模拟器使用 iOS 测试专用签名。Mac 也以独立测试 Bundle ID 运行。应用业务夹具的额外 TLS 根及 Gmail API 地址位于临时构建，产品构建使用正常传输配置。
- Mac 的发送快捷键和退出关闭引擎锚点各保留一处。M2.5 的 Swift 探针按 Mac 源文件编译通过。Rust WAL 基准并行运行时 P99 为 14.009 ms，串行全套运行时为 6.899 ms，后者低于 10 ms 门槛。M2.5 历史签名基线的整套性能对比未重新跑。

### 既有数据

模拟器重新安装时观察到容器 UUID 变化，旧绝对路径会阻断发件箱重试。iOS 引擎在清理孤儿文件前，事务性更新既有正文、下载附件、草稿附件和发件箱的受管路径。Rust 回归用两套容器路径验证文件留存、草稿 MIME 重建和一次发送。若旧版本已经清理了待发原文，失败项可恢复有关联的本地草稿并重新发送。

### 对照证据

- [Mac 基线收件箱](images/ios-mac-parity/mac-inbox-7309a6f.png) · [Mac 当前收件箱](images/ios-mac-parity/mac-inbox.png) · [iPhone 邮箱](images/ios-mac-parity/iphone-mailboxes-light.png) · [iPhone 收件箱](images/ios-mac-parity/iphone-inbox-light.png)
- [iPhone 安全阅读](images/ios-mac-parity/iphone-reading.png) · [收件人和抄送](images/ios-mac-parity/iphone-recipient-header.png) · [附件操作](images/ios-mac-parity/iphone-attachment-actions.png) · [全部回复](images/ios-mac-parity/iphone-reply-all.png) · [本机 Mock 译文](images/ios-mac-parity/iphone-translation.png)
- [发件箱撤回倒计时](images/ios-mac-parity/iphone-outbox-countdown.png) · [Gmail Mock 发送失败](images/ios-mac-parity/iphone-outbox-failure.png) · [GreenMail 恢复发送](images/ios-mac-parity/iphone-greenmail-sent.png) · [提前唤醒前的列表](images/ios-mac-parity/iphone-snoozed.png)
- [深色设置](images/ios-mac-parity/iphone-general-dark.png) · [深色横屏邮箱](images/ios-mac-parity/iphone-mailboxes-landscape-dark.png) · [最大字号的邮箱](images/ios-mac-parity/iphone-accessibility-mailboxes.png) · [最大字号的收件箱](images/ios-mac-parity/iphone-accessibility-inbox.png) · [Bark 本机测试](images/ios-mac-parity/iphone-bark-test.png)
- [批量操作后的未选邮件](images/ios-mac-parity/iphone-bulk-unselected.png) · [同账号移动目标](images/ios-mac-parity/iphone-bulk-target.png) · [重启后的收藏顺序](images/ios-mac-parity/iphone-favorites-reopened.png)
- [废纸篓清空确认](images/ios-mac-parity/iphone-trash-clear-confirmation.png) · [垃圾邮件清空确认](images/ios-mac-parity/iphone-junk-clear-confirmation.png) · [转发保留原有粗体](images/ios-mac-parity/iphone-forward-quoted-html.png) · [重开后的常规设置](images/ios-mac-parity/iphone-general-reopened.png) · [重开后的代理](images/ios-mac-parity/iphone-proxy-reopened.png)

最大 Dynamic Type 模式下，XCTest 从无障碍层级找到设置、搜索、写信及邮箱操作，并读回系统「减少动态效果」已开启。

六项增量 XCTest 均通过，结果位于本机临时目录 `/tmp/simplemail-ios-mac-parity/supplement`。批量操作和收藏使用 `recheck.xcresult`，清空确认、转发引用、常规与代理使用 `acceptance.xcresult`。本机 GreenMail 在 XCTest 后独立读回文件夹、标记与转发 MIME，结果记录在 `server-acceptance.log`。

### Mac 列表裁切对照

从 `7309a6f` 导出原 Mac Swift 源码，对比当前工作区。两版用相同 Xcode 27.2、Mac Rust XCFramework 和 arm64 Debug 配置，独立 Bundle ID 各打开同一份三账号合成数据库副本。合成账户的同步暂停，使两版在同一离线状态下渲染。两版各在等待 3 秒和 7 秒的取证窗口截图。四个 PNG 的 SHA-256 都为 `6814f8ecd53db345b2c08dc1406b0cda612d253f0820e344121f13e3bae56e38`。

半个头像、仅显示发件人及主题裁切在基线已存在，等待窗口稳定后仍可复现。本轮更新两版对照截图，Mac 列表布局保留基线行为。

### 本机开发签名候选

正常工程使用本机已缓存的 Apple Development 身份与开发描述文件，产生以下候选。两份包通过 `codesign --verify --deep --strict`。Mac 签名权限与项目清单一致。iPhone 包的 application identifier 与内嵌开发描述文件匹配，架构为 arm64，最低系统为 18.0，描述文件到期时间为 2026-12-17 05:36:40 UTC。

| 候选 | 工作区内路径 | 可执行文件 SHA-256 |
| --- | --- | --- |
| Mac Release arm64／x86_64 | `apple/DerivedData/ParityMac/Build/Products/Release/SimpleMail.app` | `fc5f92de100f6e8149fa97355c438c30527ce16c54036cf6dc1e1fccad6ef9a8` |
| iPhone Debug arm64 | `apple/DerivedData/ParityiPhone/Build/Products/Debug-iphoneos/SimpleMail-iOS.app` | `17479fe8df9a86fa8cd357f8a79f83f753d5ee50415b441a0044ece0f161b2f9` |

### 模拟器原生补验

在隔离的 iPhone SE 第三代模拟器（iOS 27.2）用临时目录中的 AXe 2.2.0 直接发送触控和硬件键盘事件。使用正常写信、设置、系统 Files、草稿箱及发件箱入口，SQLite 和 GreenMail 仅用于独立读回。应用源码及签名产物哈希保持不变，两份签名候选再次通过严格校验。 [AXe 2.2.0](https://github.com/cameroncooke/AXe/releases/tag/v2.2.0)

| 路径 | 实际读回 |
| --- | --- |
| 附件缓存上限 | 点按实际数字，使用硬件键盘将 512 MB 改为 731 MB，点击「保存常规设置」后显示「已保存」。SQLite 的 `cache_limit_mb` 和重启后的字段均为 731。 [重启后的字段](images/ios-mac-parity/iphone-cache-limit-reopened.png) |
| 新增粗体与草稿恢复 | 在写信页输入一行普通文本，点按「粗体」后再输入下一行。SQLite 草稿 HTML 为 `PlainNativeProof<div><b>BoldNativeProof</b></div>`。关闭并重启后，编辑草稿页保留粗体和附件。 [写入后](images/ios-mac-parity/iphone-native-rich-attachment.png) · [重启后的草稿](images/ios-mac-parity/iphone-native-draft-reopened.png) |
| 本地 Files 导入与发送 | 选中「我的 iPhone」本地文件 `parity-native-attachment.txt` 并点击「打开」。草稿缓存副本和 GreenMail 发件人 Sent、收件人 INBOX 里的 MIME 解码附件均与源文件逐字节一致，46 字节，SHA-256 为 `953ed54b6389fd1b53f553a49cb37bb84a828626dfea5ee9c882676ddbf93500`。两处各一封，Message-ID 相同，普通文本与粗体均保留。 [系统 Files 选择](images/ios-mac-parity/iphone-native-files-selected.png) · [发送反馈](images/ios-mac-parity/iphone-native-attachment-sent.png) |

之前的 XCTest 曾无法把键盘输入送入富文本和数字字段。原生输入通过。应用共享文档目录在系统选择器中仍显示为空，合成文件放到模拟器的本地 File Provider 后可见。系统选择器日志显示「打开」按钮中央的触控未下发，按钮内部靠下的位置收到触控后应用成功导入。 [此前 Files 停留画面](images/ios-mac-parity/iphone-files-picker-limit.png)

重启的 GreenMail 最初缺少测试账号的 Sent 文件夹，发件箱报告 `No accessible Sent mailbox`，收件人尚未收到邮件。补齐隔离服务的 Sent 和 Drafts 后，在同一发件箱项重试，界面显示「邮件已发送」。只读数据库、系统触控及服务端读回分别保存在本机临时目录 `/tmp/simplemail-ios-mac-parity/native-final` 的 `sqlite-readback.log`、`files-event-delivery.log` 和 `greenmail-mime.log`。

### 实体 iPhone 待验

实机 iOS 18 和最新系统的文件提供器、外接键盘和 VoiceOver 导航，Apple 翻译语言包下载与切换、系统通知点击、首次解锁后的后台刷新，以及实际设备的 Google OAuth 与设置切换。交付范围为本地源码、应用构建、隔离模拟验证和上述取证。

后台刷新时间由 iOS 决定，锁屏时本机既有的钥匙串访问策略仍生效。独立写信窗口和 Finder 文件位置在 iPhone 上分别由写信面板、Files 与系统分享承接。Apple 提供 `BGAppRefreshTask` 和翻译会话的调度及语言包能力说明。 [Apple 后台任务](https://developer.apple.com/documentation/uikit/using-background-tasks-to-update-your-app) · [Apple TranslationSession](https://developer.apple.com/documentation/translation/translationsession)
