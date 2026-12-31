//! Converts a document tree into Markdown.

use std::fmt::Write;

use pulldown_cmark::Alignment;

use crate::escape::{
    code_fence_len, escape_line_start, is_alert_label, is_thematic_break, push_link_target,
};
use crate::inline::{self, Style};
use crate::layout::{self, LineWriter};
use crate::output::Output;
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
    output: Output,
    previous: Option<Previous>,
    /// Reusable scratch buffers. No function keeps data in them across calls.
    scratch: Scratch,
}

#[derive(Default)]
struct Scratch {
    buffer: String,
    table: table::TableBuf,
}

impl<'a> DocumentWriter<'a> {
    pub(crate) fn new(renderer: &'a Renderer, has_front_matter: bool, input_len: usize) -> Self {
        DocumentWriter {
            renderer,
            has_front_matter,
            output: Output::with_capacity(input_len.saturating_add(input_len / 8)),
            previous: None,
            scratch: Scratch::default(),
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
            &mut self.scratch,
        );
    }

    /// Returns the output. It ends with a newline if it is not empty.
    pub(crate) fn finish(self) -> String {
        let mut text = self.output.text;
        if !text.is_empty() {
            text.push('\n');
        }
        text
    }
}

impl Renderer {
    fn blocks_into<'a>(
        &self,
        blocks: &'a [Block<'a>],
        context: Context<'a>,
        output: &mut Output,
        scratch: &mut Scratch,
    ) {
        self.blocks_after(&mut None, blocks, context, output, scratch);
    }

    /// Renders the blocks after `previous`, and replaces it with the last block.
    fn blocks_after<'a>(
        &self,
        previous: &mut Option<Previous>,
        blocks: &'a [Block<'a>],
        context: Context<'a>,
        output: &mut Output,
        scratch: &mut Scratch,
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
        output: &mut Output,
        scratch: &mut Scratch,
    ) -> Previous {
        let blank_line = previous.is_some_and(|previous| {
            let blank_line = match (previous, &block.kind) {
                // A definition cannot interrupt a paragraph.
                (Previous::Paragraph, BlockKind::LinkDefinition(_)) => true,
                _ => !context.tight && needs_blank_line(previous, block, context.tree),
            };
            separate(output, blank_line);
            blank_line
        });
        match &block.kind {
            BlockKind::Paragraph { content, .. } => {
                let at_line_start = previous.is_some() || !context.after_checkbox;
                self.paragraph_into(
                    *content,
                    context,
                    at_line_start,
                    output,
                    &mut scratch.buffer,
                );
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
                    &mut scratch.buffer,
                );
            }
            BlockKind::Quote { alert } => {
                output.text.push_str("> ");
                output.nested("> ", |output| {
                    let start = output.text.len();
                    if let Some(label) = alert {
                        output.text.push_str("[!");
                        output.text.push_str(label);
                        output.text.push(']');
                        match children.first().map(|block| &block.kind) {
                            None => return,
                            // Some lists cannot interrupt a paragraph, and the
                            // parser reads the label as a paragraph.
                            Some(BlockKind::List { .. }) => output.blank_line(),
                            Some(_) => output.new_line(),
                        }
                    }
                    self.blocks_into(children, context.nested(2), output, scratch);
                    if alert.is_none() && is_alert_label(&output.text[start..]) {
                        // This is the escape for a bracket.
                        output.text.insert(start, '\\');
                    }
                });
            }
            BlockKind::Code { info, text } => {
                let needs_fence = matches!(
                    previous,
                    Some(Previous::List { .. } | Previous::Footnote | Previous::DefinitionList)
                );
                match info {
                    None if !needs_fence => {
                        let text = text.strip_suffix('\n').unwrap_or(text);
                        output.text.push_str("    ");
                        output.nested("    ", |output| output.push_lines(text));
                    }
                    _ => push_fenced(output, info.unwrap_or_default(), text),
                }
            }
            BlockKind::Html(html) => {
                output.push_lines(html);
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
                output.text.push_str("[^");
                output.text.push_str(label);
                output.text.push_str("]: ");
                output.nested("    ", |output| {
                    self.blocks_into(children, context.nested(4), output, scratch);
                });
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
                output
                    .text
                    .push_str(if is_ambiguous { "***" } else { "---" });
            }
            BlockKind::LinkDefinition(definition) => {
                output.text.push('[');
                output.text.push_str(&definition.label);
                output.text.push_str("]: ");
                push_link_target(&mut output.text, &definition.dest, &definition.title);
                return Previous::LinkDefinition;
            }
            BlockKind::Ignored(text) => {
                output.push_lines(text);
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
        output: &mut Output,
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
        output: &mut Output,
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
                let mut line = Output::default();
                self.content_into(content, tree, Wrap::Never, false, false, &mut line, buffer);
                if layout::is_fragile(&line.text) {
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
        output: &mut Output,
        buffer: &mut String,
    ) {
        let start = output.text.len();
        for _ in 0..level {
            output.text.push('#');
        }
        output.text.push(' ');
        let mut text_start = output.text.len();
        let is_single_line =
            self.content_into(content, tree, Wrap::Never, false, false, output, buffer);
        if is_single_line {
            // Without an escape, these characters would be a closing sequence.
            let text = &output.text[text_start..];
            let before = text.trim_end_matches('#');
            if before.len() < text.len() && (before.is_empty() || before.ends_with(' ')) {
                output.text.insert(output.text.len() - 1, '\\');
            }
        } else {
            // Only a heading with an underline can have more than one line.
            output.text.truncate(start);
            text_start = start;
            self.content_into(content, tree, Wrap::Preserve, true, false, output, buffer);
        }
        let is_empty = output.text.len() == text_start;
        if let Some(attributes) = attributes {
            if let Some((Inline::HardBreak { .. }, _)) = siblings(content).last() {
                output.new_line();
            } else if !is_empty {
                output.text.push(' ');
            }
            output.text.push_str(attributes);
        } else if closed && output.text[text_start..].ends_with('}') {
            // Without the closing sequence, this text would be an attribute.
            output.text.push_str(" #");
        } else if is_empty && is_single_line {
            // Remove the space after the marker.
            output.text.pop();
        }
        if !is_single_line {
            output.new_line();
            output.text.push_str(if level == 1 { "===" } else { "---" });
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
        output: &mut Output,
        scratch: &mut Scratch,
    ) {
        for (index, (item, children)) in siblings(items).enumerate() {
            let BlockKind::Item { checked } = item.kind else {
                unreachable!("the children of a list are items");
            };
            if index > 0 {
                separate(output, loose);
            }
            let item_start = output.text.len();
            match numbering {
                None => output.text.push(marker),
                Some(numbering) => {
                    let offset = if numbering.constant { 0 } else { index as u64 };
                    let number = numbering.start.saturating_add(offset).min(MAX_ITEM_NUMBER);
                    let _ = write!(output.text, "{number}{marker}");
                }
            }
            output.text.push(' ');
            let indent = &SPACES[..output.text.len() - item_start];
            let starts_with_text = matches!(
                children.first().map(|block| &block.kind),
                Some(BlockKind::Paragraph { .. })
            );
            let context = Context {
                tight: !loose,
                bullet: numbering.is_none().then_some(marker),
                after_checkbox: checked.is_some(),
                ..context.nested(indent.len())
            };
            output.nested(indent, |output| {
                if let Some(checked) = checked {
                    output.text.push_str(if checked { "[x]" } else { "[ ]" });
                    if starts_with_text {
                        output.text.push(' ');
                    } else if !children.is_empty() {
                        output.new_line();
                    }
                }
                let start = output.text.len();
                self.blocks_into(children, context, output, scratch);
                // For example, `* **` is a thematic break and not an item.
                if starts_with_text && checked.is_none() && numbering.is_none() {
                    let is_break = output.text[start..].starts_with(['-', '*', ' '])
                        && output.text[item_start..]
                            .split('\n')
                            .next()
                            .is_some_and(is_thematic_break);
                    if is_break {
                        let content = escape_line_start(&output.text[start..]);
                        output.text.truncate(start);
                        output.text.push_str(&content);
                    }
                }
            });
        }
    }

    fn definition_list_into<'a>(
        &self,
        parts: &'a [Block<'a>],
        context: Context<'a>,
        output: &mut Output,
        scratch: &mut Scratch,
    ) {
        let mut is_first = true;
        let mut after_empty = false;
        for (part, children) in siblings(parts) {
            if let BlockKind::Term(term) = part.kind {
                if !is_first {
                    // A blank line after an empty definition ends the list.
                    separate(output, !after_empty);
                }
                self.paragraph_into(term, context, true, output, &mut scratch.buffer);
                after_empty = false;
            } else {
                separate(output, part.blank_before);
                let tight = siblings(children).any(|(block, _)| {
                    matches!(block.kind, BlockKind::Paragraph { tight: true, .. })
                });
                let context = Context {
                    tight,
                    ..context.nested(2)
                };
                output.text.push_str(": ");
                output.nested("  ", |output| {
                    self.blocks_into(children, context, output, scratch);
                });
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
        output: &mut Output,
        scratch: &mut Scratch,
    ) {
        let buf = &mut scratch.table;
        let buffer = &mut scratch.buffer;
        buf.clear();
        for (row, cells) in siblings(rows) {
            for (cell, _) in siblings(cells) {
                let BlockKind::Cell(content) = cell.kind else {
                    unreachable!("the children of a row are cells");
                };
                let content = context.tree.content(content);
                let start = buf.content.text.len();
                let tree = context.tree;
                self.content_into(
                    content,
                    tree,
                    Wrap::Never,
                    false,
                    true,
                    &mut buf.content,
                    buffer,
                );
                let cell_text = &buf.content.text[start..];
                let width = if cell_text
                    .as_bytes()
                    .iter()
                    .fold(true, |ok, &b| ok & (0x20..=0x7e).contains(&b))
                {
                    cell_text.len()
                } else {
                    if cell_text.contains('\n') {
                        let replaced = cell_text.replace('\n', " ");
                        buf.content.text.truncate(start);
                        buf.content.text.push_str(&replaced);
                    }
                    layout::display_width(&buf.content.text[start..])
                };
                let end = buf.content.text.len();
                buf.cells.push((start..end, width));
            }
            let BlockKind::Row { extra } = &row.kind else {
                unreachable!("the children of a table are rows");
            };
            for extra in extra {
                let start = buf.content.text.len();
                buf.content.text.push_str(extra);
                let end = buf.content.text.len();
                let width = layout::display_width(extra);
                buf.cells.push((start..end, width));
            }
            buf.row_offsets.push(buf.cells.len());
        }
        table::render_into(output, alignments, buf);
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

/// Starts a new line, after an empty line if `blank_line` is true.
fn separate(output: &mut Output, blank_line: bool) {
    if blank_line {
        output.blank_line();
    } else {
        output.new_line();
    }
}

fn push_fenced(output: &mut Output, info: &str, text: &str) {
    let marker = if info.contains('`') { '~' } else { '`' };
    let fence_len = code_fence_len(text, marker);
    for _ in 0..fence_len {
        output.text.push(marker);
    }
    if info.starts_with(marker) {
        output.text.push(' ');
    }
    output.text.push_str(info);
    if !text.is_empty() {
        output.new_line();
        output.push_lines(text.strip_suffix('\n').unwrap_or(text));
    }
    output.new_line();
    for _ in 0..fence_len {
        output.text.push(marker);
    }
}
