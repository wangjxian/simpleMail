use std::time::Duration;

use reqwest::Url;
use serde::Deserialize;
use simplemail_core::{
    push::valid_key,
    store::{Account, MailStore},
};
use simplemail_proto::transport::Proxy;

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub struct PushChannel {
    pub account_id: String,
    pub receiving: bool,
    pub relay: Option<Relay>,
}

#[derive(Clone, Deserialize)]
pub struct Relay {
    pub server: String,
    pub credential: String,
    pub namespace: String,
    pub owner: String,
}

impl Relay {
    pub fn valid(&self) -> bool {
        valid_key(&self.credential)
            && valid_key(&self.namespace)
            && self.namespace != self.credential
            && valid_key(&self.owner)
            && Url::parse(&self.server).is_ok_and(|url| {
                (url.scheme() == "https"
                    || (cfg!(test)
                        && url.scheme() == "http"
                        && url.host_str() == Some("127.0.0.1")))
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && url.path() == "/"
            })
    }

    pub(crate) async fn forward(&self, store: &MailStore, account: &Account, id: i64) -> bool {
        if !self.valid() || account.push_key(&self.namespace).as_ref() != Some(&self.owner) {
            return false;
        }
        let Ok(Some((_, message))) = store.push_message(account, &self.namespace, Some(id), None)
        else {
            return false;
        };
        let Ok(badge) = store.push_unread(&account.id) else {
            return false;
        };
        let Ok(client) = Proxy::Direct.http_client_with_timeout(Duration::from_secs(15)) else {
            return false;
        };
        client
            .post(format!("{}/event", self.server.trim_end_matches('/')))
            .bearer_auth(&self.credential)
            .json(&serde_json::json!({"account":self.owner, "message":message, "badge":badge}))
            .send()
            .await
            .is_ok_and(|response| response.status() == reqwest::StatusCode::ACCEPTED)
    }
}
