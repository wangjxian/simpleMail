use std::{
    borrow::Cow,
    cell::Cell,
    collections::{HashMap, HashSet},
};

use ammonia::{Builder, UrlRelative};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use lol_html::{HtmlRewriter, RewriteStrSettings, Settings, element, rewrite_str, text};
use mail_parser::decoders::html::{add_html_token, html_to_text};
use serde::{Deserialize, Serialize};

use crate::{
    cid_key,
    mime::{cid_url_id, paragraphs},
};

const MAX_HTML_BYTES: usize = 2 * 1024 * 1024;
const MAX_HTML_DEPTH: usize = 512;
const LIGHT_FOREGROUND: f64 = 0.65;
const LIGHT_BACKGROUND: f64 = 0.5;

pub struct ComposedBody {
    pub plain: String,
    pub html: String,
    pub inline_images: Vec<ComposedImage>,
}

pub struct ComposedImage {
    pub content_id: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

pub fn sanitize_composed_body(
    html: &str,
    message_uuid: &str,
    attachment_budget: usize,
) -> Result<ComposedBody, String> {
    const BODY_LIMIT: &str = "Email HTML exceeds the 2 MiB size limit";
    const IMAGE_LIMIT: &str = "Inline images and attachments exceed the 20 MiB size limit";
    if html.len() > MAX_HTML_BYTES.saturating_add(attachment_budget.saturating_mul(2)) {
        return Err(format!("{BODY_LIMIT} or {IMAGE_LIMIT}"));
    }
    let mut images = Vec::new();
    let mut remaining = attachment_budget;
    let rewritten = rewrite_str(
        html,
        RewriteStrSettings {
            element_content_handlers: vec![element!("img[src]", |el| {
                let Some(src) = el.get_attribute("src") else {
                    return Ok(());
                };
                let src = unescape(&src);
                let Some((mime_type, encoded)) = data_image(&src) else {
                    return Ok(());
                };
                if encoded.len() > remaining.div_ceil(3).saturating_mul(4) {
                    return Err(IMAGE_LIMIT.into());
                }
                let bytes = STANDARD
                    .decode(encoded)
                    .or_else(|_| STANDARD_NO_PAD.decode(encoded))
                    .map_err(|_| "Invalid base64 data in inline image")?;
                if !raster_image(&mime_type, &bytes) {
                    return Err("Inline image data does not match its media type".into());
                }
                remaining = remaining.checked_sub(bytes.len()).ok_or(IMAGE_LIMIT)?;
                let content_id = format!("{message_uuid}-{}@simplemail.local", images.len());
                el.set_attribute("src", &format!("cid:{content_id}"))?;
                images.push(ComposedImage {
                    content_id,
                    mime_type,
                    bytes,
                });
                Ok(())
            })],
            ..Default::default()
        },
    )
    .map_err(|error| error.to_string())?;
    if rewritten.len() > MAX_HTML_BYTES {
        return Err(BODY_LIMIT.into());
    }
    let bounded = bounded_html(&rewritten).ok_or("Email HTML is nested too deeply")?;
    let html = sanitize_with_aliases(
        &bounded,
        HashSet::new(),
        HashMap::new(),
        Some(
            images
                .iter()
                .map(|image| image.content_id.clone())
                .collect(),
        ),
    );
    let referenced: HashSet<_> = html
        .match_indices(" src=\"cid:")
        .filter_map(|(start, prefix)| {
            html[start + prefix.len()..]
                .split_once('"')
                .map(|(id, _)| id)
        })
        .collect();
    images.retain(|image| referenced.contains(image.content_id.as_str()));
    Ok(ComposedBody {
        plain: html_to_text(&html),
        html,
        inline_images: images,
    })
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct PrivacyReport {
    pub has_remote_images: bool,
    pub remote_image_count: u32,
    pub tracker_count: u32,
}

pub const fn csp_header(allow_remote_images: bool) -> &'static str {
    if allow_remote_images {
        "default-src 'none'; img-src sm-cid: data: https:; style-src 'unsafe-inline';"
    } else {
        "default-src 'none'; img-src sm-cid: data:; style-src 'unsafe-inline';"
    }
}

pub(crate) fn prepare(
    html: &str,
    ids: impl Iterator<Item = String>,
) -> (String, PrivacyReport, bool) {
    let mut aliases = HashMap::new();
    let cids = ids
        .filter_map(|id| {
            let key = cid_key(&id)?;
            aliases
                .entry(id.to_ascii_lowercase())
                .or_insert_with(|| key.clone());
            Some(key)
        })
        .collect();
    let Some(prepared) = (html.len() <= MAX_HTML_BYTES)
        .then(|| bounded_html(html))
        .flatten()
    else {
        let text = html_to_text(&html[..html.floor_char_boundary(MAX_HTML_BYTES)]);
        return (
            paragraphs(&text.replace('\n', "\n\n")),
            PrivacyReport::default(),
            false,
        );
    };
    let html = sanitize_with_aliases(&prepared, cids, aliases, None);
    let light_paper =
        sanitized_paper_preference(&html).unwrap_or_else(|| raw_prefers_light_paper(&prepared));
    let (html, report) = prepare_remote_images(html);
    (html, report, light_paper)
}

/// Accept only sanitized message HTML. Keep the reader's HTTPS-only CSP intact.
pub fn prepare_remote_images(html: String) -> (String, PrivacyReport) {
    let mut report = PrivacyReport::default();
    if !html.contains("<img") {
        return (html, report);
    }
    let rewritten = rewrite_str(
        &html,
        RewriteStrSettings {
            element_content_handlers: vec![element!("img[src]", |el| {
                let src = el.get_attribute("src").unwrap_or_default();
                let upgrade = src
                    .get(..7)
                    .is_some_and(|s| s.eq_ignore_ascii_case("http://"));
                if upgrade {
                    el.set_attribute("src", &format!("https://{}", &src[7..]))?;
                }
                if upgrade || has_scheme(&unescape(&src), &["https"]) {
                    let style = el
                        .get_attribute("style")
                        .map(|v| unescape(&v))
                        .unwrap_or_default();
                    report.remote_image_count = report.remote_image_count.saturating_add(1);
                    let width = el.get_attribute("width").map(|v| unescape(&v));
                    let height = el.get_attribute("height").map(|v| unescape(&v));
                    let width = property(&style, "width").or(width.as_deref());
                    let height = property(&style, "height").or(height.as_deref());
                    if width.is_some_and(tiny) && height.is_some_and(tiny)
                        || el.has_attribute("hidden")
                        || hidden_style(&style)
                    {
                        report.tracker_count = report.tracker_count.saturating_add(1);
                    }
                }
                Ok(())
            })],
            ..RewriteStrSettings::default()
        },
    );
    report.has_remote_images = report.remote_image_count > 0;
    (rewritten.unwrap_or(html), report)
}

pub fn sanitized_prefers_light_paper(html: &str) -> bool {
    sanitized_paper_preference(html).unwrap_or_default()
}

fn sanitized_paper_preference(html: &str) -> Option<bool> {
    if !html.contains(" style=\"") && !html.contains("<font ") {
        return None;
    }
    let preference = Cell::new(None);
    let record = |value: &str, background: bool| {
        let light = match color_luminance(value) {
            ColorLuminance::Transparent => return,
            ColorLuminance::Unknown => !background,
            ColorLuminance::Known(value) if background => value > LIGHT_BACKGROUND,
            ColorLuminance::Known(value) => value < LIGHT_FOREGROUND,
        };
        preference.set(Some(preference.get().unwrap_or_default() || light));
    };
    let mut rewriter = HtmlRewriter::new(
        Settings {
            element_content_handlers: vec![element!("[style], font[color]", |el| {
                if preference.get() == Some(true) {
                    return Ok(());
                }
                if let Some(style) = el.get_attribute("style") {
                    let style = unescape(&style);
                    for (name, value) in style.split(';').filter_map(|rule| rule.split_once(':')) {
                        let value = value.split('!').next().unwrap_or_default();
                        match name.trim() {
                            "color" => record(value, false),
                            "background-color" => record(value, true),
                            _ => {}
                        }
                    }
                }
                if el.tag_name() == "font"
                    && let Some(color) = el.get_attribute("color")
                {
                    record(&unescape(&color), false);
                }
                Ok(())
            })],
            ..Settings::default()
        },
        |_: &[u8]| {},
    );
    let _ = rewriter
        .write(html.as_bytes())
        .and_then(|()| rewriter.end());
    preference.get()
}

fn raw_prefers_light_paper(html: &str) -> bool {
    if html.len() > MAX_HTML_BYTES {
        return false;
    }
    let designed = Cell::new(false);
    let dark = Cell::new(false);
    let mut stylesheet = String::new();
    let supports_dark = |value: &str| {
        value
            .split_ascii_whitespace()
            .any(|word| word.eq_ignore_ascii_case("dark"))
    };
    let mut rewriter = HtmlRewriter::new(
        Settings {
            element_content_handlers: vec![
                element!(
                    "body[background], table[background], td[background], th[background], [bgcolor], font[color]",
                    |el| {
                        let themed_background = ["bgcolor", "background"].iter().any(|attr| {
                            el.get_attribute(attr).is_some_and(|value| {
                                let value = unescape(&value);
                                let value = value.trim();
                                let luminance = if *attr == "bgcolor"
                                    && value.len() == 6
                                    && value.bytes().all(|byte| byte.is_ascii_hexdigit())
                                {
                                    color_luminance(&format!("#{value}"))
                                } else {
                                    color_luminance(value)
                                };
                                match luminance {
                                    ColorLuminance::Known(value) => value > LIGHT_BACKGROUND,
                                    ColorLuminance::Unknown => true,
                                    ColorLuminance::Transparent => false,
                                }
                            })
                        });
                        let themed_font = el.tag_name() == "font"
                            && el.get_attribute("color").is_some_and(|value| {
                                !matches!(
                                    color_luminance(&unescape(&value)),
                                    ColorLuminance::Transparent
                                )
                            });
                        designed.set(designed.get() || themed_background || themed_font);
                        Ok(())
                    }
                ),
                element!("[style]", |el| {
                    let style = unescape(&el.get_attribute("style").unwrap_or_default());
                    if has_design_colors(&style) {
                        designed.set(true);
                    }
                    dark.set(
                        dark.get() || property(&style, "color-scheme").is_some_and(supports_dark),
                    );
                    Ok(())
                }),
                element!("meta", |el| {
                    if el.get_attribute("name").is_some_and(|name| {
                        ["color-scheme", "supported-color-schemes"]
                            .iter()
                            .any(|key| name.trim().eq_ignore_ascii_case(key))
                    }) && el
                        .get_attribute("content")
                        .is_some_and(|value| supports_dark(&unescape(&value)))
                    {
                        dark.set(true);
                    }
                    Ok(())
                }),
                text!("style", |chunk| {
                    stylesheet.push_str(chunk.as_str());
                    if chunk.last_in_text_node() {
                        stylesheet.push('\n');
                    }
                    Ok(())
                }),
            ],
            ..Settings::default()
        },
        |_: &[u8]| {},
    );
    let _ = rewriter
        .write(html.as_bytes())
        .and_then(|()| rewriter.end());
    let mut comment_free = String::new();
    let mut css = stylesheet.as_str();
    while let Some((before, comment)) = css.split_once("/*") {
        comment_free.push_str(before);
        comment_free.push(' ');
        css = comment.split_once("*/").map_or("", |(_, after)| after);
    }
    comment_free.push_str(css);
    for rule in comment_free.split(['{', '}']) {
        if property(rule, "color-scheme").is_some_and(supports_dark)
            || rule
                .trim_start()
                .get(..6)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("@media"))
                && rule
                    .split('(')
                    .skip(1)
                    .filter_map(|part| part.split_once(')'))
                    .any(|(query, _)| {
                        query.split_once(':').is_some_and(|(name, value)| {
                            name.trim().eq_ignore_ascii_case("prefers-color-scheme")
                                && value.trim().eq_ignore_ascii_case("dark")
                        })
                    })
        {
            return false;
        }
        if has_design_colors(rule) {
            designed.set(true);
        }
    }
    designed.get() && !dark.get()
}

