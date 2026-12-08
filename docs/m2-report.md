# SimpleMail M2（macOS MVP）验收报告

- **目标分支**：`m2-mvp`（自 `m1-skeleton` `0734298` 切出；`main` `a050f8b` 与 `m1-skeleton` `0734298` 未改动）
- **实现提交**：M2.1 `65be835` → M2.2 `82d410f` → M2.3 `134875a` → M2.4 `4e3d454` → 真机签名验证与沙箱修复（见 [m2-macos-real-device-verification.md](m2-macos-real-device-verification.md)）
- **本地验证环境**：macOS 27.2.1（Build `26B131`）、Xcode 27.2（`27B52`）、Rust 1.94.0、Docker 29.8.2（GreenMail `2.1.17`）
- **交付边界说明**：
  - **本地测试结果**：下表与各验收项均在当前 `m2-mvp` 工作树实跑通过；
  - **远端推送**：**无**（按安全边界要求禁止 `git push`，所有提交均保留在本地 `m2-mvp`）；
  - **已部署行为**：**无**（未向真实邮箱发送 `--example smoke`、未读取 `.env.local`、未安装签名的生产应用）。

---

## 1. 本地全量构建与自动化测试门禁

在 `m2-mvp` 代码提交 `4e3d454` 上完整复跑全部门禁命令（均从仓库根目录运行）：

| 命令 | 结果 | 关键产出与数据 |
| :--- | :--- | :--- |
| `cargo fmt --manifest-path rust/Cargo.toml --all --check` | **PASS**（exit 0） | 零格式差异 |
| `cargo clippy --manifest-path rust/Cargo.toml --locked --workspace --all-targets -- -D warnings` | **PASS**（exit 0） | 零警告（覆盖全部 7 个 Rust crate 及全部测试目标） |
| `cargo test --manifest-path rust/Cargo.toml --locked --workspace` | **PASS**（exit 0） | **84 passed, 0 failed**（`simplemail-core` 27 + `cache` 4、`simplemail-ffi` 3、`simplemail-mime` 13、`simplemail-notify` 5、`simplemail-proto` 16 + `gmail_sync` 11、`simplemail-translate` 5；7 项 GreenMail 测试由专用脚本执行） |
| `./rust/test-greenmail.sh` | **PASS**（exit 0） | **7 passed, 0 failed**（13.24s；容器与临时证书均已自动清理） |
| `cargo xtask build-apple` | **PASS**（exit 0） | 生成 `SimpleMailCoreFFI.xcframework`（`lipo -archs` = `x86_64 arm64`）与 `SimpleMailCore.swift` |
| `xcodebuild ... -configuration Debug ... ARCHS='arm64 x86_64' ONLY_ACTIVE_ARCH=NO CODE_SIGNING_ALLOWED=NO build` | **PASS**（exit 0） | `** BUILD SUCCEEDED **`；Swift 6 严格并发零报错零警告；产物含 `x86_64 arm64`，部署目标 macOS 26.0 |
| `xcodebuild ... -configuration Release ... ARCHS='arm64 x86_64' ONLY_ACTIVE_ARCH=NO CODE_SIGNING_ALLOWED=NO build` | **PASS**（exit 0） | `** BUILD SUCCEEDED **`；Swift 6 严格并发零报错零警告；产物含 `x86_64 arm64` |

