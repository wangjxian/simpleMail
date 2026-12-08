use std::time::Duration;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::{StreamExt, TryStreamExt, stream};
use reqwest::{Client, Method, RequestBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};
use simplemail_core::{
    Folder, HEADER_LIMIT, Header, SentReceipt,
    provider::{
        FolderRole, GMAIL_ARCHIVE, GmailMessage, GmailProfile, HistoryResult, MailProvider,
        MessageLocation, MetadataResults, MoveOutcome, ProviderError, ProviderFuture,
        ProviderResult, RemoteFolder, RemoteLocation, RemoteMessageState, gmail_in_archive,
        gmail_move_source,
    },
};

use crate::{Result, account, transport::Proxy};

const ENDPOINT: &str = "https://gmail.googleapis.com/gmail/v1/users/me/";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const HEADERS: &[&str] = &["From", "Subject", "Date", "Message-ID", "To", "Cc"];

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
    api_base_url: Url,
    token_url: Url,
    batch_url: Option<Url>,
    access_token: tokio::sync::Mutex<String>,
    refresher: Option<TokenRefresher>,
}

pub type TokenRefresher = Arc<dyn Fn() -> ProviderFuture<'static, String> + Send + Sync>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    email_address: String,
    #[serde(default)]
    history_id: String,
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
    thread_id: Option<String>,
    snippet: Option<String>,
    internal_date: Option<String>,
    payload: Option<Payload>,
}
#[derive(Deserialize)]
struct Payload {
    #[serde(default)]
    headers: Vec<Field>,
    #[serde(default)]
    parts: Vec<Payload>,
    filename: Option<String>,
    body: Option<PartBody>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartBody {
    attachment_id: Option<String>,
}
#[derive(Deserialize)]
struct Field {
    name: String,
    value: String,
}
#[derive(Deserialize, Serialize)]
struct RawMessage {
    raw: String,
}

impl Payload {
    fn has_attachments(&self) -> bool {
        self.filename.as_ref().is_some_and(|name| !name.is_empty())
            || self
                .body
                .as_ref()
                .is_some_and(|body| body.attachment_id.is_some())
            || self.parts.iter().any(Self::has_attachments)
    }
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

    fn into_message(self) -> GmailMessage {
        let mut headers = String::new();
        for name in HEADERS {
            use std::fmt::Write;
            let value = self.header(name).replace(['\r', '\n'], " ");
            writeln!(&mut headers, "{name}: {value}").expect("writing to String");
        }
        headers.push('\n');
        let mut metadata = crate::metadata::header_metadata(headers.as_bytes());
        metadata.thread_key = self.thread_id.unwrap_or_else(|| self.id.clone());
        metadata.snippet = self.snippet.unwrap_or_default();
        if let Some(date) = self.internal_date.and_then(|s| s.parse::<i64>().ok()) {
            metadata.received_at = date / 1000;
        }
        metadata.has_attachments = self.payload.as_ref().is_some_and(Payload::has_attachments);
        metadata.is_read = !self.label_ids.iter().any(|label| label == "UNREAD");
        metadata.is_starred = self.label_ids.iter().any(|label| label == "STARRED");
        GmailMessage {
            id: self.id,
            labels: self.label_ids,
            metadata,
        }
    }
}

impl Gmail {
    pub fn new(proxy: &Proxy, access_token: String) -> Result<Self> {
        Self::with_endpoints(proxy, access_token, ENDPOINT, TOKEN_URL)
    }

    pub fn with_endpoints(
        proxy: &Proxy,
        access_token: String,
        api_base_url: &str,
        token_url: &str,
    ) -> Result<Self> {
        let api_base_url = http_endpoint(api_base_url)?;
        let batch_url = Some(api_base_url.join("/batch/gmail/v1")?);
        Ok(Self {
            client: proxy.http_client()?,
            api_base_url,
            token_url: http_endpoint(token_url)?,
            batch_url,
            access_token: tokio::sync::Mutex::new(access_token),
            refresher: None,
        })
    }