fn has_design_colors(style: &str) -> bool {
    property(style, "color")
        .is_some_and(|value| !matches!(color_luminance(value), ColorLuminance::Transparent))
        || ["background", "background-color", "background-image"]
            .iter()
            .any(|name| {
                property(style, name).is_some_and(|value| match color_luminance(value) {
                    ColorLuminance::Known(value) => value > LIGHT_BACKGROUND,
                    ColorLuminance::Transparent => false,
                    ColorLuminance::Unknown => {
                        let value = value.to_ascii_lowercase();
                        value.contains("url(") || value.contains("gradient(")
                            || value.split_ascii_whitespace().any(|token| {
                                matches!(color_luminance(token), ColorLuminance::Known(light) if light > LIGHT_BACKGROUND)
                            })
                    }
                })
            })
}

enum ColorLuminance {
    Transparent,
    Known(f64),
    Unknown,
}

fn color_luminance(value: &str) -> ColorLuminance {
    let value = value.trim();
    if value.is_empty()
        || [
            "transparent",
            "currentcolor",
            "inherit",
            "initial",
            "unset",
            "revert",
            "revert-layer",
        ]
        .iter()
        .any(|keyword| value.eq_ignore_ascii_case(keyword))
    {
        return ColorLuminance::Transparent;
    }
    let Some([red, green, blue, alpha]) = color_components(value) else {
        return ColorLuminance::Unknown;
    };
    if alpha == 0.0 {
        return ColorLuminance::Transparent;
    }
    let linear = |channel: f64| {
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    ColorLuminance::Known(0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue))
}

