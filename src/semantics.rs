//! Compares the meaning of documents.

use std::borrow::Cow;

use pulldown_cmark::{Alignment, LinkType};

use crate::Wrap;
use crate::escape::has_single_spaces;
use crate::tree::*;

/// A unit of meaning. Two documents are equivalent if their tokens are equal.
///
/// Tokens exclude style, for example markers, escapes, and indentation.
#[derive(Debug, PartialEq)]
pub(crate) enum Token<'a> {
    Paragraph {
        tight: bool,
    },
    Heading {
        level: u8,
        attributes: Option<&'a str>,
    },
    Quote(Option<&'static str>),
    CodeBlock {
        info: &'a str,
        text: Cow<'a, str>,
    },
    HtmlBlock(&'a str),
    List {
        start: Option<u64>,
    },
    Item {
        checked: Option<bool>,
    },
    Footnote(&'a str),
    DefinitionList,
    Term,
    Definition,
    Table(&'a [Alignment]),
    Row {
        extra: &'a [Cow<'a, str>],
    },
    Cell,
    Rule,
    LinkDefinition(&'a LinkDefinition<'a>),
    Ignored(&'a str),
    Text(Cow<'a, str>),
    Code(&'a str),
    Html(Cow<'a, str>),
    Math {
        display: bool,
        text: Cow<'a, str>,
    },
    FootnoteReference(&'a str),
    SoftBreak,
    HardBreak,
    Span(SpanKind),
    Link {
        image: bool,
        kind: LinkType,
        dest: &'a str,
        title: &'a str,
        label: &'a str,
    },
    /// The end of the most recent token that contains other tokens.
    End,
}

/// Returns the meaning of a document. If `wrap` permits new line breaks in
/// paragraphs, a soft line break is the same as a space.
pub(crate) fn tokens<'a>(tree: &'a Tree<'a>, wrap: Wrap) -> Vec<Token<'a>> {
    let mut writer = Writer {
        tree,
        sink: CollectSink(Vec::with_capacity(
            (tree.blocks.len() + tree.inlines.len()) * 2,
        )),
        ignore_breaks: wrap != Wrap::Preserve,
    };
    writer.blocks(&tree.blocks);
    writer.sink.0
}

/// Returns true if `tree` has the same meaning as `expected`.
pub(crate) fn matches(tree: &Tree<'_>, wrap: Wrap, expected: &[Token<'_>]) -> bool {
    let mut writer = Writer {
        tree,
        sink: MatchSink {
            expected,
            index: 0,
            pending_text: None,
            ok: true,
        },
        ignore_breaks: wrap != Wrap::Preserve,
    };
    writer.blocks(&tree.blocks);
    writer.sink.flush_text();
    writer.sink.ok && writer.sink.index == writer.sink.expected.len()
}

trait Sink<'a> {
    fn is_ok(&self) -> bool;
    fn push(&mut self, token: Token<'a>);
    fn text(&mut self, value: &'a str);
    fn trim_space(&mut self);
}

struct CollectSink<'a>(Vec<Token<'a>>);

impl<'a> Sink<'a> for CollectSink<'a> {
    #[inline]
    fn is_ok(&self) -> bool {
        true
    }

    #[inline]
    fn push(&mut self, token: Token<'a>) {
        self.0.push(token);
    }

    /// Adds text. A run of whitespace is the same as one space.
    fn text(&mut self, value: &'a str) {
        if let Some(Token::Text(existing)) = self.0.last_mut() {
            if value.is_empty()
                || (existing.ends_with(' ')
                    && value.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\n')))
            {
                return;
            }
            push_collapsed(existing.to_mut(), value);
            return;
        }
        if has_single_spaces(value) {
            self.0.push(Token::Text(Cow::Borrowed(value)));
            return;
        }
        let mut owned = String::with_capacity(value.len());
        push_collapsed(&mut owned, value);
        self.0.push(Token::Text(Cow::Owned(owned)));
    }

    /// Removes a space at the end of a line.
    fn trim_space(&mut self) {
        if let Some(Token::Text(text)) = self.0.last_mut() {
            match text {
                Cow::Borrowed(s) => *s = s.trim_end_matches(' '),
                Cow::Owned(s) => s.truncate(s.trim_end_matches(' ').len()),
            }
            if text.is_empty() {
                self.0.pop();
            }
        }
    }
}

struct MatchSink<'a, 'e> {
    expected: &'e [Token<'e>],
    index: usize,
    pending_text: Option<Cow<'a, str>>,
    ok: bool,
}

impl<'a> MatchSink<'a, '_> {
    #[inline]
    fn flush_text(&mut self) {
        if let Some(text) = self.pending_text.take() {
            match self.expected.get(self.index) {
                Some(Token::Text(expected)) if expected.as_ref() == text.as_ref() => {
                    self.index += 1;
                }
                _ => self.ok = false,
            }
        }
    }
}

impl<'a> Sink<'a> for MatchSink<'a, '_> {
    #[inline]
    fn is_ok(&self) -> bool {
        self.ok
    }

    #[inline]
    fn push(&mut self, token: Token<'a>) {
        self.flush_text();
        if !self.ok {
            return;
        }
        match self.expected.get(self.index) {
            Some(expected) if *expected == token => self.index += 1,
            _ => self.ok = false,
        }
    }

    fn text(&mut self, value: &'a str) {
        if let Some(existing) = &mut self.pending_text {
            if value.is_empty()
                || (existing.ends_with(' ')
                    && value.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\n')))
            {
                return;
            }
            push_collapsed(existing.to_mut(), value);
            return;
        }
        if has_single_spaces(value) {
            self.pending_text = Some(Cow::Borrowed(value));
            return;
        }
        let mut owned = String::with_capacity(value.len());
        push_collapsed(&mut owned, value);
        self.pending_text = Some(Cow::Owned(owned));
    }

    fn trim_space(&mut self) {
        if let Some(text) = &mut self.pending_text {
            match text {
                Cow::Borrowed(s) => *s = s.trim_end_matches(' '),
                Cow::Owned(s) => s.truncate(s.trim_end_matches(' ').len()),
            }
            if text.is_empty() {
                self.pending_text = None;
            }
        }
    }
}

struct Writer<'a, S> {
    tree: &'a Tree<'a>,
    sink: S,
    ignore_breaks: bool,
}

impl<'a, S: Sink<'a>> Writer<'a, S> {
    fn blocks(&mut self, blocks: &'a [Block<'a>]) {
        for (block, children) in siblings(blocks) {
            if !self.sink.is_ok() {
                return;
            }
            self.block(&block.kind, children);
        }
    }

    fn block(&mut self, block: &'a BlockKind<'a>, children: &'a [Block<'a>]) {
        match block {
            BlockKind::Paragraph { content, tight } => {
                let token = Token::Paragraph { tight: *tight };
                self.leaf(token, *content, self.ignore_breaks);
            }
            BlockKind::Heading {
                level,
                content,
                attributes,
                ..
            } => {
                let token = Token::Heading {
                    level: *level,
                    attributes: attributes.as_deref(),
                };
                self.leaf(token, *content, true);
            }
            BlockKind::Quote { alert } => self.container(Token::Quote(*alert), children),
            BlockKind::Code { info, text } => {
                // Code without a closing fence can lack the last newline.
                let text = if !text.is_empty() && !text.ends_with('\n') {
                    Cow::Owned(format!("{text}\n"))
                } else {
                    Cow::Borrowed(text.as_ref())
                };
                let info = info.unwrap_or_default();
                self.sink.push(Token::CodeBlock { info, text });
            }
            BlockKind::Html(html) => self.sink.push(Token::HtmlBlock(html)),
            BlockKind::List { numbering, .. } => {
                let start = numbering.map(|numbering| numbering.start);
                self.container(Token::List { start }, children);
            }
            BlockKind::Item { checked } => {
                self.container(Token::Item { checked: *checked }, children);
            }
            BlockKind::Footnote { label } => self.container(Token::Footnote(label), children),
            BlockKind::DefinitionList => self.container(Token::DefinitionList, children),
            BlockKind::Term(content) => self.leaf(Token::Term, *content, self.ignore_breaks),
            BlockKind::Definition => self.container(Token::Definition, children),
            BlockKind::Table { alignments } => self.container(Token::Table(alignments), children),
            BlockKind::Row { extra } => self.container(Token::Row { extra }, children),
            BlockKind::Cell(content) => self.leaf(Token::Cell, *content, true),
            BlockKind::Rule => self.sink.push(Token::Rule),
            BlockKind::LinkDefinition(definition) => {
                self.sink.push(Token::LinkDefinition(definition));
            }
            BlockKind::Ignored(text) => self.sink.push(Token::Ignored(text)),
        }
    }

    fn container(&mut self, token: Token<'a>, blocks: &'a [Block<'a>]) {
        self.sink.push(token);
        if !self.sink.is_ok() {
            return;
        }
        self.blocks(blocks);
        self.sink.push(Token::End);
    }

    fn leaf(&mut self, token: Token<'a>, content: Content, ignore_breaks: bool) {
        self.sink.push(token);
        if !self.sink.is_ok() {
            return;
        }
        self.inlines(self.tree.content(content), ignore_breaks);
        self.sink.trim_space();
        self.sink.push(Token::End);
    }

    fn inlines(&mut self, content: &'a [Inline<'a>], ignore_breaks: bool) {
        for (inline, children) in siblings(content) {
            if !self.sink.is_ok() {
                return;
            }
            let token = match inline {
                Inline::Text { value, .. } => {
                    self.sink.text(&self.tree.values[*value as usize]);
                    continue;
                }
                Inline::SoftBreak if ignore_breaks => {
                    self.sink.text(" ");
                    continue;
                }
                Inline::Span { kind, .. } => {
                    self.sink.push(Token::Span(*kind));
                    self.inlines(children, ignore_breaks);
                    Token::End
                }
                Inline::Link { index, .. } => {
                    let link = &self.tree.links[*index as usize];
                    self.sink.push(Token::Link {
                        image: link.image,
                        kind: link.kind,
                        dest: link.dest.as_ref(),
                        title: link.title.as_ref(),
                        label: link.label.as_ref(),
                    });
                    self.inlines(children, ignore_breaks);
                    Token::End
                }
                Inline::SoftBreak => {
                    self.sink.trim_space();
                    Token::SoftBreak
                }
                Inline::HardBreak { .. } => {
                    self.sink.trim_space();
                    Token::HardBreak
                }
                Inline::Code { text, .. } => Token::Code(text.as_ref()),
                Inline::Html(html) => Token::Html(trim_lines(html.as_ref())),
                Inline::Math { display, text } => Token::Math {
                    display: *display,
                    text: trim_lines(text.as_ref()),
                },
                Inline::FootnoteReference(label) => Token::FootnoteReference(label.as_ref()),
            };
            self.sink.push(token);
        }
    }
}

/// Appends `value` to `out`, collapsing runs of `' '`, `'\t'`, and `'\n'` into
/// a single `' '`.
fn push_collapsed(out: &mut String, value: &str) {
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && !matches!(bytes[i], b' ' | b'\t' | b'\n') {
            i += 1;
        }
        if i > start {
            out.push_str(&value[start..i]);
        }
        if i < bytes.len() {
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n') {
                i += 1;
            }
            if !out.ends_with(' ') {
                out.push(' ');
            }
        }
    }
}

/// Removes the indentation of each line. It has no meaning in inline content.
fn trim_lines(text: &str) -> Cow<'_, str> {
    if !text.contains('\n') {
        return Cow::Borrowed(text.trim_matches([' ', '\t']));
    }
    let mut output = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            output.push('\n');
        }
        output.push_str(line.trim_matches([' ', '\t']));
    }
    Cow::Owned(output)
}
