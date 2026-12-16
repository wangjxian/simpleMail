use base64::{Engine, engine::general_purpose::STANDARD};
use encoding_rs::{BIG5, Encoding, GB18030, GBK};
use sha2::{Digest, Sha256};
use simplemail_mime::{
    BlockSegment, attachment_bytes, cid_key, csp_header, parse_and_sanitize,
    rehydrate_plain_segments, rehydrate_tagged_translation, sanitize_filename,
    sanitized_prefers_light_paper,
};

fn encoded(encoding: &'static Encoding, value: &str) -> Vec<u8> {
    let (bytes, _, errors) = encoding.encode(value);
    assert!(!errors);
    bytes.into_owned()
}

fn html_message(html: &str) -> Vec<u8> {
    format!("Subject: Safe\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{html}").into_bytes()
}

#[test]
fn paper_preference_uses_raw_markup_and_dark_mode_opt_in() {
    let newsletter = r##"<meta name=color-scheme content="light dark"><style>@media (prefers-color-scheme: dark){.t{color:#eee!important}}</style><table bgcolor=#fff><tr><td><p class=t style="color:#222222">Hello</p></td></tr></table>"##;
    let parsed = parse_and_sanitize(&html_message(newsletter));
    assert!(parsed.prefers_light_paper);
    assert!(sanitized_prefers_light_paper(&parsed.html));
    assert!(parsed.html.contains("#222222"));
    assert!(!parsed.html.contains("color-scheme"));
    assert!(!parsed.html.contains("#eee"));

    for (raw, expected) in [
        ("<p>Hello</p>", false),
        ("<body bgcolor='#fff'>Hello</body>", true),
        (
            "<table background='https://example.test/bg.png'>Hello</table>",
            true,
        ),
        ("<style>p { color: #123; }</style><p>Hello</p>", true),
        ("<p style='COLOR: #123'>color-scheme: dark</p>", true),
        (
            "<p style='border-color: red'>&lt;style&gt; or bgcolor</p>",
            false,
        ),
        ("<style>p { border-color: red; }</style><p>Hello</p>", false),
        (
            "<meta name='color-scheme' content='light dark'><body bgcolor='#fff'>Hello</body>",
            false,
        ),
        (
            "<meta name='color-scheme' content='light'><body bgcolor='#fff'>Hello</body>",
            true,
        ),
        (
            "<style>:root { color-scheme: dark; }</style><p>Hello</p>",
            false,
        ),
        (
            "<style>@media screen and (prefers-color-scheme: DARK) { p { color: #fff; } }</style>",
            false,
        ),
        (
            "<p style='background-color: #fff; color-scheme: light dark'>Hello</p>",
            true,
        ),
        (
            "<meta name=color-scheme content='light dark'><p style='border-color:red'>Hello</p>",
            false,
        ),
    ] {
        let parsed = parse_and_sanitize(&html_message(raw));
        assert_eq!(parsed.prefers_light_paper, expected, "{raw}");
        assert!(!parsed.html.contains("<style"));
        assert!(!parsed.html.contains("bgcolor="));
    }
}