fn color_components(value: &str) -> Option<[f64; 4]> {
    if let Some(hex) = value.strip_prefix('#') {
        let (bits, count) = match hex.len() {
            3 | 4 => (4, hex.len()),
            6 | 8 => (8, hex.len() / 2),
            _ => return None,
        };
        if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let mut number = u32::from_str_radix(hex, 16).ok()?;
        let mask = (1 << bits) - 1;
        let mut rgba = [1.0; 4];
        for channel in rgba[..count].iter_mut().rev() {
            *channel = f64::from(number & mask) / f64::from(mask);
            number >>= bits;
        }
        return Some(rgba);
    }
    if let Some((name, arguments)) = value.split_once('(') {
        if !name.eq_ignore_ascii_case("rgb") && !name.eq_ignore_ascii_case("rgba") {
            return None;
        }
        let arguments = arguments.strip_suffix(')')?;
        let (channels, alpha) = if arguments.contains(',') {
            let mut components = arguments.split(',').map(str::trim);
            let channels = [components.next()?, components.next()?, components.next()?];
            let alpha = components.next();
            if components.next().is_some() {
                return None;
            }
            (channels, alpha)
        } else {
            let (rgb, alpha) = arguments
                .split_once('/')
                .map_or((arguments, None), |(rgb, alpha)| (rgb, Some(alpha.trim())));
            let mut components = rgb.split_ascii_whitespace();
            let channels = [components.next()?, components.next()?, components.next()?];
            if components.next().is_some() {
                return None;
            }
            (channels, alpha)
        };
        let [red, green, blue] = channels;
        return Some([
            css_component(red, 255.0)?,
            css_component(green, 255.0)?,
            css_component(blue, 255.0)?,
            match alpha {
                Some(value) => css_component(value, 1.0)?,
                None => 1.0,
            },
        ]);
    }

    // shortcut: common CSS names only, expand when more names need explicit luminance.
    let rgb: u32 = match value.to_ascii_lowercase().as_str() {
        "white" => 0xffffff,
        "whitesmoke" => 0xf5f5f5,
        "snow" => 0xfffafa,
        "ivory" => 0xfffff0,
        "aliceblue" => 0xf0f8ff,
        "ghostwhite" => 0xf8f8ff,
        "antiquewhite" => 0xfaebd7,
        "beige" => 0xf5f5dc,
        "linen" => 0xfaf0e6,
        "lightyellow" => 0xffffe0,
        "lightcyan" => 0xe0ffff,
        "gainsboro" => 0xdcdcdc,
        "lightgray" | "lightgrey" => 0xd3d3d3,
        "silver" => 0xc0c0c0,
        "darkgray" | "darkgrey" => 0xa9a9a9,
        "gray" | "grey" => 0x808080,
        "dimgray" | "dimgrey" => 0x696969,
        "slategray" | "slategrey" => 0x708090,
        "darkslategray" | "darkslategrey" => 0x2f4f4f,
        "black" => 0x000000,
        "red" => 0xff0000,
        "green" => 0x008000,
        "blue" => 0x0000ff,
        "navy" => 0x000080,
        "yellow" => 0xffff00,
        "aqua" | "cyan" => 0x00ffff,
        "lime" => 0x00ff00,
        _ => return None,
    };
    let [_, r, g, b] = rgb.to_be_bytes();
    Some([r, g, b, 255].map(|channel| f64::from(channel) / 255.0))
}

