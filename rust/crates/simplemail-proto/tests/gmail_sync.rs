use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{Engine, engine::general_purpose::URL_SAFE};
use serde_json::{Value, json};
use simplemail_core::{
    provider::{
        FolderRole, MailEvent, MailProvider, MessageLocation, ProviderError, SNOOZED_FOLDER,
        SyncStatus,
    },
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
    first_batch_ids: HashSet<String>,
    profiles: usize,
    initial_pages: usize,
    refresh_calls: usize,
    require_auth: bool,
    invalid_grant: bool,
    offline: bool,
    throttled_metadata: bool,
    transient_metadata: bool,
    expired_metadata_auth: bool,
    bad_metadata: bool,
    next_modify_error: Option<u16>,
    deliver_during_delete: bool,
    modify_calls: usize,
    modify_requests: Vec<Value>,
    label_requests: Vec<Value>,
    deleted_label: bool,
    reject_profile: bool,
    download_calls: Vec<String>,
    draft_requests: Vec<(String, String, Option<String>)>,
    sent_raw: Option<String>,
    search_queries: Vec<String>,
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
    let mut length = None;
    let mut token = String::new();
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 || line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        if name.eq_ignore_ascii_case("content-length") {
            length = Some(value.trim().parse()?);
        }
        if name.eq_ignore_ascii_case("authorization") {
            token = value.trim().into();
        }
        if target.starts_with("/upload/") && name.eq_ignore_ascii_case("content-type") {
            assert_eq!(value.trim(), "message/rfc822");
        }
    }
    let mut body = vec![0; length.unwrap_or(0)];
    stream.read_exact(&mut body).await?;
    let response = if method == "POST"
        && (target.ends_with("/trash") || target.ends_with("/untrash"))
        && length != Some(0)
    {
        reply(411, json!({"error":"Length Required"}))
    } else {
        route(
            &mut state.lock().unwrap(),
            method,
            target,
            &token,
            std::str::from_utf8(&body)?,
        )
    };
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
    if data.transient_metadata && id == "m65" {
        return (500, json!({"error":"retry later"}));
    }
    if data.expired_metadata_auth && id == "m74" {
        return (401, json!({"error":"expired credentials"}));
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
                    {"name":"To","value":"receiver@example.test"},
                    {"name":"List-Unsubscribe","value":if id == "snooze-fixture" { "<mailto:remove@example.test>" } else { "" }}],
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
            if message == "snooze-fixture" {
                for header in [
                    "List-Unsubscribe",
                    "Precedence",
                    "References",
                    "In-Reply-To",
                ] {
                    assert!(
                        path.contains(&format!("metadataHeaders={header}")),
                        "{path}"
                    );
                }
            }
            if data.batch_sizes.is_empty() {
                data.first_batch_ids.insert(message.to_owned());
            }
            let (status, result) = metadata(data, message);
            let retry = if status == 403 {
                "Retry-After: 87\r\n"
            } else {
                ""
            };
            output.push_str(&format!("--{BOUNDARY}\r\nContent-Type: application/http\r\nContent-ID: <response-{id}>\r\n\r\nHTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\n{retry}\r\n{result}\r\n"));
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
    let path = url.path();
    let media = path.strip_prefix("/upload");
    let path = media
        .unwrap_or(path)
        .strip_prefix("/gmail/v1/users/me/")
        .unwrap_or_default();
    if path.starts_with("messages/with-attachment") {
        data.download_calls.push(target.into());
    }
    match (method, path) {
        ("GET", "drafts/legacy") => reply(
            200,
            json!({"id":"legacy","message":{"id":"legacy-message"}}),
        ),
        ("POST" | "PUT" | "DELETE", path) if path == "drafts" || path.starts_with("drafts/") => {
            let raw = if method == "DELETE" {
                None
            } else {
                assert!(media.is_some());
                assert_eq!(query["uploadType"], "media");
                Some(body.into())
            };
            data.draft_requests.push((method.into(), path.into(), raw));
            match (method, path) {
                ("PUT", "drafts/first") if data.draft_requests.len() == 2 => reply(
                    200,
                    json!({"id":"first","message":{"id":"updated-message"}}),
                ),
                ("PUT", "drafts/first") | ("DELETE", "drafts/missing") => reply(404, json!({})),
                ("POST", "drafts") if data.draft_requests.len() == 1 => {
                    reply(200, json!({"id":"first","message":{"id":"first-message"}}))
                }
                ("POST", "drafts") => reply(
                    200,
                    json!({"id":"replacement","message":{"id":"replacement-message"}}),
                ),
                ("DELETE", "drafts/replacement") => reply(204, json!({})),
                _ => panic!("unexpected draft request"),
            }
        }
        ("POST", "messages/send") => {
            assert!(media.is_some());
            assert_eq!(query["uploadType"], "media");
            data.sent_raw = Some(body.into());
            reply(200, json!({"id":"sent1"}))
        }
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
        ("GET", "labels") => {
            let mut labels = [
                "INBOX",
                "SENT",
                "DRAFT",
                "SPAM",
                "TRASH",
                "STARRED",
                "IMPORTANT",
                "Label_test",
            ]
            .map(|name| json!({"id":name,"name":name}))
            .to_vec();
            if !data.label_requests.is_empty() {
                labels.push(json!({"id":"Label_snoozed","name": SNOOZED_FOLDER}));
            }
            reply(200, json!({"labels":labels}))
        }
        ("POST", "labels") => {
            let request: Value = serde_json::from_str(body).unwrap();
            data.label_requests.push(request);
            reply(200, json!({"id":"Label_snoozed","name": SNOOZED_FOLDER}))
        }
        ("GET", "messages") => {
            let label = query.get("labelIds").map(|value| value.as_ref());
            if let Some(message_id) = query
                .get("q")
                .and_then(|query| query.strip_prefix("rfc822msgid:"))
            {
                assert_eq!(label, Some("SENT"));
                assert_eq!(query["maxResults"], "1");
                let sent = data
                    .sent_raw
                    .as_ref()
                    .is_some_and(|mime| mime.contains(&format!("Message-ID: <{message_id}>")));
                return reply(
                    200,
                    if sent {
                        json!({"messages":[{"id":"sent1"}]})
                    } else {
                        json!({})
                    },
                );
            }
            if data.deleted_label && label == Some("Label_test") {
                return reply(404, json!({"error":"label deleted"}));
            }
            let limit = query["maxResults"].parse::<usize>().unwrap();
            if let Some(q) = query.get("q")
                && q.starts_with("subject:")
            {
                assert!(label.is_none());
                assert_eq!(limit, 500);
                data.search_queries.push(q.to_string());
                return if query.get("pageToken").is_some_and(|page| page == "older") {
                    let mut ids = data
                        .messages
                        .keys()
                        .filter(|id| id.starts_with("older-search-"))
                        .collect::<Vec<_>>();
                    ids.sort_unstable();
                    reply(
                        200,
                        json!({"messages": ids.into_iter().map(|id| json!({"id":id})).collect::<Vec<_>>()}),
                    )
                } else {
                    reply(
                        200,
                        json!({"messages": [{"id": "known-mail"}], "nextPageToken": "older"}),
                    )
                };
            }
            let excludes_snoozed = query
                .get("q")
                .is_some_and(|q| q.contains("-label:SimpleMail/Snoozed"));
            let mut matching: Vec<_> = data
                .messages
                .iter()
                .filter(|(_, labels)| match label {
                    Some(label) => labels.contains(label),
                    None => !["INBOX", "SENT", "DRAFT", "SPAM", "TRASH"]
                        .into_iter()
                        .chain(excludes_snoozed.then_some("Label_snoozed"))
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
        ("POST", "messages/batchDelete") => {
            let request: Value = serde_json::from_str(body).unwrap();
            assert!(request["ids"].as_array().unwrap().len() <= 1000);
            if std::mem::take(&mut data.deliver_during_delete) {
                data.messages
                    .insert("just-arrived".into(), Labels::from(["TRASH".into()]));
            }
            for id in request["ids"].as_array().unwrap() {
                let labels = data.messages.remove(id.as_str().unwrap()).unwrap();
                assert!(labels.contains("TRASH"));
            }
            reply(200, json!({}))
        }
        ("POST", path) if path.ends_with("/trash") => {
            let id = path.split('/').nth(1).unwrap();
            let labels = data.messages.get_mut(id).unwrap();
            labels.remove("INBOX");
            labels.insert("TRASH".into());
            reply(200, json!({"id":id,"labelIds":labels}))
        }
        ("POST", path) if path.ends_with("/untrash") => {
            let id = path.split('/').nth(1).unwrap();
            let Some(labels) = data.messages.get_mut(id) else {
                return reply(404, json!({"error":"gone"}));
            };
            if !labels.remove("TRASH") {
                return reply(400, json!({"error":"already out of Trash"}));
            }
            reply(200, json!({"id":id,"labelIds":labels}))
        }
        ("POST", path) if path.ends_with("/modify") => {
            data.modify_calls += 1;
            if let Some(status) = data.next_modify_error.take() {
                return reply(status, json!({"error":"fixture modify failure"}));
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
            data.modify_requests.push(request);
            reply(200, json!({"id":id,"labelIds":labels}))
        }
        _ => reply(404, json!({"error":"unmapped fixture request"})),
    }
}

#[tokio::test]
async fn gmail_remote_search_passes_query_and_caches_batch_results() -> Result<()> {
    let mut data = seeded(0);
    data.messages
        .insert("older-search-result".into(), Labels::new());
    for n in 0..49 {
        data.messages
            .insert(format!("older-search-window-{n:02}"), Labels::new());
    }
    data.messages
        .insert("older-search-z-tail".into(), Labels::new());
    let mock = Mock::new(data).await?;
    let provider = mock.gmail("fixture-token")?;
    let store = Arc::new(MailStore::open_in_memory()?);
    store.insert_account(&Account {
        id: "search".into(),
        email: "search@example.test".into(),
        transport: "gmail_api".into(),
        keychain_ref: "test:search".into(),
        ..Default::default()
    })?;
    store.upsert_gmail_message(
        "search",
        &simplemail_core::provider::GmailMessage {
            id: "known-mail".into(),
            ..Default::default()
        },
    )?;
    let (events, mut received) = broadcast::channel(16);
    let sync = SyncCoordinator::new(store.clone(), Arc::new(events));
    let query = "subject:发票 newer_than:5y";
    let result = sync.search_remote("search", &provider, query).await?;
    assert!(result.has_more);
    let hits = result.matches;
    assert_eq!(hits.len(), 50);
    assert_eq!(hits[0].thread_key, "thread-older-search-result");
    assert_eq!(
        store.unified_messages(FolderRole::Archive, 50, 0)?.len(),
        50
    );
    assert_eq!(
        store.message(hits[0].id)?.unwrap().gmail_id.as_deref(),
        Some("older-search-result")
    );
    assert_eq!(
        store
            .search_messages(
                "older-search-result",
                Some("search"),
                false,
                false,
                10,
                None
            )?
            .items[0]
            .id,
        hits[0].id
    );
    assert!(matches!(
        received.try_recv()?,
        MailEvent::FoldersUpdated { .. }
    ));
    assert!(matches!(
        received.try_recv()?,
        MailEvent::MessagesUpdated { .. }
    ));
    assert!(received.try_recv().is_err());
    let tail = sync.search_remote("search", &provider, query).await?;
    assert!(!tail.has_more);
    assert_eq!(tail.matches.len(), 1);
    assert_eq!(tail.matches[0].thread_key, "thread-older-search-z-tail");
    assert!(
        sync.search_remote("search", &provider, query)
            .await?
            .matches
            .is_empty()
    );
    store.set_sync_paused("search", true)?;
    assert!(
        sync.search_remote("search", &provider, query)
            .await?
            .matches
            .is_empty()
    );
    let data = mock.data.lock().unwrap();
    assert_eq!(data.search_queries, [query; 6]);
    assert_eq!(data.batch_sizes, [10, 10, 10, 10, 10, 1, 1]);
    assert!(!data.checks.contains_key("known-mail"));
    Ok(())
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
    assert!(matches!(
        provider.fetch_attachment(&location, "throttled").await,
        Err(ProviderError::RateLimited(_))
    ));
    assert!(matches!(
        provider.fetch_attachment(&location, "unavailable").await,
        Err(ProviderError::Transient(_))
    ));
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
    gmail_store(MailStore::open_in_memory()?)
}

#[tokio::test]
async fn checked_empty_rejects_replacements_and_preserves_new_arrivals() -> Result<()> {
    let mut data = seeded(1001);
    for labels in data.messages.values_mut() {
        *labels = Labels::from(["TRASH".into()]);
    }
    let mock = Mock::new(data).await?;
    let gmail = mock.gmail("fixture")?;
    let saved = gmail.folder_snapshot("TRASH").await?;
    assert_eq!(saved.count(), 1001);
    {
        let mut data = mock.data.lock().unwrap();
        let labels = data.messages.remove("m0").unwrap();
        data.messages.insert("m1200".into(), labels);
    }
    assert!(
        MailProvider::empty_folder(&gmail, "TRASH", Some(&saved))
            .await
            .is_err()
    );
    assert_eq!(mock.data.lock().unwrap().messages.len(), 1001);
    let updated = gmail.folder_snapshot("TRASH").await?;
    mock.data.lock().unwrap().deliver_during_delete = true;
    assert!(
        MailProvider::empty_folder(&gmail, "TRASH", Some(&updated))
            .await
            .is_err()
    );
    let remaining = gmail.folder_snapshot("TRASH").await?;
    assert_eq!(remaining.count(), 1);
    assert!(
        mock.data
            .lock()
            .unwrap()
            .messages
            .contains_key("just-arrived")
    );
    MailProvider::empty_folder(&gmail, "TRASH", Some(&remaining)).await?;
    assert!(mock.data.lock().unwrap().messages.is_empty());
    Ok(())
}

#[tokio::test]
async fn gmail_trash_reaches_server_before_emptying() -> Result<()> {
    let mock = Mock::new(seeded(2)).await?;
    let gmail = Arc::new(mock.gmail("fixture")?);
    let store = store()?;
    let events = Arc::new(broadcast::channel(32).0);
    SyncCoordinator::new(store.clone(), events.clone())
        .sync_account("gmail", &*gmail)
        .await?;
    let id = store.unified_messages(FolderRole::Inbox, 1, 0)?[0].id;
    let trash = store.folder_by_role("gmail", FolderRole::Trash)?.unwrap();
    let queue = QueueProcessor::new(store.clone(), gmail, events, "gmail".into())?;
    queue.enqueue_op(id, Operation::Trash { to_folder_id: None })?;
    queue.drain().await?;
    assert!(store.pending_ops("gmail")?.is_empty());
    assert!(
        mock.data
            .lock()
            .unwrap()
            .messages
            .values()
            .any(|labels| labels.contains("TRASH"))
    );
    queue.empty_folder(trash.id).await?;
    assert!(store.message(id)?.is_none());
    assert_eq!(mock.data.lock().unwrap().messages.len(), 1);
    Ok(())
}

#[tokio::test]
async fn restores_gmail_trash_to_inbox_without_removing_custom_labels() -> Result<()> {
    let mock = Mock::new(Data {
        messages: HashMap::from([(
            "restore-fixture".into(),
            Labels::from(["TRASH".into(), "Label_test".into(), "UNREAD".into()]),
        )]),
        ..Default::default()
    })
    .await?;
    let gmail = Arc::new(mock.gmail("fixture")?);
    let store = store()?;
    let custom = gmail
        .remote_labels()
        .await?
        .into_iter()
        .find(|folder| folder.remote_name == "Label_test")
        .unwrap();
    let custom_id = store.upsert_folder("gmail", &custom)?;
    let (events, _) = broadcast::channel(32);
    let events = Arc::new(events);
    SyncCoordinator::new(store.clone(), events.clone())
        .sync_account("gmail", &*gmail)
        .await?;
    let deleted = store.unified_messages(FolderRole::Trash, 10, 0)?[0].id;
    let inbox = store.folder_by_role("gmail", FolderRole::Inbox)?.unwrap();
    let queue = QueueProcessor::new(store.clone(), gmail, events, "gmail".into())?;
    mock.data.lock().unwrap().next_modify_error = Some(503);
    queue.enqueue_op(
        deleted,
        Operation::Move {
            to_folder_id: inbox.id,
        },
    )?;
    assert!(store.unified_messages(FolderRole::Trash, 10, 0)?.is_empty());
    assert_eq!(store.messages_in_folder(custom_id, 10, 0)?[0].id, deleted);
    queue.drain().await?;
    assert_eq!(store.pending_ops("gmail")?[0].retry_count, 1);
    queue.on_network_online()?;
    queue.drain().await?;

    assert!(store.pending_ops("gmail")?.is_empty());
    assert!(store.unified_messages(FolderRole::Trash, 10, 0)?.is_empty());
    assert_eq!(store.messages_in_folder(inbox.id, 10, 0)?[0].id, deleted);
    let state = mock.data.lock().unwrap();
    assert_eq!(
        state.messages["restore-fixture"],
        Labels::from(["INBOX".into(), "Label_test".into(), "UNREAD".into()])
    );
    assert_eq!(
        state.modify_requests,
        [json!({"addLabelIds":["INBOX"],"removeLabelIds":[]})]
    );
    Ok(())
}

#[tokio::test]
async fn gmail_replays_offline_snooze_and_wakes_by_swapping_labels_in_one_request() -> Result<()> {
    let mock = Mock::new(Data {
        messages: HashMap::from([(
            "snooze-fixture".into(),
            Labels::from(["INBOX".into(), "Label_test".into()]),
        )]),
        ..Default::default()
    })
    .await?;
    let gmail = Arc::new(mock.gmail("fixture")?);
    let store = store()?;
    let (events, _) = broadcast::channel(32);
    let events = Arc::new(events);
    SyncCoordinator::new(store.clone(), events.clone())
        .sync_account("gmail", &*gmail)
        .await?;
    let message = &store.unified_messages(FolderRole::Inbox, 10, 0)?[0];
    assert!(!message.is_focused);
    let id = message.id;
    let queue = QueueProcessor::new(store.clone(), gmail.clone(), events, "gmail".into())?;
    mock.data.lock().unwrap().offline = true;
    let future = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64 + 120;
    queue.snooze_message(id, future)?;
    assert!(store.unified_messages(FolderRole::Inbox, 10, 0)?.is_empty());
    assert_eq!(store.unified_counts(FolderRole::Snoozed)?.total, 1);
    queue.drain().await?;
    assert_eq!(store.pending_ops("gmail")?[0].retry_count, 1);
    mock.data.lock().unwrap().offline = false;
    queue.on_network_online()?;
    queue.drain().await?;
    assert!(store.pending_ops("gmail")?.is_empty());
    assert_eq!(
        gmail.ensure_snoozed_folder().await?.remote_name,
        "Label_snoozed"
    );
    assert!(
        store
            .unified_messages(FolderRole::Archive, 10, 0)?
            .is_empty()
    );
    assert_eq!(store.list_snoozed_messages(10, 0)?[0].id, id);
    assert!(
        gmail
            .list_message_ids(simplemail_core::provider::GMAIL_ARCHIVE, 1)
            .await?
            .is_empty()
    );
    queue.unsnooze_message(id, true)?;
    queue.drain().await?;
    assert!(store.pending_ops("gmail")?.is_empty());
    assert!(store.list_snoozed_messages(10, 0)?.is_empty());
    let returned = &store.unified_messages(FolderRole::Inbox, 10, 0)?[0];
    assert_eq!(returned.id, id);
    assert!(!returned.is_read);
    {
        let data = mock.data.lock().unwrap();
        assert_eq!(
            data.label_requests,
            [json!({
                "name":SNOOZED_FOLDER, "labelListVisibility":"labelShow", "messageListVisibility":"show"
            })]
        );
        assert_eq!(
            data.modify_requests,
            [
                json!({"addLabelIds":["Label_snoozed"],"removeLabelIds":["INBOX"]}),
                json!({"addLabelIds":["INBOX","UNREAD"],"removeLabelIds":["Label_snoozed"]})
            ]
        );
        assert_eq!(
            data.messages["snooze-fixture"],
            Labels::from(["INBOX".into(), "UNREAD".into(), "Label_test".into()])
        );
    }
    queue.snooze_message(id, future)?;
    queue.drain().await?;
    queue.enqueue_op(id, Operation::Archive { to_folder_id: None })?;
    queue.drain().await?;
    assert!(store.list_snoozed_messages(10, 0)?.is_empty());
    assert_eq!(
        store.unified_messages(FolderRole::Archive, 10, 0)?[0].id,
        id
    );
    let data = mock.data.lock().unwrap();
    assert_eq!(
        data.messages["snooze-fixture"],
        Labels::from(["UNREAD".into(), "Label_test".into()])
    );
    Ok(())
}

fn gmail_store(store: MailStore) -> Result<Arc<MailStore>> {
    store.insert_account(&Account {
        id: "gmail".into(),
        email: "fixture@example.test".into(),
        transport: "gmail_api".into(),
        provider_id: "gmail".into(),
        keychain_ref: "fixture:reference".into(),
        ..Default::default()
    })?;
    Ok(Arc::new(store))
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
    let updates: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|event| match event {
            MailEvent::MessagesUpdated { folder_ids, .. } => Some(folder_ids),
            _ => None,
        })
        .collect();
    assert_eq!(updates.len(), 6);
    assert_eq!(updates.last(), Some(&initial.folder_ids));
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
        assert_eq!(data.batch_sizes[..20], [10; 20]);
        assert_eq!(data.batch_sizes[20..], [1]);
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
    mock.data.lock().unwrap().next_modify_error = Some(404);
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
async fn transient_bootstrap_stops_before_next_chunk_and_keeps_progress() -> Result<()> {
    let mut data = seeded(80);
    data.phase = 2;
    data.transient_metadata = true;
    let mock = Mock::new(data).await?;
    let gmail = mock.gmail("fixture")?;
    let store = gmail_store(MailStore::open_in_memory()?)?;
    let (events, mut rx) = broadcast::channel(128);
    let sync = SyncCoordinator::new(store.clone(), Arc::new(events))
        .with_gmail_retry(Duration::from_millis(1), Duration::from_millis(2));
    assert!(matches!(
        sync.sync_account("gmail", &gmail).await,
        Err(ProviderError::Transient(_))
    ));
    let inbox = store.folder_by_role("gmail", FolderRole::Inbox)?.unwrap();
    assert_eq!(inbox.total_count, 19);
    assert!(store.account("gmail")?.unwrap().gmail_history_id.is_none());
    let updates: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|event| match event {
            MailEvent::MessagesUpdated { folder_ids, .. } => Some(folder_ids),
            _ => None,
        })
        .collect();
    assert_eq!(updates.len(), 2);
    assert!(updates.iter().all(|folders| folders.contains(&inbox.id)));
    {
        let mut data = mock.data.lock().unwrap();
        assert_eq!(data.batch_sizes, [10, 10, 1, 1]);
        assert!(!data.checks.contains_key("m59"));
        data.transient_metadata = false;
    }
    sync.sync_account("gmail", &gmail).await?;
    assert_eq!(store.folder(inbox.id)?.unwrap().total_count, 80);
    let data = mock.data.lock().unwrap();
    assert_eq!(data.checks["m79"], 1);
    assert_eq!(data.checks["m64"], 1);
    assert_eq!(data.checks["m65"], 4);
    assert_eq!(data.profiles, 1);
    Ok(())
}

#[tokio::test]
async fn gmail_metadata_reports_expired_auth_over_rate_limiting() -> Result<()> {
    let mut data = seeded(80);
    data.phase = 2;
    data.throttled_metadata = true;
    data.expired_metadata_auth = true;
    let mock = Mock::new(data).await?;
    let gmail = mock.gmail("fixture")?;
    let store = gmail_store(MailStore::open_in_memory()?)?;
    let (events, _) = broadcast::channel(128);
    let sync = SyncCoordinator::new(store.clone(), Arc::new(events));
    assert!(matches!(
        sync.sync_account("gmail", &gmail).await,
        Err(ProviderError::AuthExpired(_))
    ));
    assert_eq!(
        store
            .folder_by_role("gmail", FolderRole::Inbox)?
            .unwrap()
            .total_count,
        8
    );
    Ok(())
}

#[tokio::test]
async fn rate_limited_gmail_resumes_without_refetching_completed_messages() -> Result<()> {
    let mut data = seeded(80);
    data.phase = 3;
    data.throttled_metadata = true;
    data.messages.insert("sent1".into(), ["SENT".into()].into());
    let mock = Mock::new(data).await?;
    let gmail = mock.gmail("fixture")?;
    assert!(matches!(
        gmail.profile().await,
        Err(ProviderError::RateLimited(_))
    ));
    mock.data.lock().unwrap().phase = 2;
    let path = std::env::temp_dir().join(format!(
        "simplemail-gmail-bootstrap-{}-{}",
        std::process::id(),
        mock.origin.rsplit_once(':').unwrap().1
    ));
    std::fs::create_dir(&path)?;
    let database = path.join("mail.sqlite");
    let store = gmail_store(MailStore::open(&database)?)?;
    let (events, mut rx) = broadcast::channel(128);
    let events = Arc::new(events);
    let sync = SyncCoordinator::new(store.clone(), events.clone())
        .with_gmail_retry(Duration::from_millis(5), Duration::from_millis(20));
    assert_eq!(
        sync.sync_account("gmail", &gmail).await,
        Err(ProviderError::RateLimited(Duration::from_secs(87)))
    );
    let inbox = store.folder_by_role("gmail", FolderRole::Inbox)?.unwrap();
    let sent = store.folder_by_role("gmail", FolderRole::Sent)?.unwrap();
    assert_eq!(inbox.total_count, 9);
    assert_eq!(sent.total_count, 0);
    assert!(matches!(
        sync.sync_folder("gmail", inbox.id, &gmail).await,
        Err(ProviderError::RateLimited(delay)) if delay > Duration::from_secs(80)
    ));
    {
        let data = mock.data.lock().unwrap();
        assert!(data.first_batch_ids.contains("m79"));
        assert!(!data.first_batch_ids.contains("m0"));
        assert_eq!(data.batch_sizes, [10]);
        assert_eq!(data.checks["m75"], 1);
        assert_eq!(data.profiles, 2);
    }
    assert_eq!(store.account("gmail")?.unwrap().gmail_history_id, None);
    assert_eq!(store.account("gmail")?.unwrap().initial_sync_done_at, None);
    assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(
        |event| matches!(event, MailEvent::MessagesUpdated { folder_ids, .. } if folder_ids.contains(&inbox.id))
    ));
    {
        let mut data = mock.data.lock().unwrap();
        data.throttled_metadata = false;
        data.phase = 1;
    }
    drop(sync);
    drop(store);
    let store = Arc::new(MailStore::open(&database)?);
    let sync = SyncCoordinator::new(store.clone(), events)
        .with_gmail_retry(Duration::from_millis(5), Duration::from_millis(20));
    assert!(
        sync.sync_account("gmail", &gmail)
            .await?
            .new_message_ids
            .is_empty()
    );
    assert_eq!(store.folder(inbox.id)?.unwrap().total_count, 80);
    assert_eq!(store.folder(sent.id)?.unwrap().total_count, 1);
    {
        let data = mock.data.lock().unwrap();
        assert_eq!(data.profiles, 2);
        assert_eq!(data.checks["m79"], 1);
        assert_eq!(data.checks["m75"], 2);
    }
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
    assert!(store.setting::<Value>("gmail_bootstrap:gmail")?.is_none());
    drop(sync);
    drop(store);
    std::fs::remove_file(database)?;
    std::fs::remove_dir(path)?;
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

#[tokio::test]
async fn gmail_legacy_draft_is_matched_using_the_stored_resource_id() -> Result<()> {
    use simplemail_core::{
        drafts::DraftSyncer,
        provider::{GmailMessage, MessageMetadata, RemoteFolder},
        store::Draft,
    };

    let mock = Mock::new(Data::default()).await?;
    let gmail = Arc::new(mock.gmail("fixture")?);
    let store = store()?;
    let folder = store.upsert_folder(
        "gmail",
        &RemoteFolder {
            remote_name: "DRAFT".into(),
            role: Some(FolderRole::Drafts),
            ..Default::default()
        },
    )?;
    let draft_id = store.save_draft(&Draft {
        account_id: "gmail".into(),
        remote_ref: Some("legacy".into()),
        remote_synced_at: Some(100),
        ..Default::default()
    })?;
    let legacy = store.draft(draft_id)?.unwrap();
    let gmail_draft = |id: &str| GmailMessage {
        id: id.into(),
        labels: vec!["DRAFT".into()],
        metadata: MessageMetadata::default(),
    };
    let independent = store.upsert_gmail_message("gmail", &gmail_draft("independent-message"))?;
    let duplicate = store.upsert_gmail_message("gmail", &gmail_draft("legacy-message"))?;
    assert_eq!(
        store
            .list_messages_page(Some(folder), None, 0, None, 10)?
            .items
            .len(),
        2
    );

    let (events, mut received) = broadcast::channel(32);
    let syncer = DraftSyncer::new((*store).clone(), "gmail".into(), gmail, Arc::new(events))
        .with_min_upload_interval(Duration::from_millis(1));
    syncer.resume_pending()?;
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), received.recv()).await??,
        MailEvent::DraftsUpdated { .. }
    ));
    syncer.stop().await;

    let page = store.list_messages_page(Some(folder), None, 0, None, 10)?;
    assert_eq!(
        page.items.iter().map(|row| row.id).collect::<Vec<_>>(),
        [independent]
    );
    assert!(store.message(duplicate)?.is_some());
    assert_eq!(store.draft(draft_id)?.unwrap(), legacy);
    assert!(mock.data.lock().unwrap().draft_requests.is_empty());
    Ok(())
}

