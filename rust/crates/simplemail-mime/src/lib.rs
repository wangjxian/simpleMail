mod html;
mod mime;
mod translation;

pub use html::{PrivacyReport, csp_header};
pub use mime::{
    BodyPart, BodySource, InlineResource, ParsedAttachment, ParsedMessage, attachment_bytes,
    cid_key, decode_transfer, normalize_cid, parse_and_sanitize, parse_body, raw_part_index,
    sanitize_filename,
};
pub use translation::{
    BlockSegment, InlineTagSpec, RehydrateResult, TranslationBlock, rehydrate_plain_segments,
    rehydrate_tagged_translation,
};