fn css_component(value: &str, scale: f64) -> Option<f64> {
    let (number, scale) = value
        .strip_suffix('%')
        .map_or((value, scale), |number| (number, 100.0));
    let number = number.parse::<f64>().ok()?;
    number.is_finite().then(|| (number / scale).clamp(0.0, 1.0))
}

pub(crate) fn sanitize(html: &str, cids: HashSet<String>) -> String {
    sanitize_with_aliases(html, cids, HashMap::new(), None)
}

fn sanitize_with_aliases(
    html: &str,
    cids: HashSet<String>,
    aliases: HashMap<String, String>,
    composed_cids: Option<HashSet<String>>,
) -> String {
    Builder::new()
        .tags(
            [
                "p",
                "div",
                "span",
                "br",
                "hr",
                "h1",
                "h2",
                "h3",
                "h4",
                "h5",
                "h6",
                "blockquote",
                "pre",
                "code",
                "ul",
                "ol",
                "li",
                "table",
                "thead",
                "tbody",
                "tfoot",
                "tr",
                "td",
                "th",
                "a",
                "img",
                "b",
                "strong",
                "i",
                "em",
                "u",
                "s",
                "del",
                "sub",
                "sup",
                "small",
                "font",
                "center",
            ]
            .into_iter()
            .collect(),
        )
        .clean_content_tags(
            [
                "script", "style", "iframe", "object", "embed", "form", "button", "svg", "math",
                "template", "noscript",
            ]
            .into_iter()
            .collect(),
        )
        .generic_attributes(
            ["style", "title", "dir", "lang", "hidden", "align"]
                .into_iter()
                .collect(),
        )
        .tag_attributes(
            [
                ("a", ["href"].into_iter().collect()),
                (
                    "img",
                    ["src", "alt", "width", "height"].into_iter().collect(),
                ),
                (
                    "table",
                    ["border", "cellpadding", "cellspacing", "width"]
                        .into_iter()
                        .collect(),
                ),
                (
                    "td",
                    ["colspan", "rowspan", "width", "height"]
                        .into_iter()
                        .collect(),
                ),
                (
                    "th",
                    ["colspan", "rowspan", "width", "height"]
                        .into_iter()
                        .collect(),
                ),
                ("font", ["color", "face", "size"].into_iter().collect()),
            ]
            .into_iter()
            .collect(),
        )
        .url_schemes(
            ["http", "https", "mailto", "sm-cid", "cid", "data"]
                .into_iter()
                .collect(),
        )
        .url_relative(UrlRelative::Deny)
        .filter_style_properties(
            [
                "color",
                "background-color",
                "font-family",
                "font-size",
                "font-style",
                "font-weight",
                "text-align",
                "text-decoration",
                "vertical-align",
                "white-space",
                "line-height",
                "border",
                "border-color",
                "border-style",
                "border-width",
                "padding",
                "padding-left",
                "padding-right",
                "padding-top",
                "padding-bottom",
                "margin",
                "margin-left",
                "margin-right",
                "margin-top",
                "margin-bottom",
                "width",
                "height",
                "max-width",
                "display",
                "visibility",
                "opacity",
            ]
            .into_iter()
            .collect(),
        )
        .attribute_filter(move |tag, attr, value| match (tag, attr) {
            ("a", "href") if has_scheme(value, &["http", "https", "mailto"]) => {
                Some(Cow::Borrowed(value))
            }
            ("img", "src") if has_scheme(value, &["http", "https"]) => Some(Cow::Borrowed(value)),
            ("img", "src") if composed_cids.is_none() && safe_data_image(value) => {
                Some(Cow::Borrowed(value))
            }
            ("img", "src") if has_scheme(value, &["cid"]) => {
                let raw = value.split_once(':')?.1;
                if let Some(ids) = &composed_cids {
                    return ids.contains(raw).then_some(Cow::Borrowed(value));
                }
                let id = cid_url_id(raw).or_else(|| crate::normalize_cid(raw))?;
                let key = cid_key(&id)?;
                let key = if cids.contains(&key) {
                    &key
                } else {
                    aliases.get(&id.to_ascii_lowercase())?
                };
                Some(Cow::Owned(format!("sm-cid://{key}")))
            }
            ("img", "src")
                if value
                    .strip_prefix("sm-cid://")
                    .is_some_and(|key| cids.contains(key)) =>
            {
                Some(Cow::Borrowed(value))
            }
            (_, "href" | "src") => None,
            (_, "style") if safe_style(value) => Some(Cow::Owned(normalize_style_keys(value))),
            (_, "style") => None,
            _ => Some(Cow::Borrowed(value)),
        })
        .clean(html)
        .to_string()
}

