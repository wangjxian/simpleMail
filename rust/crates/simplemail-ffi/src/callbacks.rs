use std::{future::Future, pin::Pin, sync::Arc};

use crate::{
    MailError,
    core::provider::{MailEvent, SyncStatus},
};
use simplemail_notify::{SystemNotification, SystemNotificationSink};
use simplemail_translate::{AppleLocalTranslator, TranslateError};

#[uniffi::export(callback_interface)]
pub trait SecretStore: Send + Sync {
    fn get_secret(&self, key: String) -> Result<Option<String>, MailError>;
    fn set_secret(&self, key: String, value: String) -> Result<(), MailError>;
    fn delete_secret(&self, key: String) -> Result<(), MailError>;
}

#[uniffi::export(callback_interface)]
pub trait MailEventListener: Send + Sync {
    fn on_event(&self, event: FfiMailEvent);
}

#[uniffi::export(callback_interface)]
pub trait SystemNotificationBridge: Send + Sync {
    fn deliver_notification(&self, notification: FfiSystemNotification) -> Result<(), MailError>;
    fn local_minute(&self) -> u16;
}

#[uniffi::export(rust, foreign)]
#[async_trait::async_trait]
pub trait AppleTranslatorBridge: Send + Sync {
    fn detect_source_language(&self, text: String) -> Option<String>;

    async fn translate_texts(
        &self,
        source_lang: String,
        target_lang: String,
        texts: Vec<String>,
    ) -> Result<Vec<String>, MailError>;
}

pub(crate) struct Apple(pub Arc<dyn AppleTranslatorBridge>);

impl AppleLocalTranslator for Apple {
    fn detect_source_language(&self, text: &str) -> Option<String> {
        self.0.detect_source_language(text.into())
    }

    fn translate_texts<'a>(
        &'a self,
        source: &'a str,
        target: &'a str,
        texts: Vec<String>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, TranslateError>> + Send + 'a>> {
        Box::pin(async move {
            self.0
                .translate_texts(source.into(), target.into(), texts)
                .await
                .map_err(|error| match error {
                    MailError::LanguagePackMissing {
                        source_lang,
                        target_lang,
                    } => TranslateError::LanguagePackMissing {
                        source_lang,
                        target_lang,
                    },
                    error => TranslateError::Local(error.to_string()),
                })
        })
    }
}

#[derive(uniffi::Record)]
pub struct FfiSystemNotification {
    pub account_id: String,
    pub message_id: i64,
    pub is_outbox_failure: bool,
    pub title: String,
    pub body: String,
    pub group: String,
}

pub(crate) struct Notifications(pub Box<dyn SystemNotificationBridge>);

impl SystemNotificationSink for Notifications {
    fn notify(&self, n: SystemNotification) -> Result<(), String> {
        self.0
            .deliver_notification(FfiSystemNotification {
                account_id: n.account_id,
                message_id: n.message_id,
                is_outbox_failure: n.is_outbox_failure,
                title: n.title,
                body: n.body,
                group: n.group,
            })
            .map_err(|error| error.to_string())
    }
}

#[derive(Clone, Copy, uniffi::Enum)]
pub enum FfiSyncStatus {
    Syncing,
    Idle,
    Paused,
    BackingOff,
    AuthRequired,
}

impl From<SyncStatus> for FfiSyncStatus {
    fn from(value: SyncStatus) -> Self {
        match value {
            SyncStatus::Syncing => Self::Syncing,
            SyncStatus::Idle => Self::Idle,
            SyncStatus::Paused => Self::Paused,
            SyncStatus::BackingOff => Self::BackingOff,
            SyncStatus::AuthRequired => Self::AuthRequired,
        }
    }
}

#[derive(uniffi::Enum)]
pub enum FfiToastLevel {
    Warning,
}

#[derive(uniffi::Enum)]
pub enum FfiMailEvent {
    AccountsUpdated,
    FoldersUpdated {
        account_id: String,
    },
    MessagesUpdated {
        account_id: String,
        folder_ids: Vec<i64>,
    },
    NewMessages {
        account_id: String,
        message_ids: Vec<i64>,
    },
    DraftsUpdated {
        account_id: String,
    },
    OutboxUpdated {
        account_id: String,
    },
    OutboxSent {
        account_id: String,
        outbox_id: i64,
        rfc_message_id: String,
    },
    OutboxFailed {
        account_id: String,
        outbox_id: i64,
        message: String,
    },
    AccountAuthError {
        account_id: String,
        message: String,
    },
    SyncStatusChanged {
        account_id: String,
        status: FfiSyncStatus,
    },
    Toast {
        level: FfiToastLevel,
        message: String,
    },
}

impl From<MailEvent> for FfiMailEvent {
    fn from(event: MailEvent) -> Self {
        match event {
            MailEvent::AccountsUpdated => Self::AccountsUpdated,
            MailEvent::FoldersUpdated { account_id } => Self::FoldersUpdated { account_id },
            MailEvent::MessagesUpdated {
                account_id,
                folder_ids,
            } => Self::MessagesUpdated {
                account_id,
                folder_ids,
            },
            MailEvent::NewMessages {
                account_id,
                message_ids,
            } => Self::NewMessages {
                account_id,
                message_ids,
            },
            MailEvent::DraftsUpdated { account_id } => Self::DraftsUpdated { account_id },
            MailEvent::OutboxUpdated { account_id } => Self::OutboxUpdated { account_id },
            MailEvent::OutboxSent {
                account_id,
                outbox_id,
                rfc_message_id,
            } => Self::OutboxSent {
                account_id,
                outbox_id,
                rfc_message_id,
            },
            MailEvent::OutboxFailed {
                account_id,
                outbox_id,
                error,
            } => Self::OutboxFailed {
                account_id,
                outbox_id,
                message: error,
            },
            MailEvent::AccountAuthError {
                account_id,
                message,
            } => Self::AccountAuthError {
                account_id,
                message,
            },
            MailEvent::SyncStatusChanged { account_id, status } => Self::SyncStatusChanged {
                account_id,
                status: status.into(),
            },
            MailEvent::Toast { message, .. } => Self::Toast {
                level: FfiToastLevel::Warning,
                message,
            },
        }
    }
}
