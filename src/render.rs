//! Converts a document tree into Markdown.

use std::fmt::Write;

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
struct Context {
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

impl Context {
    fn nested(self, indent: usize) -> Self {
        Context {
            indent: self.indent + indent,
            tight: false,
            bullet: None,
            file_start: false,
            after_checkbox: false,
        }
    }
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

/// Renders a document one block at a time.
pub(crate) struct DocumentWriter<'a> {
    renderer: &'a Renderer,
    context: Context,
    output: String,
    previous: Option<Block<'a>>,
    list_marker: Option<char>,
    scratch: RenderScratch<'static>,
}

impl<'a> DocumentWriter<'a> {
    pub(crate) fn new(renderer: &'a Renderer, has_front_matter: bool, input_len: usize) -> Self {
        DocumentWriter {
            renderer,
            context: Context {
                indent: 0,
                tight: false,
                bullet: None,
                file_start: !has_front_matter,
                after_checkbox: false,
            },
            output: String::with_capacity(input_len.saturating_add(input_len / 8)),
            previous: None,
            list_marker: None,
            scratch: RenderScratch::default(),
        }
    }

    pub(crate) fn push(&mut self, block: Block<'a>) {
        let mut scratch = std::mem::take(&mut self.scratch).recycle();
        self.renderer.block_into(
            &block,
            self.previous.as_ref(),
            &mut self.list_marker,
            self.context,
            &mut self.output,
            &mut scratch,
        );
        self.scratch = scratch.recycle();
        self.previous = Some(block);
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
    /// Renders a document. The output ends with a newline if it is not empty.
    pub(crate) fn document(
        &self,
        blocks: &[Block<'_>],
        has_front_matter: bool,
        input_len: usize,
    ) -> String {
        let mut writer = DocumentWriter::new(self, has_front_matter, input_len);
        self.blocks_into(
            blocks,
            writer.context,
            &mut writer.output,
            &mut RenderScratch::default(),
        );
        writer.finish()
    }

    fn blocks<'a>(
        &self,
        blocks: &'a [Block<'a>],
        context: Context,
        scratch: &mut RenderScratch<'a>,
    ) -> String {
        let mut output = String::new();
        self.blocks_into(blocks, context, &mut output, scratch);
        output
    }

