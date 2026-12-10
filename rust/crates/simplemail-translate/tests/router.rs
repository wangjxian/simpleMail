use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use lol_html::{RewriteStrSettings, element, rewrite_str};
use serde_json::{Value, json};
use simplemail_core::{
    cache::{CURRENT_PAPER_VERSION, CachedBody},
    provider::{GmailMessage, MessageMetadata},
    store::{Account, MailStore, StoreResult},
};
use simplemail_mime::parse_and_sanitize;
use simplemail_proto::transport::Proxy;
use simplemail_translate::*;

#[path = "../../../test_support/http.rs"]
mod http;
use http::MockHttp;

const SUBJECT: &str = "A note about our upcoming conference";
const HTML: &str = "<p>Our conference begins next week and we are looking forward to seeing you at the event. <a href=\"https://original.test/register\">Register here</a>.</p><p>Please let us know if you have any questions about the schedule or your travel plans.</p>";
const SHORT_ENGLISH: &str = "This is a sample email for testing.";

fn fixture() -> StoreResult<(MailStore, i64, CachedBody)> {
    let fixture = message_fixture(SUBJECT, HTML)?;
    assert_eq!(fixture.2.blocks.len(), 2);
    Ok(fixture)
}

fn message_fixture(subject: &str, html: &str) -> StoreResult<(MailStore, i64, CachedBody)> {
    let store = MailStore::open_in_memory()?;
    store.insert_account(&Account {
        id: "test".into(),
        email: "mail@example.test".into(),
        transport: "gmail".into(),
        keychain_ref: "test-keychain".into(),
        ..Default::default()
    })?;
    let id = store.upsert_gmail_message(
        "test",
        &GmailMessage {
            id: "msg1".into(),
            labels: Vec::new(),
            metadata: MessageMetadata {
                thread_key: "thread".into(),
                subject: subject.into(),
                ..Default::default()
            },
        },
    )?;
    let parsed = parse_and_sanitize(
        format!("Subject: {subject}\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{html}")
            .as_bytes(),
    );
    let body = CachedBody {
        prefers_light_paper: Some(parsed.prefers_light_paper),
        paper_version: CURRENT_PAPER_VERSION,
        subject: parsed.subject,
        from_name: parsed.from_name,
        from_addr: parsed.from_addr,
        reply_headers: Some(parsed.reply_headers),
        html: parsed.html,
        plain_text: parsed.plain_text,
        snippet: parsed.snippet,
        blocks: parsed.blocks,
        privacy: parsed.privacy,
        content_hash: parsed.content_hash,
    };
    Ok((store, id, body))
}

struct Apple {
    calls: AtomicUsize,
    unavailable: bool,
}

#[tokio::test]
async fn chinese_script_detection_and_deepl_target_aliases() -> StoreResult<()> {
    let mock = MockHttp::start(|request| {
        let body: Value = serde_json::from_str(&request.body).unwrap();
        (200, json!({"translations":[{"text":body["target_lang"]}]}))
    })
    .await?;
    let config = DeepLConfig {
        api_key: "test".into(),
        api_base_url: mock.origin.clone(),
        proxy: Proxy::Direct,
    };
    for text in [
        "你好，明天見面吧",
        "您好，附件為本月帳單",
        "週末愉快，下次再聊",
    ] {
        assert_eq!(detect_language(text, ""), Some("zh-Hant"));
    }
    for text in [
        "你好，明天見面吧",
        "您好，附件為本月帳單",
        "週末愉快，下次再聊",
        "你好，明天再聊",
    ] {
        let request = TranslationRequest {
            engine: TranslationEngine::DeepL(&config),
            target_lang: "zh-Hans",
            translate_subject: false,
        };
        assert_eq!(
            TranslationRouter::test_translation(&request, text).await?,
            "ZH-HANS"
        );
    }
    for (target, expected) in [
        ("zh-CN", "ZH-HANS"),
        ("zh-Hant", "ZH-HANT"),
        ("zh-TW", "ZH-HANT"),
        ("en", "EN-US"),
        ("pt", "PT-BR"),
    ] {
        let request = TranslationRequest {
            engine: TranslationEngine::DeepL(&config),
            target_lang: target,
            translate_subject: false,
        };
        assert_eq!(
            TranslationRouter::test_translation(
                &request,
                "Bonjour, nous vous remercions de votre réponse."
            )
            .await?,
            expected
        );
    }
    assert_eq!(
        simplemail_mime::plain_subject("Re: <urgent> a < b && c > d"),
        "Re: <urgent> a < b && c > d"
    );
    assert_eq!(
        simplemail_mime::plain_subject("<b>Re:</b> a &lt; b &amp;&amp; c &gt; d"),
        "Re: a < b && c > d"
    );
    Ok(())
}

