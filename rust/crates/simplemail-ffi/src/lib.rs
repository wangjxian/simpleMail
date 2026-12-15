use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use simplemail_core as core;
use simplemail_proto::{
    account::{AccountBudget, DirectAccount, DirectConfig},
    gmail::{self, Gmail},
    profiles,
    transport::Proxy,
};

uniffi::setup_scaffolding!();

mod accounts;
mod callbacks;
mod compose;
mod messages;
mod runtime;
mod settings;

pub use accounts::*;
pub use callbacks::*;
pub use compose::*;
pub use messages::*;
pub use settings::*;

#[derive(Debug, uniffi::Error)]
pub enum MailError {
    Failed {
        message: String,
    },
    LanguagePackMissing {
        source_lang: String,
        target_lang: String,
    },
    ArchiveFolderMissing {
        account_id: String,
    },
    ArchiveDisabled {
        account_id: String,
    },
}

impl std::fmt::Display for MailError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed { message } => f.write_str(message),
            Self::LanguagePackMissing {
                source_lang,
                target_lang,
            } => write!(
                f,
                "Translation language pack is missing ({source_lang} → {target_lang})"
            ),
            Self::ArchiveFolderMissing { account_id } => write!(
                f,
                "Create Archive or disable archiving for account {account_id}"
            ),
            Self::ArchiveDisabled { account_id } => {
                write!(f, "Archiving is disabled for account {account_id}")
            }
        }
    }
}
impl std::error::Error for MailError {}

impl From<uniffi::UnexpectedUniFFICallbackError> for MailError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Failed {
            message: error.reason,
        }
    }
}

fn failure(error: impl std::fmt::Display) -> MailError {
    MailError::Failed {
        message: error.to_string(),
    }
}

#[derive(Clone, uniffi::Enum)]
pub enum ProxyOptions {
    Direct,
    System,
    Explicit {
        url: String,
        username: String,
        password: String,
    },
}

#[uniffi::export(callback_interface)]
pub trait SystemProxyResolver: Send + Sync {
    fn resolve(&self, url: String) -> Result<ProxyOptions, MailError>;
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub starttls: bool,
}

impl From<Endpoint> for core::Endpoint {
    fn from(endpoint: Endpoint) -> Self {
        Self {
            host: endpoint.host,
            port: endpoint.port,
            tls: if endpoint.starttls {
                core::TlsMode::StartTls
            } else {
                core::TlsMode::Implicit
            },
        }
    }
}

#[uniffi::export]
pub fn valid_mail_server(host: String, port: u16) -> bool {
    simplemail_proto::transport::valid_mail_server(&host, port)
}

impl From<core::Endpoint> for Endpoint {
    fn from(value: core::Endpoint) -> Self {
        Self {
            host: value.host,
            port: value.port,
            starttls: matches!(value.tls, core::TlsMode::StartTls),
        }
    }
}

#[derive(uniffi::Record)]
pub struct ProviderProfile {
    pub id: String,
    pub name: String,
    pub credential_hint: String,
    pub imap: Endpoint,
    pub smtp: Endpoint,
}

#[uniffi::export]
pub async fn provider_profiles() -> Vec<ProviderProfile> {
    profiles::PROFILES
        .iter()
        .map(|p| ProviderProfile {
            id: p.id.into(),
            name: p.name.into(),
            credential_hint: p.credential_hint.into(),
            imap: p.imap().into(),
            smtp: p.smtp().into(),
        })
        .collect()
}

#[derive(Clone, uniffi::Record)]
pub struct DirectSettings {
    pub profile_id: String,
    pub email: String,
    pub sender_name: String,
    pub password: String,
    pub imap: Option<Endpoint>,
    pub smtp: Option<Endpoint>,
}

fn validate_servers(
    profile: &str,
    imap: Option<&Endpoint>,
    smtp: Option<&Endpoint>,
) -> Result<(), MailError> {
    if profile == "custom" {
        if [imap, smtp].into_iter().any(|server| {
            !server.is_some_and(|s| simplemail_proto::transport::valid_mail_server(&s.host, s.port))
        }) {
            return Err(failure("Invalid mail server host or port"));
        }
    } else if imap.is_some() || smtp.is_some() || profiles::find(profile).is_none() {
        return Err(failure("Invalid preset mail server configuration"));
    }
    Ok(())
}

#[derive(uniffi::Record)]
pub struct Folder {
    pub id: String,
    pub name: String,
}

#[derive(uniffi::Record)]
pub struct Header {
    pub id: String,
    pub message_id: String,
    pub subject: String,
    pub from: String,
    pub date: String,
}

