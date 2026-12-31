//! Converts a document tree into Markdown.

use std::fmt::Write;

use pulldown_cmark::Alignment;

use crate::escape::{
    code_fence_len, escape_line_start, is_alert_label, is_thematic_break, push_link_target,
};
use crate::inline::{self, Style};
use crate::layout::{self, Fragment, LayoutScratch};
use crate::tree::*;
use crate::{Bullet, Emphasis, Syntax, Wrap, table};

/// The largest list item number that CommonMark permits.
const MAX_ITEM_NUMBER: u64 = 999_999_999;

/// Reusable spaces for list item continuation indentation (max prefix is 11 bytes).
const SPACES: &str = "                ";

pub(crate) struct Renderer {
    pub(crate) syntax: Syntax,
    pub(crate) wrap: Wrap,
    pub(crate) emphasis: Emphasis,
    pub(crate) bullet: Bullet,
    /// True to use the emphasis delimiters of the input.
    pub(crate) keep_markers: bool,
}

/// The position of a sequence of blocks in the document.
#[derive(Clone, Copy)]
struct Context<'a> {
    tree: &'a Tree<'a>,
    /// The number of columns to the left of the blocks.
    indent: usize,
    /// True if there are no blank lines between the blocks.
    tight: bool,
    /// The character before the first block on the same line, if the block is
    /// in a bullet list item.
    bullet: Option<char>,
    /// True if the first block is at the start of the file.
    file_start: bool,
    /// True if the first block is after a checkbox on the same line.
    after_checkbox: bool,
}

impl Context<'_> {
    fn nested(self, indent: usize) -> Self {
        Context {
            tree: self.tree,
            indent: self.indent + indent,
            tight: false,
            bullet: None,
            file_start: false,
            after_checkbox: false,
        }
    }
}

/// The properties of a block that have an effect on the block after it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Previous {
    Paragraph,
    List {
        marker: char,
    },
    /// Indented code after one of these blocks can become a part of it.
    Footnote,
    DefinitionList,
    Html,
    LinkDefinition,
    Ignored,
    Other,
}

/// Reusable scratch buffers shared across a single document render.
#[derive(Default)]
struct RenderScratch<'a> {
    fragments: Vec<Fragment<'a>>,
    layout: LayoutScratch,
}

impl RenderScratch<'_> {
    /// Keeps the memory of the buffers, but not their content. Thus, the result
    /// can hold text with a different lifetime.
    fn recycle<'b>(mut self) -> RenderScratch<'b> {
        self.fragments.clear();
        RenderScratch {
            // The standard library reuses the memory of the vector.
            fragments: self
                .fragments
                .into_iter()
                .map(|_| unreachable!("the vector is empty"))
                .collect(),
            layout: self.layout,
        }
    }
}

/// Renders a document whose tree is available in parts.
pub(crate) struct DocumentWriter<'a> {
    renderer: &'a Renderer,
    has_front_matter: bool,
    output: String,
    previous: Option<Previous>,
    scratch: RenderScratch<'static>,
}

impl<'a> DocumentWriter<'a> {
    pub(crate) fn new(renderer: &'a Renderer, has_front_matter: bool, input_len: usize) -> Self {
        DocumentWriter {
            renderer,
            has_front_matter,
            output: String::with_capacity(input_len.saturating_add(input_len / 8)),
            previous: None,
            scratch: RenderScratch::default(),
        }
    }

    /// Renders the next blocks of the document.
    pub(crate) fn push(&mut self, tree: &Tree<'_>) {
        let context = Context {
            tree,
            indent: 0,
            tight: false,
            bullet: None,
            file_start: !self.has_front_matter,
            after_checkbox: false,
        };
        let mut scratch = std::mem::take(&mut self.scratch).recycle();
        self.renderer.blocks_after(
            &mut self.previous,
            &tree.blocks,
            context,
            &mut self.output,
            &mut scratch,
        );
        self.scratch = scratch.recycle();
    }

    /// Returns the output. It ends with a newline if it is not empty.
    pub(crate) fn finish(mut self) -> String {
        if !self.output.is_empty() {
            self.output.push('\n');
        }
        self.output
    }
}

