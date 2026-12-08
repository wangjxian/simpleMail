use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::{StreamExt, TryStreamExt, stream};
use reqwest::{Client, Method, RequestBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};
use simplemail_core::{Folder, HEADER_LIMIT, Header, SentReceipt};

use crate::{Result, account, transport::Proxy};

const ENDPOINT: &str = "https://gmail.googleapis.com/gmail/v1/users/me/";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const HEADERS: &[&str] = &["From", "Subject", "Date", "Message-ID"];

#[derive(Deserialize)]
pub struct Token {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: u64,
}

#[derive(Deserialize)]
struct OAuthFailure {
    error: String,
}

pub fn redirect_uri(client_id: &str) -> Result<String> {
    let prefix = client_id
        .strip_suffix(".apps.googleusercontent.com")
        .ok_or("expected a Google iOS OAuth Client ID")?;
    if prefix.is_empty()
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("invalid Google OAuth Client ID".into());
    }
    Ok(format!(
        "com.googleusercontent.apps.{prefix}:/oauth2redirect"
    ))
}

pub async fn exchange_code(
    proxy: &Proxy,
    client_id: &str,
    code: &str,
    verifier: &str,
) -> Result<Token> {
    let redirect = redirect_uri(client_id)?;
    token(
        proxy,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("code", code),
            ("code_verifier", verifier),
            ("redirect_uri", &redirect),
        ],
    )
    .await
}

pub async fn refresh(proxy: &Proxy, client_id: &str, refresh_token: &str) -> Result<Token> {
    redirect_uri(client_id)?;
    token(
        proxy,
        &[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", refresh_token),
        ],
    )
    .await
}

async fn token(proxy: &Proxy, form: &[(&str, &str)]) -> Result<Token> {
    let response = proxy
        .http_client()?
        .post(TOKEN_URL)
        .form(form)
        .send()
        .await
        .map_err(|err| err.without_url())?;
    let status = response.status();
    if !status.is_success() {
        let problem = response.json::<OAuthFailure>().await.ok();
        let message = match problem.as_ref().map(|body| body.error.as_str()) {
            Some("invalid_grant") => {
                "invalid_grant; authorize again if the refresh token has expired or been revoked"
            }
            Some("invalid_client" | "unauthorized_client") => {
                "check the Google iOS OAuth client and redirect configuration"
            }
            _ => "token endpoint rejected the request",
        };
        return Err(format!("Google OAuth {status}: {message}").into());
    }
    let token: Token = response
        .json()
        .await
        .map_err(|_| "invalid Google token response")?;
    if token.access_token.is_empty() || token.expires_in == 0 {
        return Err("invalid Google token response".into());
    }
    Ok(token)
}

pub struct Gmail {
    client: Client,
    access_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    email_address: String,
}
#[derive(Deserialize)]
struct Labels {
    #[serde(default)]
    labels: Vec<Label>,
}
#[derive(Deserialize)]
struct Label {
    id: String,
    name: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Messages {
    #[serde(default)]
    messages: Vec<MessageRef>,
    next_page_token: Option<String>,
}
#[derive(Deserialize)]
struct MessageRef {
    id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    id: String,
    #[serde(default)]
    label_ids: Vec<String>,
    payload: Option<Payload>,
}
#[derive(Deserialize)]
struct Payload {
    #[serde(default)]
    headers: Vec<Field>,
}
#[derive(Deserialize)]
struct Field {
    name: String,
    value: String,
}
#[derive(Serialize)]
struct RawMessage {
    raw: String,
}

impl Metadata {
    fn header(&self, name: &str) -> &str {
        self.payload
            .as_ref()
            .and_then(|part| {
                part.headers
                    .iter()
                    .find(|field| field.name.eq_ignore_ascii_case(name))
            })
            .map(|field| field.value.as_str())
            .unwrap_or_default()
    }

    fn into_header(self) -> Header {
        Header {
            id: self.id.clone(),
            message_id: self.header("Message-ID").into(),
            subject: self.header("Subject").into(),
            from: self.header("From").into(),
            date: self.header("Date").into(),
        }
    }
}

impl Gmail {
    pub fn new(proxy: &Proxy, access_token: String) -> Result<Self> {
        Ok(Self {
            client: proxy.http_client()?,
            access_token,
        })
    }

    fn request(&self, method: Method, path: &[&str]) -> RequestBuilder {
        let mut url = Url::parse(ENDPOINT).expect("valid Gmail endpoint");
        url.path_segments_mut()
            .expect("hierarchical Gmail endpoint")
            .pop_if_empty()
            .extend(path);
        self.client
            .request(method, url)
            .bearer_auth(&self.access_token)
    }