#[tokio::test]
async fn gmail_updates_and_recovers_drafts_and_sends_with_bcc() -> Result<()> {
    use simplemail_core::{
        cache::LocalCache,
        drafts::{ComposeAttachment, ComposePayload, DraftSyncer, save_local_draft},
        outbox::OutboxRunner,
        provider::{GmailMessage, MailAddress, MessageMetadata, RemoteFolder},
    };

    let mock = Mock::new(Data::default()).await?;
    let gmail = Arc::new(mock.gmail("fixture")?);
    let store = store()?;
    let drafts_folder = store.upsert_folder(
        "gmail",
        &RemoteFolder {
            remote_name: "DRAFT".into(),
            role: Some(FolderRole::Drafts),
            ..Default::default()
        },
    )?;
    let (events, _) = broadcast::channel(32);
    let events = Arc::new(events);
    let syncer = DraftSyncer::new(
        (*store).clone(),
        "gmail".into(),
        gmail.clone(),
        events.clone(),
    );
    let mut payload = ComposePayload {
        from_email: "fixture@example.test".into(),
        bcc: vec![MailAddress {
            email: "hidden@example.test".into(),
            name: String::new(),
        }],
        ..Default::default()
    };
    let path = std::env::temp_dir().join(format!(
        "simplemail-gmail-outbox-{}-{}",
        std::process::id(),
        mock.origin.rsplit_once(':').unwrap().1
    ));
    let cache = LocalCache::new(&path).await?;
    let attachment = path.join("fixture.bin");
    std::fs::File::create(&attachment)?.set_len(20 * 1024 * 1024)?;
    payload.attachments.push(ComposeAttachment {
        path: attachment,
        filename: "fixture.bin".into(),
        mime_type: "application/octet-stream".into(),
    });
    let mut id = None;
    for (revision, expected, message_id) in [
        ("First", "first", "first-message"),
        ("Revised", "first", "updated-message"),
        ("Recreated", "replacement", "replacement-message"),
    ] {
        payload.subject = revision.into();
        let draft = save_local_draft(&store, id, "gmail", &payload)?;
        id = Some(draft.id);
        syncer.flush_on_close(draft.id).await?;
        assert_eq!(
            store.draft(draft.id)?.unwrap().remote_ref.as_deref(),
            Some(expected)
        );
        let summary = store.upsert_gmail_message(
            "gmail",
            &GmailMessage {
                id: message_id.into(),
                labels: vec!["DRAFT".into()],
                metadata: MessageMetadata {
                    subject: revision.into(),
                    ..Default::default()
                },
            },
        )?;
        assert!(store.message(summary)?.is_some());
        assert!(
            !store
                .list_messages_page(Some(drafts_folder), None, 0, None, 10)?
                .items
                .iter()
                .any(|row| row.id == summary)
        );
    }
    syncer.discard_draft(id.unwrap()).await?;
    gmail.delete_remote_draft("missing").await?;
    {
        let data = mock.data.lock().unwrap();
        let requests: Vec<_> = data
            .draft_requests
            .iter()
            .map(|(method, path, _)| (method.as_str(), path.as_str()))
            .collect();
        assert_eq!(
            requests,
            [
                ("POST", "drafts"),
                ("PUT", "drafts/first"),
                ("PUT", "drafts/first"),
                ("POST", "drafts"),
                ("DELETE", "drafts/replacement"),
                ("DELETE", "drafts/missing"),
            ]
        );
        for (index, subject) in [
            (0, "First"),
            (1, "Revised"),
            (2, "Recreated"),
            (3, "Recreated"),
        ] {
            let raw = data.draft_requests[index].2.as_deref().unwrap();
            assert!(raw.contains(&format!("Subject: {subject}")));
            assert!((27 * 1024 * 1024..35 * 1000 * 1000).contains(&raw.len()));
        }
    }
    let runner = OutboxRunner::new(
        (*store).clone(),
        cache,
        "gmail".into(),
        gmail.clone(),
        events,
    );
    let item = runner.enqueue_send(None, payload, 0).await?;
    runner.tick().await?;
    std::fs::remove_dir_all(path)?;
    assert_eq!(store.outbox_item(item.id)?.unwrap().state, "sent");
    assert_eq!(store.account("gmail")?.unwrap().sent_autosave, Some(true));
    assert!(gmail.find_sent_by_message_id(&item.rfc_message_id).await?);
    assert!(
        !gmail
            .find_sent_by_message_id("<other@example.test>")
            .await?
    );
    let data = mock.data.lock().unwrap();
    let raw = data.sent_raw.as_ref().unwrap();
    assert!(raw.contains("Bcc: hidden@example.test"));
    assert!((27 * 1024 * 1024..35 * 1000 * 1000).contains(&raw.len()));
    Ok(())
}