    fn blocks_into<'a>(
        &self,
        blocks: &'a [Block<'a>],
        context: Context,
        output: &mut String,
        scratch: &mut RenderScratch<'a>,
    ) {
        let mut previous: Option<&Block> = None;
        let mut list_marker = None;
        for block in blocks {
            self.block_into(block, previous, &mut list_marker, context, output, scratch);
            previous = Some(block);
        }
    }

    /// Renders the block after `previous`.
    ///
    /// `list_marker` is the marker of `previous`, or `None` if `previous` is not
    /// a list. This function changes it to the same information for `block`.
    fn block_into<'a>(
        &self,
        block: &'a Block<'a>,
        previous: Option<&Block<'_>>,
        list_marker: &mut Option<char>,
        context: Context,
        output: &mut String,
        scratch: &mut RenderScratch<'a>,
    ) {
        let blank_line = match previous {
            Some(previous) => {
                let blank_line = match (&previous.kind, &block.kind) {
                    // A definition cannot interrupt a paragraph.
                    (BlockKind::Paragraph { .. }, BlockKind::LinkDefinition { .. }) => true,
                    _ => !context.tight && needs_blank_line(previous, block),
                };
                output.push_str(if blank_line { "\n\n" } else { "\n" });
                blank_line
            }
            None => false,
        };
        let previous_marker = list_marker.take();
        match &block.kind {
            BlockKind::Paragraph { content, .. } => {
                let at_line_start = previous.is_some() || !context.after_checkbox;
                self.paragraph_into(content, context.indent, at_line_start, output, scratch);
            }
            BlockKind::Heading(heading) => self.heading_into(heading, output, scratch),
            BlockKind::Quote { alert, blocks } => {
                let mut content = self.blocks(blocks, context.nested(2), scratch);
                if alert.is_none() && is_alert_label(&content) {
                    content = escape_line_start(&content);
                }
                if let Some(label) = alert {
                    output.push_str("> [!");
                    output.push_str(label);
                    output.push(']');
                    match blocks.first().map(|block| &block.kind) {
                        None => {}
                        // Some lists cannot interrupt a paragraph, and the
                        // parser reads the label as a paragraph.
                        Some(BlockKind::List(_)) => {
                            output.push_str("\n>\n");
                            push_prefixed(output, &content, "> ", "> ");
                        }
                        Some(_) => {
                            output.push('\n');
                            push_prefixed(output, &content, "> ", "> ");
                        }
                    }
                } else {
                    push_prefixed(output, &content, "> ", "> ");
                }
            }
            BlockKind::Code { info, text } => {
                // Indented code after one of these blocks can become a part
                // of that block.
                let needs_fence = previous.is_some_and(|previous| {
                    matches!(
                        previous.kind,
                        BlockKind::List(_)
                            | BlockKind::Footnote { .. }
                            | BlockKind::DefinitionList(_)
                    )
                });
                match info {
                    None if !needs_fence => push_prefixed(
                        output,
                        text.strip_suffix('\n').unwrap_or(text),
                        "    ",
                        "    ",
                    ),
                    _ => push_fenced(output, info.as_deref().unwrap_or_default(), text),
                }
            }
            BlockKind::Html(html) => output.push_str(html),
            BlockKind::List(list) => {
                // At the start of an item, a second equal bullet could
                // become a part of a thematic break.
                let avoid = match previous {
                    None => context.bullet,
                    Some(_) => previous_marker,
                };
                let marker = self.list_marker(list, avoid);
                self.list_into(list, marker, context, output, scratch);
                *list_marker = Some(marker);
            }
            BlockKind::Footnote { label, blocks } => {
                let content = self.blocks(blocks, context.nested(4), scratch);
                let mut prefix = String::with_capacity(label.len() + 5);
                prefix.push_str("[^");
                prefix.push_str(label);
                prefix.push_str("]: ");
                push_prefixed(output, &content, &prefix, "    ");
            }
            BlockKind::DefinitionList(parts) => {
                self.definition_list_into(parts, context, output, scratch);
            }
            BlockKind::Table(table) => self.table_into(table, output, scratch),
            BlockKind::Rule => {
                // `---` can also be front matter, a heading underline, or a
                // part of the item marker.
                let is_ambiguous = match previous {
                    Some(_) => !blank_line,
                    None => context.file_start || context.bullet == Some('-'),
                };
                output.push_str(if is_ambiguous { "***" } else { "---" });
            }
            BlockKind::LinkDefinition { label, dest, title } => {
                output.push('[');
                output.push_str(label);
                output.push_str("]: ");
                push_link_target(output, dest, title);
            }
            BlockKind::Ignored(text) => output.push_str(text),
        }
    }

    fn fill_fragments<'a>(
        &self,
        content: &'a [Inline<'a>],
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
        inline::fragments_into(content, style, fragments);
    }

    fn paragraph_into<'a>(
        &self,
        content: &'a [Inline<'a>],
        indent: usize,
        at_line_start: bool,
        output: &mut String,
        scratch: &mut RenderScratch<'a>,
    ) {
        let wrap = match self.wrap {
            Wrap::Width(width) => Wrap::Width(width.saturating_sub(indent)),
            wrap => wrap,
        };
        self.fill_fragments(
            content,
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

    fn heading_into<'a>(
        &self,
        heading: &'a Heading<'a>,
        output: &mut String,
        scratch: &mut RenderScratch<'a>,
    ) {
        self.fill_fragments(&heading.content, false, false, &mut scratch.fragments);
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
            Some(if heading.level == 1 { "===" } else { "---" })
        };
        if underline.is_none() {
            // Without an escape, these characters would be a closing sequence.
            let before = text.trim_end_matches('#');
            if before.len() < text.len() && (before.is_empty() || before.ends_with(' ')) {
                text.insert(text.len() - 1, '\\');
            }
        }
        if let Some(attributes) = &heading.attributes {
            if let Some(Inline::HardBreak { .. }) = heading.content.last() {
                text.push('\n');
            } else if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(attributes);
        } else if heading.closed && text.ends_with('}') {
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
                for _ in 0..heading.level {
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
    fn list_marker(&self, list: &List<'_>, avoid: Option<char>) -> char {
        let candidates = match (&list.numbering, self.bullet) {
            (Some(_), _) => ['.', ')'],
            (None, Bullet::Dash) => ['-', '*'],
            (None, Bullet::Asterisk) => ['*', '-'],
            (None, Bullet::Plus) => ['+', '-'],
        };
        if avoid == Some(candidates[0]) {
            candidates[1]
        } else {
            candidates[0]
        }
    }

    fn list_into<'a>(
        &self,
        list: &'a List<'a>,
        marker: char,
        context: Context,
        output: &mut String,
        scratch: &mut RenderScratch<'a>,
    ) {
        let mut prefix = String::with_capacity(12);
        let mut first_prefix = String::new();
        let mut content = String::new();
        let mut check_buf = String::new();
        for (index, item) in list.items.iter().enumerate() {
            if index > 0 {
                output.push_str(if list.loose { "\n\n" } else { "\n" });
            }
            prefix.clear();
            match &list.numbering {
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
                &item.blocks,
                Context {
                    tight: !list.loose,
                    bullet: list.numbering.is_none().then_some(marker),
                    after_checkbox: item.checked.is_some(),
                    ..context.nested(prefix.len())
                },
                &mut content,
                scratch,
            );
            // For example, `* **` is a thematic break and not an item.
            let starts_with_text = matches!(
                item.blocks.first().map(|block| &block.kind),
                Some(BlockKind::Paragraph { .. })
            );
            if starts_with_text && item.checked.is_none() {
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
            if let Some(checked) = item.checked {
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
        parts: &'a [DefinitionPart<'a>],
        context: Context,
        output: &mut String,
        scratch: &mut RenderScratch<'a>,
    ) {
        let mut content = String::new();
        for (index, part) in parts.iter().enumerate() {
            match part {
                DefinitionPart::Term(term_content) => {
                    // A blank line after an empty definition ends the list.
                    let after_empty = index > 0
                        && matches!(
                            &parts[index - 1],
                            DefinitionPart::Definition { blocks, .. } if blocks.is_empty()
                        );
                    if index > 0 {
                        output.push_str(if after_empty { "\n" } else { "\n\n" });
                    }
                    self.paragraph_into(term_content, context.indent, true, output, scratch);
                }
                DefinitionPart::Definition {
                    blocks,
                    blank_before,
                } => {
                    output.push_str(if *blank_before { "\n\n" } else { "\n" });
                    let tight = blocks.iter().any(|block| {
                        matches!(block.kind, BlockKind::Paragraph { tight: true, .. })
                    });
                    let context = Context {
                        tight,
                        ..context.nested(2)
                    };
                    content.clear();
                    self.blocks_into(blocks, context, &mut content, scratch);
                    push_prefixed(output, &content, ": ", "  ");
                }
            }
        }
    }

    fn table_into<'a>(
        &self,
        table: &'a Table<'a>,
        output: &mut String,
        scratch: &mut RenderScratch<'a>,
    ) {
        let num_rows = table.rows.len();
        let total_cells: usize = table
            .rows
            .iter()
            .map(|row| row.cells.len() + row.extra.len())
            .sum();
        let mut buf = table::TableBuf {
            text: String::with_capacity(total_cells.saturating_mul(8)),
            cells: Vec::with_capacity(total_cells),
            row_offsets: Vec::with_capacity(num_rows + 1),
        };
        buf.row_offsets.push(0);
        for row in &table.rows {
            for cell in &row.cells {
                self.fill_fragments(cell, true, false, &mut scratch.fragments);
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
            for extra in &row.extra {
                let start = buf.text.len();
                buf.text.push_str(extra);
                let end = buf.text.len();
                let width = layout::display_width(extra);
                buf.cells.push((start..end, width));
            }
            buf.row_offsets.push(buf.cells.len());
        }
        table::render_into(output, &table.alignments, &buf);
    }
}

/// Returns true if there must be a blank line between two adjacent blocks.
fn needs_blank_line(previous: &Block<'_>, next: &Block<'_>) -> bool {
    use BlockKind::{Footnote, Html, Ignored, LinkDefinition, Paragraph};
    match (&previous.kind, &next.kind) {
        // Authors use these without blank lines, so keep the input as it is.
        (Html(_), _)
        | (LinkDefinition { .. } | Ignored(_), LinkDefinition { .. } | Ignored(_))
        | (Footnote { .. }, Footnote { .. }) => next.blank_before,
        // After a blank line, a tag on its own line would be an HTML block.
        (LinkDefinition { .. }, Paragraph { content, .. })
            if matches!(content.first(), Some(Inline::Html(_))) =>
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
