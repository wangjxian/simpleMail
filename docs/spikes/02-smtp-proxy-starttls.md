# lettre 通过代理进行 SMTP STARTTLS

保留 `lettre 0.11.25`。它公开了 `AsyncSmtpConnection::connect_with_transport`，接受实现 `AsyncTokioStream` 的流。SimpleMail 将自建 SOCKS5 或 HTTP CONNECT 隧道交给该接口，lettre 在收到 SMTP 问候后执行 EHLO 和 STARTTLS，通过 rustls 校验证书及目标主机名，重新 EHLO。隐式 TLS 则先在上层用 tokio-rustls 握手，再交给 lettre。见 [lettre 0.11.25 源码](https://docs.rs/crate/lettre/0.11.25/source/src/transport/smtp/client/async_connection.rs)。

在本机实际通过直连、Clash SOCKS5、Clash HTTP CONNECT 三种路由连接 `smtp.mail.me.com:587`，均验证加密后的 EHLO 和 QUIT。Apple 的 [iCloud 邮件服务器设置](https://support.apple.com/102525) 给出该主机和端口。公网上的探针止于无凭据的协议握手，登录与实际投递另用本地 GreenMail 和真实账户验收。

```sh
cd rust
cargo run --locked -p simplemail-proto --example smtp_starttls -- direct
cargo run --locked -p simplemail-proto --example smtp_starttls -- socks5://127.0.0.1:7890
cargo run --locked -p simplemail-proto --example smtp_starttls -- http://127.0.0.1:7890
```

三次均输出 `smtp.mail.me.com:587: verified STARTTLS and encrypted EHLO/QUIT`。本地 GreenMail 2.1.17 还验证了 STARTTLS 后的 SMTP AUTH、投递、IMAP 读取和 Sent 回读。当前无需更换 SMTP 库。