补充本机真机签名与专项探针验证（详见 [m2-macos-real-device-verification.md](m2-macos-real-device-verification.md)）：
- **Personal Team 双架构签名与权限校验（PASS）**：使用本机 `Apple Development`（Team `JVPSV9AASN`）完成 Debug/Release 双架构签名构建，`codesign --verify --deep --strict` 全通过；`Build.xcconfig` 已配置 `CODE_SIGN_INJECT_BASE_ENTITLEMENTS[config=Release] = NO`，经 `apple/test-signed-entitlements.py` 确认 Debug 仅含三项沙箱权限 + `get-task-allow`（支持 LLDB），Release 严格仅含三项沙箱权限。
- **真实签名 App 启动与零崩溃日志（PASS；锁屏限制项见第 3 节）**：真实签名 Debug / Release `SimpleMail.app` 均拉起 `SimpleMail` 主窗（`942 × 784`）并正常退出，`DiagnosticReports` 零崩溃；因当前 Mac 处于锁屏态（`CGSSessionScreenIsLocked=1`），关闭主窗退入菜单栏常驻待解锁前台实测。
- **Debug → Release 跨重编钥匙串无弹框（PASS）**：在 `SecKeychainSetUserInteractionAllowed(false)` 下完成 Debug 写入 → Release 读取删除 → Debug 核空，全程 0 授权弹窗。
- **App Sandbox 附件隔离属性（PASS，实机发现并修复）**：实机复现 App Sandbox 下对未打标附件直接调用 `setxattr` 亦报 `EPERM`，已将 `QuarantineHelper.swift` 切换为 Foundation 官方 `URLResourceValues.quarantineProperties`（`kLSQuarantineTypeEmailAttachment`），经签名沙箱探针 `apple/tests/QuarantineProbe.swift` 验证：已带内核 `0086;...` 隔离属性的文件原样保留，未打标文件成功写入 `0081;...` 且零 `EPERM`；`QuickLookPreview` 正常装载预览项并在离窗时清理 `dataSource`/`delegate`（前台面板隐藏待解锁前台复测）。
- **macOS 26 `Translation.framework` 实测（PARTIAL）**：真实查询 `en → zh-Hans` 与 `zh-Hans → en` 均返回 `.supported`（本机未预装语言包），经 UniFFI 准确透传 `MailError.LanguagePackMissing` 至设置页 `.translationTask` 入口；`.installed` 离线端侧翻译输出待下载语言包后复验。
- **真实子进程 `SIGKILL` (`kill -9`) Recall 崩溃恢复（PASS）**：在 5 秒 Recall 倒计时内对真实子进程发 `SIGKILL`，到点后拉起新进程对接同一 SQLite 与本地 GreenMail，独立 IMAP 核对收件箱 1 封、Sent 1 份、`state='sent'` 且已清理 `.eml`。
- **真实 `WKWebView` 引擎级 CSP / `sm-cid://` / 原位译文切换（PASS）**：实测默认 `csp_blocked` 下本地回环追踪服务端收到 **0 次**额外请求/连接（并触发 WebKit `img-src` `securitypolicyviolation`），`sm-cid://` 加载 3×2 真实 PNG，原位译文切换零新增链接/图片且恢复精确原 DOM；`RichComposeWebView` 阻断远程图片、粘贴降为纯文本并拒绝 `javascript:` 链接。
- **HTML 净化与译文防注入 Fuzz（PASS）**：Claude 独立运行 50,000 份随机 HTML 文档 / 39,448 语义块及全套 XSS/mXSS/CSS 逃逸探针，确认零逃逸、零新增链接或图片。

---

## 2. M2 六项验收标准逐条核对

严格对齐 `architecture_and_spec.md` §2.4：

### 验收 #1：断网时标记已读、移动共 20 封，联网后 1 分钟内服务器状态与本地一致
- **本地自动验证结果（PASS）**：
  - `simplemail-core`：`queue::tests::offline_twenty_ops_recover_in_fifo_with_new_uids_and_account_limit` 验证断网入队 20 条操作（标记已读/未读 + 跨文件夹移动）、乐观更新本地状态、相反操作抵消、按单封严格 FIFO 串行且跨邮件受连接池上限约束、重连立即唤醒收敛；配套覆盖跨端移动永久错误恢复与重复行合并、崩溃重启 `running` 恢复等 19 项队列回归。
  - `simplemail-proto`（Gmail HTTP Mock）：`twenty_offline_gmail_operations_converge_on_reconnect` 验证 20 条 Gmail 离线操作重连收敛。
  - **GreenMail 实容器回归**：`greenmail_m2_queue_incremental_idle_and_relocation` 对真实 IMAP 服务器离线入队 20 封标记已读与移动操作，重连排空队列后通过独立 IMAP 连接核对全部 20 封的服务器文件夹归属、UID 与 `\Seen` 标志与本地 SQLite 100% 一致（耗时 < 15 秒，远低于 1 分钟）。
  - macOS App 层通过 `NWPathMonitor` 监听网络恢复并自动调用 `engine.onNetworkOnline()`。
