//! Optional, single-account monitor. Run as an unprivileged user in a dedicated private directory.
#[cfg(unix)]
mod monitor {
    use serde::Deserialize;
    use simplemail_core::{
        store::{Account, MailStore, StoreResult},
        sync::SyncCoordinator,
    };
    use simplemail_notify::{
        NotificationDispatcher, NotificationSettings, PushChannel, Relay, SystemNotification,
        SystemNotificationSink,
    };
    use simplemail_proto::{
        account::{AccountBudget, DirectConfig},
        gmail::Gmail,
        imap::ImapProvider,
        profiles,
        transport::Proxy,
    };
    use std::{fs, os::unix::fs::MetadataExt, sync::Arc};

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Config {
        profile: String,
        email: String,
        secret: String,
        client_id: Option<String>,
        relay: Relay,
    }

    struct Headless;
    impl SystemNotificationSink for Headless {
        fn notify(&self, _: SystemNotification) -> Result<(), String> {
            Err("No local notifications".into())
        }
    }

    pub async fn run() -> StoreResult<()> {
        std::env::set_current_dir(std::env::args_os().nth(1).ok_or("directory")?)?;
        let directory = fs::metadata(".")?;
        let file = fs::symlink_metadata("monitor.json")?;
        if directory.mode() & 0o077 != 0
            || !file.is_file()
            || file.mode() & 0o077 != 0
            || directory.uid() != file.uid()
        {
            return Err("private directory required".into());
        }
        let config: Config = serde_json::from_slice(&fs::read("monitor.json")?)?;
        let gmail = config.profile == "gmail_api";
        if gmail != config.client_id.is_some() || config.client_id.as_deref() == Some("") {
            return Err("invalid login mode".into());
        }
        let account = Account {
            id: "monitor".into(),
            email: config.email,
            provider_id: if gmail {
                "gmail".into()
            } else {
                config.profile
            },
            transport: if gmail { "gmail_api" } else { "imap_smtp" }.into(),
            keychain_ref: "monitor".into(),
            ..Default::default()
        };
        if !config.relay.valid()
            || config.secret.is_empty()
            || account.push_key(&config.relay.namespace).as_ref() != Some(&config.relay.owner)
        {
            return Err("invalid configuration".into());
        }
        let store = MailStore::open("monitor.sqlite")?;
        match store.account(&account.id)? {
            None => store.insert_account(&account)?,
            Some(saved)
                if saved.push_key(&config.relay.namespace) == Some(config.relay.owner.clone()) => {}
            _ => return Err("wrong database".into()),
        }
        let (tx, rx) = tokio::sync::broadcast::channel(256);
        let sync = SyncCoordinator::new(Arc::new(store.clone()), Arc::new(tx));
        let settings = NotificationSettings {
            push: Some(PushChannel {
                account_id: account.id.clone(),
                receiving: false,
                relay: Some(config.relay),
            }),
            ..Default::default()
        };
        let dispatcher = NotificationDispatcher::new(Arc::new(Headless));
        let listener = dispatcher.run_notification_listener(store, rx, settings, || 0);
        let detect = async {
            if gmail {
                let gmail = Gmail::new(&Proxy::Direct, String::new())?
                    .with_refresh_token(config.client_id.ok_or("missing client")?, config.secret);
                if !gmail
                    .profile()
                    .await?
                    .email_address
                    .eq_ignore_ascii_case(&account.email)
                {
                    return Err("wrong mailbox".into());
                }
                sync.run_gmail(&account.id, &gmail, Default::default())
                    .await?;
            } else {
                let profile = profiles::find(&account.provider_id).ok_or("invalid preset")?;
                let provider = ImapProvider::new(
                    DirectConfig::preset(profile, account.email, config.secret, Proxy::Direct),
                    Arc::new(AccountBudget::new(profile.connection_limit)),
                )?;
                sync.run_imap_idle(&account.id, &provider, None, Default::default())
                    .await?;
            }
            Ok(())
        };
        tokio::select! { result = detect => result, result = listener => result }
    }
}

#[cfg(unix)]
#[tokio::main]
async fn main() {
    if monitor::run().await.is_err() {
        eprintln!("Mail monitor stopped. Check private configuration and service availability.");
        std::process::exit(1);
    }
}

#[cfg(not(unix))]
fn main() {
    panic!("Mail monitor requires Unix permissions");
}