    pub fn with_batch_url(mut self, url: Option<&str>) -> Result<Self> {
        self.batch_url = url.map(http_endpoint).transpose()?;
        Ok(self)
    }

    pub fn with_token_refresher(mut self, refresher: TokenRefresher) -> Self {
        self.refresher = Some(refresher);
        self
    }

    pub fn with_refresh_token(self, client_id: String, refresh_token: String) -> Self {
        let client = self.client.clone();
        let url = self.token_url.clone();
        self.with_token_refresher(Arc::new(move || {
            let client = client.clone();
            let url = url.clone();
            let client_id = client_id.clone();
            let refresh_token = refresh_token.clone();
            Box::pin(async move {
                let response = client
                    .post(url)
                    .form(&[
                        ("grant_type", "refresh_token"),
                        ("client_id", client_id.as_str()),
                        ("refresh_token", refresh_token.as_str()),
                    ])
                    .send()
                    .await
                    .map_err(http_error)?;
                let status = response.status();
                if !status.is_success() {
                    let body = response.text().await.map_err(http_error)?;
                    if serde_json::from_str::<OAuthFailure>(&body)
                        .is_ok_and(|problem| problem.error == "invalid_grant")
                    {
                        return Err(ProviderError::AuthExpired(
                            "Google OAuth invalid_grant".into(),
                        ));
                    }
                    return Err(refresh_error(api_status_error(status, &body)));
                }
                let token: Token = response.json().await.map_err(http_error)?;
                if token.access_token.is_empty() || token.expires_in == 0 {
                    return Err(ProviderError::Other("invalid Google token response".into()));
                }
                Ok(token.access_token)
            })
        }))
    }

    fn request(&self, method: Method, path: &[&str]) -> RequestBuilder {
        let mut url = self.api_base_url.clone();
        url.path_segments_mut()
            .expect("hierarchical Gmail endpoint")
            .pop_if_empty()
            .extend(path);
        self.client.request(method, url)
    }

    async fn send(&self, request: RequestBuilder) -> ProviderResult<reqwest::Response> {
        let initial_token = self.access_token.lock().await.clone();
        let retry = self.refresher.as_ref().and_then(|_| request.try_clone());
        let response = request
            .bearer_auth(&initial_token)
            .send()
            .await
            .map_err(http_error)?;
        let response = if response.status() == StatusCode::UNAUTHORIZED {
            let (Some(refresh), Some(retry)) = (&self.refresher, retry) else {
                return Err(status_error(StatusCode::UNAUTHORIZED));
            };
            drop(response);
            let token = {
                let mut current = self.access_token.lock().await;
                if *current == initial_token {
                    let token = refresh().await.map_err(refresh_error)?;
                    if token.is_empty() {
                        return Err(ProviderError::AuthExpired(
                            "Google refresh returned no access token".into(),
                        ));
                    }
                    *current = token;
                }
                current.clone()
            };
            retry.bearer_auth(token).send().await.map_err(http_error)?
        } else {
            response
        };
        if response.status() == StatusCode::FORBIDDEN {
            let body = response.text().await.map_err(http_error)?;
            return Err(api_status_error(StatusCode::FORBIDDEN, &body));
        }
        Ok(response)
    }

    async fn json<T: serde::de::DeserializeOwned>(
        &self,
        request: RequestBuilder,
    ) -> ProviderResult<T> {
        let response = self.send(request).await?;
        check_status(response.status())?;
        response.json().await.map_err(http_error)
    }

    pub async fn email(&self) -> Result<String> {
        let response: Profile = self.json(self.request(Method::GET, &["profile"])).await?;
        Ok(response.email_address)
    }

    pub async fn labels(&self) -> Result<Vec<Folder>> {
        let labels = self.remote_labels().await?;
        Ok(labels
            .into_iter()
            .map(|label| Folder {
                id: label.remote_name,
                name: label.display_name,
            })
            .collect())
    }