#[tokio::test]
async fn gmail_poll_notifies_new_unread_mail_after_silent_200_message_import() -> Result<()> {
    use simplemail_notify::{
        NotificationDispatcher, NotificationSettings, SystemNotification, SystemNotificationSink,
    };
    use tokio::{
        sync::mpsc,
        time::{Instant, timeout},
    };

    struct System(mpsc::UnboundedSender<SystemNotification>);
    impl SystemNotificationSink for System {
        fn notify(&self, notification: SystemNotification) -> std::result::Result<(), String> {
            self.0
                .send(notification)
                .map_err(|_| "test sink closed".into())
        }
    }
    let mut data = seeded(201);
    data.messages.remove("m7");
    let mock = Mock::new(data).await?;
    let gmail = mock.gmail("fixture")?;
    let store = store()?;
    let (events, mut statuses) = broadcast::channel(128);
    let (system, mut delivered) = mpsc::unbounded_channel();
    let dispatcher = NotificationDispatcher::new(Arc::new(System(system)));
    let config = NotificationSettings {
        system_enabled: true,
        ..Default::default()
    };
    let listener = tokio::spawn({
        let (store, rx) = ((*store).clone(), events.subscribe());
        async move {
            dispatcher
                .run_notification_listener(store, rx, config, || 600)
                .await
        }
    });
    let sync = Arc::new(
        SyncCoordinator::new(store.clone(), Arc::new(events))
            .with_gmail_retry(Duration::from_millis(2), Duration::from_millis(10)),
    );
    let interval = Duration::from_millis(200);
    let poll = tokio::spawn({
        let sync = sync.clone();
        async move {
            sync.run_gmail(
                "gmail",
                &gmail,
                PollConfig {
                    interval,
                    ..Default::default()
                },
            )
            .await
        }
    });
    timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                statuses.recv().await.unwrap(),
                MailEvent::SyncStatusChanged {
                    status: SyncStatus::Idle,
                    ..
                }
            ) {
                break;
            }
        }
    })
    .await?;
    let inbox = store.folder_by_role("gmail", FolderRole::Inbox)?.unwrap();
    assert_eq!(inbox.total_count, 200);
    assert!(delivered.try_recv().is_err());
    {
        let mut data = mock.data.lock().unwrap();
        data.phase = 1;
        data.messages.get_mut("m2").unwrap().remove("INBOX");
        data.messages
            .insert("new".into(), ["INBOX".into(), "UNREAD".into()].into());
    }
    let arrived = Instant::now();
    let notification = timeout(interval + Duration::from_secs(1), delivered.recv())
        .await?
        .unwrap();
    assert_eq!(notification.body, "Subject new");
    assert!(arrived.elapsed() < interval + Duration::from_secs(1));
    assert_eq!(notification.title, "Fixture");
    assert_eq!(notification.group, "fixture@example.test");
    assert!(
        store
            .message(notification.message_id)?
            .unwrap()
            .notified_at
            .is_some()
    );
    assert!(delivered.try_recv().is_err());
    sync.cancel("gmail");
    poll.await??;
    listener.abort();
    Ok(())
}
