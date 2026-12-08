use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE};
use serde_json::{Value, json};
use simplemail_core::{
    provider::{FolderRole, MailEvent, MailProvider, MessageLocation, ProviderError, SyncStatus},
    queue::{Operation, QueueProcessor},
    store::{Account, MailStore},
    sync::{PollConfig, SyncCoordinator},
};
use simplemail_proto::{Result, gmail::Gmail, transport::Proxy};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::broadcast,
    task::JoinHandle,
};

type Labels = BTreeSet<String>;

#[derive(Default)]
struct Data {
    messages: HashMap<String, Labels>,
    phase: u8,
    checks: HashMap<String, usize>,
    batch_sizes: Vec<usize>,
    profiles: usize,
    initial_pages: usize,
    refresh_calls: usize,
    require_auth: bool,
    invalid_grant: bool,
    offline: bool,
    throttled_metadata: bool,
    bad_metadata: bool,
    fail_next_modify: bool,
    modify_calls: usize,
    deleted_label: bool,
    reject_profile: bool,
    download_calls: Vec<String>,
}

struct Mock {
    origin: String,
    data: Arc<Mutex<Data>>,
    listener: JoinHandle<()>,
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.listener.abort();
    }
}

impl Mock {
    async fn new(data: Data) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let data = Arc::new(Mutex::new(data));
        let state = data.clone();
        let listener = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let state = state.clone();
                tokio::spawn(async move {
                    serve(stream, state).await.unwrap();
                });
            }
        });
        Ok(Self {
            origin,
            data,
            listener,
        })
    }

    fn gmail(&self, token: &str) -> Result<Gmail> {
        Gmail::with_endpoints(
            &Proxy::Direct,
            token.into(),
            &format!("{}/gmail/v1/users/me/", self.origin),
            &format!("{}/token", self.origin),
        )
    }
}

fn seeded(count: usize) -> Data {
    Data {
        messages: (0..count)
            .map(|i| (format!("m{i}"), ["INBOX".into(), "UNREAD".into()].into()))
            .collect(),
        ..Default::default()
    }
}

struct Response {
    status: u16,
    content_type: &'static str,
    body: String,
}

fn reply(status: u16, body: Value) -> Response {
    Response {
        status,
        content_type: "application/json",
        body: body.to_string(),
    }
}