#[test]
fn paper_preference_uses_the_contrast_of_surviving_colors() {
    for (raw, expected, cached_expected) in [
        (
            r##"<table bgcolor="#111111"><tr><td style="color:#ffffff">White</td></tr></table>"##,
            false,
            false,
        ),
        (
            r##"<div style="background:#111111;color:#f5f5f5">White</div>"##,
            false,
            false,
        ),
        (
            r##"<div style="background-color:#111111;color:#ffffff">White</div>"##,
            false,
            false,
        ),
        (
            r##"<div style="background-color:#111111;color:#fff">White <span style="color:inherit">inherited</span></div>"##,
            false,
            false,
        ),
        (
            "<table bgcolor=111111><tr><td>Dark</td></tr></table>",
            false,
            false,
        ),
        (
            "<div style='background: #111 no-repeat'>Dark</div>",
            false,
            false,
        ),
        (
            "<table bgcolor='#ffffff'><tr><td><img src='https://example.test/logo.png'></td></tr></table>",
            true,
            false,
        ),
        ("<font color='WHITE'>White</font>", false, false),
        ("<font color='#333f'>Dark</font>", true, true),
        ("<div style='color:#f5f5f580'>White</div>", false, false),
        ("<div style='color:#1110'>Transparent</div>", false, false),
        (
            "<div style='color:rgba(0,0,0,0)'>Transparent</div>",
            false,
            false,
        ),
        (
            "<div style='color:rgba(100%,100%,100%,0.5)'>White</div>",
            false,
            false,
        ),
        (
            "<div style='color:rgb(245 245 245 / 80%)'>White</div>",
            false,
            false,
        ),
        ("<div style='color:rgb(34,34,34)'>Dark</div>", true, true),
        (
            "<div style='color:hsl(0,0%,10%)'>Unclassified</div>",
            true,
            true,
        ),
        (
            "<div style='background-color:silver;color:lightgrey'>Light background</div>",
            true,
            true,
        ),
    ] {
        let parsed = parse_and_sanitize(&html_message(raw));
        assert_eq!(
            parsed.prefers_light_paper, expected,
            "{raw}: {}",
            parsed.html
        );
        assert_eq!(
            sanitized_prefers_light_paper(&parsed.html),
            cached_expected,
            "{raw}: {}",
            parsed.html
        );
    }
}

#[test]
fn legacy_cjk_bodies_and_raw_headers() {
    const SIMPLIFIED: &str = "您好，欢迎使用邮件客户端。请查收最新的测试文档，祝您工作顺利！";
    const TRADITIONAL: &str = "您好，歡迎使用電子郵件。請查收最新的測試文件，祝您工作順利！";
    for (encoding, sample, charset) in [
        (GB18030, "你好，𠀀是一个四字节字符。", Some("gb18030")),
        (GBK, SIMPLIFIED, Some("gbk")),
        (GBK, SIMPLIFIED, Some("gb2312")),
        (BIG5, TRADITIONAL, Some("big5")),
        (GB18030, SIMPLIFIED, Some("iso-8859-1")),
        (GB18030, SIMPLIFIED, Some("us-ascii")),
        (GB18030, "您好，这是四字节的𠀀。", None),
        (GB18030, SIMPLIFIED, None),
        (BIG5, TRADITIONAL, Some("iso-8859-1")),
        (BIG5, TRADITIONAL, None),
    ] {
        let title = &sample[..sample.char_indices().nth(5).unwrap().0];
        let mut raw = b"Subject: ".to_vec();
        raw.extend(encoded(encoding, title));
        raw.extend(b"\r\nFrom: ");
        raw.extend(encoded(encoding, title));
        raw.extend(b" <sender@example.test>\r\nContent-Type: text/plain");
        if let Some(charset) = charset {
            raw.extend(format!("; charset={charset}").as_bytes());
        }
        raw.extend(b"\r\n\r\n");
        raw.extend(encoded(encoding, sample));
        let parsed = parse_and_sanitize(&raw);
        assert_eq!(
            parsed.plain_text,
            sample,
            "{charset:?} for {}",
            encoding.name()
        );
        assert_eq!(parsed.subject, title, "{charset:?} for {}", encoding.name());
        assert_eq!(parsed.from_name, title);
        assert_eq!(parsed.from_addr, "sender@example.test");
    }
}

#[test]
fn mime_recovery_and_plain_text_paragraphs() {
    for raw in [
        b"".as_slice(),
        b"Subject: broken\r\nContent-Type: text/html\r\nContent-Transfer-Encoding: base64\r\n\r\n###%",
        b"Subject: broken\r\nContent-Type: text/plain\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nhello=QZ",
        b"Subject: missing end\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nhello from broken multipart",
        b"Subject: no content type\r\n\r\nhello",
    ] {
        let parsed = parse_and_sanitize(raw);
        assert_eq!(parsed.content_hash.len(), 64);
        assert!(!parsed.html.contains("<script"));
        if raw.windows(5).any(|b| b == b"hello") {
            assert!(parsed.html.contains("hello"), "{parsed:?}");
        }
    }
    let parsed = parse_and_sanitize(b"Subject: Plain\r\n\r\n<Hi> & all\r\nsecond line\r\n\r\nlast");
    assert_eq!(
        parsed.html,
        r#"<p data-sm-blk="0">&lt;Hi&gt; &amp; all<br>second line</p><p data-sm-blk="1">last</p>"#
    );
    assert_eq!(parsed.snippet, "<Hi> & all second line last");
    assert_eq!(
        parsed.content_hash,
        format!("{:x}", Sha256::digest(format!("Plain\0{}", parsed.html)))
    );
    let long = format!("Subject: long\r\n\r\n{}", "邮".repeat(240));
    assert_eq!(
        parse_and_sanitize(long.as_bytes()).snippet.chars().count(),
        200
    );
}

