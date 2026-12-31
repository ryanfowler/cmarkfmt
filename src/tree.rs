//! The document tree. It holds all information that the output must retain.

use pulldown_cmark::{Alignment, LinkType};

pub(crate) struct Block {
    pub(crate) kind: BlockKind,
    /// True if there is a blank line before this block in the input.
    pub(crate) blank_before: bool,
}

pub(crate) enum BlockKind {
    Paragraph {
        content: Vec<Inline>,
        /// True if this is the text of a tight list item.
        tight: bool,
    },
    Heading(Heading),
    Quote {
        /// The alert label, for example `NOTE`.
        alert: Option<&'static str>,
        blocks: Vec<Block>,
    },
    Code {
        /// The text after the opening fence. `None` for indented code.
        info: Option<String>,
        text: String,
    },
    Html(String),
    List(List),
    Footnote {
        label: String,
        blocks: Vec<Block>,
    },
    DefinitionList(Vec<DefinitionPart>),
    Table(Table),
    Rule,
    LinkDefinition {
        label: String,
        dest: String,
        title: String,
    },
    /// Input text that the parser ignores. The output contains it verbatim.
    Ignored(String),
}

pub(crate) struct Heading {
    pub(crate) level: usize,
    pub(crate) content: Vec<Inline>,
    /// The attributes in the input, which include the braces.
    pub(crate) attributes: Option<String>,
    /// True if the input has a closing sequence of `#` characters.
    pub(crate) closed: bool,
}

pub(crate) struct List {
    pub(crate) numbering: Option<Numbering>,
    pub(crate) loose: bool,
    pub(crate) items: Vec<Item>,
}

pub(crate) struct Numbering {
    pub(crate) start: u64,
    /// True if all items have the same number.
    pub(crate) constant: bool,
}

pub(crate) struct Item {
    /// The state of the task list checkbox.
    pub(crate) checked: Option<bool>,
    pub(crate) blocks: Vec<Block>,
}

pub(crate) enum DefinitionPart {
    Term(Vec<Inline>),
    Definition {
        blocks: Vec<Block>,
        blank_before: bool,
    },
}

pub(crate) struct Table {
    pub(crate) alignments: Vec<Alignment>,
    /// The first row is the header.
    pub(crate) rows: Vec<Row>,
}

pub(crate) struct Row {
    pub(crate) cells: Vec<Vec<Inline>>,
    /// Cells that have no column. The parser ignores them.
    pub(crate) extra: Vec<String>,
}

pub(crate) enum Inline {
    Text {
        /// The text as it is in the input, with escapes and entities.
        source: String,
        /// The text that a reader sees.
        value: String,
    },
    Code {
        text: String,
        /// The number of backticks before the text in the input.
        fence_len: usize,
    },
    Html(String),
    Math {
        display: bool,
        text: String,
    },
    FootnoteReference(String),
    SoftBreak,
    HardBreak {
        /// True if the input has a space before the line break.
        after_space: bool,
    },
    Span {
        kind: SpanKind,
        /// The delimiter in the input.
        delimiter: String,
        content: Vec<Inline>,
    },
    Link(Link),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SpanKind {
    Emphasis,
    Strong,
    Strikethrough,
    Superscript,
    Subscript,
}

pub(crate) struct Link {
    pub(crate) image: bool,
    pub(crate) kind: LinkType,
    pub(crate) dest: String,
    pub(crate) title: String,
    /// The label of a reference link.
    pub(crate) label: String,
    /// The complete link as it is in the input.
    pub(crate) source: String,
    pub(crate) content: Vec<Inline>,
}

/// Applies `format` to each fenced code block.
pub(crate) fn format_code(blocks: &mut [Block], format: &dyn Fn(&str, &str) -> Option<String>) {
    for block in blocks {
        match &mut block.kind {
            BlockKind::Code {
                info: Some(info),
                text,
            } => {
                let language = info.split_whitespace().next().unwrap_or_default();
                if let Some(formatted) = format(language, text) {
                    *text = crate::document::normalize_newlines(&formatted);
                    if !text.is_empty() && !text.ends_with('\n') {
                        text.push('\n');
                    }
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
