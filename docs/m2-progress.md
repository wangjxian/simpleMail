# SimpleMail M2（macOS MVP）推进记录

- **分支**：`m2-mvp`（基于 `m1-skeleton` `073429811677591cc6987112566cd33231073fc5`；`main` 与 `m1-skeleton` 保持原样，未执行 `git push`）
- **协调者**：Antigravity (AGY)
- **开发 / 评审分工**：业务代码全部由 Orca `codex` worker 实现，代码评审全部由 Orca `claude` worker 只读完成
- **范围边界**：严格收敛在 M2（macOS MVP），未提前实现 M3（会话聚合、重点/其他分流、推迟、存档规则、FTS5 分词搜索、深色模式）或 M4（iPhone 与账号同步）；未读取或提交 `.env.local`，未执行针对真实邮箱的 `--example smoke`。

## 切片总览

| 切片 | 内容 | 状态 | Commit SHA |
| :--- | :--- | :--- | :--- |
| **M2.1** | 存储与同步底座（Schema v1、离线队列 #1、IMAP IDLE/增量同步、Gmail 200 初始化 + `historyId`） | 已完成 | `65be835` |
| **M2.2** | `simplemail-mime` 安全净化（编码修复、`ammonia`、追踪检测、`lol_html` 分块）+ 按需附件下载与缓存 | 已完成 | `82d410f` |
| **M2.3** | 按需翻译（Apple/DeepL/LLM、离线缓存 #3、提示注入安全 #4）、草稿 60s 节流 #5、发件箱/Recall #2、系统通知 + Bark #6 | 已完成 | `134875a` |
| **M2.4** | `simplemail-ffi` 完整绑定 + `xtask build-apple` + macOS SwiftUI 三栏 UI / 写信 / 设置中心 / 菜单栏 / 快捷键 | 已完成 | `4e3d454` |

## 新增依赖记录

| 切片 | Crate | 版本（Cargo.toml / Cargo.lock） | 用途 |
| :--- | :--- | :--- | :--- |
| M2.1 | `rusqlite`（`bundled`） | `0.37` / `0.37.0` | SQLite WAL、Schema 迁移与 FTS5 建表 |
| M2.1 | `serde_json` | `1` / `1.0.157` | Schema JSON 字段、Gmail API、队列 payload 序列化 |
| M2.1 | `socket2` | `0.6` / `0.6.5` | IMAP 连接 TCP keepalive |
| M2.2 | `ammonia` | `4` / `4.2.6` | HTML 白名单安全净化与译文二次净化 |
| M2.2 | `lol_html` | `2` / `2.9.0` | 语义块 `data-sm-blk` 切分、内联占位符提取与追踪检测 |
| M2.2 | `encoding_rs` | `0.8` / `0.8.44` | GB18030 / GBK / Big5 等老旧编码解码 |
| M2.2 | `chardetng` | `0.1` / `0.1.17` | 缺失/错标字符集自动检测 |
| M2.2 | `sha2` | `0.10` / `0.10.9` | 译文 `content_hash`、CID 键与缓存路径哈希 |
| M2.3 | `whatlang` | `0.16` / `0.16.4` | 翻译源语言自动检测 |
| M2.3 | `uuid`（`v4`） | `1` / `1.29.3` | 唯一 RFC 5322 Message-ID 生成 |
| M2.3 | `aes` | `0.8` / `0.8.4` | Bark 加密推送 AES 块密码 |
| M2.3 | `cbc`（`alloc`） | `0.1` / `0.1.2` | Bark AES-128/256-CBC PKCS7 加密 |
| M2.3 | `aes-gcm` | `0.10` / `0.10.3` | Bark AES-128/256-GCM 认证加密 |
| M2.3 | `rand` | `0.8` / `0.8.8` | Bark 高熵随机 IV 生成 |
| M2.4 | （无新增 crate） | `Cargo.lock` 仅新增 `simplemail-ffi` 对现有锁文件 crate（含 `async-trait`）的依赖边 | UniFFI 0.33 异步外部回调接口与全功能 FFI 接线 |

## 架构说明与偏差记录