    fn metadata_request(&self, id: &str) -> RequestBuilder {
        self.request(Method::GET, &["messages", id])
            .query(&[("format", "metadata")])
            .query(
                &HEADERS
                    .iter()
                    .map(|header| ("metadataHeaders", *header))
                    .collect::<Vec<_>>(),
            )
    }

    async fn metadata(&self, id: &str) -> ProviderResult<Metadata> {
        let response = self.send(self.metadata_request(id)).await?;
        metadata_status(response.status(), "")?;
        response.json().await.map_err(http_error)
    }

    pub async fn headers(&self, label: &str) -> Result<Vec<Header>> {
        let ids = self.list_message_ids(label, HEADER_LIMIT as usize).await?;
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
        let sent: MessageRef = self
            .json(
                self.request(Method::POST, &["messages", "send"])
                    .json(&RawMessage {
                        raw: URL_SAFE_NO_PAD.encode(raw),
                    }),
            )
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
            let matches: Messages = self
                .json(self.request(Method::GET, &["messages"]).query(&[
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

fn http_endpoint(value: &str) -> Result<Url> {
    let url = Url::parse(value).map_err(|_| "invalid Gmail endpoint URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("invalid Gmail endpoint URL".into());
    }
    Ok(url)
}

fn http_error(error: reqwest::Error) -> ProviderError {
    if error.is_decode() || error.is_builder() {
        ProviderError::Other("invalid Gmail request or response".into())
    } else {
        ProviderError::Transient("Gmail network request failed".into())
    }
}

fn status_error(status: StatusCode) -> ProviderError {
    let message = format!("Gmail HTTP {status}");
    match status {
        StatusCode::UNAUTHORIZED => ProviderError::AuthExpired(message),
        StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST | StatusCode::GONE => {
            ProviderError::Permanent(message)
        }
        StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT => {
            ProviderError::Transient(message)
        }
        status if status.is_server_error() => ProviderError::Transient(message),
        _ => ProviderError::Other(message),
    }
}

fn api_status_error(status: StatusCode, body: &str) -> ProviderError {
    if status == StatusCode::FORBIDDEN
        && serde_json::from_str::<serde_json::Value>(body).is_ok_and(|value| {
            value
                .pointer("/error/errors")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|errors| {
                    errors.iter().any(|error| {
                        matches!(
                            error.get("reason").and_then(serde_json::Value::as_str),
                            Some("rateLimitExceeded" | "userRateLimitExceeded")
                        )
                    })
                })
        })
    {
        return ProviderError::Transient("Gmail request rate limit exceeded".into());
    }
    status_error(status)
}

fn refresh_error(error: ProviderError) -> ProviderError {
    match error {
        ProviderError::Transient(_) | ProviderError::AuthExpired(_) => error,
        _ => ProviderError::AuthExpired("Google OAuth credential refresh failed".into()),
    }
}

fn metadata_status(status: StatusCode, body: &str) -> ProviderResult<()> {
    match status {
        status if status.is_success() => Ok(()),
        StatusCode::BAD_REQUEST => Err(ProviderError::Other(
            "Gmail rejected the metadata request".into(),
        )),
        status => Err(api_status_error(status, body)),
    }
}

fn check_status(status: StatusCode) -> ProviderResult<()> {
    if status.is_success() {
        Ok(())
    } else {
        Err(status_error(status))
    }
}

impl From<Label> for RemoteFolder {
    fn from(label: Label) -> Self {
        let role = match label.id.as_str() {
            "INBOX" => Some(FolderRole::Inbox),
            "SENT" => Some(FolderRole::Sent),
            "DRAFT" => Some(FolderRole::Drafts),
            "SPAM" => Some(FolderRole::Junk),
            "TRASH" => Some(FolderRole::Trash),
            "STARRED" => Some(FolderRole::Starred),
            "IMPORTANT" => Some(FolderRole::Important),
            _ => None,
        };
        Self {
            remote_name: label.id,
            display_name: label.name,
            role,
            delimiter: Some("/".into()),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryPage {
    history_id: String,
    #[serde(default)]
    history: Vec<HistoryRecord>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryRecord {
    #[serde(default)]
    messages_added: Vec<HistoryMessage>,
    #[serde(default)]
    messages_deleted: Vec<HistoryMessage>,
    #[serde(default)]
    labels_added: Vec<HistoryMessage>,
    #[serde(default)]
    labels_removed: Vec<HistoryMessage>,
}

#[derive(Deserialize)]
struct HistoryMessage {
    message: MessageRef,
}

fn page_token(seen: &mut HashSet<String>, next: Option<String>) -> ProviderResult<Option<String>> {
    match next {
        Some(token) if !seen.insert(token.clone()) => Err(ProviderError::Other(
            "Gmail returned a repeated page token".into(),
        )),
        _ => Ok(next),
    }
}

impl Gmail {
    pub async fn profile(&self) -> ProviderResult<GmailProfile> {
        let profile: Profile = self.json(self.request(Method::GET, &["profile"])).await?;
        if profile.history_id.is_empty() {
            return Err(ProviderError::Other(
                "Gmail profile did not include a history ID".into(),
            ));
        }
        Ok(GmailProfile {
            email_address: profile.email_address,
            history_id: profile.history_id,
        })
    }

    pub async fn remote_labels(&self) -> ProviderResult<Vec<RemoteFolder>> {
        let labels: Labels = self.json(self.request(Method::GET, &["labels"])).await?;
        Ok(labels.labels.into_iter().map(RemoteFolder::from).collect())
    }

    pub async fn list_message_ids(&self, label: &str, limit: usize) -> ProviderResult<Vec<String>> {
        let mut ids = Vec::new();
        let mut seen_ids = HashSet::new();
        let mut seen_tokens = HashSet::new();
        let mut page = None;
        while ids.len() < limit {
            let remaining = (limit - ids.len()).min(500);
            let request = self
                .request(Method::GET, &["messages"])
                .query(&[("maxResults", remaining)]);
            let request = if label == GMAIL_ARCHIVE {
                request.query(&[("q", "-in:inbox -in:sent -in:drafts -in:spam -in:trash")])
            } else {
                request.query(&[("labelIds", label)])
            };
            let request = if matches!(label, "TRASH" | "SPAM") {
                request.query(&[("includeSpamTrash", true)])
            } else {
                request
            };
            let request = if let Some(token) = &page {
                request.query(&[("pageToken", token)])
            } else {
                request
            };
            let response = self.send(request).await?;
            let status = response.status();
            if label != GMAIL_ARCHIVE && matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE)
            {
                return Err(ProviderError::MailboxUnavailable(format!(
                    "Gmail label is unavailable (HTTP {status})"
                )));
            }
            check_status(status)?;
            let response: Messages = response.json().await.map_err(http_error)?;
            ids.extend(
                response
                    .messages
                    .into_iter()
                    .map(|m| m.id)
                    .filter(|id| seen_ids.insert(id.clone()))
                    .take(remaining),
            );
            page = page_token(&mut seen_tokens, response.next_page_token)?;
            if page.is_none() {
                break;
            }
        }
        Ok(ids)
    }

    async fn direct_metadata(&self, ids: Vec<String>) -> MetadataResults {
        stream::iter(ids.into_iter().map(|id| async move {
            let metadata = self.metadata(&id).await.and_then(|message| {
                if message.id != id {
                    Err(ProviderError::Other(
                        "Gmail returned a different message ID".into(),
                    ))
                } else {
                    Ok(message.into_message())
                }
            });
            (id, metadata)
        }))
        .buffered(8)
        .collect()
        .await
    }

    pub async fn batch_get_metadata(&self, ids: &[String]) -> ProviderResult<MetadataResults> {
        let Some(batch_url) = &self.batch_url else {
            return Ok(self.direct_metadata(ids.to_vec()).await);
        };
        let boundary = "simplemail_gmail_metadata_batch";
        let mut all = Vec::new();
        for chunk in ids.chunks(50) {
            use std::fmt::Write;
            let mut body = String::new();
            for (i, id) in chunk.iter().enumerate() {
                let request = self.metadata_request(id).build().map_err(http_error)?;
                let target = format!(
                    "{}?{}",
                    request.url().path(),
                    request.url().query().unwrap_or_default()
                );
                write!(body,"--{boundary}\r\nContent-Type: application/http\r\nContent-ID: <item{i}>\r\n\r\nGET {target} HTTP/1.1\r\n\r\n")
                    .expect("writing to String");
            }
            write!(body, "--{boundary}--\r\n").expect("writing to String");
            let response = self
                .send(
                    self.client
                        .post(batch_url.clone())
                        .header(
                            reqwest::header::CONTENT_TYPE,
                            format!("multipart/mixed; boundary={boundary}"),
                        )
                        .body(body),
                )
                .await?;
            if matches!(
                response.status(),
                StatusCode::NOT_FOUND
                    | StatusCode::METHOD_NOT_ALLOWED
                    | StatusCode::NOT_IMPLEMENTED
            ) {
                all.extend(self.direct_metadata(chunk.to_vec()).await);
                continue;
            }
            check_status(response.status())?;
            let boundary = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .and_then(|header| {
                    header
                        .split(';')
                        .skip(1)
                        .filter_map(|part| part.trim().split_once('='))
                        .find(|(key, _)| key.eq_ignore_ascii_case("boundary"))
                        .map(|(_, value)| value.trim().trim_matches('"').to_owned())
                })
                .filter(|boundary| !boundary.is_empty())
                .ok_or_else(|| {
                    ProviderError::Other("Gmail batch did not include a multipart boundary".into())
                })?;
            let body = response.text().await.map_err(http_error)?;
            let mut parts = batch_parts(&body, &boundary);
            for (i, id) in chunk.iter().enumerate() {
                let result = match parts.remove(&i) {
                    Some(Err(ProviderError::AuthExpired(_))) => self.metadata(id).await,
                    Some(result) => result,
                    None => Err(ProviderError::Transient(
                        "Gmail batch omitted a response".into(),
                    )),
                }
                .and_then(|message| {
                    if message.id != *id {
                        Err(ProviderError::Other(
                            "Gmail batch returned a different message ID".into(),
                        ))
                    } else {
                        Ok(message.into_message())
                    }
                });
                all.push((id.clone(), result));
            }
        }
        Ok(all)
    }

    pub async fn list_history(&self, id: &str) -> ProviderResult<HistoryResult> {
        let mut result = HistoryResult::default();
        let mut seen = HashSet::new();
        let mut page = None;
        loop {
            let request = self
                .request(Method::GET, &["history"])
                .query(&[("startHistoryId", id)]);
            let request = if let Some(token) = &page {
                request.query(&[("pageToken", token)])
            } else {
                request
            };
            let response = self.send(request).await?;
            if response.status() == StatusCode::NOT_FOUND {
                return Err(ProviderError::HistoryExpired);
            }
            check_status(response.status())?;
            let response: HistoryPage = response.json().await.map_err(http_error)?;
            result.history_id = response.history_id;
            for record in response.history {
                result
                    .added
                    .extend(record.messages_added.into_iter().map(|m| m.message.id));
                result
                    .deleted
                    .extend(record.messages_deleted.into_iter().map(|m| m.message.id));
                result.labels_changed.extend(
                    record
                        .labels_added
                        .into_iter()
                        .chain(record.labels_removed)
                        .map(|m| m.message.id),
                );
            }
            page = page_token(&mut seen, response.next_page_token)?;
            if page.is_none() {
                return Ok(result);
            }
        }
    }

    pub async fn modify_labels(
        &self,
        id: &str,
        add: &[&str],
        remove: &[&str],
    ) -> ProviderResult<()> {
        if add.is_empty() && remove.is_empty() {
            return Ok(());
        }
        let response = self
            .send(
                self.request(Method::POST, &["messages", id, "modify"])
                    .json(&serde_json::json!({"addLabelIds":add,"removeLabelIds":remove})),
            )
            .await?;
        check_status(response.status())
    }

    pub async fn trash_message(&self, id: &str) -> ProviderResult<()> {
        let response = self
            .send(self.request(Method::POST, &["messages", id, "trash"]))
            .await?;
        check_status(response.status())
    }

    pub async fn empty_folder(&self, label: &str) -> ProviderResult<()> {
        if !matches!(label, "TRASH" | "SPAM") {
            return Err(ProviderError::Permanent(
                "only Gmail Trash and Spam can be permanently emptied".into(),
            ));
        }
        loop {
            let ids = self.list_message_ids(label, 1000).await?;
            if ids.is_empty() {
                return Ok(());
            }
            let response = self
                .send(
                    self.request(Method::POST, &["messages", "batchDelete"])
                        .json(&serde_json::json!({"ids": ids})),
                )
                .await?;
            check_status(response.status())?;
        }
    }

    pub async fn create_label(&self, name: &str) -> ProviderResult<RemoteFolder> {
        let label: Label = self
            .json(
                self.request(Method::POST, &["labels"])
                    .json(&serde_json::json!({"name":name})),
            )
            .await?;
        Ok(label.into())
    }

    pub async fn fetch_raw_message(&self, id: &str) -> ProviderResult<Vec<u8>> {
        let response: RawMessage = self
            .json(
                self.request(Method::GET, &["messages", id])
                    .query(&[("format", "raw")]),
            )
            .await?;
        URL_SAFE_NO_PAD
            .decode(response.raw.trim_end_matches('='))
            .map_err(|_| ProviderError::Other("invalid Gmail raw message encoding".into()))
    }
}

fn batch_parts(body: &str, boundary: &str) -> HashMap<usize, ProviderResult<Metadata>> {
    let marker = format!("--{boundary}");
    let mut parts = HashMap::new();
    let separator = format!("\r\n{marker}");
    for part in body.trim_start_matches(&marker).split(&separator) {
        let Some((outer, http)) = part.trim_start_matches("\r\n").split_once("\r\n\r\n") else {
            continue;
        };
        let index = outer
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("Content-ID"))
            .and_then(|(_, value)| {
                value
                    .trim()
                    .trim_matches(['<', '>'])
                    .trim_start_matches("response-")
                    .strip_prefix("item")?
                    .parse::<usize>()
                    .ok()
            });
        let Some(index) = index else {
            continue;
        };
        let (head, payload) = http.split_once("\r\n\r\n").unwrap_or((http, ""));
        let status = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|status| status.parse::<StatusCode>().ok());
        let result = status
            .ok_or_else(|| ProviderError::Other("invalid Gmail batch HTTP response".into()))
            .and_then(|status| metadata_status(status, payload))
            .and_then(|()| {
                serde_json::from_str(payload.trim())
                    .map_err(|_| ProviderError::Other("invalid Gmail batch metadata".into()))
            });
        parts.insert(index, result);
    }
    parts
}

fn gmail_id(location: &MessageLocation) -> ProviderResult<&str> {
    location
        .gmail_id
        .as_deref()
        .ok_or_else(|| ProviderError::Permanent("no Gmail message ID".into()))
}

impl MailProvider for Gmail {
    fn list_folders(&self) -> ProviderFuture<'_, Vec<RemoteFolder>> {
        Box::pin(self.remote_labels())
    }

    fn gmail_profile(&self) -> ProviderFuture<'_, GmailProfile> {
        Box::pin(self.profile())
    }

    fn list_message_ids<'a>(
        &'a self,
        label: &'a str,
        limit: usize,
    ) -> ProviderFuture<'a, Vec<String>> {
        Box::pin(self.list_message_ids(label, limit))
    }

    fn batch_get_metadata<'a>(&'a self, ids: &'a [String]) -> ProviderFuture<'a, MetadataResults> {
        Box::pin(self.batch_get_metadata(ids))
    }

    fn list_history<'a>(&'a self, id: &'a str) -> ProviderFuture<'a, HistoryResult> {
        Box::pin(self.list_history(id))
    }

    fn set_read<'a>(&'a self, loc: &'a MessageLocation, value: bool) -> ProviderFuture<'a, ()> {
        Box::pin(async move {
            let (add, remove): (&[&str], &[&str]) = if value {
                (&[], &["UNREAD"])
            } else {
                (&["UNREAD"], &[])
            };
            self.modify_labels(gmail_id(loc)?, add, remove).await
        })
    }

    fn set_starred<'a>(&'a self, loc: &'a MessageLocation, value: bool) -> ProviderFuture<'a, ()> {
        Box::pin(async move {
            let (add, remove): (&[&str], &[&str]) = if value {
                (&["STARRED"], &[])
            } else {
                (&[], &["STARRED"])
            };
            self.modify_labels(gmail_id(loc)?, add, remove).await
        })
    }

    fn move_message<'a>(
        &'a self,
        loc: &'a MessageLocation,
        folder: &'a str,
    ) -> ProviderFuture<'a, MoveOutcome> {
        if folder == GMAIL_ARCHIVE {
            return self.archive_message(loc, None);
        }
        if folder == "TRASH" {
            return MailProvider::trash_message(self, loc, None);
        }
        Box::pin(async move {
            let remove = gmail_move_source(
                loc.locations
                    .iter()
                    .map(|entry| entry.folder.as_str())
                    .filter(|source| *source != folder),
            );
            self.modify_labels(gmail_id(loc)?, &[folder], remove.as_slice())
                .await?;
            Ok(MoveOutcome::default())
        })
    }

