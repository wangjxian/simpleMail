# SimpleMail M3（体验闭环）验收报告

M3 开发在独立分支 `m3-polish`（基于 `main` `6b60806` / `v0.1.1`）上分 4 个切片完成，全部功能切片均经过「Codex 实现与门禁 → Claude 只读评审 → 返工收敛（0 Blocker / 0 Major）」。

## 1. 切片交付与提交记录

| 切片 | 核心产出 | Commit SHA | 评审结论 |
| --- | --- | --- | --- |
| M3.1 | 重点/其他零成本分流（发件人/域名覆盖、`has_replied` 历史回填、`List-Unsubscribe`/`Precedence` 头）、存档三态规则、IMAP/Gmail 推迟与 `SnoozeScheduler` 后台唤醒 | `ce2802f` | `APPROVE_WITH_MINOR`（0 Blocker / 0 Major） |
| M3.2 | `jieba-rs` + SQLite FTS5 中文全文检索与异步断点回填、IMAP/Gmail 远端补搜（跳过本地、支持 `has_more` 与 UTF-8 降级提示）、会话聚合与去重、完整 M3 UniFFI 导出 | `0c6b35a` | `APPROVE_WITH_MINOR`（0 Blocker / 0 Major） |
| M3.3 | macOS SwiftUI M3 全套交互：侧边栏 8 项聚合目录（含「已推迟」）、收件箱「重点/其他」与筛选、120ms 防抖全局搜索与远端补搜、5 预设推迟弹层与 `H`/`/`/`⌘F` 快捷键、首次存档询问弹窗、设置页恢复禁用存档、时间正序会话流（单实例 `WKWebView` 复用）、发件人微卡片 4 项动作与深色模式收口 | `9018a47` | `APPROVE`（0 Blocker / 0 Major / 0 Minor） |
| M3.4 | 全量回归校验、Release 1 万封中文 FTS5 压测与验收报告 | 本提交 | 全量门禁通过 |

### 新增依赖
- `jieba-rs = "0.8"`（按 `architecture_and_spec.md` §2.2.10 明确要求引入，仅此一项新增直接依赖，通过 `LazyLock<Jieba>` 进程级惰性初始化）。

---

## 2. 本地自动化构建与测试结果

