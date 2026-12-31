//! The document tree. It holds all information that the output must retain.
//!
//! The nodes are in arrays, in which each node comes before its children. Thus,
//! a tree needs few memory allocations, and it can reuse them.

use std::borrow::Cow;

use pulldown_cmark::{Alignment, LinkType};

#[derive(Default)]
pub(crate) struct Tree<'a> {
    /// Each block comes directly before its children.
    pub(crate) blocks: Vec<Block<'a>>,
    /// The inline content of all blocks. Each inline comes directly before its
    /// children.
    pub(crate) inlines: Vec<Inline<'a>>,
    pub(crate) links: Vec<Link<'a>>,
    /// The text that a reader sees, for each [`Inline::Text`]. Only verification
    /// uses this, so it is empty in other cases.
    pub(crate) values: Vec<Cow<'a, str>>,
}

impl<'a> Tree<'a> {
    pub(crate) fn clear(&mut self) {
        self.blocks.clear();
        self.inlines.clear();
        self.links.clear();
        self.values.clear();
    }

    pub(crate) fn content(&self, content: Content) -> &[Inline<'a>] {
        &self.inlines[content.start as usize..content.end as usize]
    }

    /// Applies `format` to each fenced code block.
    pub(crate) fn format_code(&mut self, format: &dyn Fn(&str, &str) -> Option<String>) {
        for block in &mut self.blocks {
            if let BlockKind::Code {
                info: Some(info),
                text,
            } = &mut block.kind
            {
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
        }
    }
}

/// The position of the inline content of one block in [`Tree::inlines`].
#[derive(Clone, Copy)]
pub(crate) struct Content {
    pub(crate) start: u32,
    pub(crate) end: u32,
}

/// A node in an array in which each node comes before its children.
pub(crate) trait Node {
    /// The number of nodes below this node. This includes indirect children.
    fn descendants(&self) -> usize;
}

/// Returns each of the sibling nodes in `nodes`, and the nodes below it.
pub(crate) fn siblings<T: Node>(nodes: &[T]) -> impl Iterator<Item = (&T, &[T])> {
    let mut rest = nodes;
    std::iter::from_fn(move || {
        let (node, after) = rest.split_first()?;
        let (below, after) = after.split_at(node.descendants());
        rest = after;
        Some((node, below))
    })
}

pub(crate) struct Block<'a> {
    pub(crate) kind: BlockKind<'a>,
    /// True if there is a blank line before this block in the input.
    pub(crate) blank_before: bool,
    /// See [`Node::descendants`].
    pub(crate) descendants: u32,
}

impl Node for Block<'_> {
    fn descendants(&self) -> usize {
        self.descendants as usize
    }
}

pub(crate) enum BlockKind<'a> {
    Paragraph {
        content: Content,
        /// True if this is the text of a tight list item.
        tight: bool,
    },
    Heading {
        level: u8,
        content: Content,
        /// True if the input has a closing sequence of `#` characters.
        closed: bool,
        /// The attributes in the input, which include the braces.
        attributes: Option<Cow<'a, str>>,
    },
    Quote {
        /// The alert label, for example `NOTE`.
        alert: Option<&'static str>,
    },
    Code {
        /// The text after the opening fence. `None` for indented code.
        info: Option<&'a str>,
        text: Cow<'a, str>,
    },
    Html(Cow<'a, str>),
    /// The children are items.
    List {
        numbering: Option<Numbering>,
        loose: bool,
    },
    Item {
        /// The state of the task list checkbox.
        checked: Option<bool>,
    },
    Footnote {
        label: Cow<'a, str>,
    },
    /// The children are terms and definitions.
    DefinitionList,
    Term(Content),
    Definition,
    /// The children are rows. The first row is the header.
    Table {
        alignments: Vec<Alignment>,
    },
    /// The children are cells.
    Row {
        /// Cells that have no column. The parser ignores them.
        extra: Vec<Cow<'a, str>>,
    },
    Cell(Content),
    Rule,
    LinkDefinition(Box<LinkDefinition<'a>>),
    /// Input text that the parser ignores. The output contains it verbatim.
    Ignored(String),
}

#[derive(Clone, Copy)]
pub(crate) struct Numbering {
    pub(crate) start: u64,
    /// True if all items have the same number.
    pub(crate) constant: bool,
}

#[derive(Debug, PartialEq)]
pub(crate) struct LinkDefinition<'a> {
    pub(crate) label: Cow<'a, str>,
    pub(crate) dest: Cow<'a, str>,
    pub(crate) title: Cow<'a, str>,
}

pub(crate) enum Inline<'a> {
    Text {
        /// The text as it is in the input, with escapes and entities.
        source: Cow<'a, str>,
        /// The index in [`Tree::values`].
        value: u32,
    },
    Code {
        text: Cow<'a, str>,
        /// The number of backticks before the text in the input.
        fence_len: u32,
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
        /// See [`Node::descendants`].
        descendants: u32,
    },
    Link {
        /// The index in [`Tree::links`].
        index: u32,
        /// See [`Node::descendants`].
        descendants: u32,
    },
}

impl Node for Inline<'_> {
    fn descendants(&self) -> usize {
        match self {
            Inline::Span { descendants, .. } | Inline::Link { descendants, .. } => {
                *descendants as usize
            }
            _ => 0,
        }
    }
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
    /// The complete link as it is in the input. This does not include the
    /// indentation of its lines if the output needs the source.
    pub(crate) source: Cow<'a, str>,
}