async fn serve(stream: TcpStream, state: Arc<Mutex<Data>>) -> Result<()> {
    let mut stream = BufReader::new(stream);
    let mut first = String::new();
    if stream.read_line(&mut first).await? == 0 {
        return Ok(());
    }
    let mut fields = first.split_whitespace();
    let method = fields.next().unwrap();
    let target = fields.next().unwrap();
    let mut length = 0;
    let mut token = String::new();
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 || line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse()?;
        }
        if name.eq_ignore_ascii_case("authorization") {
            token = value.trim().into();
        }
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await?;
    let response = route(
        &mut state.lock().unwrap(),
        method,
        target,
        &token,
        std::str::from_utf8(&body)?,
    );
    stream.write_all(format!("HTTP/1.1 {} Fixture\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        response.status,response.content_type,response.body.len(),response.body).as_bytes()).await?;
    Ok(())
}

fn metadata(data: &mut Data, id: &str) -> (u16, Value) {
    let attempts = data.checks.entry(id.into()).or_default();
    *attempts += 1;
    if data.throttled_metadata && id == "m75" {
        return (
            403,
            json!({"error":{"errors":[{"reason":"userRateLimitExceeded"}]}}),
        );
    }
    if data.bad_metadata {
        return (400, json!({"error":"bad metadata request"}));
    }
    if id == "m6" && *attempts == 1 {
        return (500, json!({"error":"retry"}));
    }
    if id == "m7" && data.phase == 0 {
        return (404, json!({"error":"gone"}));
    }
    let Some(labels) = data.messages.get(id) else {
        return (404, json!({"error":"gone"}));
    };
    let ordinal = id
        .strip_prefix('m')
        .and_then(|i| i.parse::<i64>().ok())
        .unwrap_or(250);
    (
        200,
        json!({
            "id": id, "threadId": format!("thread-{id}"), "labelIds": labels, "snippet": format!("Snippet {id}"),
            "internalDate": ((1_700_000_000 + ordinal)*1000).to_string(),
            "payload":{
                "headers":[{"name":"Subject","value":format!("Subject {id}")},
                    {"name":"Message-ID","value":format!("<{id}@example.test>")},
                    {"name":"From","value":"Fixture <fixture@example.test>"},
                    {"name":"To","value":"receiver@example.test"}],
                "parts":[{"filename":"test.txt","body":{"attachmentId":"part1"}}]
            }
        }),
    )
}

fn route(data: &mut Data, method: &str, target: &str, token: &str, body: &str) -> Response {
    if data.offline {
        return reply(503, json!({"error":"offline"}));
    }
    let url = reqwest::Url::parse(&format!("http://local{target}")).unwrap();
    let query: HashMap<_, _> = url.query_pairs().collect();
    if url.path() == "/token" {
        assert_eq!(method, "POST");
        assert!(body.contains("grant_type=refresh_token"));
        data.refresh_calls += 1;
        return if data.invalid_grant {
            reply(400, json!({"error":"invalid_grant"}))
        } else {
            reply(
                200,
                json!({"access_token":"fixture-refreshed","expires_in":3600}),
            )
        };
    }
    if data.require_auth && token != "Bearer fixture-refreshed" {
        return reply(401, json!({"error":"expired"}));
    }
    if url.path() == "/batch/gmail/v1" {
        const BOUNDARY: &str = "response_batch_fixture";
        let mut output = String::new();
        let mut size = 0;
        for part in body.split("--simplemail_gmail_metadata_batch") {
            let Some(id) = part
                .lines()
                .find_map(|line| line.strip_prefix("Content-ID: <"))
                .and_then(|id| id.strip_suffix('>'))
            else {
                continue;
            };
            let path = part
                .lines()
                .find_map(|line| line.strip_prefix("GET "))
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap();
            let message = path
                .split("/messages/")
                .nth(1)
                .unwrap()
                .split('?')
                .next()
                .unwrap();
            let (status, result) = metadata(data, message);
            output.push_str(&format!("--{BOUNDARY}\r\nContent-Type: application/http\r\nContent-ID: <response-{id}>\r\n\r\nHTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\n\r\n{result}\r\n"));
            size += 1;
        }
        data.batch_sizes.push(size);
        output.push_str(&format!("--{BOUNDARY}--\r\n"));
        return Response {
            status: 200,
            content_type: "multipart/mixed; boundary=\"response_batch_fixture\"",
            body: output,
        };
    }
    let path = url
        .path()
        .strip_prefix("/gmail/v1/users/me/")
        .unwrap_or_default();
    if path.starts_with("messages/with-attachment") {
        data.download_calls.push(target.into());
    }
    match (method, path) {
        ("GET", "profile") => {
            data.profiles += 1;
            if data.reject_profile {
                return reply(400, json!({"error":"unavailable profile"}));
            }
            if data.phase == 3 {
                return reply(
                    403,
                    json!({"error":{"errors":[{"reason":"rateLimitExceeded"}]}}),
                );
            }
            let history = if data.phase >= 2 { "400" } else { "100" };
            reply(
                200,
                json!({"emailAddress":"fixture@example.test","historyId":history}),
            )
        }
        ("GET", "labels") => reply(
            200,
            json!({"labels":(["INBOX","SENT","DRAFT","SPAM","TRASH","STARRED","IMPORTANT","Label_test"]
            .map(|name| json!({"id":name,"name":name})))}),
        ),
        ("GET", "messages") => {
            let label = query.get("labelIds").map(|value| value.as_ref());
            if data.deleted_label && label == Some("Label_test") {
                return reply(404, json!({"error":"label deleted"}));
            }
            let limit = query["maxResults"].parse::<usize>().unwrap();
            let mut matching: Vec<_> = data
                .messages
                .iter()
                .filter(|(_, labels)| match label {
                    Some(label) => labels.contains(label),
                    None => !["INBOX", "SENT", "DRAFT", "SPAM", "TRASH"]
                        .into_iter()
                        .any(|label| labels.contains(label)),
                })
                .map(|(id, _)| id)
                .collect();
            matching.sort_by_key(|id| {
                std::cmp::Reverse(
                    id.trim_start_matches('m')
                        .parse::<u32>()
                        .unwrap_or(u32::MAX),
                )
            });
            if label == Some("INBOX") && data.phase == 0 {
                data.initial_pages += 1;
            }
            let start = query
                .get("pageToken")
                .map_or(0, |token| token.parse().unwrap());
            let end = (start + limit.min(70)).min(matching.len());
            let mut response = json!({"messages":matching[start..end].iter().map(|id| json!({"id":id})).collect::<Vec<_>>()});
            if end < matching.len() {
                response["nextPageToken"] = json!(end.to_string());
            }
            reply(200, response)
        }
        ("GET", "history") => match (
            query.get("startHistoryId").map(|value| value.as_ref()),
            query.get("pageToken"),
        ) {
            (Some("100"), None) if data.phase == 1 => reply(
                200,
                json!({
                    "historyId":"200","nextPageToken":"two","history":[{"messagesAdded":[{"message":{"id":"new"}}],
                    "messagesDeleted":[{"message":{"id":"m0"}}],"labelsAdded":[{"message":{"id":"m1"},"labelIds":["STARRED"]}]}]
                }),
            ),
            (Some("100"), Some(_)) if data.phase == 1 => reply(
                200,
                json!({
                    "historyId":"200","history":[{"labelsRemoved":[{"message":{"id":"m2"},"labelIds":["INBOX"]}]}]
                }),
            ),
            (Some("200"), _) if data.phase >= 2 => reply(404, json!({"error":"expired history"})),
            _ => reply(200, json!({"historyId":"400"})),
        },
        ("GET", "messages/with-attachment/attachments/native") => {
            reply(200, json!({"size":2,"data":" _-A=\r\n"}))
        }
        ("GET", "messages/with-attachment/attachments/logo") => {
            reply(200, json!({"size":8,"data":"iVBORw0KGgo="}))
        }
        ("GET", "messages/with-attachment/attachments/throttled") => {
            reply(429, json!({"error":"rate limited"}))
        }
        ("GET", "messages/with-attachment/attachments/unavailable") => {
            reply(503, json!({"error":"temporarily unavailable"}))
        }
        ("GET", "messages/with-attachment")
            if query.get("format").is_some_and(|format| format == "raw") =>
        {
            reply(200, json!({"raw":URL_SAFE.encode(ATTACHMENT_RAW)}))
        }
        ("GET", "messages/with-attachment")
            if query.get("format").is_some_and(|format| format == "full") =>
        {
            reply(
                200,
                json!({"id":"with-attachment","payload":{
                    "mimeType":"multipart/mixed", "headers":[{"name":"Subject","value":"Gmail fixture"}],
                    "parts":[
                    {"mimeType":"text/html","body":{"data":URL_SAFE.encode(b"<p>Hello<img src='cid:logo@example.test'></p>")}},
                    {"mimeType":"image/png","headers":[{"name":"Content-ID","value":"<logo@example.test>"}],"body":{"attachmentId":"logo","size":8}},
                    {"mimeType":"multipart/mixed","parts":[{"mimeType":"application/octet-stream",
                    "filename":"fixture.bin","body":{"attachmentId":"native","size":2},
                    "headers":[{"name":"Content-ID","value":"<Native@example.test>"}]}]}]
                }}),
            )
        }
        ("GET", path) if path.starts_with("messages/") => {
            if query.get("format").is_some_and(|format| format == "raw") {
                return reply(200, json!({"raw":"bWVzc2FnZQ"}));
            }
            let (status, body) = metadata(data, path.trim_start_matches("messages/"));
            reply(status, body)
        }
        ("POST", path) if path.ends_with("/modify") => {
            data.modify_calls += 1;
            if std::mem::take(&mut data.fail_next_modify) {
                return reply(404, json!({"error":"label no longer available"}));
            }
            let id = path.split('/').nth(1).unwrap();
            let Some(labels) = data.messages.get_mut(id) else {
                return reply(404, json!({"error":"gone"}));
            };
            let request: Value = serde_json::from_str(body).unwrap();
            for label in request["addLabelIds"].as_array().unwrap() {
                labels.insert(label.as_str().unwrap().into());
            }
            for label in request["removeLabelIds"].as_array().unwrap() {
                labels.remove(label.as_str().unwrap());
            }
            reply(200, json!({"id":id,"labelIds":labels}))
        }
        _ => reply(404, json!({"error":"unmapped fixture request"})),
    }
}

const ATTACHMENT_RAW: &[u8] = b"Subject: Gmail M2.2\r\nContent-Type: multipart/mixed; boundary=A\r\n\r\n\
    --A\r\nContent-Type: text/plain\r\n\r\nbody\r\n\
    --A\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=fixture.bin\r\n\
    Content-Transfer-Encoding: base64\r\n\r\n/+A=\r\n--A--\r\n";

#[tokio::test]
async fn raw_and_native_attachment_downloads_refresh_and_classify_errors() -> Result<()> {
    let mock = Mock::new(Data {
        require_auth: true,
        ..Default::default()
    })
    .await?;
    let gmail = mock
        .gmail("fixture-expired")?
        .with_refresh_token("fixture-client".into(), "fixture-refresh".into());
    let location = MessageLocation {
        gmail_id: Some("with-attachment".into()),
        rfc_message_id: None,
        locations: Vec::new(),
    };
    let provider: &dyn MailProvider = &gmail;
    assert_eq!(
        provider.fetch_attachment(&location, "native").await?,
        [255, 224]
    );
    assert_eq!(mock.data.lock().unwrap().refresh_calls, 1);
    assert_eq!(provider.fetch_raw_message(&location).await?, ATTACHMENT_RAW);
    let raw = simplemail_mime::parse_and_sanitize(ATTACHMENT_RAW);
    assert_eq!(raw.attachments.len(), 1);
    let raw_attachment = &raw.attachments[0];
    assert_eq!(
        provider
            .fetch_attachment(&location, &raw_attachment.part_id)
            .await?,
        [255, 224]
    );
    let native = gmail
        .fetch_message_attachment_descriptors("with-attachment")
        .await?;
    let native = native.iter().find(|a| a.part_id == "native").unwrap();
    assert_eq!(native.filename, raw_attachment.filename);
    assert_eq!(native.size, 2);
    assert_eq!(native.content_id.as_deref(), Some("native@example.test"));
    for id in ["missing", "part:99"] {
        assert!(matches!(
            provider.fetch_attachment(&location, id).await,
            Err(ProviderError::Permanent(_))
        ));
    }
    for id in ["throttled", "unavailable"] {
        assert!(matches!(
            provider.fetch_attachment(&location, id).await,
            Err(ProviderError::Transient(_))
        ));
    }
    Ok(())
}

#[tokio::test]
async fn gmail_loads_body_and_inline_cid_before_requesting_a_native_attachment() -> Result<()> {
    let mock = Mock::new(Data::default()).await?;
    let gmail = mock.gmail("fixture")?;
    let location = MessageLocation {
        gmail_id: Some("with-attachment".into()),
        rfc_message_id: None,
        locations: Vec::new(),
    };
    let provider: &dyn MailProvider = &gmail;
    assert!(matches!(
        provider.fetch_attachment(&location, "part:broken").await,
        Err(ProviderError::Permanent(_))
    ));
    let body = simplemail_mime::parse_body(provider.fetch_body(&location).await?);
    assert_eq!(body.subject, "Gmail fixture");
    assert!(body.html.contains("sm-cid://"));
    assert_eq!(body.inline_resources[0].bytes, b"\x89PNG\r\n\x1a\n");
    assert_eq!(body.attachments.len(), 1);
    assert_eq!(body.attachments[0].part_id, "native");
    let prefix = "/gmail/v1/users/me/messages/with-attachment";
    assert_eq!(
        mock.data.lock().unwrap().download_calls,
        [
            format!("{prefix}?format=full"),
            format!("{prefix}/attachments/logo"),
        ]
    );
    assert_eq!(
        provider
            .fetch_attachment(&location, &body.attachments[0].part_id)
            .await?,
        [255, 224]
    );
    assert_eq!(
        mock.data.lock().unwrap().download_calls.last().unwrap(),
        &format!("{prefix}/attachments/native")
    );
    Ok(())
}

fn store() -> Result<Arc<MailStore>> {
    let store = Arc::new(MailStore::open_in_memory()?);
    store.insert_account(&Account {
        id: "gmail".into(),
        email: "fixture@example.test".into(),
        transport: "gmail_api".into(),
        provider_id: "gmail".into(),
        keychain_ref: "fixture:reference".into(),
        ..Default::default()
    })?;
    Ok(store)
}

#[tokio::test]
async fn paginated_window_batch_partial_failures_history_and_expired_cursor() -> Result<()> {
    let mock = Mock::new(seeded(200)).await?;
    let gmail = mock.gmail("fixture")?;
    let store = store()?;
    let (events, mut rx) = broadcast::channel(128);
    let sync = SyncCoordinator::new(store.clone(), Arc::new(events))
        .with_gmail_retry(Duration::from_millis(2), Duration::from_millis(10));
    let initial = sync.sync_account("gmail", &gmail).await?;
    assert!(initial.new_message_ids.is_empty());
    assert_eq!(
        store.account("gmail")?.unwrap().gmail_history_id.as_deref(),
        Some("100")
    );
    assert!(
        store
            .account("gmail")?
            .unwrap()
            .initial_sync_done_at
            .is_some()
    );
    let inbox = store.folder_by_role("gmail", FolderRole::Inbox)?.unwrap();
    assert_eq!(inbox.total_count, 199);
    let latest = store.messages_in_folder(inbox.id, 1, 0)?.pop().unwrap();
    assert_eq!(latest.from_name, "Fixture");
    assert_eq!(latest.thread_key, "thread-m199");
    assert!(latest.has_attachments);
    {
        let mut data = mock.data.lock().unwrap();
        assert_eq!(data.initial_pages, 3);
        assert_eq!(data.batch_sizes, [50, 50, 50, 50, 1]);
        assert_eq!(data.checks["m6"], 2);
        assert_eq!(data.checks["m7"], 1);
        data.phase = 1;
        data.messages.remove("m0");
        data.messages
            .get_mut("m1")
            .unwrap()
            .insert("STARRED".into());
        data.messages.get_mut("m2").unwrap().remove("INBOX");
        data.messages
            .insert("new".into(), ["INBOX".into(), "UNREAD".into()].into());
    }
    let delta = sync.sync_account("gmail", &gmail).await?;
    assert_eq!(delta.new_message_ids.len(), 1);
    assert_eq!(
        store
            .message(delta.new_message_ids[0])?
            .unwrap()
            .gmail_id
            .as_deref(),
        Some("new")
    );
    assert_eq!(
        store.account("gmail")?.unwrap().gmail_history_id.as_deref(),
        Some("200")
    );
    let starred = store.folder_by_role("gmail", FolderRole::Starred)?.unwrap();
    assert_eq!(
        store.messages_in_folder(starred.id, 10, 0)?[0]
            .gmail_id
            .as_deref(),
        Some("m1")
    );
    let archive = store.folder_by_role("gmail", FolderRole::Archive)?.unwrap();
    assert_eq!(
        store.messages_in_folder(archive.id, 10, 0)?[0]
            .gmail_id
            .as_deref(),
        Some("m2")
    );
    assert_eq!(store.folder(inbox.id)?.unwrap().total_count, 198);
    let pruned = store
        .messages_in_folder(inbox.id, 200, 0)?
        .into_iter()
        .find(|message| message.gmail_id.as_deref() == Some("m3"))
        .unwrap()
        .id;
    {
        let mut data = mock.data.lock().unwrap();
        data.phase = 2;
        data.messages.remove("m3");
    }
    let report = sync.sync_account("gmail", &gmail).await?;
    assert!(report.new_message_ids.is_empty());
    assert_eq!(
        store.account("gmail")?.unwrap().gmail_history_id.as_deref(),
        Some("400")
    );
    assert_eq!(store.folder(inbox.id)?.unwrap().total_count, 198);
    assert!(store.message(pruned)?.is_none());
    assert_eq!(mock.data.lock().unwrap().profiles, 2);
    assert_eq!(gmail.fetch_raw_message("new").await?, b"message");
    let mut notifications = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let MailEvent::NewMessages { message_ids, .. } = event {
            notifications.extend(message_ids);
        }
    }
    assert_eq!(notifications, delta.new_message_ids);
    Ok(())
}

