//! The document tree. It holds all information that the output must retain.

use std::borrow::Cow;

use pulldown_cmark::{Alignment, LinkType};

pub(crate) struct Block<'a> {
    pub(crate) kind: BlockKind<'a>,
    /// True if there is a blank line before this block in the input.
    pub(crate) blank_before: bool,
}

pub(crate) enum BlockKind<'a> {
    Paragraph {
        content: Vec<Inline<'a>>,
        /// True if this is the text of a tight list item.
        tight: bool,
    },
    Heading(Heading<'a>),
    Quote {
        /// The alert label, for example `NOTE`.
        alert: Option<&'static str>,
        blocks: Vec<Block<'a>>,
    },
    Code {
        /// The text after the opening fence. `None` for indented code.
        info: Option<Cow<'a, str>>,
        text: Cow<'a, str>,
    },
    Html(Cow<'a, str>),
    List(List<'a>),
    Footnote {
        label: Cow<'a, str>,
        blocks: Vec<Block<'a>>,
    },
    DefinitionList(Vec<DefinitionPart<'a>>),
    Table(Table<'a>),
    Rule,
    LinkDefinition {
        label: Cow<'a, str>,
        dest: Cow<'a, str>,
        title: Cow<'a, str>,
    },
    /// Input text that the parser ignores. The output contains it verbatim.
    Ignored(Cow<'a, str>),
}

pub(crate) struct Heading<'a> {
    pub(crate) level: usize,
    pub(crate) content: Vec<Inline<'a>>,
    /// The attributes in the input, which include the braces.
    pub(crate) attributes: Option<Cow<'a, str>>,
    /// True if the input has a closing sequence of `#` characters.
    pub(crate) closed: bool,
}

pub(crate) struct List<'a> {
    pub(crate) numbering: Option<Numbering>,
    pub(crate) loose: bool,
    pub(crate) items: Vec<Item<'a>>,
}

pub(crate) struct Numbering {
    pub(crate) start: u64,
    /// True if all items have the same number.
    pub(crate) constant: bool,
}

pub(crate) struct Item<'a> {
    /// The state of the task list checkbox.
    pub(crate) checked: Option<bool>,
    pub(crate) blocks: Vec<Block<'a>>,
}

pub(crate) enum DefinitionPart<'a> {
    Term(Vec<Inline<'a>>),
    Definition {
        blocks: Vec<Block<'a>>,
        blank_before: bool,
    },
}

pub(crate) struct Table<'a> {
    pub(crate) alignments: Vec<Alignment>,
    /// The first row is the header.
    pub(crate) rows: Vec<Row<'a>>,
}

pub(crate) struct Row<'a> {
    pub(crate) cells: Vec<Vec<Inline<'a>>>,
    /// Cells that have no column. The parser ignores them.
    pub(crate) extra: Vec<Cow<'a, str>>,
}

pub(crate) enum Inline<'a> {
    Text {
        /// The text as it is in the input, with escapes and entities.
        source: Cow<'a, str>,
        /// The text that a reader sees. Empty when `need_values` is false.
        value: Cow<'a, str>,
    },
    Code {
        text: Cow<'a, str>,
        /// The number of backticks before the text in the input.
        fence_len: usize,
    },
    Html(Cow<'a, str>),
    Math {
        display: bool,
        text: Cow<'a, str>,
    },
    FootnoteReference(Cow<'a, str>),
    SoftBreak,
    HardBreak {
        /// True if the input has a space before the line break.
        after_space: bool,
    },
    Span {
        kind: SpanKind,
        /// The delimiter in the input.
        delimiter: &'a str,
        content: Vec<Inline<'a>>,
    },
    Link(Link<'a>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SpanKind {
    Emphasis,
    Strong,
    Strikethrough,
    Superscript,
    Subscript,
}

pub(crate) struct Link<'a> {
    pub(crate) image: bool,
    pub(crate) kind: LinkType,
    pub(crate) dest: Cow<'a, str>,
    pub(crate) title: Cow<'a, str>,
    /// The label of a reference link.
    pub(crate) label: Cow<'a, str>,
    /// The complete link as it is in the input.
    pub(crate) source: Cow<'a, str>,
    pub(crate) content: Vec<Inline<'a>>,
}

/// Applies `format` to each fenced code block.
pub(crate) fn format_code(blocks: &mut [Block<'_>], format: &dyn Fn(&str, &str) -> Option<String>) {
    for block in blocks {
        match &mut block.kind {
            BlockKind::Code {
                info: Some(info),
                text,
            } => {
                let language = info.split_whitespace().next().unwrap_or_default();
                if let Some(formatted) = format(language, text) {
                    let mut normalized =
                        crate::document::normalize_newlines(&formatted).into_owned();
                    if !normalized.is_empty() && !normalized.ends_with('\n') {
                        normalized.push('\n');
                    }
                    *text = Cow::Owned(normalized);
                }
            }
            BlockKind::Quote { blocks, .. } | BlockKind::Footnote { blocks, .. } => {
                format_code(blocks, format);
            }
            BlockKind::List(list) => {
                for item in &mut list.items {
                    format_code(&mut item.blocks, format);
                }
            }
            BlockKind::DefinitionList(parts) => {
                for part in parts {
                    if let DefinitionPart::Definition { blocks, .. } = part {
                        format_code(blocks, format);
                    }
                }
            }
            _ => {}
        }
    }
}
