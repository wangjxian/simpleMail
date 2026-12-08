mod html;
mod mime;
mod translation;

pub use html::{PrivacyReport, csp_header};

pub fn sanitize_composed_body(html: &str) -> (String, String) {
    let (html, _) = html::prepare(html, std::iter::empty());
    let plain = mail_parser::decoders::html::html_to_text(&html);
    (plain, html)
}

pub fn plain_subject(subject: &str) -> String {
    use lol_html::{RewriteStrSettings, element, rewrite_str};
    let text = rewrite_str(
        subject,
        RewriteStrSettings {
            element_content_handlers: vec![
                element!(
                    "script,style,iframe,object,embed,svg,math,template,noscript",
                    |el| {
                        el.remove();
                        Ok(())
                    }
                ),
                element!(
                    "a,b,strong,i,em,u,s,del,small,span,font,p,div,code,sub,sup,br,img",
                    |el| {
                        el.remove_and_keep_content();
                        Ok(())
                    }
                ),
            ],
            ..Default::default()
        },
    )
    .unwrap_or_else(|_| subject.to_owned());
    html::unescape(&text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace(char::is_control, "")
}
pub use mime::{
    BodyPart, BodySource, InlineResource, ParsedAttachment, ParsedMessage, attachment_bytes,
    cid_key, decode_transfer, normalize_cid, parse_and_sanitize, parse_body, raw_part_index,
    sanitize_filename,
};
pub use translation::{
    BlockSegment, InlineTagSpec, RehydrateResult, TranslationBlock, rehydrate_plain_segments,
    rehydrate_tagged_translation, sanitize_translation_html,
};
