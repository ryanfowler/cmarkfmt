//! Converts a document tree into Markdown.

use std::fmt::Write;

use pulldown_cmark::Alignment;

use crate::escape::{
    code_fence_len, escape_line_start, is_alert_label, is_thematic_break, push_link_target,
};
use crate::inline::{self, Style};
use crate::layout::{self, LineWriter};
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

/// Renders a document whose tree is available in parts.
pub(crate) struct DocumentWriter<'a> {
    renderer: &'a Renderer,
    has_front_matter: bool,
    output: String,
    previous: Option<Previous>,
    /// Memory for temporary text. No function keeps text in it.
    buffer: String,
}

impl<'a> DocumentWriter<'a> {
    pub(crate) fn new(renderer: &'a Renderer, has_front_matter: bool, input_len: usize) -> Self {
        DocumentWriter {
            renderer,
            has_front_matter,
            output: String::with_capacity(input_len.saturating_add(input_len / 8)),
            previous: None,
            buffer: String::new(),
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
        self.renderer.blocks_after(
            &mut self.previous,
            &tree.blocks,
            context,
            &mut self.output,
            &mut self.buffer,
        );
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
        buffer: &mut String,
    ) {
        self.blocks_after(&mut None, blocks, context, output, buffer);
    }

    /// Renders the blocks after `previous`, and replaces it with the last block.
    fn blocks_after<'a>(
        &self,
        previous: &mut Option<Previous>,
        blocks: &'a [Block<'a>],
        context: Context<'a>,
        output: &mut String,
        buffer: &mut String,
    ) {
        for (block, children) in siblings(blocks) {
            *previous = Some(self.block_into(*previous, block, children, context, output, buffer));
        }
    }

    fn block_into<'a>(
        &self,
        previous: Option<Previous>,
        block: &'a Block<'a>,
        children: &'a [Block<'a>],
        context: Context<'a>,
        output: &mut String,
        buffer: &mut String,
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
                self.paragraph_into(*content, context, at_line_start, output, buffer);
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
                    *level,
                    content,
                    *closed,
                    attributes,
                    context.tree,
                    output,
                    buffer,
                );
            }
            BlockKind::Quote { alert } => {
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
                }
                output.push_str("> ");
                let start = output.len();
                self.blocks_into(children, context.nested(2), output, buffer);
                if alert.is_none() && is_alert_label(&output[start..]) {
                    // This is the escape for a bracket.
                    output.insert(start, '\\');
                }
                prefix_lines(output, start, "> ", buffer);
            }
            BlockKind::Code { info, text } => {
                let needs_fence = matches!(
                    previous,
                    Some(Previous::List { .. } | Previous::Footnote | Previous::DefinitionList)
                );
                match info {
                    None if !needs_fence => {
                        output.push_str("    ");
                        let start = output.len();
                        output.push_str(text.strip_suffix('\n').unwrap_or(text));
                        prefix_lines(output, start, "    ", buffer);
                    }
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
                    children, *numbering, *loose, marker, context, output, buffer,
                );
                return Previous::List { marker };
            }
            BlockKind::Footnote { label } => {
                output.push_str("[^");
                output.push_str(label);
                output.push_str("]: ");
                let start = output.len();
                self.blocks_into(children, context.nested(4), output, buffer);
                prefix_lines(output, start, "    ", buffer);
                return Previous::Footnote;
            }
            BlockKind::DefinitionList => {
                self.definition_list_into(children, context, output, buffer);
                return Previous::DefinitionList;
            }
            BlockKind::Table { alignments } => {
                self.table_into(alignments, children, context, output, buffer);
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

    /// Appends inline content to `output`. Returns true if the content has no line
    /// breaks that must stay.
    #[allow(clippy::too_many_arguments)]
    fn content_into(
        &self,
        content: &[Inline<'_>],
        tree: &Tree<'_>,
        wrap: Wrap,
        at_line_start: bool,
        in_table: bool,
        output: &mut String,
        buffer: &mut String,
    ) -> bool {
        let style = Style {
            emphasis: self.emphasis,
            keep_markers: self.keep_markers,
            in_table,
        };
        let lines = LineWriter::new(output, buffer, wrap, self.syntax, at_line_start);
        inline::write(content, &tree.links, style, lines)
    }

    fn paragraph_into(
        &self,
        content: Content,
        context: Context<'_>,
        at_line_start: bool,
        output: &mut String,
        buffer: &mut String,
    ) {
        let tree = context.tree;
        let content = tree.content(content);
        let mut wrap = self.wrap;
        if let Wrap::Width(width) = wrap {
            wrap = Wrap::Width(width.saturating_sub(context.indent));
            // Most paragraphs start with a word, which cannot be fragile.
            let starts_with_word = matches!(
                content.first(),
                Some(Inline::Text { source, .. }) if source.starts_with(char::is_alphanumeric)
            );
            if at_line_start && !starts_with_word {
                let mut line = String::new();
                self.content_into(content, tree, Wrap::Never, false, false, &mut line, buffer);
                if layout::is_fragile(&line) {
                    wrap = Wrap::Preserve;
                }
            }
        }
        self.content_into(content, tree, wrap, at_line_start, false, output, buffer);
    }

    #[allow(clippy::too_many_arguments)]
    fn heading_into(
        &self,
        level: u8,
        content: &[Inline<'_>],
        closed: bool,
        attributes: Option<&str>,
        tree: &Tree<'_>,
        output: &mut String,
        buffer: &mut String,
    ) {
        let start = output.len();
        for _ in 0..level {
            output.push('#');
        }
        output.push(' ');
        let mut text_start = output.len();
        let is_single_line =
            self.content_into(content, tree, Wrap::Never, false, false, output, buffer);
        if is_single_line {
            // Without an escape, these characters would be a closing sequence.
            let text = &output[text_start..];
            let before = text.trim_end_matches('#');
            if before.len() < text.len() && (before.is_empty() || before.ends_with(' ')) {
                output.insert(output.len() - 1, '\\');
            }
        } else {
            // Only a heading with an underline can have more than one line.
            output.truncate(start);
            text_start = start;
            self.content_into(content, tree, Wrap::Preserve, true, false, output, buffer);
        }
        let is_empty = output.len() == text_start;
        if let Some(attributes) = attributes {
            if let Some((Inline::HardBreak { .. }, _)) = siblings(content).last() {
                output.push('\n');
            } else if !is_empty {
                output.push(' ');
            }
            output.push_str(attributes);
        } else if closed && output[text_start..].ends_with('}') {
            // Without the closing sequence, this text would be an attribute.
            output.push_str(" #");
        } else if is_empty && is_single_line {
            // Remove the space after the marker.
            output.pop();
        }
        if !is_single_line {
            output.push_str(if level == 1 { "\n===" } else { "\n---" });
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
        buffer: &mut String,
    ) {
        for (index, (item, children)) in siblings(items).enumerate() {
            let BlockKind::Item { checked } = item.kind else {
                unreachable!("the children of a list are items");
            };
            if index > 0 {
                output.push_str(if loose { "\n\n" } else { "\n" });
            }
            let item_start = output.len();
            match numbering {
                None => output.push(marker),
                Some(numbering) => {
                    let offset = if numbering.constant { 0 } else { index as u64 };
                    let number = numbering.start.saturating_add(offset).min(MAX_ITEM_NUMBER);
                    let _ = write!(output, "{number}{marker}");
                }
            }
            output.push(' ');
            let rest = &SPACES[..output.len() - item_start];
            let starts_with_text = matches!(
                children.first().map(|block| &block.kind),
                Some(BlockKind::Paragraph { .. })
            );
            if let Some(checked) = checked {
                output.push_str(if checked { "[x]" } else { "[ ]" });
                if starts_with_text {
                    output.push(' ');
                } else if !children.is_empty() {
                    output.push('\n');
                    output.push_str(rest);
                }
            }
            let start = output.len();
            self.blocks_into(
                children,
                Context {
                    tight: !loose,
                    bullet: numbering.is_none().then_some(marker),
                    after_checkbox: checked.is_some(),
                    ..context.nested(rest.len())
                },
                output,
                buffer,
            );
            // For example, `* **` is a thematic break and not an item.
            if starts_with_text && checked.is_none() && numbering.is_none() {
                let first_line = output[item_start..].split('\n').next().unwrap_or_default();
                if is_thematic_break(first_line) {
                    let content = escape_line_start(&output[start..]);
                    output.truncate(start);
                    output.push_str(&content);
                }
            }
            prefix_lines(output, start, rest, buffer);
        }
    }

    fn definition_list_into<'a>(
        &self,
        parts: &'a [Block<'a>],
        context: Context<'a>,
        output: &mut String,
        buffer: &mut String,
    ) {
        let mut is_first = true;
        let mut after_empty = false;
        for (part, children) in siblings(parts) {
            if let BlockKind::Term(term) = part.kind {
                if !is_first {
                    // A blank line after an empty definition ends the list.
                    output.push_str(if after_empty { "\n" } else { "\n\n" });
                }
                self.paragraph_into(term, context, true, output, buffer);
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
                output.push_str(": ");
                let start = output.len();
                self.blocks_into(children, context, output, buffer);
                prefix_lines(output, start, "  ", buffer);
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
        buffer: &mut String,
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
                let start = buf.text.len();
                let tree = context.tree;
                self.content_into(
                    content,
                    tree,
                    Wrap::Never,
                    false,
                    true,
                    &mut buf.text,
                    buffer,
                );
                if buf.text[start..].contains('\n') {
                    let replaced = buf.text[start..].replace('\n', " ");
                    buf.text.truncate(start);
                    buf.text.push_str(&replaced);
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

/// Adds a prefix to each line of `output[start..]` but the first, which already
/// has its prefix. A line without content gets no trailing whitespace.
fn prefix_lines(output: &mut String, start: usize, prefix: &str, buffer: &mut String) {
    let tail_start = output[start..]
        .find('\n')
        .map_or(output.len(), |len| start + len);
    buffer.clear();
    buffer.push_str(&output[tail_start..]);
    output.truncate(tail_start);
    if tail_start == start {
        output.truncate(output.trim_end_matches(' ').len());
    }
    // The text in the buffer starts with a line break.
    for line in buffer.split('\n').skip(1) {
        output.push('\n');
        output.push_str(if line.is_empty() {
            prefix.trim_end()
        } else {
            prefix
        });
        output.push_str(line);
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

#[cfg(test)]
mod tests {
    use super::prefix_lines;

    fn prefixed(output: &str, start: usize) -> String {
        let mut output = output.to_owned();
        prefix_lines(&mut output, start, "> ", &mut String::new());
        output
    }

    #[test]
    fn lines_without_content_have_no_trailing_space() {
        assert_eq!(prefixed("> ", 2), ">");
        assert_eq!(prefixed("> \nfoo", 2), ">\n> foo");
        assert_eq!(prefixed("> a\n\nb", 2), "> a\n>\n> b");
        assert_eq!(prefixed("> \n", 2), ">\n>");
    }
}
