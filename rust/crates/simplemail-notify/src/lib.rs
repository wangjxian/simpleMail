use std::{collections::BTreeMap, sync::Arc};

use serde::{Deserialize, Serialize};
use simplemail_core::{
    provider::MailEvent,
    store::{MailStore, StoreResult},
};
use tokio::{sync::broadcast, task::JoinSet};

mod relay;
pub use relay::{PushChannel, Relay};

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct NotificationSettings {
    #[serde(skip)]
    pub push: Option<PushChannel>,
    pub system_enabled: bool,
    pub enabled_accounts: Option<Vec<String>>,
    pub only_focused: bool,
    pub dnd_enabled: bool,
    pub dnd_start_minute: u16,
    pub dnd_end_minute: u16,
}

impl NotificationSettings {
    pub fn in_do_not_disturb(&self, minute: u16) -> bool {
        let (start, end) = (self.dnd_start_minute, self.dnd_end_minute);
        if !self.dnd_enabled || [start, end, minute].into_iter().any(|time| time >= 1440) {
            return false;
        }
        if start <= end {
            (start..end).contains(&minute)
        } else {
            minute >= start || minute < end
        }
    }

    fn allows(&self, account: &str, minute: u16) -> bool {
        !self.in_do_not_disturb(minute)
            && self
                .enabled_accounts
                .as_ref()
                .is_none_or(|ids| ids.iter().any(|id| id == account))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct SystemNotification {
    pub account_id: String,
    pub message_id: i64,
    pub is_outbox_failure: bool,
    pub title: String,
    pub body: String,
    pub group: String,
}

pub trait SystemNotificationSink: Send + Sync {
    fn notify(&self, notification: SystemNotification) -> Result<(), String>;
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct DeliveryReport {
    pub relay_accepted: usize,
    pub relay_unconfirmed: usize,
    pub claimed: usize,
    pub system_delivered: usize,
    pub system_failed: usize,
}

#[derive(Clone)]
pub struct NotificationDispatcher {
    system: Arc<dyn SystemNotificationSink>,
}

impl NotificationDispatcher {
    pub fn new(system: Arc<dyn SystemNotificationSink>) -> Self {
        Self { system }
    }

    pub async fn handle_new_messages(
        &self,
        store: &MailStore,
        account_id: &str,
        message_ids: &[i64],
        settings: &NotificationSettings,
        now_local_minute: u16,
    ) -> StoreResult<DeliveryReport> {
        let mut report = DeliveryReport::default();
        let channel = settings
            .push
            .as_ref()
            .filter(|p| p.account_id == account_id);
        // Only the receiving phone suppresses local alerts for the paired mailbox.
        let system = settings.system_enabled && !channel.is_some_and(|p| p.receiving);
        let relay = channel.and_then(|p| p.relay.as_ref());
        if !(system || relay.is_some()) || !settings.allows(account_id, now_local_minute) {
            return Ok(report);
        }
        let Some(account) = store.account(account_id)? else {
            return Ok(report);
        };
        let group = if account.display_name.is_empty() {
            &account.email
        } else {
            &account.display_name
        };
        for &id in message_ids {
            let Some(message) = store.message(id)? else {
                continue;
            };
            // Claim before delivery so a crash or a partial sink failure cannot send a duplicate.
            if !store.claim_notification(account_id, id, settings.only_focused)? {
                continue;
            }
            report.claimed += 1;
            let sender = if message.from_name.is_empty() {
                message.from_addr
            } else {
                message.from_name
            };
            if system {
                let notification = SystemNotification {
                    account_id: account_id.into(),
                    message_id: id,
                    is_outbox_failure: false,
                    title: sender,
                    body: message.subject,
                    group: group.clone(),
                };
                if self.system.notify(notification).is_ok() {
                    report.system_delivered += 1;
                } else {
                    report.system_failed += 1;
                }
            }
            if let Some(relay) = relay {
                if relay.forward(store, &account, id).await {
                    report.relay_accepted += 1;
                } else {
                    report.relay_unconfirmed += 1;
                }
            }
        }
        Ok(report)
    }

    pub fn notify_outbox_failed(
        &self,
        account_id: &str,
        outbox_id: i64,
        error: &str,
        settings: &NotificationSettings,
        now_local_minute: u16,
    ) -> bool {
        settings.system_enabled
            && settings.allows(account_id, now_local_minute)
            && self
                .system
                .notify(SystemNotification {
                    account_id: account_id.into(),
                    message_id: outbox_id,
                    is_outbox_failure: true,
                    title: "Message could not be sent".into(),
                    body: error.into(),
                    group: account_id.into(),
                })
                .is_ok()
    }

    pub async fn run_notification_listener(
        &self,
        store: MailStore,
        mut events: broadcast::Receiver<MailEvent>,
        settings: NotificationSettings,
        local_minute: impl Fn() -> u16,
    ) -> StoreResult<()> {
        let mut batches = JoinSet::new();
        let settings = Arc::new(settings);
        let deliver = |account_id: String, message_ids: Vec<i64>| {
            let (dispatcher, store, settings) = (self.clone(), store.clone(), settings.clone());
            let minute = local_minute();
            async move {
                dispatcher
                    .handle_new_messages(&store, &account_id, &message_ids, &settings, minute)
                    .await
            }
        };
        let log_failure = |batch: Result<StoreResult<DeliveryReport>, tokio::task::JoinError>| {
            if batch.map_err(Into::into).and_then(|result| result).is_err() {
                eprintln!("Notification batch failed");
            }
        };
        loop {
            tokio::select! {
                Some(batch) = batches.join_next(), if !batches.is_empty() => {
                    log_failure(batch);
                }
                event = events.recv() => match event {
                    Ok(MailEvent::NewMessages { account_id, message_ids }) => {
                        batches.spawn(deliver(account_id, message_ids));
                    }
                    Ok(MailEvent::OutboxFailed { account_id, outbox_id, error }) => {
                        self.notify_outbox_failed(&account_id, outbox_id, &error, &settings, local_minute());
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        match store.recent_unnotified_messages() {
                            Ok(messages) => {
                                let mut by_account = BTreeMap::<_, Vec<_>>::new();
                                for (account, id) in messages {
                                    by_account.entry(account).or_default().push(id);
                                }
                                for (account, ids) in by_account {
                                    batches.spawn(deliver(account, ids));
                                }
                            }
                            Err(_) => eprintln!("Could not rescan unread notifications"),
                        }
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            }
        }
        while let Some(batch) = batches.join_next().await {
            log_failure(batch);
        }
        Ok(())
    }
}