impl Renderer {
    fn blocks_into<'a>(
        &self,
        blocks: &'a [Block<'a>],
        context: Context<'a>,
        output: &mut String,
        scratch: &mut RenderScratch<'a>,
    ) {
        self.blocks_after(&mut None, blocks, context, output, scratch);
    }

    /// Renders the blocks after `previous`, and replaces it with the last block.
    fn blocks_after<'a>(
        &self,
        previous: &mut Option<Previous>,
        blocks: &'a [Block<'a>],
        context: Context<'a>,
        output: &mut String,
        scratch: &mut RenderScratch<'a>,
    ) {
        for (block, children) in siblings(blocks) {
            *previous = Some(self.block_into(*previous, block, children, context, output, scratch));
        }
    }

    fn block_into<'a>(
        &self,
        previous: Option<Previous>,
        block: &'a Block<'a>,
        children: &'a [Block<'a>],
        context: Context<'a>,
        output: &mut String,
        scratch: &mut RenderScratch<'a>,
    ) -> Previous {
        let blank_line = previous.is_some_and(|previous| {
            let blank_line = match (previous, &block.kind) {
                // A definition cannot interrupt a paragraph.
                (Previous::Paragraph, BlockKind::LinkDefinition(_)) => true,
                _ => !context.tight && needs_blank_line(previous, block, context.tree),
            };
            output.push_str(if blank_line { "\n\n" } else { "\n" });
            blank_line
        });
        match &block.kind {
            BlockKind::Paragraph { content, .. } => {
                let at_line_start = previous.is_some() || !context.after_checkbox;
                self.paragraph_into(*content, context, at_line_start, output, scratch);
                return Previous::Paragraph;
            }
            BlockKind::Heading {
                level,
                content,
                closed,
                attributes,
            } => {
                let content = context.tree.content(*content);
                let attributes = attributes.as_deref();
                self.heading_into(
                    *level, content, *closed, attributes, context, output, scratch,
                );
            }
            BlockKind::Quote { alert } => {
                let mut content = String::new();
                self.blocks_into(children, context.nested(2), &mut content, scratch);
                if let Some(label) = alert {
                    output.push_str("> [!");
                    output.push_str(label);
                    output.push(']');
                    match children.first().map(|block| &block.kind) {
                        None => return Previous::Other,
                        // Some lists cannot interrupt a paragraph, and the
                        // parser reads the label as a paragraph.
                        Some(BlockKind::List { .. }) => output.push_str("\n>\n"),
                        Some(_) => output.push('\n'),
                    }
                } else if is_alert_label(&content) {
                    content = escape_line_start(&content);
                }
                push_prefixed(output, &content, "> ", "> ");
            }
            BlockKind::Code { info, text } => {
                let needs_fence = matches!(
                    previous,
                    Some(Previous::List { .. } | Previous::Footnote | Previous::DefinitionList)
                );
                match info {
                    None if !needs_fence => push_prefixed(
                        output,
                        text.strip_suffix('\n').unwrap_or(text),
                        "    ",
                        "    ",
                    ),
                    _ => push_fenced(output, info.unwrap_or_default(), text),
                }
            }
            BlockKind::Html(html) => {
                output.push_str(html);
                return Previous::Html;
            }
            BlockKind::List { numbering, loose } => {
                // At the start of an item, a second equal bullet could
                // become a part of a thematic break.
                let avoid = match previous {
                    None => context.bullet,
                    Some(Previous::List { marker }) => Some(marker),
                    Some(_) => None,
                };
                let marker = self.list_marker(numbering.is_some(), avoid);
                self.list_into(
                    children, *numbering, *loose, marker, context, output, scratch,
                );
                return Previous::List { marker };
            }
            BlockKind::Footnote { label } => {
                let mut content = String::new();
                self.blocks_into(children, context.nested(4), &mut content, scratch);
                let mut prefix = String::with_capacity(label.len() + 5);
                prefix.push_str("[^");
                prefix.push_str(label);
                prefix.push_str("]: ");
                push_prefixed(output, &content, &prefix, "    ");
                return Previous::Footnote;
            }
            BlockKind::DefinitionList => {
                self.definition_list_into(children, context, output, scratch);
                return Previous::DefinitionList;
            }
            BlockKind::Table { alignments } => {
                self.table_into(alignments, children, context, output, scratch);
            }
            BlockKind::Rule => {
                // `---` can also be front matter, a heading underline, or a
                // part of the item marker.
                let is_ambiguous = match previous {
                    Some(_) => !blank_line,
                    None => context.file_start || context.bullet == Some('-'),
                };
                output.push_str(if is_ambiguous { "***" } else { "---" });
            }
            BlockKind::LinkDefinition(definition) => {
                output.push('[');
                output.push_str(&definition.label);
                output.push_str("]: ");
                push_link_target(output, &definition.dest, &definition.title);
                return Previous::LinkDefinition;
            }
            BlockKind::Ignored(text) => {
                output.push_str(text);
                return Previous::Ignored;
            }
            BlockKind::Item { .. }
            | BlockKind::Term(_)
            | BlockKind::Definition
            | BlockKind::Row { .. }
            | BlockKind::Cell(_) => unreachable!("the parent renders these blocks"),
        }
        Previous::Other
    }

    fn fill_fragments<'a>(
        &self,
        content: &'a [Inline<'a>],
        tree: &'a Tree<'a>,
        in_table: bool,
        split_words: bool,
        fragments: &mut Vec<Fragment<'a>>,
    ) {
        let style = Style {
            emphasis: self.emphasis,
            keep_markers: self.keep_markers,
            in_table,
            split_words,
        };
        inline::fragments_into(content, &tree.links, style, fragments);
    }

    fn paragraph_into<'a>(
        &self,
        content: Content,
        context: Context<'a>,
        at_line_start: bool,
        output: &mut String,
        scratch: &mut RenderScratch<'a>,
    ) {
        let wrap = match self.wrap {
            Wrap::Width(width) => Wrap::Width(width.saturating_sub(context.indent)),
            wrap => wrap,
        };
        self.fill_fragments(
            context.tree.content(content),
            context.tree,
            false,
            matches!(wrap, Wrap::Width(_)),
            &mut scratch.fragments,
        );
        layout::lines_into(
            output,
            &scratch.fragments,
            wrap,
            self.syntax,
            at_line_start,
            &mut scratch.layout,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn heading_into<'a>(
        &self,
        level: u8,
        content: &'a [Inline<'a>],
        closed: bool,
        attributes: Option<&str>,
        context: Context<'a>,
        output: &mut String,
        scratch: &mut RenderScratch<'a>,
    ) {
        self.fill_fragments(content, context.tree, false, false, &mut scratch.fragments);
        let mut text = String::new();
        let underline = if layout::single_line_into(&mut text, &scratch.fragments) {
            None
        } else {
            // Only a heading with an underline can have more than one line.
            layout::lines_into(
                &mut text,
                &scratch.fragments,
                Wrap::Preserve,
                self.syntax,
                true,
                &mut scratch.layout,
            );
            Some(if level == 1 { "===" } else { "---" })
        };
        if underline.is_none() {
            // Without an escape, these characters would be a closing sequence.
            let before = text.trim_end_matches('#');
            if before.len() < text.len() && (before.is_empty() || before.ends_with(' ')) {
                text.insert(text.len() - 1, '\\');
            }
        }
        if let Some(attributes) = attributes {
            if let Some((Inline::HardBreak { .. }, _)) = siblings(content).last() {
                text.push('\n');
            } else if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(attributes);
        } else if closed && text.ends_with('}') {
            // Without the closing sequence, this text would be an attribute.
            text.push_str(" #");
        }
        match underline {
            Some(underline) => {
                output.push_str(&text);
                output.push('\n');
                output.push_str(underline);
            }
            None => {
                for _ in 0..level {
                    output.push('#');
                }
                if !text.is_empty() {
                    output.push(' ');
                    output.push_str(&text);
                }
            }
        }
    }

    /// Selects the marker character of a list. The result is not `avoid`.
    fn list_marker(&self, is_numbered: bool, avoid: Option<char>) -> char {
        let candidates = match (is_numbered, self.bullet) {
            (true, _) => ['.', ')'],
            (false, Bullet::Dash) => ['-', '*'],
            (false, Bullet::Asterisk) => ['*', '-'],
            (false, Bullet::Plus) => ['+', '-'],
        };
        if avoid == Some(candidates[0]) {
            candidates[1]
        } else {
            candidates[0]
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn list_into<'a>(
        &self,
        items: &'a [Block<'a>],
        numbering: Option<Numbering>,
        loose: bool,
        marker: char,
        context: Context<'a>,
        output: &mut String,
        scratch: &mut RenderScratch<'a>,
    ) {
        let mut prefix = String::with_capacity(12);
        let mut first_prefix = String::new();
        let mut content = String::new();
        let mut check_buf = String::new();
        for (index, (item, children)) in siblings(items).enumerate() {
            let BlockKind::Item { checked } = item.kind else {
                unreachable!("the children of a list are items");
            };
            if index > 0 {
                output.push_str(if loose { "\n\n" } else { "\n" });
            }
            prefix.clear();
            match numbering {
                None => {
                    prefix.push(marker);
                    prefix.push(' ');
                }
                Some(numbering) => {
                    let offset = if numbering.constant { 0 } else { index as u64 };
                    let number = numbering.start.saturating_add(offset).min(MAX_ITEM_NUMBER);
                    let _ = write!(prefix, "{number}{marker} ");
                }
            }
            content.clear();
            self.blocks_into(
                children,
                Context {
                    tight: !loose,
                    bullet: numbering.is_none().then_some(marker),
                    after_checkbox: checked.is_some(),
                    ..context.nested(prefix.len())
                },
                &mut content,
                scratch,
            );
            // For example, `* **` is a thematic break and not an item.
            let starts_with_text = matches!(
                children.first().map(|block| &block.kind),
                Some(BlockKind::Paragraph { .. })
            );
            if starts_with_text && checked.is_none() {
                let first_line = content.split('\n').next().unwrap_or_default();
                if matches!(prefix.as_bytes()[0], b'-' | b'*' | b'_') {
                    check_buf.clear();
                    check_buf.push_str(&prefix);
                    check_buf.push_str(first_line);
                    if is_thematic_break(&check_buf) {
                        content = escape_line_start(&content);
                    }
                }
            }
            let rest = &SPACES[..prefix.len()];
            if let Some(checked) = checked {
                let checkbox = if checked { "[x]" } else { "[ ]" };
                if content.is_empty() {
                    output.push_str(&prefix);
                    output.push_str(checkbox);
                } else if starts_with_text {
                    first_prefix.clear();
                    first_prefix.push_str(&prefix);
                    first_prefix.push_str(checkbox);
                    first_prefix.push(' ');
                    push_prefixed(output, &content, &first_prefix, rest);
                } else {
                    output.push_str(&prefix);
                    output.push_str(checkbox);
                    output.push('\n');
                    push_prefixed(output, &content, rest, rest);
                }
            } else {
                push_prefixed(output, &content, &prefix, rest);
            }
        }
    }

    fn definition_list_into<'a>(
        &self,
        parts: &'a [Block<'a>],
        context: Context<'a>,
        output: &mut String,
        scratch: &mut RenderScratch<'a>,
    ) {
        let mut content = String::new();
        let mut is_first = true;
        let mut after_empty = false;
        for (part, children) in siblings(parts) {
            if let BlockKind::Term(term) = part.kind {
                if !is_first {
                    // A blank line after an empty definition ends the list.
                    output.push_str(if after_empty { "\n" } else { "\n\n" });
                }
                self.paragraph_into(term, context, true, output, scratch);
                after_empty = false;
            } else {
                output.push_str(if part.blank_before { "\n\n" } else { "\n" });
                let tight = siblings(children).any(|(block, _)| {
                    matches!(block.kind, BlockKind::Paragraph { tight: true, .. })
                });
                let context = Context {
                    tight,
                    ..context.nested(2)
                };
                content.clear();
                self.blocks_into(children, context, &mut content, scratch);
                push_prefixed(output, &content, ": ", "  ");
                after_empty = children.is_empty();
            }
            is_first = false;
        }
    }

    fn table_into<'a>(
        &self,
        alignments: &[Alignment],
        rows: &'a [Block<'a>],
        context: Context<'a>,
        output: &mut String,
        scratch: &mut RenderScratch<'a>,
    ) {
        // This also counts the rows, but not the cells without a column.
        let estimated_cells = rows.len();
        let mut buf = table::TableBuf {
            text: String::with_capacity(estimated_cells.saturating_mul(8)),
            cells: Vec::with_capacity(estimated_cells),
            row_offsets: vec![0],
        };
        for (row, cells) in siblings(rows) {
            for (cell, _) in siblings(cells) {
                let BlockKind::Cell(content) = cell.kind else {
                    unreachable!("the children of a row are cells");
                };
                let content = context.tree.content(content);
                self.fill_fragments(content, context.tree, true, false, &mut scratch.fragments);
                let start = buf.text.len();
                if !layout::single_line_into(&mut buf.text, &scratch.fragments) {
                    layout::lines_into(
                        &mut buf.text,
                        &scratch.fragments,
                        Wrap::Never,
                        self.syntax,
                        false,
                        &mut scratch.layout,
                    );
                    if buf.text[start..].contains('\n') {
                        let replaced = buf.text[start..].replace('\n', " ");
                        buf.text.truncate(start);
                        buf.text.push_str(&replaced);
                    }
                }
                let end = buf.text.len();
                let width = layout::display_width(&buf.text[start..end]);
                buf.cells.push((start..end, width));
            }
            let BlockKind::Row { extra } = &row.kind else {
                unreachable!("the children of a table are rows");
            };
            for extra in extra {
                let start = buf.text.len();
                buf.text.push_str(extra);
                let end = buf.text.len();
                let width = layout::display_width(extra);
                buf.cells.push((start..end, width));
            }
            buf.row_offsets.push(buf.cells.len());
        }
        table::render_into(output, alignments, &buf);
    }
}