    async fn json<T: serde::de::DeserializeOwned>(request: RequestBuilder) -> Result<T> {
        let response = request.send().await.map_err(|error| error.without_url())?;
        let status = response.status();
        if !status.is_success() {
            return Err(match status {
                StatusCode::UNAUTHORIZED => "Gmail HTTP 401; refresh the access token",
                StatusCode::FORBIDDEN => {
                    "Gmail HTTP 403; check Gmail API, consent, and account access"
                }
                _ => return Err(format!("Gmail API returned HTTP {status}").into()),
            }
            .into());
        }
        Ok(response.json().await.map_err(|error| error.without_url())?)
    }

    pub async fn email(&self) -> Result<String> {
        let response: Profile = Self::json(self.request(Method::GET, &["profile"])).await?;
        Ok(response.email_address)
    }

    pub async fn labels(&self) -> Result<Vec<Folder>> {
        let response: Labels = Self::json(self.request(Method::GET, &["labels"])).await?;
        Ok(response
            .labels
            .into_iter()
            .map(|label| Folder {
                id: label.id,
                name: label.name,
            })
            .collect())
    }

    async fn metadata(&self, id: &str) -> Result<Metadata> {
        let req = self
            .request(Method::GET, &["messages", id])
            .query(&[("format", "metadata")]);
        Self::json(
            req.query(
                &HEADERS
                    .iter()
                    .map(|header| ("metadataHeaders", *header))
                    .collect::<Vec<_>>(),
            ),
        )
        .await
    }

    pub async fn headers(&self, label: &str) -> Result<Vec<Header>> {
        let mut ids = Vec::new();
        let mut page = None;
        while ids.len() < HEADER_LIMIT as usize {
            let remaining = (HEADER_LIMIT as usize - ids.len()).to_string();
            let mut req = self
                .request(Method::GET, &["messages"])
                .query(&[("labelIds", label), ("maxResults", remaining.as_str())]);
            if let Some(token) = &page {
                req = req.query(&[("pageToken", token)]);
            }
            let response: Messages = Self::json(req).await?;
            ids.extend(
                response
                    .messages
                    .into_iter()
                    .map(|item| item.id)
                    .take(HEADER_LIMIT as usize - ids.len()),
            );
            if response.next_page_token.is_none() {
                break;
            }
            if response.next_page_token == page {
                return Err("Gmail returned a repeated page token".into());
            }
            page = response.next_page_token;
        }
        stream::iter(
            ids.into_iter()
                .map(|id| async move { Ok(self.metadata(&id).await?.into_header()) }),
        )
        .buffered(8)
        .try_collect()
        .await
    }

    pub async fn send_test(&self, email: &str) -> Result<SentReceipt> {
        let mail = account::test_message(email, "")?;
        let message_id = account::message_id(&mail)?;
        let raw = mail.formatted();
        let sent: MessageRef = Self::json(self.request(Method::POST, &["messages", "send"]).json(
            &RawMessage {
                raw: URL_SAFE_NO_PAD.encode(raw),
            },
        ))
        .await
        .map_err(|error| {
            format!("Gmail send result: {error}. Check Sent before retrying ({message_id})")
        })?;
        self.confirm_sent(&sent.id).await.map_err(|error| {
            format!(
                "Gmail accepted {}, but Sent verification failed: {error}",
                sent.id
            )
            .into()
        })
    }

    async fn confirm_sent(&self, id: &str) -> Result<SentReceipt> {
        let metadata = self.metadata(id).await?;
        let message_id = metadata.header("Message-ID").to_owned();
        if message_id.is_empty() || !metadata.label_ids.iter().any(|label| label == "SENT") {
            return Err("sent message lacks Message-ID or SENT label".into());
        }
        let query = format!("rfc822msgid:{}", message_id.trim_matches(['<', '>']));
        for attempt in 0..=5 {
            let matches: Messages = Self::json(self.request(Method::GET, &["messages"]).query(&[
                ("labelIds", "SENT"),
                ("q", &query),
                ("maxResults", "2"),
            ]))
            .await?;
            if matches.messages.len() > 1 || matches.next_page_token.is_some() {
                return Err("Gmail has multiple Sent copies".into());
            }
            if matches
                .messages
                .first()
                .is_some_and(|message| message.id == id)
            {
                return Ok(SentReceipt {
                    message_id,
                    copies: 1,
                });
            }
            if attempt < 5 {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        Err("Gmail Sent search did not return the submitted message".into())
    }
}
