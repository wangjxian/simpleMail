use std::time::{Duration, SystemTime, UNIX_EPOCH};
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
    cache::MAX_ATTACHMENT_BYTES,
    provider::{
        DraftUploadOutcome, FolderRole, FolderSnapshot, GMAIL_ARCHIVE, GMAIL_METADATA_BATCH_SIZE,
        GmailMessage, GmailProfile, HistoryResult, MAX_GMAIL_RETRY_AFTER, MailProvider,
        MessageLocation, MetadataResults, MoveOutcome, ProviderError, ProviderFuture,
        ProviderResult, REMOTE_SEARCH_LIMIT, RemoteFolder, RemoteLocation, RemoteMessageState,
        RemoteSearchHits, RemoteSearchKnown, RemoteSearchPage, SNOOZED_FOLDER, SendOutcome,
        SentCopyStatus, gmail_in_archive, gmail_move_source,
    },
};
use simplemail_mime::{BodyPart, BodySource, ParsedAttachment, normalize_cid, raw_part_index};

use crate::{
    Result, account,
    transport::{BULK_TIMEOUT, Proxy},
};

const ENDPOINT: &str = "https://gmail.googleapis.com/gmail/v1/users/me/";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const RATE_LIMIT_DELAY: Duration = Duration::from_secs(30);
const HEADERS: &[&str] = &[
    "From",
    "Subject",
    "Date",
    "Message-ID",
    "To",
    "Cc",
    "References",
    "In-Reply-To",
    "List-Unsubscribe",
    "Precedence",
];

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
    bulk_client: Client,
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
struct DraftRef {
    id: String,
    message: Option<MessageRef>,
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
    #[serde(rename = "partId")]
    part_id: Option<String>,
    #[serde(default)]
    headers: Vec<Field>,
    #[serde(default)]
    parts: Vec<Payload>,
    filename: Option<String>,
    #[serde(rename = "mimeType")]
    mime_type: Option<String>,
    body: Option<PartBody>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartBody {
    attachment_id: Option<String>,
    size: Option<u64>,
    data: Option<String>,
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

#[derive(Deserialize)]
struct AttachmentData {
    data: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct GmailAttachmentDescriptor {
    pub part_id: String,
    pub content_id: Option<String>,
    pub filename: String,
    pub mime_type: String,
    pub size: u64,
}

impl Payload {
    fn field(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|field| field.name.eq_ignore_ascii_case(name))
            .map(|field| field.value.as_str())
    }

    fn raw_headers(&self, names: &[&str]) -> Vec<u8> {
        use std::fmt::Write;
        let mut headers = String::new();
        for name in names {
            if let Some(value) = self.field(name) {
                write!(headers, "{name}: {}\r\n", value.replace(['\r', '\n'], " ")).unwrap();
            }
        }
        headers.push_str("\r\n");
        headers.into_bytes()
    }

    fn find_part(&self, id: &str) -> Option<&Self> {
        if self.part_id.as_deref().unwrap_or_default() == id {
            Some(self)
        } else {
            self.parts.iter().find_map(|part| part.find_part(id))
        }
    }

    fn has_attachments(&self) -> bool {
        self.filename.as_ref().is_some_and(|name| !name.is_empty())
            || self
                .body
                .as_ref()
                .is_some_and(|body| body.attachment_id.is_some())
            || self.parts.iter().any(Self::has_attachments)
    }

    fn attachment_descriptors(&self, target: &mut Vec<GmailAttachmentDescriptor>) {
        if let Some(body) = &self.body
            && let Some(id) = &body.attachment_id
        {
            target.push(GmailAttachmentDescriptor {
                part_id: id.clone(),
                content_id: self
                    .headers
                    .iter()
                    .find(|header| header.name.eq_ignore_ascii_case("Content-ID"))
                    .map(|header| {
                        header
                            .value
                            .trim()
                            .trim_matches(['<', '>'])
                            .to_ascii_lowercase()
                    }),
                filename: self
                    .filename
                    .clone()
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| "attachment".into()),
                mime_type: self
                    .mime_type
                    .clone()
                    .unwrap_or_else(|| "application/octet-stream".into()),
                size: body.size.unwrap_or_default(),
            });
        }
        for part in &self.parts {
            part.attachment_descriptors(target);
        }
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
        for field in self.payload.iter().flat_map(|payload| &payload.headers) {
            use std::fmt::Write;
            if let Some(name) = HEADERS
                .iter()
                .find(|name| field.name.eq_ignore_ascii_case(name))
            {
                let value = field.value.replace(['\r', '\n'], " ");
                writeln!(&mut headers, "{name}: {value}").expect("writing to String");
            }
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
            bulk_client: proxy.http_client_with_timeout(BULK_TIMEOUT)?,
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
        self.with_refresh_secret(Arc::new(move || Ok(refresh_token.clone())), client_id)
    }

    pub fn with_refresh_secret(
        self,
        secret: Arc<dyn Fn() -> ProviderResult<String> + Send + Sync>,
        client_id: String,
    ) -> Self {
        let client = self.client.clone();
        let url = self.token_url.clone();
        self.with_token_refresher(Arc::new(move || {
            let client = client.clone();
            let url = url.clone();
            let client_id = client_id.clone();
            let secret = secret.clone();
            Box::pin(async move {
                let refresh_token = secret()?;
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
                    let delay = response
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|value| value.to_str().ok())
                        .and_then(retry_after);
                    let body = response.text().await.map_err(http_error)?;
                    if serde_json::from_str::<OAuthFailure>(&body)
                        .is_ok_and(|problem| problem.error == "invalid_grant")
                    {
                        return Err(ProviderError::AuthExpired(
                            "Google OAuth invalid_grant".into(),
                        ));
                    }
                    return Err(refresh_error(api_status_error(status, &body, delay)));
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

    fn upload(&self, method: Method, path: &[&str], raw_mime: &[u8]) -> RequestBuilder {
        let mut url = self.api_base_url.clone();
        url.set_path(&format!("/upload{}", self.api_base_url.path()));
        url.path_segments_mut()
            .expect("hierarchical Gmail endpoint")
            .pop_if_empty()
            .extend(path);
        self.bulk_client
            .request(method, url)
            .query(&[("uploadType", "media")])
            .header(reqwest::header::CONTENT_TYPE, "message/rfc822")
            .body(raw_mime.to_vec())
    }

    async fn send(&self, request: RequestBuilder) -> ProviderResult<reqwest::Response> {
        let initial_token = {
            let mut token = self.access_token.lock().await;
            if token.is_empty()
                && let Some(refresh) = &self.refresher
            {
                *token = refresh().await.map_err(refresh_error)?;
            }
            token.clone()
        };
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
        let status = response.status();
        if matches!(
            status,
            StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
        ) {
            let delay = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(retry_after);
            let body = response.text().await.map_err(http_error)?;
            return Err(api_status_error(status, &body, delay));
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

    async fn bulk_json<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        request: RequestBuilder,
    ) -> ProviderResult<T> {
        const MAX_JSON: usize = (MAX_ATTACHMENT_BYTES as usize).div_ceil(3) * 4 + 1024 * 1024;
        let mut response = self.send(request.timeout(BULK_TIMEOUT)).await?;
        check_status(response.status())?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(http_error)? {
            if bytes.len() + chunk.len() > MAX_JSON {
                return Err(attachment_too_large());
            }
            bytes.extend_from_slice(&chunk);
        }
        tokio::task::spawn_blocking(move || {
            serde_json::from_slice(&bytes)
                .map_err(|_| ProviderError::Other("invalid Gmail download response".into()))
        })
        .await
        .map_err(|_| ProviderError::Other("Gmail download task interrupted".into()))?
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
        metadata_status(response.status(), "", None)?;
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
    let error = error.without_url();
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
        StatusCode::TOO_MANY_REQUESTS => ProviderError::RateLimited(RATE_LIMIT_DELAY),
        StatusCode::REQUEST_TIMEOUT => ProviderError::Transient(message),
        status if status.is_server_error() => ProviderError::Transient(message),
        _ => ProviderError::Other(message),
    }
}

fn retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    let seconds = if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        value.parse::<u64>().unwrap_or(u64::MAX)
    } else {
        let at = mail_parser::DateTime::parse_rfc822(value)?.to_timestamp();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
        at.saturating_sub(now).max(1) as u64
    };
    Some(Duration::from_secs(seconds.max(1)).min(MAX_GMAIL_RETRY_AFTER))
}

#[cfg(test)]
#[test]
fn retry_after_bounds_seconds_and_http_dates() {
    assert_eq!(retry_after(" 87 "), Some(Duration::from_secs(87)));
    assert_eq!(retry_after("0"), Some(Duration::from_secs(1)));
    assert_eq!(
        retry_after("184467440737095516160"),
        Some(MAX_GMAIL_RETRY_AFTER)
    );
    assert_eq!(
        retry_after("Sat, 01 Jan 9999 00:00:00 GMT"),
        Some(MAX_GMAIL_RETRY_AFTER)
    );
    assert_eq!(
        retry_after("Wed, 01 Jan 2020 00:00:00 GMT"),
        Some(Duration::from_secs(1))
    );
    assert_eq!(retry_after("invalid"), None);
}

fn api_status_error(status: StatusCode, body: &str, delay: Option<Duration>) -> ProviderError {
    if status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN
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
            }))
    {
        return ProviderError::RateLimited(delay.unwrap_or(RATE_LIMIT_DELAY));
    }
    status_error(status)
}

fn refresh_error(error: ProviderError) -> ProviderError {
    match error {
        ProviderError::Transient(_)
        | ProviderError::RateLimited(_)
        | ProviderError::AuthExpired(_) => error,
        _ => ProviderError::AuthExpired("Google OAuth credential refresh failed".into()),
    }
}

fn metadata_status(status: StatusCode, body: &str, delay: Option<Duration>) -> ProviderResult<()> {
    match status {
        status if status.is_success() => Ok(()),
        StatusCode::BAD_REQUEST => Err(ProviderError::Other(
            "Gmail rejected the metadata request".into(),
        )),
        status => Err(api_status_error(status, body, delay)),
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
            _ if label.name == SNOOZED_FOLDER => Some(FolderRole::Snoozed),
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
        if label == GMAIL_ARCHIVE {
            self.message_ids(
                None,
                Some("-in:inbox -in:sent -in:drafts -in:spam -in:trash -label:SimpleMail/Snoozed"),
                limit,
            )
            .await
        } else {
            self.message_ids(Some(label), None, limit).await
        }
    }

    async fn message_ids(
        &self,
        label: Option<&str>,
        query: Option<&str>,
        limit: usize,
    ) -> ProviderResult<Vec<String>> {
        let mut ids = Vec::new();
        let mut seen_ids = HashSet::new();
        let mut seen_tokens = HashSet::new();
        let mut page = None;
        while ids.len() < limit {
            let remaining = (limit - ids.len()).min(500);
            let response = self
                .message_id_page(label, query, remaining, page.as_deref())
                .await?;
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

    async fn message_id_page(
        &self,
        label: Option<&str>,
        query: Option<&str>,
        limit: usize,
        page: Option<&str>,
    ) -> ProviderResult<Messages> {
        let mut request = self
            .request(Method::GET, &["messages"])
            .query(&[("maxResults", limit)]);
        if let Some(label) = label {
            request = request.query(&[("labelIds", label)]);
        }
        if let Some(query) = query {
            request = request.query(&[("q", query)]);
        }
        if matches!(label, Some("TRASH" | "SPAM")) {
            request = request.query(&[("includeSpamTrash", true)]);
        }
        if let Some(token) = page {
            request = request.query(&[("pageToken", token)]);
        }
        let response = self.send(request).await?;
        let status = response.status();
        if label.is_some() && matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE) {
            return Err(ProviderError::MailboxUnavailable(format!(
                "Gmail label is unavailable (HTTP {status})"
            )));
        }
        check_status(status)?;
        response.json().await.map_err(http_error)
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
        for chunk in ids.chunks(GMAIL_METADATA_BATCH_SIZE) {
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
                let results = self.direct_metadata(chunk.to_vec()).await;
                let limited = results
                    .iter()
                    .any(|(_, result)| matches!(result, Err(ProviderError::RateLimited(_))));
                all.extend(results);
                if limited {
                    break;
                }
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
            let mut limited = false;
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
                limited |= matches!(&result, Err(ProviderError::RateLimited(_)));
                all.push((id.clone(), result));
            }
            if limited {
                break;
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
            .send(
                self.request(Method::POST, &["messages", id, "trash"])
                    .header(reqwest::header::CONTENT_LENGTH, 0),
            )
            .await?;
        check_status(response.status())
    }

    async fn untrash_message(&self, id: &str) -> ProviderResult<()> {
        let response = self
            .send(
                self.request(Method::POST, &["messages", id, "untrash"])
                    .header(reqwest::header::CONTENT_LENGTH, 0),
            )
            .await?;
        let status = response.status();
        // A retry after the Inbox update failed may find the message already restored from Trash.
        if matches!(status, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND)
            && !self
                .metadata(id)
                .await?
                .label_ids
                .iter()
                .any(|label| label == "TRASH")
        {
            return Ok(());
        }
        check_status(status)
    }

    async fn folder_ids(&self, label: &str) -> ProviderResult<Vec<String>> {
        if !matches!(label, "TRASH" | "SPAM") {
            return Err(ProviderError::Permanent(
                "only Gmail Trash and Spam can be permanently emptied".into(),
            ));
        }
        let mut ids = self.list_message_ids(label, usize::MAX).await?;
        ids.sort_unstable();
        Ok(ids)
    }

    pub async fn empty_folder(&self, label: &str) -> ProviderResult<()> {
        MailProvider::empty_folder(self, label, None).await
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
            .bulk_json(
                self.request(Method::GET, &["messages", id])
                    .query(&[("format", "raw")]),
            )
            .await?;
        decode_message_data(response.raw).await
    }

    pub async fn fetch_message_attachment_descriptors(
        &self,
        id: &str,
    ) -> ProviderResult<Vec<GmailAttachmentDescriptor>> {
        let response: Metadata = self
            .json(
                self.request(Method::GET, &["messages", id])
                    .query(&[("format", "full")]),
            )
            .await?;
        let mut attachments = Vec::new();
        if let Some(payload) = response.payload {
            payload.attachment_descriptors(&mut attachments);
        }
        Ok(attachments)
    }

    pub async fn fetch_attachment(&self, id: &str, part_id: &str) -> ProviderResult<Vec<u8>> {
        if part_id.starts_with("part:") {
            raw_part_index(part_id).ok_or_else(invalid_attachment_id)?;
            let raw = self.fetch_raw_message(id).await?;
            let part_id = part_id.to_owned();
            return tokio::task::spawn_blocking(move || {
                simplemail_mime::attachment_bytes(&raw, &part_id)
                    .ok_or_else(|| ProviderError::Permanent("MIME attachment part missing".into()))
            })
            .await
            .map_err(|_| ProviderError::Other("Gmail attachment task interrupted".into()))?;
        }
        if let Some(section) = part_id.strip_prefix("gmail:") {
            if !section.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                return Err(invalid_attachment_id());
            }
            let payload = self.full_payload(id).await?;
            let data = payload
                .find_part(section)
                .and_then(|part| part.body.as_ref())
                .and_then(|body| body.data.clone())
                .ok_or_else(invalid_attachment_id)?;
            return decode_message_data(data).await;
        }
        if part_id.is_empty() || matches!(part_id, "." | "..") {
            return Err(invalid_attachment_id());
        }
        let response: AttachmentData = self
            .bulk_json(self.request(Method::GET, &["messages", id, "attachments", part_id]))
            .await?;
        decode_message_data(response.data).await
    }

    async fn full_payload(&self, id: &str) -> ProviderResult<Payload> {
        let metadata: Metadata = self
            .bulk_json(
                self.request(Method::GET, &["messages", id])
                    .query(&[("format", "full")]),
            )
            .await?;
        metadata
            .payload
            .ok_or_else(|| ProviderError::Other("Gmail message has no payload".into()))
    }

    fn body_part<'a>(
        &'a self,
        id: &'a str,
        mut part: Payload,
        attachments: &'a mut Vec<ParsedAttachment>,
    ) -> ProviderFuture<'a, BodyPart> {
        Box::pin(async move {
            let mime_type = part
                .mime_type
                .clone()
                .unwrap_or_else(|| "application/octet-stream".into())
                .to_ascii_lowercase();
            if mime_type.starts_with("multipart/") || !part.parts.is_empty() {
                let mut children = Vec::new();
                for child in part.parts {
                    children.push(self.body_part(id, child, attachments).await?);
                }
                return Ok(BodyPart::Multipart {
                    alternative: mime_type == "multipart/alternative",
                    children,
                });
            }
            let content_id = part.field("Content-ID").and_then(normalize_cid);
            let explicit = part.field("Content-Disposition").is_some_and(|d| {
                d.split(';')
                    .next()
                    .is_some_and(|d| d.trim().eq_ignore_ascii_case("attachment"))
            });
            let filename = part.filename.as_deref().filter(|name| !name.is_empty());
            let headers = part.raw_headers(&["Content-Type"]);
            let body = part.body.take().unwrap_or(PartBody {
                attachment_id: None,
                size: None,
                data: None,
            });
            let text = !explicit
                && filename.is_none()
                && matches!(mime_type.as_str(), "text/plain" | "text/html");
            let inline = content_id.is_some()
                && matches!(
                    mime_type.as_str(),
                    "image/png" | "image/jpeg" | "image/gif" | "image/webp"
                );
            if explicit || !text && !inline {
                let part_id = body.attachment_id.clone().unwrap_or_else(|| {
                    format!("gmail:{}", part.part_id.as_deref().unwrap_or_default())
                });
                attachments.push(ParsedAttachment {
                    part_id,
                    content_id: content_id.clone(),
                    filename: filename.unwrap_or("attachment").into(),
                    mime_type: mime_type.clone(),
                    size: body
                        .size
                        .unwrap_or_default()
                        .try_into()
                        .unwrap_or(usize::MAX),
                });
            }
            if !(text || inline) {
                return Ok(BodyPart::Empty);
            }
            if body.size.is_some_and(|size| size > MAX_ATTACHMENT_BYTES) {
                return Err(attachment_too_large());
            }
            let bytes = if let Some(data) = body.data {
                decode_message_data(data).await?
            } else if let Some(part_id) = body.attachment_id {
                self.fetch_attachment(id, &part_id).await?
            } else {
                Vec::new()
            };
            Ok(BodyPart::Content {
                mime_type,
                headers,
                content_id,
                bytes,
            })
        })
    }
}

fn attachment_too_large() -> ProviderError {
    ProviderError::Permanent("Gmail download exceeds the 100 MiB limit".into())
}

fn invalid_attachment_id() -> ProviderError {
    ProviderError::Permanent("invalid Gmail attachment ID".into())
}

async fn decode_message_data(mut data: String) -> ProviderResult<Vec<u8>> {
    tokio::task::spawn_blocking(move || {
        data.retain(|c| !c.is_ascii_whitespace());
        let data = data.trim_end_matches('=');
        if data.len().saturating_mul(6) / 8 > MAX_ATTACHMENT_BYTES as usize {
            return Err(attachment_too_large());
        }
        URL_SAFE_NO_PAD.decode(data).map_err(|_| {
            ProviderError::Other("invalid Gmail message or attachment encoding".into())
        })
    })
    .await
    .map_err(|_| ProviderError::Other("Gmail decoding task interrupted".into()))?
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
        let delay = head
            .lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("Retry-After"))
            .and_then(|(_, value)| retry_after(value));
        let result = status
            .ok_or_else(|| ProviderError::Other("invalid Gmail batch HTTP response".into()))
            .and_then(|status| metadata_status(status, payload, delay))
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
    fn upsert_remote_draft<'a>(
        &'a self,
        existing_ref: Option<&'a str>,
        raw_mime: &'a [u8],
        _rfc_message_id: &'a str,
    ) -> ProviderFuture<'a, DraftUploadOutcome> {
        Box::pin(async move {
            if let Some(id) = existing_ref {
                let response = self
                    .send(self.upload(Method::PUT, &["drafts", id], raw_mime))
                    .await?;
                if response.status() != StatusCode::NOT_FOUND {
                    check_status(response.status())?;
                    let updated: DraftRef = response.json().await.map_err(http_error)?;
                    return Ok(DraftUploadOutcome {
                        remote_ref: updated.id,
                        gmail_message_id: updated.message.map(|message| message.id),
                        cleanup_warning: None,
                    });
                }
            }
            let created: DraftRef = self
                .json(self.upload(Method::POST, &["drafts"], raw_mime))
                .await?;
            Ok(DraftUploadOutcome {
                remote_ref: created.id,
                gmail_message_id: created.message.map(|message| message.id),
                cleanup_warning: None,
            })
        })
    }

    fn gmail_draft_message_id<'a>(
        &'a self,
        remote_ref: &'a str,
    ) -> ProviderFuture<'a, Option<String>> {
        Box::pin(async move {
            let response = self
                .send(
                    self.request(Method::GET, &["drafts", remote_ref])
                        .query(&[("fields", "id,message(id)")]),
                )
                .await?;
            if response.status() == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            check_status(response.status())?;
            let draft: DraftRef = response.json().await.map_err(http_error)?;
            let message = draft.message.ok_or_else(|| {
                ProviderError::Other("Gmail draft response has no message".into())
            })?;
            Ok(Some(message.id))
        })
    }

    fn delete_remote_draft<'a>(&'a self, remote_ref: &'a str) -> ProviderFuture<'a, ()> {
        Box::pin(async move {
            let response = self
                .send(self.request(Method::DELETE, &["drafts", remote_ref]))
                .await?;
            if response.status() == StatusCode::NOT_FOUND {
                return Ok(());
            }
            check_status(response.status())
        })
    }

    fn send_raw_message<'a>(
        &'a self,
        _envelope_from: &'a str,
        _envelope_to: &'a [String],
        raw_mime: &'a [u8],
        rfc_message_id: &'a str,
        _subject: Option<&'a str>,
        _sent_autosave: Option<bool>,
    ) -> ProviderFuture<'a, SendOutcome> {
        Box::pin(async move {
            let request = self.upload(Method::POST, &["messages", "send"], raw_mime);
            let response = self.send(request).await.map_err(|error| match error {
                ProviderError::Transient(_) => ProviderError::AmbiguousMessage(
                    "Gmail send outcome could not be confirmed; check Sent before retrying".into(),
                ),
                error => error,
            })?;
            check_status(response.status())?;
            Ok(SendOutcome {
                rfc_message_id: rfc_message_id.into(),
                detected_sent_autosave: Some(true),
                sent_copy: SentCopyStatus::Confirmed,
            })
        })
    }

    fn find_sent_by_message_id<'a>(&'a self, rfc_message_id: &'a str) -> ProviderFuture<'a, bool> {
        Box::pin(async move {
            let query = format!("rfc822msgid:{}", rfc_message_id.trim_matches(['<', '>']));
            let request = self.request(Method::GET, &["messages"]).query(&[
                ("labelIds", "SENT"),
                ("q", &query),
                ("maxResults", "1"),
            ]);
            Ok(!self.json::<Messages>(request).await?.messages.is_empty())
        })
    }

    fn list_folders(&self) -> ProviderFuture<'_, Vec<RemoteFolder>> {
        Box::pin(self.remote_labels())
    }

    fn search_remote<'a>(
        &'a self,
        query: &'a str,
        known: Arc<RemoteSearchKnown>,
        limit: usize,
    ) -> ProviderFuture<'a, RemoteSearchPage> {
        Box::pin(async move {
            let limit = limit.min(REMOTE_SEARCH_LIMIT);
            let (mut page, mut seen_tokens, mut seen_ids) = (None, HashSet::new(), HashSet::new());
            let mut messages = Vec::with_capacity(limit + 1);
            while messages.len() <= limit {
                let response = self
                    .message_id_page(None, Some(query), 500, page.as_deref())
                    .await?;
                let mut unseen = response
                    .messages
                    .into_iter()
                    .map(|m| m.id)
                    .filter(|id| !known.gmail_ids.contains(id) && seen_ids.insert(id.clone()));
                while messages.len() <= limit {
                    let ids = unseen
                        .by_ref()
                        .take(limit + 1 - messages.len())
                        .collect::<Vec<_>>();
                    if ids.is_empty() {
                        break;
                    }
                    for (_, result) in self.batch_get_metadata(&ids).await? {
                        match result {
                            Ok(message) => messages.push(message),
                            Err(ProviderError::Permanent(_)) => {} // Removed since messages.list.
                            Err(error) => return Err(error),
                        }
                    }
                }
                page = page_token(&mut seen_tokens, response.next_page_token)?;
                if page.is_none() {
                    break;
                }
            }
            let has_more = messages.len() > limit;
            messages.truncate(limit);
            Ok(RemoteSearchPage {
                hits: RemoteSearchHits::Gmail(messages),
                has_more,
            })
        })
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
            let id = gmail_id(loc)?;
            let source = gmail_move_source(
                loc.locations.iter().map(|entry| entry.folder.as_str()),
                folder,
            );
            if folder == "INBOX" && source == Some("TRASH") {
                self.untrash_message(id).await?;
                self.modify_labels(id, &[folder], &[]).await?;
            } else {
                self.modify_labels(id, &[folder], source.as_slice()).await?;
            }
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

    fn folder_snapshot<'a>(&'a self, folder: &'a str) -> ProviderFuture<'a, FolderSnapshot> {
        Box::pin(async move { self.folder_ids(folder).await.map(FolderSnapshot::Gmail) })
    }

    fn empty_folder<'a>(
        &'a self,
        folder: &'a str,
        expected: Option<&'a FolderSnapshot>,
    ) -> ProviderFuture<'a, ()> {
        Box::pin(async move {
            let ids = self.folder_ids(folder).await?;
            if let Some(snapshot) = expected
                && !matches!(snapshot, FolderSnapshot::Gmail(saved) if *saved == ids)
            {
                return Err(ProviderError::Permanent(
                    "文件夹内容已变化，请重新确认".into(),
                ));
            }
            for batch in ids.chunks(1000) {
                let response = self
                    .send(
                        self.request(Method::POST, &["messages", "batchDelete"])
                            .json(&serde_json::json!({"ids": batch})),
                    )
                    .await?;
                check_status(response.status())?;
            }
            if !ids.is_empty() && !self.list_message_ids(folder, 1).await?.is_empty() {
                return Err(ProviderError::Other(
                    "文件夹仍有邮件，请刷新后重新确认".into(),
                ));
            }
            Ok(())
        })
    }

    fn create_folder<'a>(&'a self, name: &'a str) -> ProviderFuture<'a, RemoteFolder> {
        Box::pin(self.create_label(name))
    }

    fn ensure_snoozed_folder(&self) -> ProviderFuture<'_, RemoteFolder> {
        Box::pin(async move {
            let is_snoozed = |folder: &RemoteFolder| folder.role == Some(FolderRole::Snoozed);
            if let Some(folder) = self.remote_labels().await?.into_iter().find(is_snoozed) {
                return Ok(folder);
            }
            let response = self
                .send(
                    self.request(Method::POST, &["labels"])
                        .json(&serde_json::json!({
                            "name": SNOOZED_FOLDER,
                            "labelListVisibility": "labelShow",
                            "messageListVisibility": "show"
                        })),
                )
                .await?;
            if matches!(
                response.status(),
                StatusCode::CONFLICT | StatusCode::BAD_REQUEST
            ) && let Some(folder) = self.remote_labels().await?.into_iter().find(is_snoozed)
            {
                return Ok(folder);
            }
            check_status(response.status())?;
            Ok(response.json::<Label>().await.map_err(http_error)?.into())
        })
    }

    fn snooze_message<'a>(
        &'a self,
        loc: &'a MessageLocation,
        snoozed: &'a str,
    ) -> ProviderFuture<'a, MoveOutcome> {
        Box::pin(async move {
            self.modify_labels(gmail_id(loc)?, &[snoozed], &["INBOX"])
                .await?;
            Ok(MoveOutcome::default())
        })
    }

    fn move_snoozed_message<'a>(
        &'a self,
        loc: &'a MessageLocation,
        snoozed: &'a str,
        destination: &'a str,
    ) -> ProviderFuture<'a, MoveOutcome> {
        Box::pin(async move {
            let id = gmail_id(loc)?;
            match destination {
                GMAIL_ARCHIVE => self.modify_labels(id, &[], &["INBOX", snoozed]).await?,
                "TRASH" => {
                    self.trash_message(id).await?;
                    self.modify_labels(id, &[], &[snoozed]).await?;
                }
                "INBOX" if loc.locations.iter().any(|entry| entry.folder == "TRASH") => {
                    self.untrash_message(id).await?;
                    self.modify_labels(id, &[destination], &[snoozed]).await?;
                }
                name if name != snoozed => self.modify_labels(id, &[name], &[snoozed]).await?,
                _ => {}
            }
            Ok(MoveOutcome::default())
        })
    }

    fn unsnooze_message<'a>(
        &'a self,
        loc: &'a MessageLocation,
        inbox: &'a str,
        snoozed: Option<&'a str>,
        mark_unread: bool,
    ) -> ProviderFuture<'a, MoveOutcome> {
        Box::pin(async move {
            let add = [inbox, "UNREAD"];
            self.modify_labels(
                gmail_id(loc)?,
                &add[..1 + usize::from(mark_unread)],
                snoozed.as_slice(),
            )
            .await?;
            Ok(MoveOutcome::default())
        })
    }

    fn fetch_raw_message<'a>(&'a self, loc: &'a MessageLocation) -> ProviderFuture<'a, Vec<u8>> {
        Box::pin(async move { self.fetch_raw_message(gmail_id(loc)?).await })
    }

    fn fetch_body<'a>(&'a self, loc: &'a MessageLocation) -> ProviderFuture<'a, BodySource> {
        Box::pin(async move {
            let id = gmail_id(loc)?;
            let payload = self.full_payload(id).await?;
            let headers = payload.raw_headers(&["Subject", "From"]);
            let mut attachments = Vec::new();
            let content = self.body_part(id, payload, &mut attachments).await?;
            Ok(BodySource::Parts {
                headers,
                content,
                attachments,
            })
        })
    }

    fn fetch_attachment<'a>(
        &'a self,
        loc: &'a MessageLocation,
        part_id: &'a str,
    ) -> ProviderFuture<'a, Vec<u8>> {
        Box::pin(async move { self.fetch_attachment(gmail_id(loc)?, part_id).await })
    }
}