#[tokio::test]
async fn bearer_refresh_retries_once_and_invalid_grant_requires_authorization() -> Result<()> {
    let mock = Mock::new(Data {
        require_auth: true,
        ..Default::default()
    })
    .await?;
    let gmail = mock
        .gmail("fixture-expired")?
        .with_refresh_token("fixture-client".into(), "fixture-refresh".into());
    let (profile, labels) = tokio::try_join!(gmail.profile(), gmail.remote_labels())?;
    assert_eq!(profile.email_address, "fixture@example.test");
    assert_eq!(labels.len(), 8);
    assert_eq!(mock.data.lock().unwrap().refresh_calls, 1);
    mock.data.lock().unwrap().invalid_grant = true;
    let gmail = mock
        .gmail("fixture-expired")?
        .with_refresh_token("fixture-client".into(), "fixture-refresh".into());
    assert!(
        matches!(gmail.profile().await,Err(ProviderError::AuthExpired(message)) if message.contains("invalid_grant"))
    );
    assert_eq!(mock.data.lock().unwrap().refresh_calls, 2);
    Ok(())
}

#[tokio::test]
async fn twenty_offline_gmail_operations_converge_on_reconnect() -> Result<()> {
    let mut data = seeded(10);
    data.phase = 1;
    let mock = Mock::new(data).await?;
    let gmail = Arc::new(mock.gmail("fixture")?);
    let store = store()?;
    let (events, _rx) = broadcast::channel(128);
    let events = Arc::new(events);
    SyncCoordinator::new(store.clone(), events.clone())
        .with_gmail_retry(Duration::from_millis(2), Duration::from_millis(10))
        .sync_account("gmail", gmail.as_ref())
        .await?;
    let inbox = store.folder_by_role("gmail", FolderRole::Inbox)?.unwrap();
    let archive = store.folder_by_role("gmail", FolderRole::Archive)?.unwrap();
    let target = store.folder_by_remote("gmail", "Label_test")?.unwrap();
    let queue = QueueProcessor::new(store.clone(), gmail, events, "gmail".into())?;
    let messages = store.messages_in_folder(inbox.id, 20, 0)?;
    assert_eq!(messages.len(), 10);
    mock.data.lock().unwrap().offline = true;
    for (index, message) in messages.iter().enumerate() {
        queue.enqueue_op(message.id, Operation::MarkRead)?;
        queue.enqueue_op(
            message.id,
            if index % 2 == 0 {
                Operation::Archive { to_folder_id: None }
            } else {
                Operation::Move {
                    to_folder_id: target.id,
                }
            },
        )?;
    }
    assert_eq!(store.pending_ops("gmail")?.len(), 20);
    assert_eq!(store.folder(inbox.id)?.unwrap().total_count, 0);
    assert_eq!(store.folder(archive.id)?.unwrap().total_count, 10);
    assert_eq!(store.folder(target.id)?.unwrap().total_count, 5);
    queue.drain().await?;
    assert_eq!(
        store
            .pending_ops("gmail")?
            .iter()
            .filter(|op| op.retry_count == 1)
            .count(),
        10
    );
    mock.data.lock().unwrap().offline = false;
    queue.on_network_online()?;
    tokio::time::timeout(Duration::from_secs(15), queue.drain()).await??;
    assert!(store.pending_ops("gmail")?.is_empty());
    for (index, original) in messages.iter().enumerate() {
        let (message, locations) = store.message_detail(original.id)?.unwrap();
        let data = mock.data.lock().unwrap();
        let labels = &data.messages[message.gmail_id.as_ref().unwrap()];
        assert!(message.is_read);
        assert!(!labels.contains("UNREAD"));
        assert!(!labels.contains("INBOX"));
        assert_eq!(labels.contains("Label_test"), index % 2 == 1);
        assert_eq!(
            locations.iter().any(|loc| loc.folder == "Label_test"),
            labels.contains("Label_test")
        );
    }
    Ok(())
}

