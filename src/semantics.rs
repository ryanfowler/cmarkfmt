//! Compares the meaning of documents.

use std::borrow::Cow;

use pulldown_cmark::{Alignment, LinkType};

use crate::Wrap;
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
        level: usize,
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
    LinkDefinition {
        label: &'a str,
        dest: &'a str,
        title: &'a str,
    },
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
pub(crate) fn tokens<'a>(blocks: &'a [Block<'a>], wrap: Wrap) -> Vec<Token<'a>> {
    let mut writer = Writer {
        tokens: Vec::with_capacity(blocks.len() * 4),
        ignore_breaks: wrap != Wrap::Preserve,
    };
    writer.blocks(blocks);
    writer.tokens
}

struct Writer<'a> {
    tokens: Vec<Token<'a>>,
    ignore_breaks: bool,
}

impl<'a> Writer<'a> {
    fn blocks(&mut self, blocks: &'a [Block<'a>]) {
        for block in blocks {
            self.block(&block.kind);
        }
    }

    fn block(&mut self, block: &'a BlockKind<'a>) {
        match block {
            BlockKind::Paragraph { content, tight } => {
                self.leaf(
                    Token::Paragraph { tight: *tight },
                    content,
                    self.ignore_breaks,
                );
            }
            BlockKind::Heading(heading) => {
                let token = Token::Heading {
                    level: heading.level,
                    attributes: heading.attributes.as_deref(),
                };
                self.leaf(token, &heading.content, true);
            }
            BlockKind::Quote { alert, blocks } => self.container(Token::Quote(*alert), blocks),
            BlockKind::Code { info, text } => {
                // Code without a closing fence can lack the last newline.
                let text = if !text.is_empty() && !text.ends_with('\n') {
                    let mut owned = String::with_capacity(text.len() + 1);
                    owned.push_str(text);
                    owned.push('\n');
                    Cow::Owned(owned)
                } else {
                    Cow::Borrowed(text.as_ref())
                };
                let info = info.as_deref().unwrap_or_default();
                self.tokens.push(Token::CodeBlock { info, text });
            }
            BlockKind::Html(html) => self.tokens.push(Token::HtmlBlock(html.as_ref())),
            BlockKind::List(list) => {
                let start = list.numbering.as_ref().map(|numbering| numbering.start);
                self.tokens.push(Token::List { start });
                for item in &list.items {
                    let checked = item.checked;
                    self.container(Token::Item { checked }, &item.blocks);
                }
                self.tokens.push(Token::End);
            }
            BlockKind::Footnote { label, blocks } => {
                self.container(Token::Footnote(label.as_ref()), blocks);
            }
            BlockKind::DefinitionList(parts) => {
                self.tokens.push(Token::DefinitionList);
                for part in parts {
                    match part {
                        DefinitionPart::Term(content) => {
                            self.leaf(Token::Term, content, self.ignore_breaks);
                        }
                        DefinitionPart::Definition { blocks, .. } => {
                            self.container(Token::Definition, blocks);
                        }
                    }
                }
                self.tokens.push(Token::End);
            }
            BlockKind::Table(table) => {
                self.tokens.push(Token::Table(&table.alignments));
                for row in &table.rows {
                    self.tokens.push(Token::Row { extra: &row.extra });
                    for cell in &row.cells {
                        self.leaf(Token::Cell, cell, true);
                    }
                    self.tokens.push(Token::End);
                }
                self.tokens.push(Token::End);
            }
            BlockKind::Rule => self.tokens.push(Token::Rule),
            BlockKind::LinkDefinition { label, dest, title } => {
                self.tokens.push(Token::LinkDefinition {
                    label: label.as_ref(),
                    dest: dest.as_ref(),
                    title: title.as_ref(),
                });
            }
            BlockKind::Ignored(text) => self.tokens.push(Token::Ignored(text.as_ref())),
        }
    }

    fn container(&mut self, token: Token<'a>, blocks: &'a [Block<'a>]) {
        self.tokens.push(token);
        self.blocks(blocks);
        self.tokens.push(Token::End);
    }

    fn leaf(&mut self, token: Token<'a>, content: &'a [Inline<'a>], ignore_breaks: bool) {
        self.tokens.push(token);
        self.inlines(content, ignore_breaks);
        self.trim_space();
        self.tokens.push(Token::End);
    }

    fn inlines(&mut self, content: &'a [Inline<'a>], ignore_breaks: bool) {
        for inline in content {
            let token = match inline {
                Inline::Text { value, .. } => {
                    self.text(value.as_ref());
                    continue;
                }
                Inline::SoftBreak if ignore_breaks => {
                    self.text(" ");
                    continue;
                }
                Inline::Span { kind, content, .. } => {
                    self.tokens.push(Token::Span(*kind));
                    self.inlines(content, ignore_breaks);
                    Token::End
                }
                Inline::Link(link) => {
                    self.tokens.push(Token::Link {
                        image: link.image,
                        kind: link.kind,
                        dest: link.dest.as_ref(),
                        title: link.title.as_ref(),
                        label: link.label.as_ref(),
                    });
                    self.inlines(&link.content, ignore_breaks);
                    Token::End
                }
                Inline::SoftBreak => {
                    self.trim_space();
                    Token::SoftBreak
                }
                Inline::HardBreak { .. } => {
                    self.trim_space();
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
            self.tokens.push(token);
        }
    }

    /// Adds text. A run of whitespace is the same as one space.
    fn text(&mut self, value: &'a str) {
        if let Some(Token::Text(existing)) = self.tokens.last_mut() {
            if value.is_empty()
                || (existing.ends_with(' ')
                    && value.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\n')))
            {
                return;
            }
            push_collapsed(existing.to_mut(), value);
            return;
        }
        if is_collapsed_text(value) {
            self.tokens.push(Token::Text(Cow::Borrowed(value)));
            return;
        }
        let mut owned = String::with_capacity(value.len());
        push_collapsed(&mut owned, value);
        self.tokens.push(Token::Text(Cow::Owned(owned)));
    }

    /// Removes a space at the end of a line.
    fn trim_space(&mut self) {
        if let Some(Token::Text(text)) = self.tokens.last_mut() {
            match text {
                Cow::Borrowed(s) => *s = s.trim_end_matches(' '),
                Cow::Owned(s) => s.truncate(s.trim_end_matches(' ').len()),
            }
            if text.is_empty() {
                self.tokens.pop();
            }
        }
    }
}

/// Returns true if `value` has no `\t`, `\n`, or consecutive spaces (`"  "`).
#[inline]
fn is_collapsed_text(value: &str) -> bool {
    let mut prev_space = false;
    for &b in value.as_bytes() {
        match b {
            b' ' => {
                if prev_space {
                    return false;
                }
                prev_space = true;
            }
            b'\t' | b'\n' => return false,
            _ => prev_space = false,
        }
    }
    true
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
