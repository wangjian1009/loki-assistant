//! RSS 正文只把可翻译的文本送进模型，链接、图片和代码留在本地。
//! 原文始终直接使用 Elfeed 的内容，译文视图仅重建受支持的排版标记。
use std::cell::RefCell;

use html5ever::tokenizer::{
    BufferQueue, CharacterTokens, EndTag, Tag, TagToken, Token, TokenSink, TokenSinkResult,
    Tokenizer,
};

use super::super::RssEntry;
use crate::translation::Segment;

#[derive(Default)]
pub(super) struct Document {
    pub segments: Vec<Segment>,
    title: usize,
    blocks: Vec<Block>,
}

#[derive(Default)]
struct Block {
    pieces: Vec<Piece>,
}

enum Piece {
    Local(String),
    Text(usize),
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

impl Document {
    pub fn new(article: &RssEntry) -> Self {
        let mut parser = Parser::default();
        parser.doc.segment("title", article.summary.title.trim());
        parser.doc.title = parser.doc.segments.len();
        let body = article.content.as_deref().unwrap_or_default();
        if article.content_type.as_deref() == Some("text/plain") {
            for line in body.lines() {
                parser.text.push_str(line);
                parser.boundary("<br>");
            }
        } else {
            let input = BufferQueue::default();
            input.push_back(body.into());
            let tokenizer = Tokenizer::new(Sink(RefCell::new(parser)), Default::default());
            let _ = tokenizer.feed(&input);
            tokenizer.end();
            parser = tokenizer.sink.0.into_inner();
        }
        parser.boundary("");
        parser.doc
    }

    fn segment(&mut self, kind: &'static str, mut text: &str) {
        // 控制每段的 UTF-8 字节数，长段优先沿句末或空白切开。
        while !text.is_empty() {
            let mut end = text.floor_char_boundary(6000);
            if end < text.len()
                && let Some((i, c)) = text[..end]
                    .char_indices()
                    .rev()
                    .find(|(i, c)| *i > end / 2 && (c.is_whitespace() || ".!?。！？".contains(*c)))
            {
                end = i + c.len_utf8();
            }
            if text[..end].trim().is_empty() {
                text = &text[end..];
                continue;
            }
            self.segments.push(Segment {
                id: self.segments.len().to_string(),
                kind,
                text: text[..end].to_owned(),
            });
            text = &text[end..];
        }
    }

    pub fn foreign(&self) -> bool {
        let mut han = 0;
        let mut other = 0;
        for c in self
            .segments
            .iter()
            .flat_map(|s| s.text.chars())
            .filter(|c| c.is_alphabetic())
            .take(4096)
        {
            match c {
                '一'..='鿿' | '㐀'..='䶿' => han += 1,
                'ぁ'..='ヿ' | '가'..='힣' => return true,
                _ => other += 1,
            }
        }
        other > han * 2
    }

    pub fn title(&self, translations: &[String]) -> Option<String> {
        (self.title > 0 && translations[..self.title].iter().all(|s| !s.is_empty()))
            .then(|| translations[..self.title].concat())
    }

    pub fn html(&self, translations: &[String], bilingual: bool) -> String {
        let mut html = String::new();
        for block in &self.blocks {
            let mut original = String::new();
            let mut translated = String::new();
            let mut changed = false;
            for piece in &block.pieces {
                match piece {
                    Piece::Local(markup) => {
                        original.push_str(markup);
                        translated.push_str(markup);
                    }
                    Piece::Text(i) => {
                        let source = &self.segments[*i].text;
                        let text = &translations[*i];
                        original.push_str(&escape(source));
                        changed |= !text.is_empty() && text != source;
                        translated.push_str(&escape(if text.is_empty() { source } else { text }));
                    }
                }
            }
            if bilingual && changed {
                html.push_str("<span class=\"rss-original\">");
                html.push_str(&original);
                html.push_str("</span>");
            }
            html.push_str(&translated);
        }
        html
    }
}

#[derive(Default)]
struct Parser {
    doc: Document,
    block: Block,
    text: String,
    skip: Vec<String>,
    code: usize,
    heading: bool,
}

impl Parser {
    fn flush_text(&mut self) {
        let text = std::mem::take(&mut self.text);
        let trimmed = text.trim();
        let pieces = &mut self.block.pieces;
        if self.code > 0
            || !trimmed.chars().any(char::is_alphabetic)
            || trimmed.starts_with("https://")
            || trimmed.starts_with("http://")
        {
            if !text.is_empty() {
                pieces.push(Piece::Local(escape(&text)));
            }
            return;
        }
        if trimmed.len() != text.trim_end().len() {
            pieces.push(Piece::Local(" ".into()));
        }
        let start = self.doc.segments.len();
        self.doc
            .segment(if self.heading { "heading" } else { "paragraph" }, trimmed);
        pieces.extend((start..self.doc.segments.len()).map(Piece::Text));
        if trimmed.len() != text.trim_start().len() {
            pieces.push(Piece::Local(" ".into()));
        }
    }

