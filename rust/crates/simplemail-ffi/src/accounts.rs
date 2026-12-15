use crate::{
    core::{
        provider::{MailEvent, MailProvider, ProviderError, SyncStatus},
        store::{Account, ProxyRecord},
    },
    runtime::State,
    *,
};
use simplemail_proto::{imap::ImapProvider, transport::connect_stream};
use std::{sync::Arc, time::Instant};
use uuid::Uuid;

#[derive(Default, uniffi::Object)]
pub struct ConfigSyncSession {
    cancelled: Mutex<bool>,
    expected: Option<FfiAccount>,
}

#[uniffi::export]
impl ConfigSyncSession {
    #[uniffi::constructor]
    pub fn new() -> Self {
        Self::default()
    }

    #[uniffi::constructor]
    pub fn editing(expected: FfiAccount) -> Self {
        Self {
            expected: Some(expected),
            ..Self::default()
        }
    }

    pub fn invalidate(&self) {
        *self.cancelled.lock().unwrap_or_else(|e| e.into_inner()) = true;
    }
}

impl ConfigSyncSession {
    fn permit(&self) -> core::store::StoreResult<std::sync::MutexGuard<'_, bool>> {
        let guard = self
            .cancelled
            .lock()
            .map_err(|_| "Sync session unavailable")?;
        if *guard {
            return Err("Sync session ended".into());
        }
        Ok(guard)
    }
}

mod backup;
pub use backup::FfiAccountRestoreResult;

#[derive(uniffi::Record)]
pub struct DirectAccountInput {
    pub profile_id: String,
    pub email: String,
    pub display_name: String,
    pub sender_name: String,
    pub proxy_id: Option<String>,
    pub imap: Option<Endpoint>,
    pub smtp: Option<Endpoint>,
    #[uniffi(default = None)]
    pub color_hex: Option<String>,
}

#[derive(uniffi::Record)]
pub struct GmailAccountInput {
    pub email: String,
    pub display_name: String,
    pub sender_name: String,
    pub client_id: String,
    pub proxy_id: Option<String>,
    #[uniffi(default = None)]
    pub color_hex: Option<String>,
}

#[derive(uniffi::Record)]
pub struct UpdateAccountInput {
    pub id: String,
    pub display_name: String,
    pub sender_name: String,
    pub proxy_id: Option<String>,
    pub signature_html: String,
    pub imap: Option<Endpoint>,
    pub smtp: Option<Endpoint>,
    #[uniffi(default = None)]
    pub color_hex: Option<String>,
}

#[derive(PartialEq, uniffi::Record)]
pub struct FfiAccount {
    pub requires_preset_verification: bool,
    pub local_password_revision: Option<String>,
    pub id: String,
    pub email: String,
    pub display_name: String,
    pub sender_name: String,
    pub profile_id: String,
    pub transport: String,
    pub proxy_id: Option<String>,
    pub imap: Option<Endpoint>,
    pub smtp: Option<Endpoint>,
    pub client_id: Option<String>,
    pub signature_html: String,
    pub archive_mode: String,
    pub sync_paused: bool,
    pub color_hex: String,
}

#[derive(Clone, uniffi::Record)]
pub struct ProxyInput {
    pub id: Option<String>,
    pub name: String,
    pub kind: String,
    pub host: String,
    pub port: u16,
    pub username: String,
}

#[derive(uniffi::Record)]
pub struct ConnectionTestReport {
    pub imap_ms: Option<u64>,
    pub imap_error: Option<String>,
    pub smtp_ms: Option<u64>,
    pub smtp_error: Option<String>,
}

fn endpoint(host: Option<String>, port: Option<u16>, tls: Option<String>) -> Option<Endpoint> {
    Some(Endpoint {
        host: host?,
        port: port?,
        starttls: tls.as_deref() == Some("starttls"),
    })
}