fn has_scheme(value: &str, allowed: &[&str]) -> bool {
    !value.chars().any(char::is_control)
        && value.split_once(':').is_some_and(|(scheme, rest)| {
            !rest.is_empty() && allowed.iter().any(|s| scheme.eq_ignore_ascii_case(s))
        })
}

fn safe_style(mut value: &str) -> bool {
    if value.contains(['\\', '@']) || value.contains("/*") {
        return false;
    }
    while let Some((before, after)) = value.split_once('(') {
        let name = before
            .trim_end()
            .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .next()
            .unwrap_or_default();
        let Some((args, tail)) = after.split_once(')') else {
            return false;
        };
        if !["rgb", "rgba", "hsl", "hsla"]
            .iter()
            .any(|color| name.eq_ignore_ascii_case(color))
            || !args.bytes().all(|b| {
                b.is_ascii_alphanumeric() || b.is_ascii_whitespace() || b"%,.+-/".contains(&b)
            })
            || before.contains(')')
        {
            return false;
        }
        value = tail;
    }
    !value.contains(')')
}

fn normalize_style_keys(value: &str) -> String {
    value
        .split(';')
        .filter_map(|rule| rule.split_once(':'))
        .map(|(key, value)| format!("{}:{value}", key.trim().to_ascii_lowercase()))
        .collect::<Vec<_>>()
        .join(";")
}