#[tokio::test]
async fn llm_falls_back_per_block_and_rejects_total_or_http_failure() -> StoreResult<()> {
    let scenario = Arc::new(AtomicUsize::new(0));
    let server_scenario = scenario.clone();
    let mock = MockHttp::start(move |request| {
        let body: Value = serde_json::from_str(&request.body).unwrap();
        let input: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        let id = input["id"].as_str().unwrap();
        let content = match (server_scenario.load(Ordering::SeqCst), id) {
            (0, "1") => "{invalid json".into(),
            (1, "0" | "1") => json!({"id":"wrong-id", "text":"wrong block"}).to_string(),
            (2, "1") => return (503, json!({})),
            _ => json!({"id":id, "text":"Translated block"}).to_string(),
        };
        (200, json!({"choices":[{"message":{"content":content}}]}))
    })
    .await?;
    let config = LlmConfig {
        base_url: mock.origin.clone(),
        api_key: None,
        model: "test".into(),
        custom_prompt: None,
        prompt_version: "1".into(),
        proxy: Proxy::Direct,
    };
    let (store, id, body) = fixture()?;
    let request = TranslationRequest {
        engine: TranslationEngine::Llm(&config),
        target_lang: "fr",
        translate_subject: true,
    };
    let run = || TranslationRouter::translate_message(&store, id, &body, SUBJECT, &request);
    let TranslationResult::Translated {
        blocks,
        from_cache: false,
        ..
    } = run().await?
    else {
        panic!("expected partial translation");
    };
    assert!(blocks[&0].contains("Translated block"));
    assert!(blocks[&1].contains("Please let us know"));
    scenario.store(1, Ordering::SeqCst);
    assert_eq!(run().await, Err(TranslateError::InvalidResponse));
    scenario.store(2, Ordering::SeqCst);
    assert_eq!(run().await, Err(TranslateError::Http(503)));
    Ok(())
}

impl AppleLocalTranslator for Apple {
    fn detect_source_language(&self, text: &str) -> Option<String> {
        text.trim().starts_with(SHORT_ENGLISH).then(|| "en".into())
    }

    fn translate_texts<'a>(
        &'a self,
        source_lang: &'a str,
        target_lang: &'a str,
        texts: Vec<String>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<String>, TranslateError>> + Send + 'a>,
    > {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!((source_lang, target_lang), ("en", "fr"));
            assert!(texts.iter().all(|text| !text.contains("<t")));
            if self.unavailable {
                return Err(TranslateError::LanguagePackMissing {
                    source_lang: source_lang.into(),
                    target_lang: target_lang.into(),
                });
            }
            Ok(texts.into_iter().map(|text| format!("FR {text}")).collect())
        })
    }
}

