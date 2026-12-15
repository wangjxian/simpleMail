use super::*;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const PAYLOAD_VERSION: u8 = 1;
const MAX_BACKUP_ACCOUNTS: usize = 128;
const MAX_BACKUP_PAYLOAD: usize = 4 * 1024 * 1024 - 53;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountBackup {
    version: u8,
    accounts: Vec<PortableAccount>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PortableAccount {
    email: String,
    display_name: String,
    sender_name: String,
    signature_html: String,
    color_hex: String,
    connection: Connection,
    credential: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case", deny_unknown_fields)]
enum Connection {
    ImapSmtp {
        profile_id: String,
        imap: Option<Endpoint>,
        smtp: Option<Endpoint>,
    },
    GmailApi {
        client_id: String,
    },
}

#[derive(uniffi::Record)]
pub struct FfiAccountRestoreResult {
    pub restored: u32,
    pub skipped: u32,
    pub restart_required: u32,
}

impl SimpleMailEngine {
    pub(crate) fn recover_pending_account_restore(&self) -> Result<(), MailError> {
        let state = self.state()?;
        let pending = state.store.pending_account_restore().map_err(failure)?;
        if pending.is_empty() {
            return Ok(());
        }
        let owned: HashSet<_> = state
            .store
            .accounts()
            .map_err(failure)?
            .into_iter()
            .map(|account| account.keychain_ref)
            .collect();
        let mut failed = false;
        for key in pending.into_iter().filter(|key| !owned.contains(key)) {
            failed |= state.secrets.delete_secret(key).is_err();
        }
        if failed {
            return Err(failure(
                "Cleanup of the previous restore is pending. Unlock Keychain and retry.",
            ));
        }
        state.store.clear_account_restore().map_err(failure)
    }

    fn import_account_payload(&self, payload: &[u8]) -> Result<(Vec<Account>, u32), MailError> {
        if payload.len() > MAX_BACKUP_PAYLOAD {
            return Err(failure("Account backup is too large"));
        }
        let backup: AccountBackup = serde_json::from_slice(payload)
            .map_err(|_| failure("Invalid account backup payload"))?;
        if backup.version != PAYLOAD_VERSION
            || backup.accounts.is_empty()
            || backup.accounts.len() > MAX_BACKUP_ACCOUNTS
        {
            return Err(failure("Invalid account backup version or account count"));
        }
        let state = self.state()?;
        self.recover_pending_account_restore()?;
        let existing = state.store.accounts().map_err(failure)?;
        let mut sort_order = existing
            .iter()
            .map(|account| account.sort_order)
            .max()
            .unwrap_or(-1);
        let mut emails: HashSet<_> = existing
            .iter()
            .map(|account| account.email.to_lowercase())
            .collect();
        let mut accounts = Vec::new();
        let mut credentials = Vec::new();
        let mut skipped = 0;
        for record in backup.accounts {
            let email = validate_email(&record.email)?;
            let color_hex = validate_color_hex(&record.color_hex)?;
            if record.credential.trim().is_empty() {
                return Err(failure("Account backup is missing a credential"));
            }
            let id = Uuid::new_v4().to_string();
            let mut account = Account {
                id,
                email,
                color_hex,
                display_name: record.display_name,
                sender_name: record.sender_name,
                signature_html: record.signature_html,
                ..Default::default()
            };
            let secret_kind = match record.connection {
                Connection::ImapSmtp {
                    profile_id,
                    imap,
                    smtp,
                } => {
                    account.transport = "imap_smtp".into();
                    account.provider_id = profile_id;
                    endpoints(&mut account, imap, smtp).map_err(|_| {
                        failure("Account backup contains an invalid server or OAuth configuration")
                    })?;
                    "password"
                }
                Connection::GmailApi { client_id } => {
                    account.transport = "gmail_api".into();
                    account.provider_id = "gmail".into();
                    account.oauth_client_id = Some(client_id);
                    "oauth_refresh"
                }
            };
            if !emails.insert(account.email.clone()) {
                skipped += 1;
                continue;
            }
            sort_order = sort_order.saturating_add(1);
            account.sort_order = sort_order;
            account.keychain_ref = format!("account:{}:{secret_kind}", account.id);
            self.make_provider(&account, None).map_err(|_| {
                failure("Account backup contains an invalid server or OAuth configuration")
            })?;
            accounts.push(account);
            credentials.push(record.credential);
        }
        if accounts.is_empty() {
            return Ok((accounts, skipped));
        }
        self.save_restored_accounts(&accounts, credentials, None)?;
        Ok((accounts, skipped))
    }

    pub(super) fn save_restored_accounts(
        &self,
        accounts: &[Account],
        credentials: Vec<String>,
        session: Option<&ConfigSyncSession>,
    ) -> Result<(), MailError> {
        let state = self.state()?;
        // Persist only references before touching Keychain. SQLite commits the rows and drops the journal together.
        let refs: Vec<_> = accounts
            .iter()
            .map(|account| account.keychain_ref.clone())
            .collect();
        state.store.stage_account_restore(&refs).map_err(failure)?;
        let saved = (|| {
            if let Some(session) = session {
                drop(session.permit().map_err(failure)?);
            }
            for (key, credential) in refs.into_iter().zip(credentials) {
                state
                    .secrets
                    .set_secret(key, credential)
                    .map_err(|_| failure("Could not save backup credentials in Keychain"))?;
            }
            state
                .store
                .commit_account_restore(accounts, || {
                    session.map(ConfigSyncSession::permit).transpose()
                })
                .map_err(|_| failure("Could not save restored accounts in the local database"))
        })();
        if let Err(error) = saved {
            self.recover_pending_account_restore()?;
            return Err(error);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Bridge, Fixture};
    use simplemail_core::store::MailStore;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FaultPlan {
        writes_until_failure: Option<u32>,
        block_cleanup: bool,
        collision: Option<(MailStore, Account)>,
    }

    #[derive(Clone, Default)]
    struct FaultSecrets {
        bridge: Bridge,
        plan: Arc<Mutex<FaultPlan>>,
    }

    impl SecretStore for FaultSecrets {
        fn get_secret(&self, key: String) -> Result<Option<String>, MailError> {
            self.bridge.get_secret(key)
        }

        fn set_secret(&self, key: String, value: String) -> Result<(), MailError> {
            self.bridge.set_secret(key, value)?;
            let mut plan = self.plan.lock().unwrap();
            if let Some((store, account)) = plan.collision.take() {
                store.insert_account(&account).map_err(failure)?;
            }
            if let Some(writes) = &mut plan.writes_until_failure {
                *writes -= 1;
                if *writes == 0 {
                    plan.writes_until_failure = None;
                    return Err(failure("injected keychain failure after write"));
                }
            }
            Ok(())
        }

        fn delete_secret(&self, key: String) -> Result<(), MailError> {
            if self.plan.lock().unwrap().block_cleanup {
                return Err(failure("injected keychain cleanup failure"));
            }
            self.bridge.delete_secret(key)
        }
    }

    fn portable_payload() -> Vec<u8> {
        let endpoint = |port| {
            Some(Endpoint {
                host: "127.0.0.1".into(),
                port,
                starttls: true,
            })
        };
        let account = |email: &str, connection, credential: &str| PortableAccount {
            email: email.into(),
            display_name: "Synthetic account".into(),
            sender_name: "Fixture".into(),
            signature_html: "<b>Fixture signature</b>".into(),
            color_hex: "#123456".into(),
            connection,
            credential: credential.into(),
        };
        serde_json::to_vec(&AccountBackup {
            version: PAYLOAD_VERSION,
            accounts: vec![
                account(
                    "imap@example.test",
                    Connection::ImapSmtp {
                        profile_id: "custom".into(),
                        imap: endpoint(1143),
                        smtp: endpoint(1025),
                    },
                    "fixture-authorization",
                ),
                account(
                    "gmail@example.test",
                    Connection::GmailApi {
                        client_id: "synthetic.apps.googleusercontent.com".into(),
                    },
                    "fixture-refresh",
                ),
            ],
        })
        .unwrap()
    }

    #[tokio::test]
    async fn roundtrip_and_skip_existing_preserve_device_state() {
        let first = Fixture::new();
        let source_secrets = FaultSecrets::default();
        let source = first
            .open_with_secrets(&source_secrets.bridge, Box::new(source_secrets.clone()))
            .await;
        let (created, skipped) = source.import_account_payload(&portable_payload()).unwrap();
        assert_eq!((created.len(), skipped), (2, 0));
        let payload = source.export_account_backup().await.unwrap();
        let second = Fixture::new();
        let target_secrets = FaultSecrets::default();
        let target = second
            .open_with_secrets(&target_secrets.bridge, Box::new(target_secrets.clone()))
            .await;
        let store = &target.state().unwrap().store;
        store
            .upsert_proxy(&ProxyRecord {
                id: "device-proxy".into(),
                kind: "direct".into(),
                ..Default::default()
            })
            .unwrap();
        let local = Account {
            id: "existing".into(),
            email: "imap@example.test".into(),
            keychain_ref: "existing-key".into(),
            archive_mode: "disabled".into(),
            proxy_id: Some("device-proxy".into()),
            sort_order: 10,
            provider_id: "custom".into(),
            transport: "imap_smtp".into(),
            ..Default::default()
        };
        target_secrets
            .set_secret(local.keychain_ref.clone(), "local fixture secret".into())
            .unwrap();
        store.insert_account(&local).unwrap();
        let (added, skipped) = target.import_account_payload(&payload).unwrap();
        assert_eq!((added.len(), skipped), (1, 1));
        let gmail = &added[0];
        assert_eq!(
            gmail.oauth_client_id.as_deref(),
            Some("synthetic.apps.googleusercontent.com")
        );
        assert_ne!(gmail.keychain_ref, created[1].keychain_ref);
        assert_eq!(gmail.sort_order, 11);
        assert!(
            target_secrets
                .get_secret(gmail.keychain_ref.clone())
                .unwrap()
                .as_deref()
                == Some("fixture-refresh")
        );
        assert!(
            target_secrets
                .get_secret(local.keychain_ref.clone())
                .unwrap()
                .as_deref()
                == Some("local fixture secret")
        );
        assert_eq!(store.account(&local.id).unwrap().unwrap(), local);
        assert_eq!(target.import_account_payload(&payload).unwrap().1, 2);
        assert_eq!(store.accounts().unwrap().len(), 2);
        source.shutdown().await;
        target.shutdown().await;
    }

    #[test]
    fn cancellation_at_commit_rolls_back_labels_and_keeps_restore_journal() {
        let store = MailStore::open_in_memory().unwrap();
        let session = ConfigSyncSession::new();
        let row = Account {
            id: "local".into(),
            email: "local@example.test".into(),
            provider_id: "qq".into(),
            transport: "imap_smtp".into(),
            keychain_ref: "existing".into(),
            ..Default::default()
        };
        store.insert_account(&row).unwrap();
        let result = store.update_account_labels(&row.id, "changed", "changed", "#ABCDE0", || {
            session.invalidate();
            session.permit()
        });
        assert!(result.is_err());
        assert_eq!(store.account(&row.id).unwrap().unwrap(), row);
        let refs = vec!["pending".to_owned()];
        store.stage_account_restore(&refs).unwrap();
        let new_row = Account {
            id: "new".into(),
            email: "new@example.test".into(),
            keychain_ref: refs[0].clone(),
            ..row.clone()
        };
        assert!(
            store
                .commit_account_restore(&[new_row], || session.permit())
                .is_err()
        );
        assert_eq!(store.pending_account_restore().unwrap(), refs);
        assert_eq!(store.accounts().unwrap(), vec![row]);
    }

    #[tokio::test]
    async fn keychain_partial_write_is_cleaned_before_a_retry() {
        let fixture = Fixture::new();
        let secrets = FaultSecrets::default();
        let engine = fixture
            .open_with_secrets(&secrets.bridge, Box::new(secrets.clone()))
            .await;
        *secrets.plan.lock().unwrap() = FaultPlan {
            writes_until_failure: Some(2),
            block_cleanup: true,
            collision: None,
        };
        assert!(engine.import_account_payload(&portable_payload()).is_err());
        let store = &engine.state().unwrap().store;
        assert!(store.accounts().unwrap().is_empty());
        assert_eq!(store.pending_account_restore().unwrap().len(), 2);
        assert_eq!(secrets.bridge.0.lock().unwrap().len(), 2);
        assert!(engine.import_account_payload(&portable_payload()).is_err());
        secrets.plan.lock().unwrap().block_cleanup = false;
        let (created, skipped) = engine.import_account_payload(&portable_payload()).unwrap();
        assert_eq!((created.len(), skipped), (2, 0));
        assert_eq!(secrets.bridge.0.lock().unwrap().len(), 2);
        assert!(store.pending_account_restore().unwrap().is_empty());
        assert!(
            secrets
                .get_secret(created[0].keychain_ref.clone())
                .unwrap()
                .as_deref()
                == Some("fixture-authorization")
        );
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn sqlite_conflict_rolls_back_all_rows_and_new_credentials() {
        let fixture = Fixture::new();
        let secrets = FaultSecrets::default();
        let engine = fixture
            .open_with_secrets(&secrets.bridge, Box::new(secrets.clone()))
            .await;
        let store = &engine.state().unwrap().store;
        let concurrent = Account {
            id: "other-writer".into(),
            email: "gmail@example.test".into(),
            keychain_ref: "other-key".into(),
            ..Default::default()
        };
        secrets.plan.lock().unwrap().collision = Some(((**store).clone(), concurrent.clone()));
        assert!(engine.import_account_payload(&portable_payload()).is_err());
        assert_eq!(store.accounts().unwrap(), vec![concurrent]);
        assert!(store.pending_account_restore().unwrap().is_empty());
        assert!(secrets.bridge.0.lock().unwrap().is_empty());
        let (restored, skipped) = engine.import_account_payload(&portable_payload()).unwrap();
        assert_eq!((restored.len(), skipped), (1, 1));
        assert_eq!(store.accounts().unwrap().len(), 2);
        engine.shutdown().await;
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl SimpleMailEngine {
    pub async fn export_account_backup(&self) -> Result<Vec<u8>, MailError> {
        let state = self.state()?;
        let _changes = state.changes.lock().await;
        let accounts = state.store.accounts().map_err(failure)?;
        if accounts.is_empty() || accounts.len() > MAX_BACKUP_ACCOUNTS {
            return Err(failure(
                "Account backup requires between 1 and 128 accounts",
            ));
        }
        let mut records = Vec::with_capacity(accounts.len());
        for account in accounts {
            let (imap, smtp) = stored_endpoints(&account);
            if account.transport == "imap_smtp" {
                validate_servers(&account.provider_id, imap.as_ref(), smtp.as_ref())?;
            }
            let credential = state
                .secret(&account.keychain_ref)
                .map_err(|_| failure("An account credential is unavailable in Keychain"))?;
            let color_hex = account_color(&account).into();
            let connection = match account.transport.as_str() {
                "imap_smtp" => Connection::ImapSmtp {
                    profile_id: account.provider_id,
                    imap,
                    smtp,
                },
                "gmail_api" => Connection::GmailApi {
                    client_id: account
                        .oauth_client_id
                        .ok_or_else(|| failure("Google OAuth client ID is missing"))?,
                },
                _ => {
                    return Err(failure(
                        "Account backup contains an unsupported account type",
                    ));
                }
            };
            records.push(PortableAccount {
                email: account.email,
                display_name: account.display_name,
                sender_name: account.sender_name,
                signature_html: account.signature_html,
                color_hex,
                connection,
                credential,
            });
        }
        let payload = serde_json::to_vec(&AccountBackup {
            version: PAYLOAD_VERSION,
            accounts: records,
        })
        .map_err(|_| failure("Could not encode account backup"))?;
        if payload.len() > MAX_BACKUP_PAYLOAD {
            return Err(failure("Account backup is too large"));
        }
        Ok(payload)
    }

    pub async fn restore_account_backup(
        &self,
        payload: Vec<u8>,
    ) -> Result<FfiAccountRestoreResult, MailError> {
        let state = self.state()?;
        let _changes = state.changes.lock().await;
        let (accounts, skipped) = self.import_account_payload(&payload)?;
        let mut restart_required = 0;
        for account in &accounts {
            if self.start_account(account, None).is_err() {
                restart_required += 1;
            }
        }
        if !accounts.is_empty() {
            let _ = state.events.send(MailEvent::AccountsUpdated);
        }
        Ok(FfiAccountRestoreResult {
            restored: accounts.len() as u32,
            skipped,
            restart_required,
        })
    }
}