#[tokio::test]
async fn gmail_permanent_write_error_refreshes_live_message_then_replays_remaining_ops()
-> Result<()> {
    let mock = Mock::new(seeded(1)).await?;
    let gmail = Arc::new(mock.gmail("fixture")?);
    let store = store()?;
    let (events, mut rx) = broadcast::channel(64);
    let events = Arc::new(events);
    SyncCoordinator::new(store.clone(), events.clone())
        .with_gmail_retry(Duration::from_millis(2), Duration::from_millis(10))
        .sync_account("gmail", gmail.as_ref())
        .await?;
    let inbox = store.folder_by_role("gmail", FolderRole::Inbox)?.unwrap();
    let message_id = store.messages_in_folder(inbox.id, 1, 0)?[0].id;
    let queue = QueueProcessor::new(store.clone(), gmail, events, "gmail".into())?;
    mock.data.lock().unwrap().fail_next_modify = true;
    queue.enqueue_op(message_id, Operation::MarkRead)?;
    queue.enqueue_op(message_id, Operation::Star)?;
    queue.drain().await?;
    assert!(store.pending_ops("gmail")?.is_empty());
    let row = store.message(message_id)?.unwrap();
    assert!(!row.is_read);
    assert!(row.is_starred);
    {
        let data = mock.data.lock().unwrap();
        assert_eq!(data.modify_calls, 2);
        assert!(data.messages["m0"].contains("UNREAD"));
        assert!(data.messages["m0"].contains("STARRED"));
    }
    assert!(
        std::iter::from_fn(|| rx.try_recv().ok())
            .any(|event| matches!(event, MailEvent::Toast { .. }))
    );
    Ok(())
}

