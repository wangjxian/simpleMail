use std::{
    collections::{BTreeMap, HashSet},
    fmt::Write,
    ops::Range,
};

use lol_html::{HtmlRewriter, Settings, element};
use serde::{Deserialize, Serialize};

use crate::html::{escape, hidden_style, sanitize, unescape, void_element};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct InlineTagSpec {
    pub tag_name: String,
    pub attributes: BTreeMap<String, String>,
    pub is_void: bool,
    #[serde(default)]
    pub original_content: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub enum BlockSegment {
    Text(String),
    OpenTag(u32),
    CloseTag(u32),
    VoidTag(u32),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct TranslationBlock {
    pub id: u32,
    pub original_html: String,
    pub template: String,
    pub tags: BTreeMap<u32, InlineTagSpec>,
    pub plain_segments: Vec<BlockSegment>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct RehydrateResult {
    pub html: String,
    pub used_fallback: bool,
}

const BLOCKS: &[&str] = &[
    "p",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "li",
    "blockquote",
    "td",
    "th",
    "div",
    "center",
];

fn is_inline(tag: &str) -> bool {
    matches!(
        tag,
        "a" | "b"
            | "strong"
            | "i"
            | "em"
            | "u"
            | "s"
            | "del"
            | "font"
            | "code"
            | "span"
            | "sub"
            | "sup"
            | "small"
            | "br"
            | "img"
    )
}

#[derive(Default)]
struct Node {
    name: String,
    attrs: BTreeMap<String, String>,
    open: Range<usize>,
    end: usize,
    close: usize,
    children: Vec<usize>,
    structural: bool,
}

impl Node {
    fn hidden(&self) -> bool {
        self.attrs.contains_key("hidden")
            || self
                .attrs
                .get("style")
                .is_some_and(|style| hidden_style(style))
    }
}

#[derive(Default)]
struct Run {
    tags: BTreeMap<u32, InlineTagSpec>,
    segments: Vec<BlockSegment>,
    visible_text: bool,
}

impl Run {
    fn add_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let text = unescape(text);
        self.visible_text |= text.chars().any(|c| {
            !c.is_whitespace()
                && !c.is_control()
                && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{feff}')
        });
        if let Some(BlockSegment::Text(previous)) = self.segments.last_mut() {
            previous.push_str(&text);
        } else {
            self.segments.push(BlockSegment::Text(text));
        }
    }

    fn add_inline(&mut self, html: &str, nodes: &[Node], node: &Node) {
        let id = self.tags.len() as u32;
        let protected = node.name == "code" || node.hidden();
        let is_void = protected || void_element(&node.name);
        self.tags.insert(
            id,
            InlineTagSpec {
                tag_name: node.name.clone(),
                attributes: node.attrs.clone(),
                is_void,
                original_content: protected.then(|| html[node.open.end..node.close].to_owned()),
            },
        );
        if is_void {
            self.segments.push(BlockSegment::VoidTag(id));
        } else {
            self.segments.push(BlockSegment::OpenTag(id));
            let mut start = node.open.end;
            for child in node.children.iter().map(|&index| &nodes[index]) {
                self.add_text(&html[start..child.open.start]);
                self.add_inline(html, nodes, child);
                start = child.end;
            }
            self.add_text(&html[start..node.close]);
            self.segments.push(BlockSegment::CloseTag(id));
        }
    }
}

struct Segmentation<'a> {
    html: &'a str,
    nodes: Vec<Node>,
    edits: Vec<(usize, String)>,
    blocks: Vec<TranslationBlock>,
}

impl Segmentation<'_> {
    fn visit(&mut self, index: usize, inside_text_block: bool) {
        let node = &self.nodes[index];
        if node.hidden() || matches!(node.name.as_str(), "pre" | "code") {
            return;
        }
        let is_block = BLOCKS.contains(&node.name.as_str());
        let has_blocks = node
            .children
            .iter()
            .any(|&child| self.nodes[child].structural);
        let wrap_runs = index == 0 || is_block || inside_text_block && is_inline(&node.name);
        let children = node.children.clone();
        let end = node.close;
        let mut start = node.open.end;
        let mut run = Run::default();
        let mut cursor = start;
        for child in children {
            let node = &self.nodes[child];
            let open = node.open.start;
            let end = node.end;
            if node.structural {
                if wrap_runs {
                    run.add_text(&self.html[cursor..open]);
                    self.add_block(start..open, None, std::mem::take(&mut run));
                }
                self.visit(child, wrap_runs);
                start = end;
            } else if wrap_runs {
                run.add_text(&self.html[cursor..open]);
                run.add_inline(self.html, &self.nodes, node);
            }
            cursor = end;
        }
        if wrap_runs {
            run.add_text(&self.html[cursor..end]);
            let attr = (is_block && !has_blocks).then(|| self.nodes[index].open.end - 1);
            self.add_block(start..end, attr, run);
        }
    }

    fn add_block(&mut self, range: Range<usize>, attr: Option<usize>, run: Run) {
        if !run.visible_text {
            return;
        }
        let id = self.blocks.len() as u32;
        if let Some(offset) = attr {
            self.edits.push((offset, format!(" data-sm-blk=\"{id}\"")));
        } else {
            self.edits
                .push((range.start, format!("<span data-sm-blk=\"{id}\">")));
            self.edits.push((range.end, "</span>".into()));
        }
        let mut template = String::new();
        for segment in &run.segments {
            match segment {
                BlockSegment::Text(text) => template.push_str(&escape(text)),
                BlockSegment::OpenTag(id) => write!(template, "<t{id}>").unwrap(),
                BlockSegment::CloseTag(id) => write!(template, "</t{id}>").unwrap(),
                BlockSegment::VoidTag(id) => write!(template, "<t{id}/>").unwrap(),
            }
        }
        self.blocks.push(TranslationBlock {
            id,
            original_html: self.html[range].into(),
            template,
            tags: run.tags,
            plain_segments: run.segments,
        });
    }
}

