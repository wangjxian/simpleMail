# SimpleMail M3 开发进度

- **基准提交**：`main` `6b60806`（tag `v0.1.1`）
- **开发分支**：`m3-polish`
- M3 功能已合入 `main`（`870d740`），QQ 推迟兼容修复（`01e901e`）也已合入主线。该提交对应的签名版已通过 macOS 真机验收。 [验收报告](m3-report.md)
- **新增依赖记录**：
  - `jieba-rs = "0.8"`（按 `architecture_and_spec.md` §2.2.10 引入，用于 FTS5 中文预分词；无其他新增直接依赖）

## 切片状态

| 切片 | 内容 | 状态 | Commit SHA | 备注 |
| --- | --- | --- | --- | --- |
| M3.1 | 重点/其他分流、存档规则、推迟（Snooze）协议与后台唤醒调度 | 已完成 | `ce2802f` | Claude 复审 `APPROVE_WITH_MINOR`（0 Blocker / 0 Major），120 项单测 + GreenMail 8/8 通过 |
| M3.2 | FTS5 中文全文搜索（`jieba-rs` + 1 万封 `< 30ms`）、远端补搜、会话聚合与 FFI 导出 | 已完成 | `0c6b35a` | Claude 复审 `APPROVE_WITH_MINOR`（0 Blocker / 0 Major），132 项单测 + GreenMail 9/9 通过 |
| M3.3 | macOS SwiftUI M3 完整 UI（重点/其他、推迟、存档弹窗、会话流、全局搜索、深色模式收口） | 已完成 | `9018a47` | Claude 终审 `APPROVE`（0 Blocker / 0 Major / 0 Minor），133 项单测 + Swift 6 零警告通过 |
| M3.4 | 全量回归测试、FTS5 Release 压测与 `docs/m3-report.md` 交付报告 | 已完成 | 见 `docs/m3-report.md` | 133 项单测 + GreenMail 9/9 + 1 万封中文检索 1.34–1.87 ms + 双架构 Release 构建全过 |