在 `m3-polish` 最新代码上执行完整门禁：

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --manifest-path rust/Cargo.toml --all --check` | 通过（Exit 0） |
| `cargo clippy --manifest-path rust/Cargo.toml --locked --workspace --all-targets -- -D warnings` | 通过（Exit 0，零警告） |
| `RUST_TEST_THREADS=1 cargo test --manifest-path rust/Cargo.toml --locked --workspace` | **133 passed / 0 failed**（`simplemail-core` 50、`cache` 5、`simplemail-ffi` 10、`mime_security` 15、`simplemail-notify` 1+5、`simplemail-proto` 23、`gmail_sync` 15、`simplemail-translate` 2+7；9 项 GreenMail 容器用例由专用脚本运行） |
| `cargo test --manifest-path rust/Cargo.toml --locked --release -p simplemail-core ten_thousand -- --nocapture` | 通过（详见 §3 验收 #1） |
| `./rust/test-greenmail.sh` | **9 / 9 通过**（Docker GreenMail 2.1.17，覆盖 M1–M2 既有回归、M3.1 命名空间/分隔符感知的 `SimpleMail/Snoozed` 与 `Archive` 创建及唤醒标未读、M3.2 IMAP `SEARCH CHARSET UTF-8` 与打开缓存命中） |
| `cargo xtask build-apple` | 通过（生成 `arm64 + x86_64` 通用 XCFramework 与 Swift 绑定） |
| `xcodebuild ... -configuration Debug ... CODE_SIGNING_ALLOWED=NO build` | 通过（`** BUILD SUCCEEDED **`，Swift 6 严格并发零警告） |
| `xcodebuild ... -configuration Release ... ARCHS='arm64 x86_64' ONLY_ACTIVE_ARCH=NO CODE_SIGNING_ALLOWED=NO build` | 通过（`** BUILD SUCCEEDED **`，`lipo -archs` 确认 `x86_64 arm64`） |

---

## 3. 对照 `architecture_and_spec.md` §2.4 M3 验收标准

### 验收 #1：本地 1 万封邮件时，两字中文词搜索 < 30 ms（Apple Silicon Mac）
- **本地自动验证结果（PASS）**：
  - Release 实测（`searches_two_character_chinese_keywords_in_ten_thousand_messages`）：
    - **`发票`**：中位 **1.865 ms**，最大 **2.408 ms**（588 条命中，校验结果集合与时间序完整）
    - **`会议`**：中位 **1.340 ms**，最大 **2.099 ms**（434 条命中）
  - Debug 模式下亦在 5.3–7.3 ms，远低于 30 ms 阈值；同时覆盖 3 字及以上中文子串（`子发票`、`报销单`、`年发票`、`人民共和国`）、前缀英文（`contrac`）、半输入邮箱（`alice.smith@example`）、FTS5 特殊字符转义防注入、级联删除清理与非阻塞后台断点回填（7 万封库打开 0.9 ms）。
- **需人工真机手测项**：
  - 在真实账户大邮箱里用 `⌘F` / `/` 连续输入中文关键词与组合过滤胶囊（`含附件` / `仅未读` / `当前账户`），体感确认 120ms 防抖无闪烁；点击底部「在服务器中继续搜索更早邮件」验证 Gmail `q=` 与国内 IMAP（QQ / 163 / iCloud）对中文 `SEARCH CHARSET UTF-8` 的返回或友好提示。

### 验收 #2：推迟到点后 1 分钟内邮件回到收件箱、标为未读并通知；App 没运行时，下次启动立即补处理
- **本地自动验证结果（PASS）**：
  - `SnoozeScheduler` 与 `QueueProcessor` 单元测试验证：到点 5 秒内自动移回收件箱、标为未读、经 `NotificationDispatcher` 触发系统通知与加密 Bark（遵守免打扰、按账户开关、仅重点与去重，不重推）；App 重启时立即补处理所有 `wake_at <= now` 的过期推迟；对已推迟邮件执行移动/归档/删除会在同一事务取消推迟，且已移入垃圾/已删除的邮件不会被误唤醒。
  - GreenMail 实容器回归（`greenmail_m31_creates_snoozed_and_archive_moves_and_wakes_unread`）与 Gmail Mock 回归验证远端 `SimpleMail/Snoozed` 文件夹/标签创建、移动、中间同步及到期唤醒全链路。
- **需人工真机手测项**：
  - 使用 Personal Team 签名启动 `SimpleMail.app`，对真实邮箱邮件按 `H` 选择自定义时间（2 分钟后），验证：① 保持 App 打开时到点 1 分钟内回到收件箱、标为未读并弹出系统通知/Bark；② 另一封设到点前退出 App，过期后重新打开 App，确认启动后立即补处理回流并通知。

### 验收 #3：没有存档文件夹的账户第一次存档时按规则提示创建或禁用
- **本地自动验证结果（PASS）**：
  - `simplemail-core` / `simplemail-proto` / `simplemail-ffi` 单元测试 + GreenMail 回归验证：IMAP 优先识别 `\Archive`，其次匹配顶层/INBOX 子级 `Archive` / `Archives` / `存档` / `归档`；缺失时在 `archive_mode = 'auto'` 下返回类型化 `MailError::ArchiveFolderMissing`（不静默创建）；选择创建则调用远端 `CREATE Archive`、切换为 `folder` 并完成归档；选择禁用则设为 `disabled`、排除在统一存档计数与列表外并拒绝后续归档，且支持在设置页「邮箱管理」切回 `auto` 恢复。
- **需人工真机手测项**：
  - 对一个未建存档目录的真实 IMAP 账户（如 QQ / 163）首次点击归档或按 `E`，确认弹出询问框并分别走查「为该账户创建 Archive 文件夹」与「此账户禁用存档」，以及在「设置 → 邮箱管理」里切回自动。

---

## 4. 其余人工走查项与已知备忘

- **人工 GUI 交互走查清单**：
  - 收件箱「重点 / 其他」分流切换、右键「移至其他 / 移至重点」、发件人微卡片 4 项操作（复制邮箱 / 筛选此人所有邮件 / 加入重点白名单 / 阻止此发件人）；
  - 多封往来会话在列表显示角标、展开后历史已读折叠单行与原地切换、列表行整会话归档/标已读/推迟与阅读区单封工具栏操作；
  - 浅色 / 深色 / 跟随系统外观下全部 M3 新增组件（搜索栏、过滤胶囊、推迟弹层、会话折叠条、首次存档弹窗）的视觉对比度。
- **已知非阻塞备忘**：
  - `apple/bench-m25.py` 中 `rust_benchmarks()` 仍校验 M2.5 时期的 20 行指标断言（M3.1/M3.2 新增了 Focused/Other 与会话分组基准输出，现共 28 行）；如需重跑完整 `bench-m25.py` 内存/性能脚本，届时同步更新该行数断言即可。
  - `apple/SimpleMail/SimpleMail.xcodeproj/project.pbxproj` 保持无硬编码 `DEVELOPMENT_TEAM`，本地带签名运行请通过 Xcode 选团队或传 `DEVELOPMENT_TEAM=JVPSV9AASN`。