fn has_preset_overrides(a: &Account) -> bool {
    a.transport == "imap_smtp"
        && profiles::find(&a.provider_id).is_some()
        && (a.imap_host.is_some()
            || a.imap_port.is_some()
            || a.imap_tls.is_some()
            || a.smtp_host.is_some()
            || a.smtp_port.is_some()
            || a.smtp_tls.is_some())
}

// Presets use built-in servers even when older rows have stale endpoint columns.
fn stored_endpoints(a: &Account) -> (Option<Endpoint>, Option<Endpoint>) {
    if a.provider_id != "custom" || a.transport != "imap_smtp" {
        return (None, None);
    }
    (
        endpoint(a.imap_host.clone(), a.imap_port, a.imap_tls.clone()),
        endpoint(a.smtp_host.clone(), a.smtp_port, a.smtp_tls.clone()),
    )
}

fn endpoints(
    account: &mut Account,
    imap: Option<Endpoint>,
    smtp: Option<Endpoint>,
) -> Result<(), MailError> {
    validate_servers(&account.provider_id, imap.as_ref(), smtp.as_ref())?;
    let tls = |starttls| {
        if starttls {
            "starttls".into()
        } else {
            "implicit".into()
        }
    };
    if let Some(imap) = imap {
        account.imap_host = Some(imap.host);
        account.imap_port = Some(imap.port);
        account.imap_tls = Some(tls(imap.starttls));
    }
    if let Some(smtp) = smtp {
        account.smtp_host = Some(smtp.host);
        account.smtp_port = Some(smtp.port);
        account.smtp_tls = Some(tls(smtp.starttls));
    }
    Ok(())
}

const ACCOUNT_PALETTE: [&str; 8] = [
    "#2563EB", "#DC2626", "#D97706", "#059669", "#7C3AED", "#DB2777", "#0891B2", "#4F46E5",
];

fn default_color(seed: &str) -> &'static str {
    // FNV-1a keeps legacy account colors stable across launches and Rust versions.
    let hash = seed.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    ACCOUNT_PALETTE[(hash % ACCOUNT_PALETTE.len() as u64) as usize]
}

fn account_color(a: &Account) -> &str {
    if a.color_hex.is_empty() {
        default_color(&a.id)
    } else {
        &a.color_hex
    }
}

fn validate_color_hex(raw: &str) -> Result<String, MailError> {
    let hex = raw.as_bytes();
    if hex.len() != 7 || hex[0] != b'#' || !hex[1..].iter().all(u8::is_ascii_hexdigit) {
        return Err(failure("Account color must use #RRGGBB"));
    }
    Ok(raw.to_ascii_uppercase())
}

fn normalize_color_hex(
    input: Option<&str>,
    used_colors: &[String],
    fallback_seed: &str,
) -> Result<String, MailError> {
    if let Some(raw) = input {
        return validate_color_hex(raw);
    }
    Ok(ACCOUNT_PALETTE
        .into_iter()
        .find(|color| {
            !used_colors
                .iter()
                .any(|used| used.eq_ignore_ascii_case(color))
        })
        .unwrap_or_else(|| default_color(fallback_seed))
        .into())
}

impl From<Account> for FfiAccount {
    fn from(a: Account) -> Self {
        let color_hex = account_color(&a).into();
        let (imap, smtp) = stored_endpoints(&a);
        Self {
            requires_preset_verification: has_preset_overrides(&a),
            // Only the generated revision crosses the bridge, never the stored value.
            local_password_revision: a
                .keychain_ref
                .strip_prefix(&format!("account:{}:password:", a.id))
                .and_then(|suffix| Uuid::parse_str(suffix).ok())
                .map(|id| id.to_string()),
            id: a.id,
            email: a.email,
            display_name: a.display_name,
            sender_name: a.sender_name,
            profile_id: a.provider_id,
            transport: a.transport,
            proxy_id: a.proxy_id,
            imap,
            smtp,
            client_id: a.oauth_client_id,
            signature_html: a.signature_html,
            archive_mode: a.archive_mode,
            sync_paused: a.sync_paused,
            color_hex,
        }
    }
}

