# SimpleMail M2（macOS MVP）推进记录

- **分支**：`m2-mvp`（基于 `m1-skeleton` `073429811677591cc6987112566cd33231073fc5`）
- **协调者**：Antigravity (AGY)
- **开发 / 评审分工**：业务代码由 Orca `codex` worker 实现，代码评审由 Orca `claude` worker 只读完成
- **范围边界**：仅 M2（macOS MVP），不提前实现 M3（会话聚合、重点/其他分流、推迟、存档规则、FTS5 分词搜索、深色模式）或 M4（iPhone 与账号同步）；禁止 `git push`，严禁读取/提交 `.env.local`。

## 切片总览

| 切片 | 内容 | 状态 | Commit SHA |
| :--- | :--- | :--- | :--- |
| **M2.1** | 存储与同步底座（Schema v1、离线队列 #1、IMAP IDLE/增量同步、Gmail 200 初始化 + `historyId`） | 已完成 | `65be835` |
| **M2.2** | `simplemail-mime` 安全净化（编码修复、`ammonia`、追踪检测、`lol_html` 分块）+ 按需附件下载与缓存 | 已完成 | `82d410f` |
| **M2.3** | 按需翻译（Apple/DeepL/LLM、离线缓存 #3、提示注入安全 #4）、草稿 60s 节流 #5、发件箱/Recall #2、系统通知 + Bark #6 | 进行中 | - |
| **M2.4** | `simplemail-ffi` 完整绑定 + `xtask build-apple` + macOS SwiftUI 三栏 UI / 写信 / 设置中心 / 菜单栏 / 快捷键 | 待开始 | - |

## 新增依赖记录

| 切片 | Crate | 版本（Cargo.toml / Cargo.lock） | 用途 |
| :--- | :--- | :--- | :--- |
| M2.1 | `rusqlite`（`bundled`） | `0.37` / `0.37.0` | SQLite WAL、Schema v1 迁移与 FTS5 建表 |
| M2.1 | `serde_json` | `1` / `1.0.157` | Schema JSON 字段、Gmail API、队列 payload 序列化 |
| M2.1 | `socket2` | `0.6` / `0.6.5` | IMAP 连接 TCP keepalive |
| M2.2 | `ammonia` | `4` / `4.2.6` | HTML 白名单安全净化与译文二次净化 |
| M2.2 | `lol_html` | `2` / `2.9.0` | 语义块 `data-sm-blk` 切分、内联占位符提取与追踪检测 |
| M2.2 | `encoding_rs` | `0.8` / `0.8.44` | GB18030 / GBK / Big5 等老旧编码解码 |
| M2.2 | `chardetng` | `0.1` / `0.1.17` | 缺失/错标字符集自动检测 |
| M2.2 | `sha2` | `0.10` / `0.10.9` | 译文 `content_hash`、CID 键与缓存路径哈希 |

## 架构说明与偏差记录

- **SQLite 存储层与 `MailProvider` 归属**：按 M2.1 切片任务要求及避免 `simplemail-proto -> simplemail-core` 循环依赖，SQLite Schema v1 存储层（`store`）与 `MailProvider` trait（`provider`）放在 `simplemail-core` 内；`simplemail-proto` 实现 IMAP/Gmail provider。
- **内联 CID URL 格式**：使用 `sm-cid://<sha256(normalized_cid)>`（64 位十六进制哈希）替代原始 `Content-ID`，杜绝大小写折叠与路径/URL 注入；M2.4 `WKURLSchemeHandler` 按当前阅读邮件上下文查表返回本地缓存字节。
- **M2.4 需接线的遗留小项**：在同步/队列删除消息时接入 `LocalCache::prune_orphans` 清理孤立缓存文件；macOS 附件下载落地启用 `LSFileQuarantineEnabled` 或设置 `com.apple.quarantine` 隔离属性。

## 切片详细日志

### M2.1 存储与同步底座（Commit `65be835`）
- **开发与评审闭环**：Codex 初版 → Claude `CHANGES_REQUESTED`（B1 + M1–M8）→ Codex 第 1 轮修复 → Claude `CHANGES_REQUESTED`（B2）→ Codex 第 2 轮修复（B2 + m1/m2/m6）→ Claude 终审 **`APPROVE_WITH_MINOR`**。
- **本地门禁结果**：`fmt` / `clippy -D warnings` / 38 项 workspace 测试 / 2 项 GreenMail 集成测试全部通过。

### M2.2 MIME 安全净化与附件（Commit `82d410f`）
- **开发与评审闭环**：Codex 初版 → Claude `CHANGES_REQUESTED`（B1 + M1–M4）→ Codex 第 1 轮修复 → Claude `CHANGES_REQUESTED`（R1 + R2）→ Codex 第 2 轮修复（R1/R2 + m-a/m-d/m-h/n-a）→ Claude 终审 **`APPROVE_WITH_MINOR`**（无 Blocker / Major；Claude 独立运行 50,000 份随机 HTML / 39,448 块 fuzz 确认零 XSS/链接/图片/脚本注入）。
- **本地门禁结果**：
  - `cargo fmt --manifest-path rust/Cargo.toml --all --check`：通过
  - `cargo clippy --manifest-path rust/Cargo.toml --locked --workspace --all-targets -- -D warnings`：通过
  - `cargo test --manifest-path rust/Cargo.toml --locked --workspace`：61/61 通过（`simplemail-core` 19 + `cache` 4、`simplemail-mime` 13、`simplemail-proto` 16 + `gmail_sync` 9；3 项 GreenMail 集成测试另跑）
  - `./rust/test-greenmail.sh`：3/3 通过（新增 `greenmail_m22_on_demand_body_cid_and_attachment` 验证 `BODYSTRUCTURE` 按节拉取正文、内联 CID 缓存与按需下载附件）

### M2.3 翻译、发件箱/Recall 与通知引擎
- 状态：准备启动 Codex 实现。
