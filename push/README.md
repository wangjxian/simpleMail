# iPhone 新邮件推送

## 先选需要的通知

- 只要本机提醒，在 Mac 或 iPhone「设置 → 通知」开启对应的系统通知，选择邮箱和免打扰时段，保存并允许通知。无需配置 APNs。本机同步发现新邮件时可显示发件人和主题，系统通知预览受设备设置控制。Mac 需保持运行和联网，iPhone 后台刷新由系统调度。
- 希望 iPhone 在应用未运行时也能收提醒，需要有推送权限的 SimpleMail、常在线的自建 HTTPS 转发服务，以及一个持续收信的来源。转发与本机提醒分别启用，默认关闭。每个客户端一次选一个推送邮箱。
- iPhone 启用 APNs 后，该邮箱暂停本地新邮件提醒，其他邮箱、发送失败提醒和 Mac 本机通知仍按本机设置处理。绑定未确认、服务中断、租期过期或注销待重试期间可能漏报。停用并确认解绑后恢复该邮箱原来的本机设置。
- 远程通知只包含通用提醒、收件箱未读数、环境和两个不透明标识，不含发件人、主题或正文。升级要同步更新客户端和转发服务。旧版本不会随源码更新，旧版独有的通知字段在读取时忽略，下次保存通知设置时移除，旧钥匙串项目不自动删除。

## 选择来源

- Mac 收信时转发。在 Mac「设置 → 通知」选邮箱并勾选「从本机转发」。沿用同步完成标记、未读、屏蔽发件人、账号筛选和免打扰规则。睡眠或退出后不能检测。
- 独立监测。在 Mac 取消勾选「从本机转发」并选择「改由独立服务监测」，保留 Mac 系统通知。服务端另行运行下述监测程序，使用独立的配置、凭据和数据库。Mac 上的暂停、免打扰、屏蔽、删除账号等操作不会远程管理监测程序。停用时先停止监测并撤销它的授权，再恢复 Mac 原设置。

## 签名与配对

iOS App ID 为 `dev.wangjx.SimpleMail.ios`。需要具备 Push Notifications 能力和相应描述文件。用 `cargo xtask build-apple --ios` 重新生成绑定。iOS 构建显式设 `SIMPLEMAIL_PUSH=YES`，Debug 使用 development，Release 使用 production。直接用开发描述文件构建 Release 时显式指定 `SM_PUSH_ENVIRONMENT=development`。发布脚本按签名类型设置并验证环境。可独立组合 `SIMPLEMAIL_CLOUD=YES`。默认签名、Mac 权限和后台模式不受影响。未签名版本不能注册。

1. 在受保护环境为邮箱生成独立的 32 字节随机配对密钥，另为每个发送端、每台手机各生成独立的 32 字节随机授权码。全部编码成 64 位小写十六进制。通过安全渠道分别提供给对应设备。客户端仅在本机钥匙串保存配置。勿使用邮箱密码、APNs 密钥或相同的码。
2. 在 Mac 或手机的通知设置选择邮箱，填写配对密钥。转发端和接收端还需填写受信任的 HTTPS 服务根地址和各自的客户端授权码。可先在 Mac 取消勾选「从本机转发」，填写配对密钥并点「改由独立服务监测」取得「服务端授权标识」。此操作不会启动监测进程。配置服务后，若改用 Mac 收信，点「恢复本机通知设置」，重新选择邮箱并勾选「从本机转发」，填入地址、发送端授权码和同一配对密钥，点「启用转发」。服务端授权标识由配对密钥、规范化邮箱和服务商连接信息派生。确认双端显示一致。
3. 在 iPhone「设置 → 通知 → APNs 新邮件通知」核对开发或生产环境与服务一致，填写相同邮箱对应的配对密钥、HTTPS 根地址和手机专用授权码，点「启用并注册」并允许通知。看到「设备绑定已确认」只代表服务已保存绑定。若显示「此版本未配置 APNs 签名」，需要换用支持推送的签名构建。启动和回前台时刷新注册。手机不落盘设备令牌。更换邮箱或服务前先解除绑定，确认注销。暂停、移除、邮箱标识变化、签名环境变化或撤销通知权限时应用会尝试注销。离线注销保留待办，前台重试。已在途的通知可能仍然显示，停用后的点击不会打开邮件。设备遗失时在服务端撤销对应客户端授权并重启。
4. 点击后按当前绑定邮箱复核 Gmail 邮件 ID，或标准 IMAP INBOX 的 UIDVALIDITY、UID 和 RFC Message-ID 字段的组合摘要。未命中时同步该邮箱一次再查。邮件移出收件箱、超出同步范围、标识缺失或不唯一时不猜测。角标随后按手机本地收件箱校正。