impl From<ProxyRecord> for ProxyInput {
    fn from(p: ProxyRecord) -> Self {
        Self {
            id: Some(p.id),
            name: p.name,
            kind: p.kind,
            host: p.host.unwrap_or_default(),
            port: p.port.unwrap_or_default(),
            username: p.username.unwrap_or_default(),
        }
    }
}

fn validate_email(email: &str) -> Result<String, MailError> {
    let email = email.trim();
    if email.chars().any(|c| c.is_whitespace() || c.is_control())
        || !email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        })
    {
        return Err(failure("Enter a valid email address"));
    }
    Ok(email.to_lowercase())
}

impl State {
    async fn begin_edit(
        &self,
        id: &str,
        session: Option<&ConfigSyncSession>,
    ) -> Result<(tokio::sync::MutexGuard<'_, ()>, Account), MailError> {
        let expected = self.account(id)?;
        if let Some(snapshot) = session.and_then(|s| s.expected.as_ref()) {
            let mut current = FfiAccount::from(expected.clone());
            // The queue owns archive_mode, the only copy_runtime_from field exposed here.
            current.archive_mode.clone_from(&snapshot.archive_mode);
            if *snapshot != current {
                return Err(failure("账号已更新，请重新打开后再修改。"));
            }
        }
        let changes = self.changes.lock().await;
        drop(
            session
                .map(ConfigSyncSession::permit)
                .transpose()
                .map_err(failure)?,
        );
        let current = self.account(id)?;
        expected.check_edit_base(&current).map_err(failure)?;
        Ok((changes, current))
    }

    pub fn secret(&self, key: &str) -> Result<String, MailError> {
        self.secrets
            .get_secret(key.into())?
            .filter(|s| !s.is_empty())
            .ok_or_else(|| failure("Credential is missing from Keychain"))
    }

    fn new_account_fields(
        &self,
        email: &str,
        color_hex: Option<&str>,
        id: &str,
    ) -> Result<(String, String), MailError> {
        let email = validate_email(email)?;
        let accounts = self.store.accounts().map_err(failure)?;
        if accounts
            .iter()
            .any(|a| a.email.eq_ignore_ascii_case(&email))
        {
            return Err(failure("This email account already exists"));
        }
        let used_colors = accounts
            .iter()
            .map(|a| account_color(a).to_owned())
            .collect::<Vec<_>>();
        Ok((email, normalize_color_hex(color_hex, &used_colors, id)?))
    }

    pub(crate) fn proxy_options(&self, id: Option<&str>) -> Result<ProxyOptions, MailError> {
        let Some(id) = id else {
            return Ok(ProxyOptions::Direct);
        };
        let proxy = self
            .store
            .proxy(id)
            .map_err(failure)?
            .ok_or_else(|| failure("Proxy no longer exists"))?;
        let password = proxy
            .keychain_ref
            .as_deref()
            .map(|key| self.secret(key))
            .transpose()?;
        proxy_options(&proxy.into(), password)
    }

    fn changed_account(&self, id: &str) {
        let _ = self.events.send(MailEvent::AccountsUpdated);
        self.events
            .send(MailEvent::FoldersUpdated {
                account_id: id.into(),
            })
            .ok();
    }
}

fn proxy_options(input: &ProxyInput, password: Option<String>) -> Result<ProxyOptions, MailError> {
    match input.kind.as_str() {
        "direct" => Ok(ProxyOptions::Direct),
        "system" => Ok(ProxyOptions::System),
        scheme @ ("http" | "socks5") => {
            let host = input.host.trim().trim_matches(['[', ']']);
            if host.is_empty() || input.port == 0 {
                return Err(failure("Proxy host and port are required"));
            }
            let host = if host.contains(':') {
                format!("[{host}]")
            } else {
                host.into()
            };
            Ok(ProxyOptions::Explicit {
                url: format!("{scheme}://{host}:{}", input.port),
                username: input.username.clone(),
                password: password.unwrap_or_default(),
            })
        }
        _ => Err(failure("Unknown proxy type")),
    }
}