#[tokio::test]
async fn throttled_gmail_window_preserves_fetched_chunks_and_commits_cursor_after_success()
-> Result<()> {
    let mut data = seeded(80);
    data.phase = 3;
    data.throttled_metadata = true;
    let mock = Mock::new(data).await?;
    let gmail = mock.gmail("fixture")?;
    assert!(matches!(
        gmail.profile().await,
        Err(ProviderError::Transient(_))
    ));
    mock.data.lock().unwrap().phase = 2;
    let store = store()?;
    let (events, mut rx) = broadcast::channel(128);
    let sync = SyncCoordinator::new(store.clone(), Arc::new(events))
        .with_gmail_retry(Duration::from_millis(5), Duration::from_millis(20));
    let start = tokio::time::Instant::now();
    assert!(
        matches!(sync.sync_account("gmail",&gmail).await,Err(ProviderError::Transient(message))
        if message.contains("rate limit"))
    );
    assert!(start.elapsed() >= Duration::from_millis(15));
    let inbox = store.folder_by_role("gmail", FolderRole::Inbox)?.unwrap();
    assert_eq!(inbox.total_count, 79);
    assert_eq!(mock.data.lock().unwrap().checks["m75"], 3);
    assert_eq!(store.account("gmail")?.unwrap().gmail_history_id, None);
    assert_eq!(store.account("gmail")?.unwrap().initial_sync_done_at, None);
    mock.data.lock().unwrap().throttled_metadata = false;
    assert!(
        sync.sync_account("gmail", &gmail)
            .await?
            .new_message_ids
            .is_empty()
    );
    assert_eq!(store.folder(inbox.id)?.unwrap().total_count, 80);
    assert_eq!(
        store.account("gmail")?.unwrap().gmail_history_id.as_deref(),
        Some("400")
    );
    assert!(
        store
            .account("gmail")?
            .unwrap()
            .initial_sync_done_at
            .is_some()
    );
    assert!(
        std::iter::from_fn(|| rx.try_recv().ok())
            .all(|event| !matches!(event, MailEvent::NewMessages { .. }))
    );
    Ok(())
}