/// Returns true if there must be a blank line between two adjacent blocks.
fn needs_blank_line(previous: Previous, next: &Block<'_>, tree: &Tree<'_>) -> bool {
    use BlockKind::{Footnote, Ignored, LinkDefinition, Paragraph};
    match (previous, &next.kind) {
        // Authors use these without blank lines, so keep the input as it is.
        (Previous::Html, _)
        | (Previous::LinkDefinition | Previous::Ignored, LinkDefinition(_) | Ignored(_))
        | (Previous::Footnote, Footnote { .. }) => next.blank_before,
        // After a blank line, a tag on its own line would be an HTML block.
        (Previous::LinkDefinition, Paragraph { content, .. })
            if matches!(tree.content(*content).first(), Some(Inline::Html(_))) =>
        {
            next.blank_before
        }
        _ => true,
    }
}

/// Appends `content` with a prefix on each line. A line without content gets
/// no trailing whitespace.
fn push_prefixed(output: &mut String, content: &str, first: &str, rest: &str) {
    for (index, line) in content.split('\n').enumerate() {
        let prefix = if index == 0 { first } else { rest };
        if index > 0 {
            output.push('\n');
        }
        if line.is_empty() {
            output.push_str(prefix.trim_end());
        } else {
            output.push_str(prefix);
            output.push_str(line);
        }
    }
}

fn push_fenced(output: &mut String, info: &str, text: &str) {
    let marker = if info.contains('`') { '~' } else { '`' };
    let fence_len = code_fence_len(text, marker);
    for _ in 0..fence_len {
        output.push(marker);
    }
    if info.starts_with(marker) {
        output.push(' ');
    }
    output.push_str(info);
    output.push('\n');
    output.push_str(text);
    if !text.is_empty() && !text.ends_with('\n') {
        output.push('\n');
    }
    for _ in 0..fence_len {
        output.push(marker);
    }
}