pub(crate) fn segment(html: &str) -> (String, Vec<TranslationBlock>) {
    let mut starts = Vec::new();
    let mut rewriter = HtmlRewriter::new(
        Settings {
            element_content_handlers: vec![element!("*", |el| {
                let name = el.tag_name();
                starts.push(Node {
                    structural: !is_inline(&name),
                    name,
                    attrs: el
                        .attributes()
                        .iter()
                        .map(|a| (a.name(), unescape(&a.value())))
                        .collect(),
                    open: el.source_location().bytes(),
                    ..Node::default()
                });
                Ok(())
            })],
            ..Settings::default()
        },
        |_: &[u8]| {},
    );
    if rewriter
        .write(html.as_bytes())
        .and_then(|()| rewriter.end())
        .is_err()
    {
        return (html.into(), Vec::new());
    }
    // Ammonia serializes a balanced fragment and escapes angle brackets in text.
    let mut nodes = vec![Node {
        close: html.len(),
        ..Node::default()
    }];
    let mut stack = vec![0];
    let mut starts = starts.into_iter().peekable();
    let mut cursor = 0;
    while let Some(relative) = html[cursor..].find('<') {
        let offset = cursor + relative;
        if starts.peek().is_some_and(|node| node.open.start == offset) {
            let mut node = starts.next().unwrap();
            let index = nodes.len();
            nodes[*stack.last().unwrap()].children.push(index);
            cursor = node.open.end;
            if void_element(&node.name) {
                node.close = cursor;
                node.end = cursor;
            } else {
                stack.push(index);
            }
            nodes.push(node);
            continue;
        }
        let closing = html[offset..]
            .strip_prefix("</")
            .and_then(|text| text.split_once('>'));
        let Some((tag, _)) = closing else {
            return (html.into(), Vec::new());
        };
        let Some(index) = stack
            .pop()
            .filter(|&index| index != 0 && nodes[index].name == tag)
        else {
            return (html.into(), Vec::new());
        };
        cursor = offset + tag.len() + 3;
        nodes[index].close = offset;
        nodes[index].end = cursor;
        if nodes[index].structural {
            nodes[*stack.last().unwrap()].structural = true;
        }
    }
    if stack.len() != 1 || starts.next().is_some() {
        return (html.into(), Vec::new());
    }
    let mut segmentation = Segmentation {
        html,
        nodes,
        edits: Vec::new(),
        blocks: Vec::new(),
    };
    segmentation.visit(0, false);
    let mut rendered = String::with_capacity(html.len());
    let mut cursor = 0;
    for (offset, edit) in segmentation.edits {
        rendered.push_str(&html[cursor..offset]);
        rendered.push_str(&edit);
        cursor = offset;
    }
    rendered.push_str(&html[cursor..]);
    (rendered, segmentation.blocks)
}

#[derive(Clone, Copy)]
enum Token {
    Open,
    Close,
    Void,
}

fn token(text: &str) -> Option<(usize, Option<u32>, Token)> {
    let rest = text.strip_prefix('<')?;
    let (rest, closing) = rest
        .strip_prefix('/')
        .map_or((rest, false), |rest| (rest, true));
    let rest = rest.strip_prefix('t')?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let (number, suffix) = rest.split_at(digits);
    let (kind, length) = if !closing && suffix.starts_with("/>") {
        (Token::Void, 2)
    } else if suffix.starts_with('>') {
        (if closing { Token::Close } else { Token::Open }, 1)
    } else {
        return None;
    };
    let id = number
        .parse()
        .ok()
        .filter(|_: &u32| digits == 1 || !number.starts_with('0'));
    Some((2 + usize::from(closing) + digits + length, id, kind))
}