### 注销和恢复

注销收到 204 后恢复原来的通知设置。403、离线和超时都会保留待注销状态。若已撤权或本机配置丢失，请先确认管理员已在转发端撤销此设备的授权并重启服务，再选择「已在服务端撤权，清理本机配置」并确认。此操作只清理本机，无法保证远端已注销。钥匙串暂时无法读取时，请解锁后重新读取。若上一次系统注册迟迟没有回调，请重新启动应用再配对。

## 单用户转发服务

使用 Node 22.23 或兼容的较新版本，仅用内置模块。每个环境独立部署和存储。使用非特权用户，仓库外的私有目录权限 0700，文件权限 0600，禁止访问日志记录头、URL、请求或响应。由同机受信任的 HTTPS 反向代理仅转发 POST /event 和 /device 到 127.0.0.1:8787，限制流量和请求大小，禁用重试和缓存。必须保护代理及私有目录，数据库包含设备令牌。不得在应用、仓库、构建变量或日志中放入服务端配置或签名密钥。

运行 `node push/relay.mjs <私有目录>`。目录包含 APNs 提供方私钥 `provider.p8` 及 `relay.json`。下面仅列字段，尖括号处均需替换。授权码摘要是对授权码的 **64 个 UTF-8 文本字节** 计算 SHA-256 后取小写十六进制。每台设备一个条目，发送端不可绑定，接收端不可提交事件。配置变化后重启。

```json
{
  "environment": "development",
  "team": "<Team ID>",
  "keyId": "<APNs Key ID>",
  "clients": {
    "<发送端授权码摘要>": {"role": "sender", "accounts": ["<服务端授权标识>"]},
    "<手机授权码摘要>": {"role": "device", "accounts": ["<服务端授权标识>"]}
  }
}
```

绑定租期 7 天，每次注册更新。注销保留版本号以拒绝乱序旧请求。转发前将事件写入 `relay.sqlite`，跨来源、重启和重复请求永久去重，需为增长预留磁盘。没有有效绑定时静默。有设备被 APNs 接受时返回 202。无未过期且已授权的绑定返回 404，所有设备均被拒绝、令牌失效或响应不确定时返回 502，重复事件返回 409。不会改走其他服务补发。设备更新后旧请求不能删除新令牌。此策略优先防重，崩溃或网络异常可能漏报。HTTP 202 只代表 APNs 接受，实际展示、顺序和角标仍受网络与系统设置影响。

## 可选的独立监测

Unix 上运行 `cargo run --locked --release --manifest-path rust/Cargo.toml -p simplemail-notify --bin simplemail-pushd -- <监测私有目录>`。每个邮箱独立目录和进程，权限同上并设 umask 077。配置 `monitor.json` 使用下述字段。监测端只能持有自己独立的 sender 授权码，不需要 APNs 密钥。它会直接登录邮箱，使用项目的 IMAP IDLE 或 Gmail history 轮询，在 `monitor.sqlite` 保存本地同步状态和邮件元数据。请按邮箱数据保护整个目录。首次同步不会推历史邮件。更换邮箱时使用新目录。

```json
{
  "profile": "<项目 IMAP 预置 ID 或 gmail_api，gmail 为应用专用密码模式>",
  "email": "<邮箱地址>",
  "secret": "<IMAP 专用授权码或 Google refresh token>",
  "client_id": "<仅 Gmail API 需要，IMAP 删除此项>",
  "relay": {
    "server": "<HTTPS 服务根地址>",
    "credential": "<监测端授权码>",
    "namespace": "<配对密钥>",
    "owner": "<服务端授权标识>"
  }
}
```

## 隔离验证

生成新绑定后运行 `bash apple/test-push.sh` 和 `python3 -B apple/test-release.py`。前者用合成 IMAP、环回 HTTP、临时 SQLite、内存生成的签名测试密钥、APNs 替身和禁网 Swift 接收探针，后者模拟签名和交付工具。真实验收需另行授权，在对应环境分别确认注册、APNs 接受、设备实际展示、角标、点击和注销。

Apple 参考资料涵盖[原生注册](https://developer.apple.com/documentation/usernotifications/registering-your-app-with-apns)、[签名环境](https://developer.apple.com/documentation/bundleresources/entitlements/aps-environment)、[提供方令牌](https://developer.apple.com/documentation/usernotifications/establishing-a-token-based-connection-to-apns)、[HTTP/2 请求](https://developer.apple.com/documentation/usernotifications/sending-notification-requests-to-apns)、[载荷](https://developer.apple.com/documentation/usernotifications/generating-a-remote-notification)和[错误处理](https://developer.apple.com/documentation/usernotifications/handling-notification-responses-from-apns)。