pub(crate) fn void_element(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn bounded_html(input: &str) -> Option<Cow<'_, str>> {
    let mut html = input;
    let mut stack: Vec<&str> = Vec::new();
    let mut rewritten = String::new();
    let mut written = 0;
    while let Some((_, rest)) = html.split_once('<') {
        html = rest;
        let raw_text = stack.last().copied().filter(|tag| {
            [
                "script", "style", "textarea", "title", "xmp", "iframe", "noembed", "noframes",
            ]
            .iter()
            .any(|name| tag.eq_ignore_ascii_case(name))
        });
        if raw_text.is_none()
            && let Some(comment) = rest.strip_prefix("!--")
        {
            let Some((_, after)) = comment.split_once("-->") else {
                break;
            };
            html = after;
            continue;
        }
        let (name, closing) = rest.strip_prefix('/').map_or((rest, false), |s| (s, true));
        let length = name
            .bytes()
            .take_while(|b| !b.is_ascii_whitespace() && !matches!(b, b'/' | b'>' | b'<'))
            .count();
        let tag = &name[..length];
        if !tag.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
            continue;
        }
        if raw_text.is_some_and(|raw| !closing || !raw.eq_ignore_ascii_case(tag)) {
            continue;
        }
        let mut quote = None;
        let mut expect_value = false;
        let mut unquoted_value = false;
        let mut end = None;
        for (index, byte) in name[length..].bytes().enumerate() {
            if let Some(active) = quote {
                if byte == active {
                    quote = None;
                }
            } else if byte == b'>' {
                end = Some(length + index + 1);
                break;
            } else if unquoted_value {
                unquoted_value = !byte.is_ascii_whitespace();
            } else if expect_value && !byte.is_ascii_whitespace() {
                expect_value = false;
                if matches!(byte, b'\'' | b'"') {
                    quote = Some(byte);
                } else {
                    unquoted_value = true;
                }
            } else if byte == b'=' {
                expect_value = true;
            }
        }
        let Some(end) = end else {
            break;
        };
        html = &name[end..];
        if closing {
            if let Some(open) = stack
                .iter()
                .rposition(|open| open.eq_ignore_ascii_case(tag))
            {
                stack.truncate(open);
            }
            continue;
        }
        let lower = tag.to_ascii_lowercase();
        implied_end_tags(&mut stack, &lower);
        if lower == "plaintext" {
            break;
        }
        let is_void = void_element(&lower);
        if !is_void && !unquoted_value && name[..end].ends_with("/>") {
            // HTML5 ignores the slash on non-void elements. Balance XHTML before sanitizing.
            let slash = input.len() - html.len() - 2;
            rewritten.push_str(&input[written..slash]);
            rewritten.push_str("></");
            rewritten.push_str(tag);
            rewritten.push('>');
            written = slash + 2;
        } else if !is_void {
            stack.push(tag);
            if stack.len() > MAX_HTML_DEPTH {
                return None;
            }
        }
    }
    if written == 0 {
        Some(Cow::Borrowed(input))
    } else {
        rewritten.push_str(&input[written..]);
        Some(Cow::Owned(rewritten))
    }
}

