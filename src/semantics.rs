//! Compares the meaning of documents.

use pulldown_cmark::{Alignment, LinkType};

use crate::Wrap;
use crate::tree::*;

/// A unit of meaning. Two documents are equivalent if their tokens are equal.
///
/// Tokens exclude style, for example markers, escapes, and indentation.
#[derive(Debug, PartialEq)]
pub(crate) enum Token {
    Paragraph {
        tight: bool,
    },
    Heading {
        level: usize,
        attributes: Option<String>,
    },
    Quote(Option<&'static str>),
    CodeBlock {
        info: String,
        text: String,
    },
    HtmlBlock(String),
    List {
        start: Option<u64>,
    },
    Item {
        checked: Option<bool>,
    },
    Footnote(String),
    DefinitionList,
    Term,
    Definition,
    Table(Vec<Alignment>),
    Row {
        extra: Vec<String>,
    },
    Cell,
    Rule,
    LinkDefinition {
        label: String,
        dest: String,
        title: String,
    },
    Ignored(String),
    Text(String),
    Code(String),
    Html(String),
    Math {
        display: bool,
        text: String,
    },
    FootnoteReference(String),
    SoftBreak,
    HardBreak,
    Span(SpanKind),
    Link {
        image: bool,
        kind: LinkType,
        dest: String,
        title: String,
        label: String,
    },
    /// The end of the most recent token that contains other tokens.
    End,
}

/// Returns the meaning of a document. If `wrap` permits new line breaks in
/// paragraphs, a soft line break is the same as a space.
pub(crate) fn tokens(blocks: &[Block<'_>], wrap: Wrap) -> Vec<Token> {
    let mut writer = Writer {
        tokens: Vec::new(),
        ignore_breaks: wrap != Wrap::Preserve,
    };
    writer.blocks(blocks);
    writer.tokens
}

struct Writer {
    tokens: Vec<Token>,
    ignore_breaks: bool,
}

impl Writer {
    fn blocks(&mut self, blocks: &[Block<'_>]) {
        for block in blocks {
            self.block(&block.kind);
        }
    }

    fn block(&mut self, block: &BlockKind<'_>) {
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
                    attributes: heading.attributes.as_deref().map(str::to_owned),
                };
                self.leaf(token, &heading.content, true);
            }
            BlockKind::Quote { alert, blocks } => self.container(Token::Quote(*alert), blocks),
            BlockKind::Code { info, text } => {
                let mut text = text.as_ref().to_owned();
                // Code without a closing fence can lack the last newline.
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                let info = info.as_deref().unwrap_or_default().to_owned();
                self.tokens.push(Token::CodeBlock { info, text });
            }
            BlockKind::Html(html) => self.tokens.push(Token::HtmlBlock(html.as_ref().to_owned())),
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
                self.container(Token::Footnote(label.as_ref().to_owned()), blocks);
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
                self.tokens.push(Token::Table(table.alignments.clone()));
                for row in &table.rows {
                    let extra = row.extra.iter().map(|s| s.as_ref().to_owned()).collect();
                    self.tokens.push(Token::Row { extra });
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
                    label: label.as_ref().to_owned(),
                    dest: dest.as_ref().to_owned(),
                    title: title.as_ref().to_owned(),
                });
            }
            BlockKind::Ignored(text) => self.tokens.push(Token::Ignored(text.as_ref().to_owned())),
        }
    }

    fn container(&mut self, token: Token, blocks: &[Block<'_>]) {
        self.tokens.push(token);
        self.blocks(blocks);
        self.tokens.push(Token::End);
    }

    fn leaf(&mut self, token: Token, content: &[Inline<'_>], ignore_breaks: bool) {
        self.tokens.push(token);
        self.inlines(content, ignore_breaks);
        self.trim_space();
        self.tokens.push(Token::End);
    }

    fn inlines(&mut self, content: &[Inline<'_>], ignore_breaks: bool) {
        for inline in content {
            let token = match inline {
                Inline::Text { value, .. } => {
                    self.text(value);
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
                        dest: link.dest.as_ref().to_owned(),
                        title: link.title.as_ref().to_owned(),
                        label: link.label.as_ref().to_owned(),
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
                Inline::Code { text, .. } => Token::Code(text.as_ref().to_owned()),
                Inline::Html(html) => Token::Html(trim_lines(html)),
                Inline::Math { display, text } => Token::Math {
                    display: *display,
                    text: trim_lines(text),
                },
                Inline::FootnoteReference(label) => {
                    Token::FootnoteReference(label.as_ref().to_owned())
                }
            };
            self.tokens.push(token);
        }
    }

    /// Adds text. A run of whitespace is the same as one space.
    fn text(&mut self, value: &str) {
        if !matches!(self.tokens.last(), Some(Token::Text(_))) {
            self.tokens.push(Token::Text(String::new()));
        }
        let Some(Token::Text(text)) = self.tokens.last_mut() else {
            return;
        };
        for c in value.chars() {
            if !matches!(c, ' ' | '\t' | '\n') {
                text.push(c);
            } else if !text.ends_with(' ') {
                text.push(' ');
            }
        }
    }

    /// Removes a space at the end of a line.
    fn trim_space(&mut self) {
        if let Some(Token::Text(text)) = self.tokens.last_mut() {
            text.truncate(text.trim_end_matches(' ').len());
            if text.is_empty() {
                self.tokens.pop();
            }
        }
    }
}

/// Removes the indentation of each line. It has no meaning in inline content.
fn trim_lines(text: &str) -> String {
    let lines = text.split('\n').map(|line| line.trim_matches([' ', '\t']));
    lines.collect::<Vec<_>>().join("\n")
}