#[tokio::test]
async fn invalid_metadata_and_token_refresh_do_not_look_like_message_deletion() -> Result<()> {
    let mock = Mock::new(Data {
        bad_metadata: true,
        ..Default::default()
    })
    .await?;
    let gmail = mock.gmail("fixture")?;
    let loc = MessageLocation {
        gmail_id: Some("missing".into()),
        rfc_message_id: None,
        locations: vec![],
    };
    assert!(matches!(
        MailProvider::fetch_message_state(&gmail, &loc).await,
        Err(ProviderError::Other(_))
    ));
    let result = gmail.batch_get_metadata(&["missing".into()]).await?;
    assert!(matches!(&result[0].1, Err(ProviderError::Other(_))));
    mock.data.lock().unwrap().bad_metadata = false;
    assert_eq!(MailProvider::fetch_message_state(&gmail, &loc).await?, None);
    mock.data.lock().unwrap().require_auth = true;
    let gmail = mock.gmail("expired")?.with_token_refresher(Arc::new(|| {
        Box::pin(async { Err(ProviderError::Permanent("token endpoint missing".into())) })
    }));
    assert!(matches!(
        MailProvider::fetch_message_state(&gmail, &loc).await,
        Err(ProviderError::AuthExpired(_))
    ));
    Ok(())
}