#[tokio::test]
async fn links_and_addresses_do_not_mask_the_language_of_a_message() -> StoreResult<()> {
    let subject = "安全提醒";
    let chinese = "请检查您的账号活动记录，并确认是否授权应用访问您的账号数据。";
    let (store, id, mut body) = message_fixture(subject, &format!("<p>{chinese}</p>"))?;
    let link = format!(
        "https://example.test/check?token={}",
        "abcXYZ012".repeat(500)
    );
    body.plain_text = format!("<{link}>{chinese}\nnotice@example.test");

    let apple = Apple {
        calls: AtomicUsize::new(0),
        unavailable: false,
    };
    let request = TranslationRequest {
        engine: TranslationEngine::Apple(&apple),
        target_lang: "zh-Hans",
        translate_subject: true,
    };
    assert_eq!(
        TranslationRouter::translate_message(&store, id, &body, subject, &request).await?,
        TranslationResult::AlreadyTargetLanguage {
            detected_lang: "zh-Hans".into()
        }
    );
    assert_eq!(
        detect_language(&format!("<{link}> notice@example.test"), ""),
        None
    );
    assert_eq!(apple.calls.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn apple_detects_short_english_in_sample_and_message() -> StoreResult<()> {
    let (store, id, body) = message_fixture("12345", &format!("<p>{SHORT_ENGLISH}</p>"))?;
    assert_eq!(detect_language(&body.plain_text, &body.subject), None);
    let apple = Apple {
        calls: AtomicUsize::new(0),
        unavailable: false,
    };
    let mut request = TranslationRequest {
        engine: TranslationEngine::Apple(&apple),
        target_lang: "fr",
        translate_subject: false,
    };
    assert_eq!(
        TranslationRouter::test_translation(&request, SHORT_ENGLISH).await?,
        format!("FR {SHORT_ENGLISH}")
    );
    assert!(matches!(
        TranslationRouter::translate_message(&store, id, &body, &body.subject, &request).await?,
        TranslationResult::Translated { blocks, .. } if blocks[&0].contains(&format!("FR {SHORT_ENGLISH}"))
    ));
    assert_eq!(
        TranslationRouter::test_translation(&request, "12345").await,
        Err(TranslateError::UnknownSourceLanguage)
    );
    request.target_lang = "en-US";
    assert_eq!(
        TranslationRouter::translate_message(&store, id, &body, &body.subject, &request).await?,
        TranslationResult::AlreadyTargetLanguage {
            detected_lang: "en".into()
        }
    );
    assert_eq!(apple.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn apple_ordered_pure_text_skip_offline_cache_and_language_pack_error() -> StoreResult<()> {
    let (store, id, body) = fixture()?;
    let online = Apple {
        calls: AtomicUsize::new(0),
        unavailable: false,
    };
    let offline = Apple {
        calls: AtomicUsize::new(0),
        unavailable: true,
    };
    let run = async |engine: &dyn AppleLocalTranslator, target_lang, translate_subject| {
        TranslationRouter::translate_message(
            &store,
            id,
            &body,
            SUBJECT,
            &TranslationRequest {
                engine: TranslationEngine::Apple(engine),
                target_lang,
                translate_subject,
            },
        )
        .await
    };
    let TranslationResult::Translated {
        blocks,
        subject,
        from_cache: false,
        ..
    } = run(&online, "fr", true).await?
    else {
        panic!()
    };
    assert!(blocks[&0].contains(r#"href="https://original.test/register""#));
    assert!(blocks[&0].contains("FR Register here"));
    assert_eq!(
        subject.as_deref(),
        Some("FR A note about our upcoming conference")
    );
    assert!(
        store
            .translation(id, &body.content_hash, "fr", "apple:v1:s1")?
            .is_some()
    );
    assert_eq!(
        run(&offline, "fr", true).await?,
        TranslationResult::Translated {
            blocks,
            subject,
            from_cache: true,
            engine_label: "Apple Local Translation",
        }
    );
    assert!(
        matches!(run(&offline, "en-US", true).await?, TranslationResult::AlreadyTargetLanguage { detected_lang } if detected_lang == "en")
    );
    assert_eq!(online.calls.load(Ordering::SeqCst), 1);
    assert_eq!(offline.calls.load(Ordering::SeqCst), 0);
    let mut cached = store
        .translation(id, &body.content_hash, "fr", "apple:v1:s1")?
        .unwrap();
    let mut cached_payload: Value = serde_json::from_str(&cached.payload_json)?;
    cached_payload["blocks"]["0"] = json!(
        r#"<p onclick="bad()">Cached text<script>bad()</script><a href="javascript:bad()">link</a></p>"#
    );
    cached.payload_json = cached_payload.to_string();
    store.upsert_translation(&cached)?;
    let TranslationResult::Translated {
        blocks,
        from_cache: true,
        ..
    } = run(&offline, "fr", true).await?
    else {
        panic!("expected cached translation");
    };
    assert!(blocks[&0].contains("Cached text"));
    assert!(!blocks[&0].contains("bad()") && !blocks[&0].contains("javascript:"));
    assert!(matches!(run(&offline, "fr", false).await,
        Err(TranslateError::LanguagePackMissing { source_lang, target_lang }) if source_lang == "en" && target_lang == "fr"));
    TranslationRouter::clear_cache(&store)?;
    assert!(
        store
            .translation(id, &body.content_hash, "fr", "apple:v1:s1")?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn deepl_sends_xml_and_rehydrates_each_block() -> StoreResult<()> {
    let mock = MockHttp::start(|request| {
        assert!(request.line.starts_with("POST /v2/translate "));
        assert_eq!(request.headers.get("authorization").unwrap(), "DeepL-Auth-Key mock-key");
        let body: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body["tag_handling"], "xml");
        assert_eq!(body["source_lang"], "EN");
        assert_eq!(body["target_lang"], "FR");
        let inputs = body["text"].as_array().unwrap();
        assert!(inputs[0].as_str().unwrap().contains("<t0>Register here</t0>"));
        (200, json!({ "translations": inputs.iter().map(|text| json!({"text":format!("FR {}", text.as_str().unwrap())})).collect::<Vec<_>>() }))
    }).await?;
    let (store, id, body) = fixture()?;
    let config = DeepLConfig {
        api_key: "mock-key".into(),
        api_base_url: format!("{}/v2/", mock.origin),
        proxy: Proxy::Direct,
    };
    let result = TranslationRouter::translate_message(
        &store,
        id,
        &body,
        SUBJECT,
        &TranslationRequest {
            engine: TranslationEngine::DeepL(&config),
            target_lang: "fr",
            translate_subject: false,
        },
    )
    .await?;
    let TranslationResult::Translated {
        blocks,
        subject: None,
        from_cache: false,
        ..
    } = result
    else {
        panic!()
    };
    assert!(blocks[&0].contains("https://original.test/register"));
    assert!(blocks[&1].contains("FR Please"));
    Ok(())
}

#[tokio::test]
async fn llm_prompt_injection_cannot_create_html_attributes_or_urls() -> StoreResult<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let mock = MockHttp::start(move |request| {
        count.fetch_add(1, Ordering::SeqCst);
        assert!(request.line.starts_with("POST /v1/chat/completions "));
        assert!(!request.headers.contains_key("authorization"));
        let body: Value = serde_json::from_str(&request.body).unwrap();
        assert!(body["messages"][0]["content"].as_str().unwrap().contains("untrusted data"));
        let data: Value = serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        let id = data["id"].as_str().unwrap();
        let text = match id {
            "subject" => "<b>Safe subject</b>\r\n<script>bad()</script><iframe src='https://evil.test'>",
            "0" => r#"<t0>Original allowed</t0><a href="https://phish.evil">Click</a><img src="https://evil.track/px.gif" width="1" height="1"><script>alert(1)</script><iframe src="https://evil.test" onload="alert(1)">"#,
            _ => r#"<t0 href="https://evil.test" onclick="go()">Click</t0></t1><t0><img src="https://evil.track/px.gif">"#,
        };
        let reply = json!({ "id": id, "text": text, "model_note": "Extra metadata" });
        (200, json!({ "choices":[{"message":{"content":format!("```json\n{reply}\n```")}}] }))
    }).await?;
    let (store, id, body) = fixture()?;
    let mut config = LlmConfig {
        base_url: format!("{}/v1", mock.origin),
        api_key: None,
        model: "model-one".into(),
        custom_prompt: None,
        prompt_version: "1".into(),
        proxy: Proxy::Direct,
    };
    async fn run(
        store: &MailStore,
        id: i64,
        body: &CachedBody,
        config: &LlmConfig,
        subject: bool,
    ) -> Result<TranslationResult, TranslateError> {
        TranslationRouter::translate_message(
            store,
            id,
            body,
            SUBJECT,
            &TranslationRequest {
                engine: TranslationEngine::Llm(config),
                target_lang: "fr",
                translate_subject: subject,
            },
        )
        .await
    }
    let TranslationResult::Translated {
        blocks,
        subject: Some(subject),
        from_cache: false,
        ..
    } = run(&store, id, &body, &config, true).await?
    else {
        panic!()
    };
    for (id, html) in &blocks {
        let mut links = Vec::new();
        rewrite_str(
            html,
            RewriteStrSettings {
                element_content_handlers: vec![
                    element!("a", |element| {
                        links.push(element.get_attribute("href").unwrap());
                        Ok(())
                    }),
                    element!("*", |element| {
                        assert!(!matches!(
                            element.tag_name().as_str(),
                            "img" | "script" | "iframe" | "t0" | "t1"
                        ));
                        assert!(
                            element
                                .attributes()
                                .iter()
                                .all(|attribute| !attribute.name().starts_with("on"))
                        );
                        Ok(())
                    }),
                ],
                ..Default::default()
            },
        )
        .unwrap();
        if *id == 0 {
            assert_eq!(links, ["https://original.test/register"]);
        } else {
            assert!(links.is_empty());
        }
    }
    assert!(subject.contains("Safe subject") && !subject.contains(['<', '>', '\n', '\r']));
    assert!(matches!(
        run(&store, id, &body, &config, true).await?,
        TranslationResult::Translated {
            from_cache: true,
            ..
        }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    config.model = "model-two".into();
    assert!(matches!(
        run(&store, id, &body, &config, true).await?,
        TranslationResult::Translated {
            from_cache: false,
            ..
        }
    ));
    config.prompt_version = "2".into();
    assert!(matches!(
        run(&store, id, &body, &config, true).await?,
        TranslationResult::Translated {
            from_cache: false,
            ..
        }
    ));
    config.custom_prompt = Some("Use a formal register".into());
    assert!(matches!(
        run(&store, id, &body, &config, true).await?,
        TranslationResult::Translated {
            from_cache: false,
            ..
        }
    ));
    assert!(matches!(
        run(&store, id, &body, &config, false).await?,
        TranslationResult::Translated {
            from_cache: false,
            subject: None,
            ..
        }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 14);
    drop(mock);
    assert_eq!(
        run(&store, id, &body, &config, true).await?,
        TranslationResult::Translated {
            blocks,
            subject: Some(subject),
            engine_label: "OpenAI-compatible",
            from_cache: true,
        }
    );
    Ok(())
}
