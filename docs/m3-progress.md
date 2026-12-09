# SimpleMail M3 开发进度

- **基准提交**：`main` `6b60806`（tag `v0.1.1`）
- **开发分支**：`m3-polish`
- **新增依赖记录**：
  - M3.2 按 `architecture_and_spec.md` §2.2.10 引入 `jieba-rs`（进行中）

## 切片状态

| 切片 | 内容 | 状态 | Commit SHA | 备注 |
| --- | --- | --- | --- | --- |
| M3.1 | 重点/其他分流、存档规则、推迟（Snooze）协议与后台唤醒调度 | 已完成 | `ce2802f` | Claude 复审 `APPROVE_WITH_MINOR`（0 Blocker / 0 Major），120 项单测 + GreenMail 8/8 通过 |
| M3.2 | FTS5 中文全文搜索（`jieba-rs` + 1 万封 `< 30ms`）、远端补搜、会话聚合与 FFI 导出 | 进行中 | - | Codex 实现中 |
| M3.3 | macOS SwiftUI M3 完整 UI（重点/其他、推迟、存档弹窗、会话流、全局搜索、深色模式收口） | 待开始 | - | - |
| M3.4 | 全量回归测试、FTS5 基准校验与 `docs/m3-report.md` 交付报告 | 待开始 | - | - |