    fn boundary(&mut self, markup: &str) {
        self.flush_text();
        if !self.block.pieces.is_empty() {
            self.doc.blocks.push(std::mem::take(&mut self.block));
        }
        if !markup.is_empty() {
            self.doc.blocks.push(Block {
                pieces: vec![Piece::Local(markup.to_owned())],
            });
        }
    }

    fn tag(&mut self, tag: Tag) {
        let name = tag.name.as_ref();
        let end = tag.kind == EndTag;
        let void = matches!(
            name,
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
                | "source"
                | "track"
                | "wbr"
        );
        if end && self.skip.last().is_some_and(|t| t == name) {
            self.skip.pop();
            return;
        }
        if !self.skip.is_empty()
            || matches!(
                name,
                "head"
                    | "style"
                    | "script"
                    | "template"
                    | "noscript"
                    | "iframe"
                    | "form"
                    | "svg"
                    | "math"
                    | "nav"
            )
            || tag.attrs.iter().any(|a| {
                &*a.name.local == "hidden"
                    || (&*a.name.local == "aria-hidden" && a.value.as_ref() == "true")
            })
        {
            if !void
                && !end
                && !tag.self_closing
                && (self.skip.is_empty() || self.skip.last().is_some_and(|t| t == name))
            {
                self.skip.push(name.to_owned());
            }
            return;
        }
        let inline = matches!(
            name,
            "a" | "strong"
                | "b"
                | "em"
                | "i"
                | "s"
                | "u"
                | "code"
                | "small"
                | "sup"
                | "sub"
                | "kbd"
        );
        let heading = matches!(name, "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
        if !inline
            && !heading
            && !matches!(
                name,
                "p" | "div"
                    | "section"
                    | "article"
                    | "br"
                    | "hr"
                    | "pre"
                    | "blockquote"
                    | "ol"
                    | "ul"
                    | "li"
                    | "img"
                    | "figure"
                    | "figcaption"
                    | "table"
                    | "thead"
                    | "tbody"
                    | "tr"
                    | "th"
                    | "td"
            )
        {
            return;
        }
        self.flush_text();
        let mut markup = if end {
            format!("</{name}>")
        } else {
            format!("<{name}>")
        };
        if !end && matches!(name, "a" | "img") {
            let key = if name == "a" { "href" } else { "src" };
            if let Some(attr) = tag.attrs.iter().find(|a| &*a.name.local == key) {
                let url = attr.value.trim();
                if reqwest::Url::parse(url).map_or_else(
                    |_| !url.contains(':'),
                    |u| {
                        matches!(u.scheme(), "http" | "https")
                            && u.username().is_empty()
                            && u.password().is_none()
                    },
                ) {
                    markup = format!("<{name} {key}=\"{}\">", escape(url));
                }
            }
        }
        if heading {
            self.heading = !end;
        }
        if matches!(name, "code" | "pre" | "kbd") {
            self.code = if end {
                self.code.saturating_sub(1)
            } else {
                self.code + 1
            };
        }
        if inline {
            self.block.pieces.push(Piece::Local(markup));
        } else {
            self.boundary(&markup);
        }
    }
}

struct Sink(RefCell<Parser>);

impl TokenSink for Sink {
    type Handle = ();
    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
        let mut parser = self.0.borrow_mut();
        match token {
            CharacterTokens(text) if parser.skip.is_empty() => parser.text.push_str(&text),
            TagToken(tag) => {
                let raw = tag.kind != EndTag
                    && matches!(tag.name.as_ref(), "script" | "style" | "iframe");
                parser.tag(tag);
                if raw {
                    return TokenSinkResult::RawData(html5ever::tokenizer::states::Rawtext);
                }
            }
            _ => {}
        }
        TokenSinkResult::Continue
    }
}