    fn archive_message<'a>(
        &'a self,
        loc: &'a MessageLocation,
        _folder: Option<&'a str>,
    ) -> ProviderFuture<'a, MoveOutcome> {
        Box::pin(async move {
            self.modify_labels(gmail_id(loc)?, &[], &["INBOX"]).await?;
            Ok(MoveOutcome::default())
        })
    }

    fn trash_message<'a>(
        &'a self,
        loc: &'a MessageLocation,
        _folder: Option<&'a str>,
    ) -> ProviderFuture<'a, MoveOutcome> {
        Box::pin(async move {
            self.trash_message(gmail_id(loc)?).await?;
            Ok(MoveOutcome::default())
        })
    }

    fn fetch_message_state<'a>(
        &'a self,
        loc: &'a MessageLocation,
    ) -> ProviderFuture<'a, Option<RemoteMessageState>> {
        Box::pin(async move {
            match self.metadata(gmail_id(loc)?).await {
                Ok(m) => {
                    let message = m.into_message();
                    let mut labels = message.labels;
                    if gmail_in_archive(&labels) {
                        labels.push(GMAIL_ARCHIVE.into());
                    }
                    labels.sort_unstable();
                    labels.dedup();
                    Ok(Some(RemoteMessageState {
                        is_read: message.metadata.is_read,
                        is_starred: message.metadata.is_starred,
                        locations: labels
                            .into_iter()
                            .map(|folder| RemoteLocation {
                                folder,
                                uid: None,
                                uid_validity: None,
                            })
                            .collect(),
                    }))
                }
                Err(ProviderError::Permanent(_)) => Ok(None),
                Err(error) => Err(error),
            }
        })
    }

    fn empty_folder<'a>(&'a self, folder: &'a str) -> ProviderFuture<'a, ()> {
        Box::pin(self.empty_folder(folder))
    }

    fn create_folder<'a>(&'a self, name: &'a str) -> ProviderFuture<'a, RemoteFolder> {
        Box::pin(self.create_label(name))
    }

    fn fetch_raw_message<'a>(&'a self, loc: &'a MessageLocation) -> ProviderFuture<'a, Vec<u8>> {
        Box::pin(async move { self.fetch_raw_message(gmail_id(loc)?).await })
    }
}