- **需人工真机 / 真实账号手测项**：
  - 在真实 QQ / 163 / iCloud / Gmail 账号上拔网线或断 Wi-Fi 批量标记已读与移动 20 封，恢复网络后于网页端核对 1 分钟内状态一致。

### 验收 #2：Recall 倒计时内强制退出 App，重启后邮件发出且只发 1 次
- **本地自动验证结果（PASS）**：
  - `simplemail-core`：`m23_tests::waiting_outbox_survives_runner_abort_and_database_reopen` 在真实文件型 SQLite 上入队带 Recall 倒计时的邮件，倒计时期间中止 `OutboxRunner` 并关闭数据库（模拟强退），越过 `send_after` 后重新打开数据库与新 Runner，验证邮件自动发出且仅发送 1 次；`outbox_recall_claim_recovery_and_failed_actions_are_guarded` 覆盖倒计时撤回恢复草稿、抢占互斥、崩溃在 `sending` 状态时按 `Message-ID` 回查 `Sent` 不重复发送。
  - `simplemail-ffi`：`tests::account_validation_and_offline_send_link_a_recallable_draft` 验证 FFI `send_message` 始终关联持久化 `draft_id` 且 Recall 返回草稿供编辑器还原。
  - **GreenMail 实容器回归**：`greenmail_m23_restarts_waiting_outbox_and_delivers_one_smtp_and_sent_copy` 模拟强退重启后通过真实 SMTP + IMAP 投递，独立核对收件箱恰好 1 封、Bcc 私有信封不泄漏、`Sent` 恰好 1 份且持久化 `sent_autosave`；`greenmail_m23_unconfirmed_sent_copy_never_retries_accepted_smtp` 确认 SMTP 2xx 后即使 Sent 回查未确认也标记 `sent`（仅 Toast 提示），绝不诱导重复发信。
- **需人工真机 / 真实账号手测项**：
  - 在 macOS App 中点发送出现底部倒计时条时 `⌘Q` 或 `kill -9` 强退 App，等待超过倒计时秒数后重启 SimpleMail，确认目标邮箱收到且仅收到 1 封，且「已发送」恰好 1 份（含 QQ 延迟保存场景）。

### 验收 #3：翻译过的邮件在断网后仍能切换翻译 / 原文
- **本地自动验证结果（PASS）**：
  - `simplemail-translate`：`router::apple_ordered_pure_text_skip_offline_cache_and_language_pack_error` 验证在线翻译后写入 SQLite `translation_cache`（键含 `message_id`、`content_hash`、`target_lang`、`engine_key`），关闭/断开模拟服务端后再次翻译直接命中本地缓存（`from_cache == true`，零网络调用），且更换模型、提示词或主题开关时不会误命中旧缓存。
  - `MailWebView.swift` 在原位替换 `[data-sm-blk="N"]` 前将原始 DOM 快照保存在 JS 内存 `window.__smOrig`，点击「🌐 查看原文」零网络即时还原；再次点击「🌐 翻译」从本地缓存秒级加载。
- **需人工真机 / 真实账号手测项**：
  - 在 macOS App 阅读区翻译一封英文邮件，断开本机网络后反复点击「🌐 查看原文 / 🌐 翻译」（以及重启 App 后断网再次点击翻译），确认主题与正文均可无感切换。