impl SimpleMailEngine {
    pub(crate) fn make_provider(
        &self,
        a: &Account,
        access: Option<String>,
    ) -> Result<Arc<dyn MailProvider>, MailError> {
        let state = self.state()?;
        let options = state.proxy_options(a.proxy_id.as_deref())?;
        let secrets = state.secrets.clone();
        let key = a.keychain_ref.clone();
        let credential = Arc::new(move || {
            secrets
                .get_secret(key.clone())
                .map_err(|e| ProviderError::Transient(e.to_string()))?
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ProviderError::AuthExpired("Account credential is missing from Keychain".into())
                })
        });
        if a.transport == "gmail_api" {
            let proxy = self.proxy(options, "https://gmail.googleapis.com/".into())?;
            let client = a
                .oauth_client_id
                .clone()
                .ok_or_else(|| failure("Google OAuth client ID is missing"))?;
            gmail::redirect_uri(&client).map_err(failure)?;
            let gmail = Gmail::new(&proxy, access.unwrap_or_default()).map_err(failure)?;
            Ok(Arc::new(gmail.with_refresh_secret(credential, client)))
        } else {
            let (config, budget) =
                self.direct_config(direct_settings(a, String::new()), options)?;
            let direct = DirectAccount::with_password_provider(config, budget, credential)
                .map_err(failure)?;
            Ok(Arc::new(ImapProvider::from_account(Arc::new(direct))))
        }
    }

    fn insert_account(
        &self,
        a: Account,
        secret: String,
        access: Option<String>,
    ) -> Result<FfiAccount, MailError> {
        let state = self.state()?;
        if secret.trim().is_empty() {
            return Err(failure("An account credential is required"));
        }
        state.secrets.set_secret(a.keychain_ref.clone(), secret)?;
        if let Err(error) = state.store.insert_account(&a) {
            let _ = state.secrets.delete_secret(a.keychain_ref);
            return Err(failure(error));
        }
        self.start_account(&a, access)?;
        state.changed_account(&a.id);
        Ok(a.into())
    }

    async fn replace_account_credential(
        &self,
        old: Account,
        secret: String,
        kind: &str,
        oauth: Option<(String, String)>,
        edit: Option<&Account>,
        session: Option<&ConfigSyncSession>,
    ) -> Result<FfiAccount, MailError> {
        let state = self.state()?;
        let account_id = &old.id;
        let repair = has_preset_overrides(&old);
        let permit = || session.map(ConfigSyncSession::permit).transpose();
        drop(permit().map_err(failure)?);
        if repair {
            let target = edit.unwrap_or(&old);
            let report = self
                .test_direct_connection(
                    direct_settings(target, secret.clone()),
                    state.proxy_options(target.proxy_id.as_deref())?,
                )
                .await;
            if !matches!(
                report,
                Ok(ConnectionTestReport {
                    imap_ms: Some(_),
                    smtp_ms: Some(_),
                    imap_error: None,
                    smtp_error: None
                })
            ) {
                return Err(failure(
                    "未能验证预置服务商的 IMAP 和 SMTP 登录，原连接和授权码未变，仍不可共享。",
                ));
            }
        }
        drop(permit().map_err(failure)?);
        old.check_edit_base(&state.account(account_id)?)
            .map_err(failure)?;
        let key = format!("account:{account_id}:{kind}:{}", Uuid::new_v4());
        if let Err(error) = state.secrets.set_secret(key.clone(), secret) {
            let _ = state.secrets.delete_secret(key);
            return Err(error);
        }
        state.stop_account(account_id).await;
        let (client, access) = oauth.unzip();
        let mut account = edit.unwrap_or(&old).clone();
        if let Some(client_id) = client {
            account.oauth_client_id = Some(client_id);
        }
        account.keychain_ref = key.clone();
        if repair {
            account.imap_host = None;
            account.imap_port = None;
            account.imap_tls = None;
            account.smtp_host = None;
            account.smtp_port = None;
            account.smtp_tls = None;
        }
        if let Err(error) = state.store.commit_account_edit(&old, &mut account, permit) {
            let _ = state.secrets.delete_secret(key);
            if let Ok(current) = state.account(account_id) {
                let _ = self.start_account(&current, None);
            }
            return Err(failure(error));
        }
        state.sync.remove_account_control(account_id);
        let _ = state.secrets.delete_secret(old.keychain_ref);
        self.start_account(&account, access)?;
        state.changed_account(account_id);
        Ok(account.into())
    }

    async fn restart_proxy_accounts(&self, id: &str) -> Result<(), MailError> {
        let state = self.state()?;
        for a in state
            .store
            .accounts()
            .map_err(failure)?
            .into_iter()
            .filter(|a| a.proxy_id.as_deref() == Some(id))
        {
            state.stop_account(&a.id).await;
            self.start_account(&a, None)?;
        }
        Ok(())
    }
}