- **SQLite 存储层与 `MailProvider` 归属**：为避免 `simplemail-proto -> simplemail-core` 循环依赖，SQLite 存储层（`store`）与 `MailProvider` trait（`provider`）放在 `simplemail-core` 内；`simplemail-proto` 实现 IMAP/Gmail provider。
- **Schema 增量迁移（v1 → v2）**：M2.3 在完全保留 Schema v1 所有表与列的前提下，通过 `schema_m23.sql`（`user_version` 事务迁移）增量添加草稿节流元数据列与 `outbox.envelope_json`（持久化 SMTP Bcc 信封以支持崩溃重启安全重发）。
- **内联 CID URL 格式**：使用 `sm-cid://<sha256(normalized_cid)>`（64 位小写十六进制）替代原始 `Content-ID`，彻底规避大小写折叠与路径/URL 注入；`WKURLSchemeHandler` 严格限定在当前阅读邮件上下文内通过 Rust 读取缓存字节。
- **草稿上传策略**：持续编辑时按 60 秒节流（每分钟最多上传 1 次，满足验收 #5），离开写信界面时立即 flush 最新版本。
- **附件沙箱隔离属性**：启用 `LSFileQuarantineEnabled = YES`，`QuarantineHelper` 先通过 `getxattr(..., XATTR_NOFOLLOW)` 保留内核自动写入的 `0086;...` 沙箱隔离属性，仅在缺失（`ENOATTR`）时通过 Foundation `URLResourceValues.quarantineProperties`（`kLSQuarantineTypeEmailAttachment`）写入并复检，避免 App Sandbox 下直接 `setxattr` 触发 `EPERM`。
- **签名权限配置**：`Build.xcconfig` 设置 `CODE_SIGN_INJECT_BASE_ENTITLEMENTS[config=Release] = NO`，保留 Debug 的 `com.apple.security.get-task-allow` 以支持 LLDB 调试，同时确保 Release 严格仅含三项沙箱权限。

## 切片详细日志

### M2.1 存储与同步底座（Commit `65be835`）
- **评审闭环**：Codex 初版 → Claude `CHANGES_REQUESTED`（B1 + M1–M8）→ Codex 第 1 轮修复 → Claude `CHANGES_REQUESTED`（B2）→ Codex 第 2 轮修复（B2 + m1/m2/m6）→ Claude 终审 **`APPROVE_WITH_MINOR`**。
- **门禁**：`fmt` / `clippy` / 38 项 workspace 测试 / 2 项 GreenMail 测试全过。

### M2.2 MIME 安全净化与附件（Commit `82d410f`）
- **评审闭环**：Codex 初版 → Claude `CHANGES_REQUESTED`（B1 + M1–M4）→ Codex 第 1 轮修复 → Claude `CHANGES_REQUESTED`（R1 + R2）→ Codex 第 2 轮修复（R1/R2 + m-a/m-d/m-h/n-a）→ Claude 终审 **`APPROVE_WITH_MINOR`**（独立运行 5 万份随机 HTML / 39,448 块 fuzz 零注入）。
- **门禁**：`fmt` / `clippy` / 61 项 workspace 测试 / 3 项 GreenMail 测试全过。

### M2.3 翻译、发件箱/Recall 与通知引擎（Commit `134875a`）
- **评审闭环**：Codex 初版 → Claude `CHANGES_REQUESTED`（0 Blocker、MAJ-1..MAJ-3）→ Codex 第 1 轮修复（MAJ-1..MAJ-3 + m1–m8/n1/n2/n6）→ Claude 复审 **`APPROVE_WITH_MINOR`**。
- **门禁**：`fmt` / `clippy` / 79 项 workspace 测试 / 7 项 GreenMail 测试全过。

### M2.4 UniFFI 绑定与 macOS SwiftUI 完整 UI（Commit `4e3d454`）
- **评审闭环**：Codex 初版 → Claude `CHANGES_REQUESTED`（B1 沙箱 `setxattr EPERM` + M1 粘贴截图超 2 MiB 静默纯文本降级）→ Codex 第 1 轮修复（B1 + M1 外发 `multipart/related` `cid:` + 11 项高价值 Minor：多线程 Tokio Runtime、QuickLook 防悬空指针、翻译代理配置、非阻塞账户启动、`empty_folder` 角色守卫、冷启动通知代理与窗口还原、可识别 Token 列表、拖拽 UTType 声明等）→ Claude 复审 **`APPROVE_WITH_MINOR`**。
- **最终全量门禁（Commit `4e3d454`）**：`fmt` / `clippy` / **84 项** workspace 测试 / **7 项** GreenMail 集成测试 / `cargo xtask build-apple` / macOS 26 Swift 6 双架构（`arm64 x86_64`）Debug 与 Release 构建全部通过。详见 [docs/m2-report.md](m2-report.md)。
