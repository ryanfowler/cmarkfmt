//! Converts a document tree into Markdown.

use crate::escape::{
    code_fence, escape_line_start, is_alert_label, is_thematic_break, link_target,
};
use crate::inline::{self, Style};
use crate::layout::{self, Fragment};
use crate::tree::*;
use crate::{Bullet, Emphasis, Syntax, Wrap, table};

/// The largest list item number that CommonMark permits.
const MAX_ITEM_NUMBER: u64 = 999_999_999;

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

impl Renderer {
    /// Renders a document. The output ends with a newline if it is not empty.
    pub(crate) fn document(&self, blocks: &[Block], has_front_matter: bool) -> String {
        let mut output = self.blocks(
            blocks,
            Context {
                indent: 0,
                tight: false,
                bullet: None,
                file_start: !has_front_matter,
                after_checkbox: false,
            },
        );
        if !output.is_empty() {
            output.push('\n');
        }
        output
    }

    fn blocks(&self, blocks: &[Block], context: Context) -> String {
        let mut output = String::new();
        let mut previous: Option<&Block> = None;
        // The marker of the previous block, if that block is a list.
        let mut list_marker = None;
        for block in blocks {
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
                    output.push_str(&self.paragraph(content, context.indent, at_line_start));
                }
                BlockKind::Heading(heading) => output.push_str(&self.heading(heading)),
                BlockKind::Quote { alert, blocks } => {
                    let mut content = self.blocks(blocks, context.nested(2));
                    if alert.is_none() && is_alert_label(&content) {
                        content = escape_line_start(&content);
                    }
                    if let Some(label) = alert {
                        let separator = match blocks.first().map(|block| &block.kind) {
                            None => "",
                            // Some lists cannot interrupt a paragraph, and the
                            // parser reads the label as a paragraph.
                            Some(BlockKind::List(_)) => "\n\n",
                            Some(_) => "\n",
                        };
                        content = format!("[!{label}]{separator}{content}");
                    }
                    push_prefixed(&mut output, &content, "> ", "> ");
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
                            &mut output,
                            text.strip_suffix('\n').unwrap_or(text),
                            "    ",
                            "    ",
                        ),
                        _ => push_fenced(&mut output, info.as_deref().unwrap_or_default(), text),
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
                    output.push_str(&self.list(list, marker, context));
                    list_marker = Some(marker);
                }
                BlockKind::Footnote { label, blocks } => {
                    let content = self.blocks(blocks, context.nested(4));
                    push_prefixed(&mut output, &content, &format!("[^{label}]: "), "    ");
                }
                BlockKind::DefinitionList(parts) => {
                    output.push_str(&self.definition_list(parts, context));
                }
                BlockKind::Table(table) => output.push_str(&self.table(table)),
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
                    output.push_str(&format!("[{label}]: {}", link_target(dest, title)));
                }
                BlockKind::Ignored(text) => output.push_str(text),
            }
            previous = Some(block);
        }
        output
    }

    fn fragments<'a>(&self, content: &'a [Inline], in_table: bool) -> Vec<Fragment<'a>> {
        let style = Style {
            emphasis: self.emphasis,
            keep_markers: self.keep_markers,
            in_table,
        };
        inline::fragments(content, style)
    }

    fn paragraph(&self, content: &[Inline], indent: usize, at_line_start: bool) -> String {
        let wrap = match self.wrap {
            Wrap::Width(width) => Wrap::Width(width.saturating_sub(indent)),
            wrap => wrap,
        };
        layout::lines(
            &self.fragments(content, false),
            wrap,
            self.syntax,
            at_line_start,
        )
    }

    fn heading(&self, heading: &Heading) -> String {
        let fragments = self.fragments(&heading.content, false);
        let (mut text, underline) = match layout::single_line(&fragments) {
            Some(text) => (text, None),
            // Only a heading with an underline can have more than one line.
            None => (
                layout::lines(&fragments, Wrap::Preserve, self.syntax, true),
                Some(if heading.level == 1 { "===" } else { "---" }),
            ),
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
            Some(underline) => format!("{text}\n{underline}"),
            None if text.is_empty() => "#".repeat(heading.level),
            None => format!("{} {text}", "#".repeat(heading.level)),
        }
    }

    /// Selects the marker character of a list. The result is not `avoid`.
    fn list_marker(&self, list: &List, avoid: Option<char>) -> char {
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

    fn list(&self, list: &List, marker: char, context: Context) -> String {
        let mut output = String::new();
        for (index, item) in list.items.iter().enumerate() {
            if index > 0 {
                output.push_str(if list.loose { "\n\n" } else { "\n" });
            }
            let prefix = match &list.numbering {
                None => format!("{marker} "),
                Some(numbering) => {
                    let offset = if numbering.constant { 0 } else { index as u64 };
                    let number = numbering.start.saturating_add(offset).min(MAX_ITEM_NUMBER);
                    format!("{number}{marker} ")
                }
            };
            let mut content = self.blocks(
                &item.blocks,
                Context {
                    tight: !list.loose,
                    bullet: list.numbering.is_none().then_some(marker),
                    after_checkbox: item.checked.is_some(),
                    ..context.nested(prefix.len())
                },
            );
            // For example, `* **` is a thematic break and not an item.
            let starts_with_text = matches!(
                item.blocks.first().map(|block| &block.kind),
                Some(BlockKind::Paragraph { .. })
            );
            let first_line = content.split('\n').next().unwrap_or_default();
            if starts_with_text
                && item.checked.is_none()
                && is_thematic_break(&format!("{prefix}{first_line}"))
            {
                content = escape_line_start(&content);
            }
            if let Some(checked) = item.checked {
                let checkbox = if checked { "[x]" } else { "[ ]" };
                let separator = match content.is_empty() {
                    true => "",
                    false if starts_with_text => " ",
                    false => "\n",
                };
                content = format!("{checkbox}{separator}{content}");
            }
            push_prefixed(&mut output, &content, &prefix, &" ".repeat(prefix.len()));
        }
        output
    }

    fn definition_list(&self, parts: &[DefinitionPart], context: Context) -> String {
        let mut output = String::new();
        for (index, part) in parts.iter().enumerate() {
            match part {
                DefinitionPart::Term(content) => {
                    // A blank line after an empty definition ends the list.
                    let after_empty = index > 0
                        && matches!(
                            &parts[index - 1],
                            DefinitionPart::Definition { blocks, .. } if blocks.is_empty()
                        );
                    if index > 0 {
                        output.push_str(if after_empty { "\n" } else { "\n\n" });
                    }
                    output.push_str(&self.paragraph(content, context.indent, true));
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
                    let content = self.blocks(blocks, context);
                    push_prefixed(&mut output, &content, ": ", "  ");
                }
            }
        }
        output
    }

    fn table(&self, table: &Table) -> String {
        let rows: Vec<Vec<String>> = table
            .rows
            .iter()
            .map(|row| {
                let cells = row.cells.iter().map(|cell| {
                    let fragments = self.fragments(cell, true);
                    layout::single_line(&fragments).unwrap_or_else(|| {
                        layout::lines(&fragments, Wrap::Never, self.syntax, false)
                            .replace('\n', " ")
                    })
                });
                cells.chain(row.extra.iter().cloned()).collect()
            })
            .collect();
        table::render(&table.alignments, &rows)
    }
}

/// Returns true if there must be a blank line between two adjacent blocks.
fn needs_blank_line(previous: &Block, next: &Block) -> bool {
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
    let fence = code_fence(text, marker);
    let separator = if info.starts_with(marker) { " " } else { "" };
    output.push_str(&format!("{fence}{separator}{info}\n{text}"));
    if !text.is_empty() && !text.ends_with('\n') {
        output.push('\n');
    }
    output.push_str(&fence);
}