fn direct_settings(a: &Account, password: String) -> DirectSettings {
    let (imap, smtp) = stored_endpoints(a);
    DirectSettings {
        email: a.email.clone(),
        profile_id: a.provider_id.clone(),
        sender_name: a.sender_name.clone(),
        password,
        imap,
        smtp,
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl SimpleMailEngine {
    pub fn list_accounts(&self) -> Result<Vec<FfiAccount>, MailError> {
        Ok(self
            .state()?
            .store
            .accounts()
            .map_err(failure)?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub async fn add_direct_account(
        &self,
        input: DirectAccountInput,
        password: String,
    ) -> Result<FfiAccount, MailError> {
        self.insert_direct(input, password, None).await
    }

    pub async fn import_synced_account(
        &self,
        input: DirectAccountInput,
        password: String,
        session: Arc<ConfigSyncSession>,
    ) -> Result<FfiAccount, MailError> {
        if profiles::find(&input.profile_id).is_none()
            || input.imap.is_some()
            || input.smtp.is_some()
            || input.proxy_id.is_some()
        {
            return Err(failure("Only preset accounts can use shared credentials"));
        }
        self.insert_direct(input, password, Some(session)).await
    }

    pub async fn shareable_password(
        &self,
        account_id: String,
    ) -> Result<Option<String>, MailError> {
        let state = self.state()?;
        let _changes = state.changes.lock().await;
        let a = state.account(&account_id)?;
        if a.transport != "imap_smtp"
            || profiles::find(&a.provider_id).is_none()
            || has_preset_overrides(&a)
        {
            return Ok(None);
        }
        state.secrets.get_secret(a.keychain_ref)
    }

    // Never redirect a local credential to a remote host or restart the mailbox.
    pub async fn apply_synced_labels(
        &self,
        expected: FfiAccount,
        session: Arc<ConfigSyncSession>,
        display_name: String,
        sender_name: String,
        color_hex: String,
    ) -> Result<(), MailError> {
        let state = self.state()?;
        let _changes = state.changes.lock().await;
        let a = state.account(&expected.id)?;
        if a.display_name != expected.display_name
            || a.sender_name != expected.sender_name
            || account_color(&a) != expected.color_hex
        {
            return Err(failure("Local account changed during sync"));
        }
        state
            .store
            .update_account_labels(
                &a.id,
                &display_name,
                &sender_name,
                &validate_color_hex(&color_hex)?,
                || session.permit(),
            )
            .map_err(failure)?;
        let _ = state.events.send(MailEvent::AccountsUpdated);
        Ok(())
    }
}

impl SimpleMailEngine {
    async fn insert_direct(
        &self,
        input: DirectAccountInput,
        password: String,
        session: Option<Arc<ConfigSyncSession>>,
    ) -> Result<FfiAccount, MailError> {
        let state = self.state()?;
        let _changes = state.changes.lock().await;
        let id = Uuid::new_v4().to_string();
        let (email, color_hex) =
            state.new_account_fields(&input.email, input.color_hex.as_deref(), &id)?;
        let mut a = Account {
            keychain_ref: format!("account:{id}:password"),
            id,
            email,
            color_hex,
            display_name: input.display_name,
            sender_name: input.sender_name,
            provider_id: input.profile_id,
            proxy_id: input.proxy_id,
            transport: "imap_smtp".into(),
            sync_paused: session.is_some(),
            ..Default::default()
        };
        endpoints(&mut a, input.imap, input.smtp)?;
        self.direct_account(
            direct_settings(&a, password.clone()),
            state.proxy_options(a.proxy_id.as_deref())?,
        )?;
        if let Some(session) = session {
            if password.trim().is_empty() {
                return Err(failure("An account credential is required"));
            }
            self.recover_pending_account_restore()?;
            if state.secrets.get_secret(a.keychain_ref.clone())?.is_some() {
                return Err(failure("Account credential already exists"));
            }
            self.save_restored_accounts(std::slice::from_ref(&a), vec![password], Some(&session))?;
            self.start_account(&a, None)?;
            state.changed_account(&a.id);
            return Ok(a.into());
        }
        self.insert_account(a, password, None)
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl SimpleMailEngine {
    pub async fn add_gmail_account(
        &self,
        input: GmailAccountInput,
        refresh_token: String,
        access_token: String,
    ) -> Result<FfiAccount, MailError> {
        let state = self.state()?;
        let _changes = state.changes.lock().await;
        let id = Uuid::new_v4().to_string();
        let (email, color_hex) =
            state.new_account_fields(&input.email, input.color_hex.as_deref(), &id)?;
        gmail::redirect_uri(&input.client_id).map_err(failure)?;
        state.proxy_options(input.proxy_id.as_deref())?;
        if access_token.is_empty() {
            return Err(failure("Google access token is missing"));
        }
        let a = Account {
            keychain_ref: format!("account:{id}:oauth_refresh"),
            id,
            email,
            color_hex,
            display_name: input.display_name,
            sender_name: input.sender_name,
            oauth_client_id: Some(input.client_id),
            provider_id: "gmail".into(),
            proxy_id: input.proxy_id,
            transport: "gmail_api".into(),
            ..Default::default()
        };
        self.insert_account(a, refresh_token, Some(access_token))
    }

    #[uniffi::method(default(session = None))]
    pub async fn update_account(
        &self,
        input: UpdateAccountInput,
        new_secret: Option<String>,
        session: Option<Arc<ConfigSyncSession>>,
    ) -> Result<FfiAccount, MailError> {
        let state = self.state()?;
        let (_changes, old) = state.begin_edit(&input.id, session.as_deref()).await?;
        let mut a = old.clone();
        a.display_name = input.display_name;
        a.sender_name = input.sender_name;
        a.signature_html = input.signature_html;
        a.proxy_id = input.proxy_id;
        if let Some(color_hex) = input.color_hex.as_deref() {
            a.color_hex = validate_color_hex(color_hex)?;
        }
        endpoints(&mut a, input.imap, input.smtp)?;
        if !has_preset_overrides(&old) || new_secret.is_none() {
            let options = state.proxy_options(a.proxy_id.as_deref())?;
            if a.transport == "imap_smtp" {
                self.direct_account(
                    direct_settings(
                        &a,
                        new_secret
                            .clone()
                            .map_or_else(|| state.secret(&a.keychain_ref), Ok)?,
                    ),
                    options,
                )?;
            }
        }
        if let Some(secret) = new_secret {
            if a.transport != "imap_smtp" || secret.trim().is_empty() {
                return Err(failure("An IMAP account and new credential are required"));
            }
            return self
                .replace_account_credential(
                    old,
                    secret,
                    "password",
                    None,
                    Some(&a),
                    session.as_deref(),
                )
                .await;
        }
        state.stop_account(&a.id).await;
        let result = state.store.commit_account_edit(&old, &mut a, || {
            session
                .as_deref()
                .map(ConfigSyncSession::permit)
                .transpose()
        });
        if let Err(error) = result {
            if let Ok(current) = state.account(&a.id) {
                let _ = self.start_account(&current, None);
            }
            return Err(failure(error));
        }
        self.start_account(&a, None)?;
        state.changed_account(&a.id);
        Ok(a.into())
    }

    pub async fn reauthorize_gmail(
        &self,
        account_id: String,
        client_id: String,
        refresh_token: String,
        access_token: String,
    ) -> Result<(), MailError> {
        let state = self.state()?;
        let _changes = state.changes.lock().await;
        let old = state.account(&account_id)?;
        if old.transport != "gmail_api" || refresh_token.is_empty() || access_token.is_empty() {
            return Err(failure("A Google account and new tokens are required"));
        }
        gmail::redirect_uri(&client_id).map_err(failure)?;
        self.replace_account_credential(
            old,
            refresh_token,
            "oauth_refresh",
            Some((client_id, access_token)),
            None,
            None,
        )
        .await
        .map(drop)
    }

    #[uniffi::method(default(session = None))]
    pub async fn reauthorize_direct_account(
        &self,
        account_id: String,
        password: String,
        session: Option<Arc<ConfigSyncSession>>,
    ) -> Result<(), MailError> {
        let state = self.state()?;
        let (_changes, old) = state.begin_edit(&account_id, session.as_deref()).await?;
        if old.transport != "imap_smtp" || password.trim().is_empty() {
            return Err(failure("An IMAP account and new credential are required"));
        }
        if !has_preset_overrides(&old) {
            self.make_provider(&old, None)?;
        }
        self.replace_account_credential(old, password, "password", None, None, session.as_deref())
            .await
            .map(drop)
    }

    pub async fn set_account_sync_paused(
        &self,
        account_id: String,
        paused: bool,
    ) -> Result<(), MailError> {
        let state = self.state()?;
        let _changes = state.changes.lock().await;
        state
            .sync
            .set_paused(&account_id, paused)
            .map_err(failure)?;
        state.stop_account(&account_id).await;
        let a = state.account(&account_id)?;
        self.start_account(&a, None)?;
        if !paused {
            state
                .events
                .send(MailEvent::SyncStatusChanged {
                    account_id: a.id.clone(),
                    status: SyncStatus::Syncing,
                })
                .ok();
        }
        state.changed_account(&a.id);
        Ok(())
    }

    pub async fn remove_account(&self, account_id: String) -> Result<(), MailError> {
        let state = self.state()?;
        let _changes = state.changes.lock().await;
        let a = state.account(&account_id)?;
        state.stop_account(&account_id).await;
        let removed = state.cache.delete_account(&state.store, &account_id).await;
        if state.store.account(&account_id).map_err(failure)?.is_some() {
            self.start_account(&a, None)?;
        } else {
            state.sync.remove_account_control(&account_id);
            self.budgets.lock().unwrap().remove(&a.email);
            state.changed_account(&account_id);
            state.secrets.delete_secret(a.keychain_ref)?;
            core::outbox::OutboxRunner::prune_orphans(&state.store, &state.cache)
                .await
                .map_err(failure)?;
        }
        removed.map_err(failure)
    }

    pub async fn test_direct_connection(
        &self,
        settings: DirectSettings,
        proxy: ProxyOptions,
    ) -> Result<ConnectionTestReport, MailError> {
        let a = self.direct_account(settings, proxy)?;
        let (imap, smtp) = tokio::join!(a.test_imap(), a.test_smtp());
        let split = |result: Result<u64, MailError>| match result {
            Ok(ms) => (Some(ms), None),
            Err(e) => (None, Some(e.to_string())),
        };
        let (imap_ms, imap_error) = split(imap);
        let (smtp_ms, smtp_error) = split(smtp);
        Ok(ConnectionTestReport {
            imap_ms,
            imap_error,
            smtp_ms,
            smtp_error,
        })
    }

    pub fn list_proxies(&self) -> Result<Vec<ProxyInput>, MailError> {
        Ok(self
            .state()?
            .store
            .proxies()
            .map_err(failure)?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub fn resolve_proxy(&self, id: Option<String>) -> Result<ProxyOptions, MailError> {
        self.state()?.proxy_options(id.as_deref())
    }

    pub async fn upsert_proxy(
        &self,
        input: ProxyInput,
        password: Option<String>,
    ) -> Result<ProxyInput, MailError> {
        let state = self.state()?;
        let _changes = state.changes.lock().await;
        let id = input
            .id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let old = state.store.proxy(&id).map_err(failure)?;
        let key = format!("proxy:{id}:password");
        let current = if let Some(reference) = old.as_ref().and_then(|p| p.keychain_ref.clone()) {
            state.secrets.get_secret(reference)?
        } else {
            None
        };
        let secret = password.or_else(|| current.clone()).filter(|p| {
            !p.is_empty()
                && !input.username.is_empty()
                && matches!(input.kind.as_str(), "http" | "socks5")
        });
        let options = proxy_options(&input, secret.clone())?;
        if !matches!(options, ProxyOptions::System) {
            self.proxy(options, String::new())?;
        }
        if let Some(secret) = &secret {
            state.secrets.set_secret(key.clone(), secret.clone())?;
        }
        let p = ProxyRecord {
            id: id.clone(),
            name: input.name,
            kind: input.kind,
            host: Some(input.host),
            port: Some(input.port),
            username: Some(input.username),
            keychain_ref: secret.as_ref().map(|_| key.clone()),
        };
        if let Err(error) = state.store.upsert_proxy(&p) {
            if secret.is_some() {
                if let Some(old) = current {
                    state.secrets.set_secret(key, old)?;
                } else {
                    state.secrets.delete_secret(key)?;
                }
            }
            return Err(failure(error));
        }
        if secret.is_none() {
            state.secrets.delete_secret(key)?;
        }
        self.restart_proxy_accounts(&id).await?;
        Ok(p.into())
    }

    pub async fn delete_proxy(&self, id: String) -> Result<(), MailError> {
        let state = self.state()?;
        let _changes = state.changes.lock().await;
        let affected = state
            .store
            .accounts()
            .map_err(failure)?
            .into_iter()
            .filter(|a| a.proxy_id.as_ref() == Some(&id))
            .collect::<Vec<_>>();
        let proxy = state.store.proxy(&id).map_err(failure)?;
        state.store.delete_proxy(&id).map_err(failure)?;
        for a in affected {
            state.stop_account(&a.id).await;
            self.start_account(&state.account(&a.id)?, None)?;
        }
        if let Some(key) = proxy.and_then(|p| p.keychain_ref) {
            state.secrets.delete_secret(key)?;
        }
        Ok(())
    }

    pub async fn test_proxy(
        &self,
        input: ProxyInput,
        password: Option<String>,
    ) -> Result<u64, MailError> {
        let state = self.state()?;
        let stored = input
            .id
            .as_deref()
            .map(|id| state.store.proxy(id))
            .transpose()
            .map_err(failure)?
            .flatten()
            .and_then(|p| p.keychain_ref);
        let password = match password {
            Some(p) => Some(p),
            None => stored.as_deref().map(|key| state.secret(key)).transpose()?,
        };
        let route = self.proxy(
            proxy_options(&input, password)?,
            "https://gmail.googleapis.com/".into(),
        )?;
        let started = Instant::now();
        connect_stream("gmail.googleapis.com", 443, &route)
            .await
            .map_err(failure)?;
        Ok(started.elapsed().as_millis() as u64)
    }
}