#[test]
fn related_alternative_cid_and_attachment_names_and_bytes() {
    let mut raw = b"Subject: nested\r\nContent-Type: multipart/mixed; boundary=M\r\n\r\n\
        --M\r\nContent-Type: multipart/related; boundary=R\r\n\r\n\
        --R\r\nContent-Type: multipart/alternative; boundary=A\r\n\r\n\
        --A\r\nContent-Type: text/plain\r\n\r\nalternate\r\n\
        --A\r\nContent-Type: text/html\r\n\r\n<p>image <img src='CiD:Logo%40example.test'></p>\r\n\
        --A--\r\n--R\r\nContent-Type: image/png\r\nContent-ID: <LOGO@EXAMPLE.TEST>\r\n\
        Content-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n--R--\r\n\
        --M\r\nContent-Type: text/plain; charset=gbk\r\nContent-Transfer-Encoding: base64\r\n\
        Content-Disposition: attachment; filename*=GB18030''%B2%E2%CA%D4.txt\r\n\r\nsuLK1A==\r\n\
        --M\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=\""
        .to_vec();
    raw.extend(encoded(GBK, "中华人民共和国文档.pdf"));
    raw.extend(b"\"\r\n\r\n%PDF\r\n--M\r\nContent-Type: application/octet-stream\r\n\
        Content-Disposition: attachment; filename=\"=?GBK?B?suLK1A==?=.dat\"\r\n\r\nbytes\r\n--M--\r\n");
    let parsed = parse_and_sanitize(&raw);
    assert_eq!(parsed.plain_text, "alternate");
    assert!(
        parsed.html.contains(&format!(
            "sm-cid://{}",
            cid_key("LOGO@EXAMPLE.TEST").unwrap()
        )),
        "{parsed:?}"
    );
    assert_eq!(parsed.inline_resources.len(), 1);
    assert_eq!(parsed.inline_resources[0].content_id, "LOGO@EXAMPLE.TEST");
    assert_eq!(parsed.inline_resources[0].bytes, b"\x89PNG\r\n\x1a\n");
    let block = &parsed.blocks[0];
    let restored = rehydrate_tagged_translation(block, &block.template);
    assert!(!restored.used_fallback);
    assert!(restored.html.contains(&format!(
        "sm-cid://{}",
        cid_key("LOGO@EXAMPLE.TEST").unwrap()
    )));
    assert_eq!(parsed.attachments.len(), 3);
    assert_eq!(parsed.attachments[0].filename, "测试.txt");
    assert_eq!(
        attachment_bytes(&raw, &parsed.attachments[0].part_id),
        Some(encoded(GBK, "测试"))
    );
    assert_eq!(parsed.attachments[1].filename, "中华人民共和国文档.pdf");
    assert_eq!(parsed.attachments[2].filename, "测试.dat");
    for a in parsed.attachments {
        assert_eq!(a.size, attachment_bytes(&raw, &a.part_id).unwrap().len());
    }
    assert!(attachment_bytes(&raw, "part:0").is_none());
    assert!(cid_key("../x").is_none());
    assert!(cid_key("id%2f..").is_none());
    assert_eq!(sanitize_filename("../../etc/passwd"), "etcpasswd");
    assert_eq!(sanitize_filename("..\\\0foo.pdf"), "foo.pdf");
    assert_eq!(
        sanitize_filename("photo\u{202e}\u{2067}\u{200b}\u{feff}\u{ad}.png"),
        "photo.png"
    );
    assert!(cid_key("<A!#$%&'*/=?^_`{|}~+@test.example>").is_some());
    let long = sanitize_filename(&format!("{}.pdf", "测".repeat(200)));
    assert!(long.len() <= 240 && long.ends_with(".pdf"));
}