### 验收 #4：翻译安全用例：正文含提示注入的邮件经 LLM 翻译后，不出现原文之外的链接或图片
- **本地自动验证结果（PASS）**：
  - `simplemail-translate`：`router::llm_prompt_injection_cannot_create_html_attributes_or_urls` 通过本地 OpenAI 兼容 Mock 服务端模拟遭提示注入劫持的 LLM，返回包含钓鱼 `<a href="https://phish.evil">`、追踪 `<img src="https://evil.track/px.gif">`、`<script>`、`<iframe>`、带属性占位符 `<t0 href="...">` 及错乱嵌套标签的恶意响应，断言端到端结果仅保留原文链接，零新增 `<a>`/`<img>`、零脚本/事件属性；主题亦以纯文本 `Text(verbatim:)` 渲染。
  - `simplemail-mime`：`mime_security` 13 项回归 + Claude 50,000 文档 / 39,448 块 fuzz 全面验证占位符校验、异常回退纯文本转义与 `ammonia` 二次净化。
- **需人工真机 / 真实账号手测项**：
  - 配置真实 OpenAI 兼容 LLM 或本地 Ollama，向测试邮箱发送含提示注入指令的邮件并在 App 中触发翻译，肉眼及 Web Inspector 检查渲染 DOM 无新增链接或图片。

### 验收 #5：持续编辑草稿时，远端草稿每分钟最多上传 1 次
- **本地自动验证结果（PASS）**：
  - `simplemail-core`：`m23_tests::continuous_draft_edits_throttle_and_flush_latest_version` 在暂停时钟下每 2 秒持续保存本地草稿共 130 秒，验证远端 `upsert_remote_draft` 仅触发 2 次且相邻间隔 `>= 60s`，关闭写信面板时 `flush_on_close` 立即上传最终版本；`draft_restart_honors_last_attempt_and_retries_with_backoff` 验证重启后持久化 `last_upload_at` 依然遵守 60 秒节流。
  - `simplemail-proto`（Gmail Mock）：`gmail_updates_and_recovers_drafts_and_sends_with_bcc` 验证 `POST drafts` → `PUT drafts/{id}` → 404 重建 → `DELETE drafts/{id}` 及大附件媒体上传。
  - **GreenMail 实容器回归**：`greenmail_m23_draft_updates_expunge_only_previous_version` 验证 IMAP 多次草稿更新后服务器 Drafts 目录仅保留最新 1 份（含带/不带 `UIDPLUS` 及存在其他 `\Deleted` 邮件的场景，且旧版本清理失败时绝不丢失新 `remote_ref`）。
- **需人工真机 / 真实账号手测项**：
  - 在 macOS App 写信区连续打字编辑草稿 2–3 分钟，在网页版 Gmail / QQ / 163 草稿箱观察远端更新频率不超过每分钟 1 次，且关闭写信页后最终内容落盘。

### 验收 #6：IMAP 新邮件到达后 10 秒内触发系统通知和 Bark 推送，Gmail 在轮询间隔 + 10 秒内；重启 App 不重复推送；首次添加账户不推送历史邮件
- **本地自动验证结果（PASS）**：
  - **GreenMail 实容器回归**：`greenmail_m23_idle_notifies_after_initial_sync_without_plaintext_bark` 验证首次同步导入历史邮件触发 **0 条**通知；完成后由另一连接追加新邮件，IMAP `IDLE` + `NotificationDispatcher` 在 **< 10 秒**内同时触发 `SystemNotificationSink` 与本地 Bark Mock 服务端，且抓包断言 HTTP 报文中不含明文主题/发件人（使用 AES-256-CBC 加密并独立验明与 OpenSSL/Bark 官方向量一致）。
  - `simplemail-proto`（Gmail Mock）：`gmail_poll_notifies_new_unread_mail_after_silent_200_message_import` 验证 200 封历史导入 **0 通知**，随后 `history.list` 轮询到达新邮件后在轮询间隔 + < 1 秒内触发系统通知与加密 Bark。
  - `simplemail-notify`：`filters_and_atomic_claim_prevent_initial_flood_and_restart_duplicates` 验证 `messages.notified_at` 原子抢占在重启数据库并重放事件后 **0 重复推送**，并覆盖跨午夜免打扰时段、屏蔽发件人、按账户开关与仅重点过滤；`listener_rescans_after_lag_and_survives_a_failed_batch` 覆盖监听容错与滞后补扫。