pub fn rehydrate_tagged_translation(block: &TranslationBlock, translated: &str) -> RehydrateResult {
    let mut text = translated;
    let mut parents = BTreeMap::new();
    let mut stack = Vec::new();
    for segment in &block.plain_segments {
        match *segment {
            BlockSegment::OpenTag(id) => {
                parents.insert(id, stack.last().copied());
                stack.push(id);
            }
            BlockSegment::VoidTag(id) => {
                parents.insert(id, stack.last().copied());
            }
            BlockSegment::CloseTag(_) => {
                stack.pop();
            }
            BlockSegment::Text(_) => {}
        }
    }
    stack.clear();
    let mut seen = HashSet::new();
    let mut valid = true;
    let mut html = String::new();
    while let Some(start) = text.find('<') {
        let escaped = escape(&unescape(&text[..start]));
        html.push_str(&escaped);
        text = &text[start..];
        let Some((length, id, kind)) = token(text) else {
            html.push_str("&lt;");
            text = &text[1..];
            continue;
        };
        text = &text[length..];
        let Some((id, tag)) = id.and_then(|id| Some((id, block.tags.get(&id)?))) else {
            valid = false;
            continue;
        };
        match kind {
            Token::Open | Token::Void => {
                valid &= seen.insert(id)
                    && parents.get(&id) == Some(&stack.last().copied())
                    && tag.is_void == matches!(kind, Token::Void);
                if matches!(kind, Token::Open) {
                    stack.push(id);
                }
                write_tag(&mut html, tag, false);
            }
            Token::Close => {
                valid &= !tag.is_void && stack.pop() == Some(id);
                write_tag(&mut html, tag, true);
            }
        }
    }
    let escaped = escape(&unescape(text));
    valid &= stack.is_empty() && seen.len() == block.tags.len();
    if !valid {
        return finish(block, &fallback_translation(block, translated), true);
    }
    html.push_str(&escaped);
    finish(block, &html, false)
}

fn fallback_translation(block: &TranslationBlock, mut input: &str) -> String {
    let mut seen = HashSet::new();
    let mut out = String::new();
    while let Some((text, suffix)) = input.split_once('<') {
        out.push_str(&fallback_text(text));
        if let Some((_, Some(id), Token::Void)) = token(&input[text.len()..])
            && let Some(tag) = block.tags.get(&id).filter(|tag| tag.is_void)
            && seen.insert(id)
        {
            write_tag(&mut out, tag, false);
        }
        if let Some(rest) = after_placeholder(suffix) {
            input = rest;
        } else {
            out.push_str("&lt;");
            input = suffix;
        }
    }
    out.push_str(&fallback_text(input));
    out
}

fn after_placeholder(suffix: &str) -> Option<&str> {
    let token = suffix.strip_prefix('/').unwrap_or(suffix).trim_start();
    if let [b't' | b'T', digit, ..] = token.as_bytes()
        && digit.is_ascii_digit()
        && let Some(end) = token.find(['<', '>'])
        && token.as_bytes()[end] == b'>'
    {
        return Some(&token[end + 1..]);
    }
    None
}

fn fallback_text(text: &str) -> String {
    let decoded = unescape(text);
    let mut input = decoded.as_str();
    let mut out = String::new();
    while let Some((text, suffix)) = input.split_once('<') {
        out.push_str(&escape(text));
        if let Some(rest) = after_placeholder(suffix) {
            input = rest;
        } else {
            out.push_str("&lt;");
            input = suffix;
        }
    }
    out.push_str(&escape(input));
    out
}

pub fn rehydrate_plain_segments(
    block: &TranslationBlock,
    translated_texts: &[String],
) -> RehydrateResult {
    let mut texts = translated_texts.iter();
    let mut html = String::new();
    for segment in &block.plain_segments {
        let (id, closing) = match *segment {
            BlockSegment::Text(_) => {
                let Some(text) = texts.next() else {
                    return finish(block, &escape(&translated_texts.concat()), true);
                };
                html.push_str(&escape(text));
                continue;
            }
            BlockSegment::OpenTag(id) | BlockSegment::VoidTag(id) => (id, false),
            BlockSegment::CloseTag(id) => (id, true),
        };
        if let Some(tag) = block.tags.get(&id) {
            write_tag(&mut html, tag, closing);
        }
    }
    if texts.next().is_some() {
        return finish(block, &escape(&translated_texts.concat()), true);
    }
    finish(block, &html, false)
}

fn write_tag(html: &mut String, tag: &InlineTagSpec, closing: bool) {
    if !is_inline(&tag.tag_name) {
        return;
    }
    if closing {
        write!(html, "</{}>", tag.tag_name).unwrap();
    } else {
        write!(html, "<{}", tag.tag_name).unwrap();
        for (name, value) in &tag.attributes {
            if name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                write!(html, " {name}=\"{}\"", escape(value)).unwrap();
            }
        }
        html.push('>');
        if tag.is_void && !void_element(&tag.tag_name) {
            if let Some(content) = &tag.original_content {
                html.push_str(content);
            }
            write!(html, "</{}>", tag.tag_name).unwrap();
        }
    }
}

fn finish(block: &TranslationBlock, html: &str, used_fallback: bool) -> RehydrateResult {
    RehydrateResult {
        html: sanitize_translation_html(block, html),
        used_fallback,
    }
}

pub fn sanitize_translation_html(block: &TranslationBlock, html: &str) -> String {
    let cids = block
        .original_html
        .split("sm-cid://")
        .skip(1)
        .filter_map(|suffix| {
            let key = suffix.get(..64)?;
            key.bytes()
                .all(|b| b.is_ascii_hexdigit())
                .then(|| key.to_owned())
        })
        .collect();
    sanitize(html, cids)
}