#[test]
fn preserves_large_transfer_encoded_attachments_byte_for_byte() {
    let bytes = [0, 255, 240, 15].repeat(256 * 1024);
    let base64 = STANDARD.encode(&bytes);
    let mut raw = b"Content-Type: multipart/mixed; boundary=x\r\n\r\n\
        --x\r\nContent-Type: text/plain\r\n\r\nA large fixture.\r\n\
        --x\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=data.bin\r\n\
        Content-Transfer-Encoding: base64\r\n\r\n".to_vec();
    for line in base64.as_bytes().chunks(76) {
        raw.extend(line);
        raw.extend(b"\r\n");
    }
    raw.extend(b"--x--\r\n");
    let parsed = parse_and_sanitize(&raw);
    assert_eq!(parsed.attachments.len(), 1);
    assert_eq!(parsed.attachments[0].size, bytes.len());
    assert_eq!(
        attachment_bytes(&raw, &parsed.attachments[0].part_id),
        Some(bytes)
    );
}

#[test]
fn upgrades_http_images_in_new_and_cached_mail_without_changing_links() {
    let html = r#"<a href="http://example.test/">web</a><img src="HTTP://images.test/top.jpg?a=1&amp;b=2" width="760" height="275">"#;
    let parsed = parse_and_sanitize(&html_message(html));
    let (cached, privacy) = simplemail_mime::prepare_remote_images(html.into());
    for (body, report) in [(parsed.html, parsed.privacy), (cached, privacy)] {
        assert!(body.contains(r#"src="https://images.test/top.jpg?a=1&amp;b=2""#));
        assert!(body.contains(r#"href="http://example.test/""#));
        assert!(report.has_remote_images);
        assert_eq!(report.remote_image_count, 1);
        assert_eq!(report.tracker_count, 0);
    }
}

#[test]
fn strictly_sanitizes_and_reports_remote_resources() {
    let png = STANDARD.encode(b"\x89PNG\r\n\x1a\n");
    let parsed = parse_and_sanitize(&html_message(&format!(
        r#"
        <script>evil-script</script><style>p {{ background:url('https://evil.test/style') }}</style>
        <iframe src="https://evil.test">fallback</iframe><object></object><embed>
        <form><input><button>submit</button></form><base href="https://evil.test">
        <svg onload="evil()"><circle/></svg><math><mtext>bad</mtext></math>
        <meta http-equiv="refresh" content="0;https://evil.test"><link rel="stylesheet" href="https://evil.test">
        <p data-sm-blk="99" style="background:url(https://evil.test/css);color:red">safe
          <a href="javascript:alert(1)">JS</a><a href="vbscript:bad">VB</a>
          <a href="file:///tmp/x">file</a><a href="data:image/png;base64,{png}">data link</a>
          <a href="mailto:a@example.test">mail</a><a href="https://safe.test">web</a>
          <img src="mailto:a@example.test"><img src="sm-cid://untrusted"><img src="cid:%2F..">
          <img src="data:image/svg+xml;base64,PHN2Zy8+"><img src="data:text/html;base64,PCFkb2M+">
          <img src="data:image/png;base64,PHN2Zy8+"><img src="data:image/png;base64,{png}">
          <img onerror="evil()" src="https://images.test/a.png" width="1" height="1">
          <img src="http://images.test/b.png" style="WIDTH: 0px; height: 0">
          <img src="https://images.test/c.png" style="DISPLAY: none">
          <img src="https://images.test/d.png" style="visibility: hidden">
          <img src="https://images.test/e.png" style="opacity: 0">
          <img src="https://images.test/f.png" width="800" height="400">
        </p>
        <div style="background:u\72l(https://evil.test/escape);@import 'https://evil.test/import';behavior:bad;-moz-binding:bad;width:expression(evil())">safe style</div>
    "#
    )));
    for unsafe_html in [
        "<script",
        "<style",
        "<iframe",
        "<object",
        "<embed",
        "<form",
        "<input",
        "<button",
        "<base",
        "<meta",
        "<link",
        "<svg",
        "<math",
        "onerror",
        "onload",
        "javascript:",
        "vbscript:",
        "file:",
        "evil.test",
        "svg+xml",
        "data:text/html",
        "sm-cid://untrusted",
        "PHN2Zy8+",
        "data-sm-blk=\"99\"",
        "expression",
        "behavior",
        "-moz-binding",
    ] {
        assert!(
            !parsed.html.contains(unsafe_html),
            "{unsafe_html}: {}",
            parsed.html
        );
    }
    assert!(
        parsed
            .html
            .contains(&format!("src=\"data:image/png;base64,{png}\""))
    );
    assert!(parsed.html.contains("href=\"mailto:a@example.test\""));
    assert!(parsed.html.contains("href=\"https://safe.test\""));
    assert!(parsed.privacy.has_remote_images);
    assert_eq!(parsed.privacy.remote_image_count, 6);
    assert_eq!(parsed.privacy.tracker_count, 5, "{}", parsed.html);
    assert_eq!(
        csp_header(false),
        "default-src 'none'; img-src sm-cid: data:; style-src 'unsafe-inline';"
    );
    assert_eq!(
        csp_header(true),
        "default-src 'none'; img-src sm-cid: data: https:; style-src 'unsafe-inline';"
    );
}

#[test]
fn tags_leaf_visible_blocks_and_extracts_segments() {
    let parsed = parse_and_sanitize(&html_message(
        r#"<div><h2>Hi <a href="https://example.test/?a=1&amp;b=2"><strong>there</strong></a><br>Bye &amp; thanks</h2>
        <pre><code>code block</code></pre><p><code>only code</code></p><p>&nbsp;<br></p>
        <blockquote><p>Quote <code>inline</code></p></blockquote><ul><li>Item</li></ul>
        <table><tr><th>Head</th><td>Cell</td></tr></table></div>
        <div>Direct <span>text</span></div><div hidden><p>Private</p></div><p style="display:none">Invisible</p>"#,
    ));
    let texts: Vec<_> = parsed
        .blocks
        .iter()
        .map(|block| block.template.as_str())
        .collect();
    assert_eq!(
        texts,
        [
            "Hi <t0><t1>there</t1></t0><t2/>Bye &amp; thanks",
            "Quote <t0/>",
            "Item",
            "Head",
            "Cell",
            "Direct <t0>text</t0>"
        ]
    );
    let block = &parsed.blocks[0];
    assert_eq!(
        block.tags[&0].attributes["href"],
        "https://example.test/?a=1&b=2"
    );
    assert!(block.original_html.contains("<strong>there</strong>"));
    assert_eq!(
        block.plain_segments,
        [
            BlockSegment::Text("Hi ".into()),
            BlockSegment::OpenTag(0),
            BlockSegment::OpenTag(1),
            BlockSegment::Text("there".into()),
            BlockSegment::CloseTag(1),
            BlockSegment::CloseTag(0),
            BlockSegment::VoidTag(2),
            BlockSegment::Text("Bye & thanks".into()),
        ]
    );
    assert_eq!(parsed.html.matches("data-sm-blk=").count(), texts.len());
}

#[test]
fn rehydrates_original_formatting_and_escapes_model_output() {
    let parsed = parse_and_sanitize(&html_message(
        r#"<p>Hi <a href="https://safe.test/"><b>there</b></a><br>Bye</p>"#,
    ));
    let b = &parsed.blocks[0];
    let translated = rehydrate_tagged_translation(b, "Bonjour <t0><t1>ami</t1></t0><t2/>Au revoir");
    assert!(!translated.used_fallback);
    assert!(translated.html.contains("<b>ami</b></a><br>Au revoir"));
    assert!(translated.html.contains("href=\"https://safe.test/\""));
    for corrupt in [
        "Hi <t0>missing inner</t0><t2/>",
        "<t1><t0>inverted</t0></t1><t2/>",
        "<t0><t1>crossed</t0></t1><t2/>",
        "<t0><t1>valid</t1></t0><t2/><t99>extra</t99>",
        "<t0><t1>duplicate</t1><t1>again</t1></t0><t2/>",
        "<t0><t1>not void</t1></t0><t2></t2>",
    ] {
        let result = rehydrate_tagged_translation(b, corrupt);
        assert!(result.used_fallback, "{corrupt}: {result:?}");
        assert!(!result.html.replace("<br>", "").contains(['<', '>']));
        assert_eq!(result.html.contains("<br>"), corrupt.contains("<t2/>"));
    }
    let injection = r#"<a href="https://phish.test">free</a><img src="https://evil.test/track.gif"><script>alert(1)</script>"#;
    let hostile =
        rehydrate_tagged_translation(b, &format!("<t0><t1>valid</t1></t0><t2/>{injection}"));
    assert!(!hostile.used_fallback);
    assert_eq!(hostile.html.matches("<a ").count(), 1);
    assert!(!hostile.html.contains("<img"));
    assert!(!hostile.html.contains("<script"));
    assert!(hostile.html.contains("&lt;script&gt;"));
    let plain = rehydrate_plain_segments(b, &[injection.into(), "ami".into(), "salut".into()]);
    assert!(!plain.used_fallback);
    assert_eq!(plain.html.matches("<a ").count(), 1);
    assert!(plain.html.contains("<b>ami</b></a><br>salut"));
    assert!(!plain.html.contains("<img"));
    assert!(!plain.html.contains("<script"));
    assert!(rehydrate_plain_segments(b, &[]).used_fallback);

    let malformed = rehydrate_tagged_translation(b, "< t0 href='ignored'>hi</T0>&lt;t1&gt;there");
    assert!(malformed.used_fallback);
    assert_eq!(malformed.html, "hithere");
    let literal = rehydrate_tagged_translation(b, "<t0><t1>hi</t1></t0><t2/>&lt;t0&gt;");
    assert!(!literal.used_fallback);
    assert!(literal.html.ends_with("&lt;t0&gt;"));
}

#[test]
fn iphone_mail_mixed_inline_photo_stays_an_attachment() {
    let raw = b"From: iPhone <sender@example.test>\r\nSubject: Photo\r\nMIME-Version: 1.0\r\n\
        Content-Type: multipart/mixed; boundary=Apple-Mail-photos\r\n\r\n\
        --Apple-Mail-photos\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHere is the photo.\r\n\
        --Apple-Mail-photos\r\nContent-Type: image/png\r\nContent-Disposition: inline; filename=IMG_0001.png\r\n\
        Content-Transfer-Encoding: base64\r\n\r\niVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGMQVDL+DwACFAFmBODefwAAAABJRU5ErkJggg==\r\n\
        --Apple-Mail-photos\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nSent from my iPhone\r\n--Apple-Mail-photos--\r\n";
    let parsed = parse_and_sanitize(raw);
    assert_eq!(
        parsed.plain_text,
        "Here is the photo.\n\nSent from my iPhone"
    );
    assert_eq!(parsed.snippet, "Here is the photo. Sent from my iPhone");
    assert_eq!(parsed.blocks.len(), 2);
    assert_eq!(parsed.attachments.len(), 1);
    let photo = &parsed.attachments[0];
    assert_eq!(photo.filename, "IMG_0001.png");
    assert!(
        attachment_bytes(raw, &photo.part_id)
            .unwrap()
            .starts_with(b"\x89PNG\r\n\x1a\n")
    );
}

#[test]
fn translates_inline_only_and_mixed_blocks_without_nesting() {
    let parsed = parse_and_sanitize(&html_message(
        r#"
        <div dir="ltr">Greeting<div><br></div><div>Body</div>Signature</div>
        <div><b>Bold</b></div><div><span>Name</span></div><div><a href="https://example.test">Link</a></div>
        <center>Centered</center><ul><li>Item<ul><li>Sub</li></ul></li></ul>
        <table><tr><td>Cell<br><table><tr><td>Inner</td></tr></table>After</td></tr></table>"#,
    ));
    let actual: Vec<_> = parsed
        .blocks
        .iter()
        .map(|block| block.template.trim())
        .collect();
    assert_eq!(
        actual,
        [
            "Greeting",
            "Body",
            "Signature",
            "<t0>Bold</t0>",
            "<t0>Name</t0>",
            "<t0>Link</t0>",
            "Centered",
            "Item",
            "Sub",
            "Cell<t0/>",
            "Inner",
            "After"
        ]
    );
    assert!(
        parsed
            .html
            .contains(r#"<div dir="ltr"><span data-sm-blk="0">Greeting</span><div>"#)
    );
    // Each recorded inner fragment corresponds to a block with no tagged descendants.
    for block in &parsed.blocks {
        let open = format!("data-sm-blk=\"{}\">", block.id);
        let html = parsed.html.split_once(&open).unwrap().1;
        assert!(html.starts_with(&block.original_html));
        assert!(!block.original_html.contains("data-sm-blk"));
    }
    assert_eq!(
        parsed.html.matches("data-sm-blk=").count(),
        parsed.blocks.len()
    );
}

#[test]
fn rehydrates_images_font_deletions_and_protected_code() {
    let parsed = parse_and_sanitize(&html_message(
        r#"<p style="color:rgb(255,0,0)">Hi <font color="red">there</font><del>old</del>
        <img src="https://safe.test/figure.png" alt="figure"><code>&lt;keep&gt;()</code></p>"#,
    ));
    assert!(parsed.html.contains("rgb("), "{}", parsed.html);
    let block = &parsed.blocks[0];
    assert!(block.template.contains("<t0>there</t0><t1>old</t1>"));
    assert!(block.template.contains("<t2/><t3/>"));
    assert!(!block.template.contains("keep"));
    let translated =
        rehydrate_tagged_translation(block, "Hola <t0>amigo</t0><t1>viejo</t1><t2/><t3/>");
    assert!(!translated.used_fallback);
    for fragment in [
        r#"<font color="red">amigo</font>"#,
        "<del>viejo</del>",
        r#"src="https://safe.test/figure.png""#,
        r#"alt="figure""#,
        "<code>&lt;keep&gt;()</code>",
    ] {
        assert!(translated.html.contains(fragment), "{}", translated.html);
    }
    let segments = block
        .plain_segments
        .iter()
        .filter_map(|segment| {
            if let BlockSegment::Text(text) = segment {
                Some(text.clone())
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    let roundtrip = rehydrate_plain_segments(block, &segments);
    assert!(!roundtrip.used_fallback);
    assert!(roundtrip.html.contains("<code>&lt;keep&gt;()</code>"));
    assert!(
        roundtrip
            .html
            .contains("src=\"https://safe.test/figure.png\"")
    );

    let fallback = rehydrate_tagged_translation(
        block,
        r#"Hola <t0 bad="value">amigo</T0><t2/><t2/><t3/>&lt;t3/&gt;<t99>! <img src="https://example.test/extra.png">"#,
    );
    assert!(fallback.used_fallback);
    assert_eq!(fallback.html.matches("<img ").count(), 1);
    assert_eq!(fallback.html.matches("<code>").count(), 1);
    assert!(fallback.html.contains("<code>&lt;keep&gt;()</code>"));
    assert!(
        fallback
            .html
            .contains("src=\"https://safe.test/figure.png\"")
    );
    assert!(fallback.html.contains("&lt;img"));
    assert!(!fallback.html.contains("<font"));
    assert!(!fallback.html.contains("t99"));
}

#[test]
fn translates_fragment_root_runs_as_well_as_block_children() {
    for (source, templates) in [
        (
            "<html><body>Hi Bob,<div><br></div><div>How are you?</div></body></html>",
            &["Hi Bob,", "How are you?"][..],
        ),
        (
            "Hello <b>world</b><br>Second line",
            &["Hello <t0>world</t0><t1/>Second line"][..],
        ),
        (
            "<span>Only span at root</span>",
            &["<t0>Only span at root</t0>"][..],
        ),
        (
            r#"Dear customer,<br><br>Your order <a href="https://example.com">#1</a> shipped.<p>Thanks</p>"#,
            &[
                "Dear customer,<t0/><t1/>Your order <t2>#1</t2> shipped.",
                "Thanks",
            ][..],
        ),
    ] {
        let parsed = parse_and_sanitize(&html_message(source));
        let actual: Vec<_> = parsed
            .blocks
            .iter()
            .map(|block| block.template.as_str())
            .collect();
        assert_eq!(actual, templates, "{source}");
        assert!(parsed.html.starts_with(r#"<span data-sm-blk="0">"#));
        assert_eq!(
            parsed.html.matches("data-sm-blk=").count(),
            parsed.blocks.len()
        );
        for block in &parsed.blocks {
            let open = format!("data-sm-blk=\"{}\">", block.id);
            let html = parsed.html.split_once(&open).unwrap().1;
            assert!(html.starts_with(&block.original_html));
            assert!(!block.original_html.contains("data-sm-blk"));
            assert!(!rehydrate_tagged_translation(block, &block.template).used_fallback);
        }
    }
}

#[test]
fn preserves_mail_layout_with_optional_end_tags_and_xhtml_anchors() {
    const LINK: &str =
        r#"<a href="https://safe.test/orders">Order</a><img src="https://safe.test/photo.png">"#;
    let rows = format!("<tr><td>Cell {LINK}").repeat(130);
    let table = parse_and_sanitize(&html_message(&format!("<table>{rows}</table>")));
    assert!(table.html.contains("<table>"));
    assert_eq!(table.html.matches("<tr>").count(), 130);
    assert_eq!(table.html.matches("<td ").count(), 130);
    assert_eq!(
        table
            .html
            .matches("href=\"https://safe.test/orders\"")
            .count(),
        130
    );
    assert_eq!(table.privacy.remote_image_count, 130);

    for (body, element, count) in [
        (format!("<p>Paragraph {LINK}").repeat(130), "<p ", 130),
        (
            format!("<ul>{}</ul>", format!("<li>Item {LINK}").repeat(130)),
            "<li ",
            130,
        ),
        (
            format!("{}{LINK}", r#"<a name="x"/>"#.repeat(130)),
            "<a ",
            131,
        ),
        (format!(r#"<p>{LINK}</p><a href="unterminated"#), "<p ", 1),
        (format!("<p>{LINK}</p><di"), "<p ", 1),
        (
            format!(
                "{}{LINK}{}",
                "<table><tr><td><div>".repeat(30),
                "</div></table>".repeat(30)
            ),
            "<table>",
            30,
        ),
    ] {
        let parsed = parse_and_sanitize(&html_message(&body));
        assert_eq!(
            parsed.html.matches(element).count(),
            count,
            "{element}: {}",
            parsed.html
        );
        assert!(parsed.html.contains("href=\"https://safe.test/orders\""));
        assert!(parsed.html.contains("src=\"https://safe.test/photo.png\""));
    }
}

#[test]
fn deep_and_oversized_html_falls_back_quickly() {
    let started = std::time::Instant::now();
    for (opening, closing) in [
        (
            "<b><i><u><s>".repeat(18_000),
            "</s></u></i></b>".repeat(18_000),
        ),
        ("<div>".repeat(600), "</div>".repeat(600)),
        ("<div>".repeat(40_000), "</div>".repeat(40_000)),
    ] {
        let result = parse_and_sanitize(&html_message(&format!(
            "{opening}<p>First</p><p><a href='https://safe.test'>Second</a></p>{closing}"
        )));
        assert_eq!(
            result
                .blocks
                .iter()
                .map(|b| b.template.as_str())
                .collect::<Vec<_>>(),
            ["First", "Second"]
        );
        assert!(!result.html.contains("<div"));
        assert!(!result.html.contains("<a "));
    }
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    let oversized = parse_and_sanitize(&html_message(&format!(
        "<p>Visible</p>{}",
        " ".repeat(2 * 1024 * 1024)
    )));
    assert!(oversized.html.len() < 100);
}
