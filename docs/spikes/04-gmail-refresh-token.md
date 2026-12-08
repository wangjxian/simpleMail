# Google 未审核的 In production refresh token

第 7 天的实测待完成。Google 将 7 天规则明确用于 External 且发布状态为 Testing 的项目，完整邮件 scope 不在基础身份 scope 的例外之列。本实验要验证本项目未审核的 In production 授权在超过 168 小时后是否还能刷新。见 [Google OAuth token 到期说明](https://developers.google.com/identity/protocols/oauth2#expiration)。

1. 在 Google Cloud 启用 Gmail API。在 Google Auth Platform 中将受众设为 External，发布状态设为 **In production**，保留未审核状态。
2. 创建 **iOS** 类型 OAuth 客户端，Bundle ID 为 `dev.wangjx.SimpleMail`。在 SimpleMail 中填入 Client ID、保存配置、确认回调格式为 `com.googleusercontent.apps.<id>:/oauth2redirect`，选择 SOCKS5 后点「登录并授权」。如出现未验证提示，按 Google 页面提示以个人账号继续。
3. 记录窗口的「授权时间」。退出 App，保留该钥匙串记录和相同 Client ID。
4. 超过 168 小时后打开 App，切换到 Google OAuth，保持原授权，点「验证 refresh token」。成功时窗口写入「最近一次刷新成功的时间」，原授权时间继续显示。两者相差超过 168 小时即通过。失败时记录错误和发布时间以便排查。

浏览器会话由 macOS 管理，OAuth token 换取、刷新和 Gmail API 请求使用窗口选定的 Rust 代理配置。App 将 refresh token 存在本机钥匙串，access token 保留在进程内。窗口的时间戳和非凭据配置保存在本机。