fn implied_end_tags(stack: &mut Vec<&str>, tag: &str) {
    fn pop(stack: &mut Vec<&str>, end: &[&str], scope: &[&str]) -> bool {
        for (index, open) in stack.iter().enumerate().rev() {
            if end.iter().any(|tag| open.eq_ignore_ascii_case(tag)) {
                stack.truncate(index);
                return true;
            }
            if scope.iter().any(|tag| open.eq_ignore_ascii_case(tag)) {
                break;
            }
        }
        false
    }
    if matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "dd"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "li"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "search"
            | "section"
            | "table"
            | "ul"
    ) {
        pop(
            stack,
            &["p"],
            &[
                "button", "table", "td", "th", "caption", "template", "object", "applet",
                "marquee", "html",
            ],
        );
    }
    match tag {
        "li" => {
            pop(stack, &["li"], &["ol", "ul", "menu", "table", "template"]);
        }
        "dt" | "dd" => {
            pop(stack, &["dt", "dd"], &["dl", "table", "template"]);
        }
        "td" | "th" => {
            pop(stack, &["td", "th"], &["tr", "table"]);
        }
        "tr" => {
            pop(
                stack,
                &["tr", "colgroup"],
                &["thead", "tbody", "tfoot", "table"],
            );
        }
        "thead" | "tbody" | "tfoot" | "colgroup" => {
            if !pop(stack, &["thead", "tbody", "tfoot", "colgroup"], &["table"]) {
                pop(stack, &["tr"], &["table"]);
            }
        }
        "option" => {
            pop(stack, &["option"], &["optgroup", "select", "datalist"]);
        }
        "optgroup" => {
            pop(stack, &["option"], &["optgroup", "select"]);
            pop(stack, &["optgroup"], &["select"]);
        }
        _ => {}
    }
}

fn property<'a>(style: &'a str, name: &str) -> Option<&'a str> {
    style
        .split(';')
        .filter_map(|rule| rule.split_once(':'))
        .rev()
        .find(|(property, _)| property.trim().eq_ignore_ascii_case(name))
        .map(|(_, value)| value.split('!').next().unwrap_or_default().trim())
}

pub(crate) fn hidden_style(style: &str) -> bool {
    property(style, "display").is_some_and(|v| v.eq_ignore_ascii_case("none"))
        || property(style, "visibility").is_some_and(|v| v.eq_ignore_ascii_case("hidden"))
        || property(style, "opacity").is_some_and(|v| v.parse::<f32>() == Ok(0.0))
}

fn tiny(value: &str) -> bool {
    value
        .trim()
        .to_ascii_lowercase()
        .trim_end_matches("px")
        .trim()
        .parse::<f32>()
        .is_ok_and(|v| (0.0..=1.0).contains(&v))
}

pub(crate) fn raster_type(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

fn data_image(value: &str) -> Option<(String, &str)> {
    let (header, data) = value.split_once(',')?;
    let header = header.to_ascii_lowercase();
    let mime = header.strip_prefix("data:")?.strip_suffix(";base64")?;
    raster_type(mime).then(|| (mime.into(), data))
}

fn safe_data_image(value: &str) -> bool {
    let Some((mime, data)) = data_image(value) else {
        return false;
    };
    let Ok(bytes) = STANDARD
        .decode(data)
        .or_else(|_| STANDARD_NO_PAD.decode(data))
    else {
        return false;
    };
    raster_image(&mime, &bytes)
}

pub(crate) fn raster_image(mime: &str, bytes: &[u8]) -> bool {
    match mime {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(b"\xff\xd8\xff"),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        _ => false,
    }
}

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub(crate) fn unescape(mut text: &str) -> String {
    let mut decoded = String::with_capacity(text.len());
    while let Some((head, tail)) = text.split_once('&') {
        decoded.push_str(head);
        let entity_end = tail
            .bytes()
            .take(32)
            .position(|byte| !(byte.is_ascii_alphanumeric() || byte == b'#'));
        if let Some(end) = entity_end.filter(|&end| tail.as_bytes()[end] == b';') {
            add_html_token(
                &mut decoded,
                &text.as_bytes()[head.len()..head.len() + end + 2],
                false,
            );
            text = &tail[end + 1..];
        } else {
            decoded.push('&');
            text = tail;
        }
    }
    decoded.push_str(text);
    decoded
}