- **需人工真机 / 真实账号手测项**：
  - 使用 Personal Team 签名运行 `SimpleMail.app`，授权 macOS 系统通知权限，配置真实自建 Bark Server URL / Device Key / 加密密钥并测试「发送测试推送」。
  - 首次添加真实 IMAP（QQ/163/iCloud）和 Gmail 账户，确认历史邮件不刷屏通知；再向其发测试信，确认 IMAP 10 秒内、Gmail 轮询间隔 + 10 秒内收到 macOS 通知和 iPhone Bark 加密推送；点击 macOS 通知确认拉起并定位邮件；重启 App 确认不重复推送。

---

## 3. 其余需人工真机复验的 macOS 交互清单

本机签名、钥匙串跨重编、沙箱附件隔离、`SIGKILL` Recall 恢复与 `WKWebView` CSP/CID/译文切换已完成真机实测（见 [m2-macos-real-device-verification.md](m2-macos-real-device-verification.md)）；下列依赖解锁前台 GUI、系统语言包下载或真实外部账号/手机的项留待人工走查：

1. **真实服务商收发冒烟（§2.5）**：QQ、163（含 RFC 2971 `ID`）、iCloud（SMTP 587 STARTTLS）、Gmail（OAuth2 `ASWebAuthenticationSession` + SOCKS5 代理 + 第 7 天 refresh token 续签验证）的文件夹同步、移动、删除、草稿与发信，以及真实自建 Bark 推到 iPhone 实机接收。
2. **Apple 端侧翻译语言包下载（`.installed` 分支）**：在「设置 → 翻译」选择 Apple 本地引擎点击「测试翻译」，确认系统 `.translationTask` 弹出语言包下载面板，安装后阅读区端侧离线翻译与断网切原文正常。
3. **解锁前台的 macOS 桌面交互细节**（本次自动化实测期间本机锁屏 `CGSSessionScreenIsLocked=1`）：
   - 关闭主窗口退入菜单栏图标常驻、最小化后点击菜单栏还原不重复开窗；
   - 阅读区外链图片/追踪拦截提示条（「显示图片」与「始终信任此发件人」）；
   - 附件按需下载、`Space` 前台 QuickLook 预览及面板隐藏、直接拖拽到 Finder/桌面；
   - 写信区 `↗` 弹出多窗口、富文本格式栏、`⌘V` 粘贴 Retina 截图内联发送（`multipart/related` `cid:`）、收件人胶囊自动补全；
   - 侧边栏收藏夹拖拽排序、同账户邮件拖拽移动与跨账户拒绝、全套单键快捷键（`J/K/C/R/A/F/E/U/S/T/Space`）在输入焦点时正确禁用。

---

## 4. 已知非阻塞 Minor 记录（留待后续迭代优化）

四轮 Claude 评审收敛后 **0 Blocker、0 Major**，以下非阻塞 Minor 已记录备查：
- `AppStore.refresh()` 在事件合并（80ms）后执行全量刷新，超大邮箱首次同步期间可按事件类型细化为增量刷新并增加草稿/发件箱 `COUNT(*)` 轻量查询；
- 写信粘贴的临时附件副本目录（`compose-files/`）可在发送完成/放弃草稿后加入自动清理；
- 独立弹出写信窗口发送邮件时，若主窗口已关闭，Recall 撤回条目前仅挂载在主窗口，可补充到独立窗口或菜单栏菜单；
- 独立账户的「草稿」文件夹同时展示本地草稿与远端已同步草稿副本，后续可按 `remote_ref` / `X-SimpleMail-Draft-Id` 做视图合并去重；
- IMAP 无 `MOVE`+`UIDPLUS` 时的非原子 `COPY` 断线重试潜在重复风险，及 IMAP 单次大附件下载的逐读空闲超时可继续细化。