#[derive(uniffi::Record)]
pub struct SentReceipt {
    pub message_id: String,
    pub copies: u32,
}

impl From<core::Folder> for Folder {
    fn from(value: core::Folder) -> Self {
        Self {
            id: value.id,
            name: value.name,
        }
    }
}
impl From<core::Header> for Header {
    fn from(value: core::Header) -> Self {
        Self {
            id: value.id,
            message_id: value.message_id,
            subject: value.subject,
            from: value.from,
            date: value.date,
        }
    }
}
impl From<core::SentReceipt> for SentReceipt {
    fn from(value: core::SentReceipt) -> Self {
        Self {
            message_id: value.message_id,
            copies: value.copies,
        }
    }
}

#[derive(uniffi::Record)]
pub struct Token {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: u64,
}

impl From<gmail::Token> for Token {
    fn from(value: gmail::Token) -> Self {
        Self {
            access_token: value.access_token,
            refresh_token: value.refresh_token,
            expires_in: value.expires_in,
        }
    }
}

#[derive(uniffi::Object)]
pub struct SimpleMailEngine {
    resolver: Box<dyn SystemProxyResolver>,
    budgets: Mutex<HashMap<String, (usize, Arc<AccountBudget>)>>,
    state: Option<runtime::State>,
}

impl SimpleMailEngine {
    fn proxy(&self, options: ProxyOptions, url: String) -> Result<Proxy, MailError> {
        let resolved = match options {
            ProxyOptions::System => self.resolver.resolve(url)?,
            explicit => explicit,
        };
        match resolved {
            ProxyOptions::Direct => Ok(Proxy::Direct),
            ProxyOptions::System => Err(failure("system proxy did not resolve to a route")),
            ProxyOptions::Explicit {
                url,
                username,
                password,
            } => {
                let mut proxy = Proxy::from_url(&url).map_err(failure)?;
                if !username.is_empty() {
                    match &mut proxy {
                        Proxy::Socks5 { credentials, .. }
                        | Proxy::HttpConnect { credentials, .. } => {
                            *credentials = Some((username, password))
                        }
                        Proxy::Direct => {
                            return Err(failure("proxy credentials require a proxy URL"));
                        }
                    }
                }
                Ok(proxy)
            }
        }
    }
    fn direct_config(
        &self,
        settings: DirectSettings,
        proxy: ProxyOptions,
    ) -> Result<(DirectConfig, Arc<AccountBudget>), MailError> {
        let mut config;
        let limit;
        validate_servers(
            &settings.profile_id,
            settings.imap.as_ref(),
            settings.smtp.as_ref(),
        )?;
        if settings.profile_id == "custom" {
            config = DirectConfig {
                imap_login: settings.email.clone(),
                email: settings.email,
                sender_name: String::new(),
                password: settings.password,
                imap: settings
                    .imap
                    .ok_or_else(|| failure("IMAP host and port are required"))?
                    .into(),
                smtp: settings
                    .smtp
                    .ok_or_else(|| failure("SMTP host and port are required"))?
                    .into(),
                imap_id: false,
                sent_subject_fallback: false,
                imap_proxy: Proxy::Direct,
                smtp_proxy: Proxy::Direct,
            };
            limit = 3;
        } else {
            let profile = profiles::find(&settings.profile_id)
                .ok_or_else(|| failure("unknown provider profile"))?;
            config =
                DirectConfig::preset(profile, settings.email, settings.password, Proxy::Direct);
            limit = profile.connection_limit;
        }
        config.sender_name = settings.sender_name;
        match proxy {
            ProxyOptions::System => {
                let route_url = |host: &str, port| {
                    if host.parse::<std::net::Ipv6Addr>().is_ok() {
                        format!("https://[{host}]:{port}/")
                    } else {
                        format!("https://{host}:{port}/")
                    }
                };
                config.imap_proxy = self.proxy(
                    ProxyOptions::System,
                    route_url(&config.imap.host, config.imap.port),
                )?;
                config.smtp_proxy = self.proxy(
                    ProxyOptions::System,
                    route_url(&config.smtp.host, config.smtp.port),
                )?;
            }
            explicit => {
                config.imap_proxy = self.proxy(explicit, String::new())?;
                config.smtp_proxy = config.imap_proxy.clone();
            }
        }
        let key = config.email.to_lowercase();
        let mut budgets = self
            .budgets
            .lock()
            .map_err(|_| failure("account state unavailable"))?;
        let entry = budgets
            .entry(key)
            .or_insert_with(|| (limit, Arc::new(AccountBudget::new(limit))));
        if entry.0 != limit {
            if Arc::strong_count(&entry.1) > 1 {
                return Err(failure("account is still using its previous profile"));
            }
            *entry = (limit, Arc::new(AccountBudget::new(limit)));
        }
        Ok((config, entry.1.clone()))
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl SimpleMailEngine {
    #[uniffi::constructor]
    pub fn new(resolver: Box<dyn SystemProxyResolver>) -> Self {
        Self {
            resolver,
            budgets: Mutex::default(),
            state: None,
        }
    }

    pub fn direct_account(
        &self,
        settings: DirectSettings,
        proxy: ProxyOptions,
    ) -> Result<Arc<ImapAccount>, MailError> {
        let (config, budget) = self.direct_config(settings, proxy)?;
        Ok(Arc::new(ImapAccount(
            DirectAccount::new(config, budget).map_err(failure)?,
        )))
    }

    pub fn gmail(
        &self,
        proxy: ProxyOptions,
        access_token: String,
    ) -> Result<Arc<GmailAccount>, MailError> {
        let proxy = self.proxy(proxy, "https://gmail.googleapis.com/".into())?;
        Ok(Arc::new(GmailAccount(
            Gmail::new(&proxy, access_token).map_err(failure)?,
        )))
    }

    pub async fn exchange_google_code(
        &self,
        proxy: ProxyOptions,
        client_id: String,
        code: String,
        verifier: String,
    ) -> Result<Token, MailError> {
        let proxy = self.proxy(proxy, "https://oauth2.googleapis.com/".into())?;
        gmail::exchange_code(&proxy, &client_id, &code, &verifier)
            .await
            .map(Into::into)
            .map_err(failure)
    }

    pub async fn refresh_google_token(
        &self,
        proxy: ProxyOptions,
        client_id: String,
        refresh_token: String,
    ) -> Result<Token, MailError> {
        let proxy = self.proxy(proxy, "https://oauth2.googleapis.com/".into())?;
        gmail::refresh(&proxy, &client_id, &refresh_token)
            .await
            .map(Into::into)
            .map_err(failure)
    }
}

#[uniffi::export]
pub fn google_redirect_uri(client_id: String) -> Result<String, MailError> {
    gmail::redirect_uri(&client_id).map_err(failure)
}

#[derive(uniffi::Object)]
pub struct ImapAccount(DirectAccount);

#[uniffi::export(async_runtime = "tokio")]
impl ImapAccount {
    pub async fn test_imap(&self) -> Result<u64, MailError> {
        self.0.test_imap().await.map_err(failure)
    }
    pub async fn test_smtp(&self) -> Result<u64, MailError> {
        self.0.test_smtp().await.map_err(failure)
    }
    pub async fn folders(&self) -> Result<Vec<Folder>, MailError> {
        self.0
            .folders()
            .await
            .map(|items| items.into_iter().map(Into::into).collect())
            .map_err(failure)
    }
    pub async fn headers(&self, folder: String) -> Result<Vec<Header>, MailError> {
        self.0
            .headers(&folder)
            .await
            .map(|items| items.into_iter().map(Into::into).collect())
            .map_err(failure)
    }
    pub async fn send_test(&self) -> Result<SentReceipt, MailError> {
        self.0.send_test().await.map(Into::into).map_err(failure)
    }
}

#[derive(uniffi::Object)]
pub struct GmailAccount(Gmail);

#[uniffi::export(async_runtime = "tokio")]
impl GmailAccount {
    pub async fn email(&self) -> Result<String, MailError> {
        self.0.email().await.map_err(failure)
    }
    pub async fn folders(&self) -> Result<Vec<Folder>, MailError> {
        self.0
            .labels()
            .await
            .map(|items| items.into_iter().map(Into::into).collect())
            .map_err(failure)
    }
    pub async fn headers(&self, folder: String) -> Result<Vec<Header>, MailError> {
        self.0
            .headers(&folder)
            .await
            .map(|items| items.into_iter().map(Into::into).collect())
            .map_err(failure)
    }
    pub async fn send_test(&self, email: String) -> Result<SentReceipt, MailError> {
        let authorized_email = self.0.email().await.map_err(failure)?;
        if !email.eq_ignore_ascii_case(&authorized_email) {
            return Err(failure("authorized Gmail account does not match"));
        }
        self.0
            .send_test(&authorized_email)
            .await
            .map(Into::into)
            .map_err(failure)
    }
}

#[cfg(test)]
mod tests;
