use simplemail_core::{Endpoint, TlsMode};

pub struct Profile {
    pub id: &'static str,
    pub name: &'static str,
    pub imap_host: &'static str,
    pub smtp_host: &'static str,
    pub smtp_port: u16,
    pub smtp_tls: TlsMode,
    pub imap_id: bool,
    pub connection_limit: usize,
    pub credential_hint: &'static str,
}

impl Profile {
    pub fn imap(&self) -> Endpoint {
        Endpoint {
            host: self.imap_host.into(),
            port: 993,
            tls: TlsMode::Implicit,
        }
    }

    pub fn smtp(&self) -> Endpoint {
        Endpoint {
            host: self.smtp_host.into(),
            port: self.smtp_port,
            tls: self.smtp_tls,
        }
    }
}

const NETEASE_HINT: &str = "在网页版设置中开启 IMAP/SMTP，然后生成客户端授权码。";
const ALI_HINT: &str = "在网页版开启第三方客户端访问，使用客户端专用密码（如已配置）。";

const fn profile(
    id: &'static str,
    name: &'static str,
    hosts: (&'static str, &'static str),
    smtp: (u16, TlsMode),
    imap_id: bool,
    connection_limit: usize,
    credential_hint: &'static str,
) -> Profile {
    Profile {
        id,
        name,
        imap_host: hosts.0,
        smtp_host: hosts.1,
        smtp_port: smtp.0,
        smtp_tls: smtp.1,
        imap_id,
        connection_limit,
        credential_hint,
    }
}

const SMTPS: (u16, TlsMode) = (465, TlsMode::Implicit);

pub const PROFILES: &[Profile] = &[
    // https://wx.mail.qq.com/list/readtemplate?name=app_intro.html#/agreement/authorizationCode
    profile(
        "qq",
        "QQ 邮箱",
        ("imap.qq.com", "smtp.qq.com"),
        SMTPS,
        false,
        2,
        "在 QQ 邮箱的帐号与安全中开启 IMAP/SMTP 并生成授权码。",
    ),
    // https://help.mail.126.com/faqDetail.do?code=d7a5dc8471cd0c0e8b4b8f4f8e49998b374173cfe9171305fa1ce630d7f67ac25c12dcb3d46222b6
    profile(
        "163",
        "网易 163 邮箱",
        ("imap.163.com", "smtp.163.com"),
        SMTPS,
        true,
        3,
        NETEASE_HINT,
    ),
    // https://help.mail.126.com/faqDetail.do?code=d7a5dc8471cd0c0e8b4b8f4f8e49998b374173cfe9171305fa1ce630d7f67ac25c12dcb3d46222b6
    profile(
        "126",
        "网易 126 邮箱",
        ("imap.126.com", "smtp.126.com"),
        SMTPS,
        true,
        3,
        NETEASE_HINT,
    ),
    // https://developers.google.com/workspace/gmail/imap/imap-smtp
    profile(
        "gmail",
        "Gmail（直连）",
        ("imap.gmail.com", "smtp.gmail.com"),
        SMTPS,
        false,
        3,
        "开启两步验证后生成 Google 应用专用密码。",
    ),
    // https://support.apple.com/102525
    profile(
        "icloud",
        "iCloud 邮件",
        ("imap.mail.me.com", "smtp.mail.me.com"),
        (587, TlsMode::StartTls),
        false,
        3,
        "在 Apple 账户的登录与安全中生成 App 专用密码。",
    ),
    // https://main.qcloudimg.com/raw/document/product/pdf/613_46019_cn.pdf#page=25
    profile(
        "tencent-enterprise",
        "腾讯企业邮",
        ("imap.exmail.qq.com", "smtp.exmail.qq.com"),
        SMTPS,
        false,
        2,
        "在网页版开启客户端协议，已开启安全登录时请生成客户端授权码。",
    ),
    // https://help.mail.126.com/faqDetail.do?code=d7a5dc8471cd0c0e8b4b8f4f8e49998b374173cfe9171305fa1ce630d7f67ac25c12dcb3d46222b6
    profile(
        "yeah",
        "网易 yeah.net",
        ("imap.yeah.net", "smtp.yeah.net"),
        SMTPS,
        true,
        3,
        NETEASE_HINT,
    ),
    // https://help.aliyun.com/zh/document_detail/465307.html
    profile(
        "ali-personal",
        "阿里个人邮箱",
        ("imap.aliyun.com", "smtp.aliyun.com"),
        SMTPS,
        false,
        3,
        ALI_HINT,
    ),
    // https://help.aliyun.com/zh/document_detail/36576.html
    profile(
        "ali-enterprise",
        "阿里企业邮",
        ("imap.qiye.aliyun.com", "smtp.qiye.aliyun.com"),
        SMTPS,
        false,
        3,
        ALI_HINT,
    ),
    // https://office.163.com/helpCenter/mail/d/1892515045314748418.html (IMAP/SMTP 截图)
    profile(
        "netease-enterprise",
        "网易企业邮",
        ("imaphz.qiye.163.com", "smtphz.qiye.163.com"),
        SMTPS,
        true,
        3,
        NETEASE_HINT,
    ),
];

pub fn find(id: &str) -> Option<&'static Profile> {
    PROFILES.iter().find(|profile| profile.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn ten_presets_have_unique_ids_and_correct_policy() {
        assert_eq!(
            PROFILES.iter().map(|p| p.id).collect::<BTreeSet<_>>(),
            [
                "qq",
                "163",
                "126",
                "gmail",
                "icloud",
                "tencent-enterprise",
                "yeah",
                "ali-personal",
                "ali-enterprise",
                "netease-enterprise"
            ]
            .into()
        );
        assert_eq!(PROFILES.len(), 10);
        for p in PROFILES {
            assert_eq!(p.imap().port, 993);
            assert!(p.imap_host.contains('.') && p.smtp_host.contains('.'));
            assert_eq!(
                p.imap_id,
                matches!(p.id, "163" | "126" | "yeah" | "netease-enterprise")
            );
            assert_eq!(
                p.connection_limit,
                if matches!(p.id, "qq" | "tencent-enterprise") {
                    2
                } else {
                    3
                }
            );
        }
        assert_eq!(
            (
                find("icloud").unwrap().smtp_port,
                find("icloud").unwrap().smtp_tls
            ),
            (587, TlsMode::StartTls)
        );
        assert_eq!(
            find("netease-enterprise").unwrap().smtp_host,
            "smtphz.qiye.163.com"
        );
    }
}
