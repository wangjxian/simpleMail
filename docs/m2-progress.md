# SimpleMail M2（macOS MVP）推进记录

- **分支**：`m2-mvp`（基于 `m1-skeleton` `073429811677591cc6987112566cd33231073fc5`）
- **协调者**：Antigravity (AGY)
- **开发 / 评审分工**：业务代码由 Orca `codex` worker 实现，代码评审由 Orca `claude` worker 只读完成
- **范围边界**：仅 M2（macOS MVP），不提前实现 M3（会话聚合、重点/其他分流、推迟、存档规则、FTS5 分词搜索、深色模式）或 M4（iPhone 与账号同步）；禁止 `git push`，严禁读取/提交 `.env.local`。

## 切片总览

| 切片 | 内容 | 状态 | Commit SHA |
| :--- | :--- | :--- | :--- |
| **M2.1** | 存储与同步底座（Schema v1、离线队列 #1、IMAP IDLE/增量同步、Gmail 200 初始化 + `historyId`） | 已完成 | `65be835` |
| **M2.2** | `simplemail-mime` 安全净化（编码修复、`ammonia`、追踪检测、`lol_html` 分块）+ 按需附件下载与缓存 | 进行中 | - |
| **M2.3** | 按需翻译（Apple/DeepL/LLM、离线缓存 #3、提示注入安全 #4）、草稿 60s 节流 #5、发件箱/Recall #2、系统通知 + Bark #6 | 待开始 | - |
| **M2.4** | `simplemail-ffi` 完整绑定 + `xtask build-apple` + macOS SwiftUI 三栏 UI / 写信 / 设置中心 / 菜单栏 / 快捷键 | 待开始 | - |

## 新增依赖记录

| 切片 | Crate | 版本（Cargo.toml / Cargo.lock） | 用途 |
| :--- | :--- | :--- | :--- |
| M2.1 | `rusqlite`（`bundled`） | `0.37` / `0.37.0` | SQLite WAL、Schema v1 迁移与 FTS5 建表 |
| M2.1 | `serde_json` | `1` / `1.0.157` | Schema JSON 字段、Gmail API、队列 payload 序列化 |
| M2.1 | `socket2` | `0.6` / `0.6.5` | IMAP 连接 TCP keepalive |

## 架构说明与偏差记录

- **SQLite 存储层与 `MailProvider` 归属**：按 M2.1 切片任务要求及避免 `simplemail-proto -> simplemail-core` 循环依赖，SQLite Schema v1 存储层（`store`）与 `MailProvider` trait（`provider`）放在 `simplemail-core` 内；`simplemail-proto` 实现 IMAP/Gmail provider。

## 切片详细日志

### M2.1 存储与同步底座（Commit `65be835`）
- **开发与评审闭环**：Codex 初版实现 → Claude 评审 `CHANGES_REQUESTED`（B1 + M1–M8）→ Codex 第 1 轮修复 → Claude 复审 `CHANGES_REQUESTED`（新引入 B2，原 B1 与 M1–M8 均已解决）→ Codex 第 2 轮修复（B2 + m1/m2/m6）→ Claude 终审 **`APPROVE_WITH_MINOR`**（无 Blocker / Major）。
- **验收映射**：覆盖 M2 验收 #1（离线 20 封标记已读/移动队列、乐观本地更新、重连重放收敛，含单元测试、Gmail HTTP Mock 测试与 GreenMail 实容器回归）及 #6 前置（`initial_sync_done_at` 抑制首次导入通知）。
- **本地门禁结果**：
  - `cargo fmt --manifest-path rust/Cargo.toml --all --check`：通过
  - `cargo clippy --manifest-path rust/Cargo.toml --locked --workspace --all-targets -- -D warnings`：通过
  - `cargo test --manifest-path rust/Cargo.toml --locked --workspace`：38/38 通过（`simplemail-core` 19、`simplemail-proto` 12、`gmail_sync` 7；2 项 GreenMail 集成测试另跑）
  - `./rust/test-greenmail.sh`：2/2 通过（含 M1 回归 + M2.1 20 封离线重放、增量同步、IDLE EXISTS、禁用 UIDPLUS 按 Message-ID 重定位）
- **非阻塞 Minor 记录**：无 `MOVE`+`UIDPLUS` 时的非原子 `COPY` 断线重试潜在重复风险；部分单文件夹刷新持续失败时重试上限待后续优化。

### M2.2 MIME 安全净化与附件
- 状态：准备启动 Codex 实现。