#[tokio::test]
async fn gmail_polling_backs_off_on_permanent_errors_and_skips_a_disappearing_label() -> Result<()>
{
    let mut data = seeded(1);
    data.reject_profile = true;
    let mock = Mock::new(data).await?;
    let gmail = mock.gmail("fixture")?;
    let store = store()?;
    let (events, mut rx) = broadcast::channel(128);
    let sync = Arc::new(SyncCoordinator::new(store.clone(), Arc::new(events)));
    let runner = sync.clone();
    let task = tokio::spawn(async move {
        runner
            .run_gmail(
                "gmail",
                &gmail,
                PollConfig {
                    interval: Duration::from_secs(60),
                    retry_base: Duration::from_secs(60),
                    ..Default::default()
                },
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while !matches!(
            rx.recv().await.unwrap(),
            MailEvent::SyncStatusChanged {
                status: SyncStatus::BackingOff,
                ..
            }
        ) {}
    })
    .await?;
    assert!(!task.is_finished());
    {
        let mut data = mock.data.lock().unwrap();
        data.reject_profile = false;
        data.deleted_label = true;
    }
    sync.on_network_online("gmail")?;
    tokio::time::timeout(Duration::from_secs(2), async {
        while !matches!(
            rx.recv().await.unwrap(),
            MailEvent::SyncStatusChanged {
                status: SyncStatus::Idle,
                ..
            }
        ) {}
    })
    .await?;
    let account = store.account("gmail")?.unwrap();
    assert!(account.initial_sync_done_at.is_some());
    assert!(store.folder_by_remote("gmail", "Label_test")?.is_none());
    assert_eq!(
        store
            .folder_by_role("gmail", FolderRole::Inbox)?
            .unwrap()
            .total_count,
        1
    );
    sync.cancel("gmail");
    tokio::time::timeout(Duration::from_secs(2), task).await???;
    Ok(())
}
