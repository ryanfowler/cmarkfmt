//! Puts inline content on lines.

use std::borrow::Cow;

use unicode_width::UnicodeWidthStr;

use crate::escape::{
    escape_link_definition_at, has_definition_label, interrupts_paragraph,
    interrupts_paragraph_with_x, push_escaped_line_start, starts_block, starts_block_with_x,
};

use crate::{Syntax, Wrap};

/// A line with this indentation always continues a paragraph.
const INDENT: &str = "    ";

/// A part of the inline content of a block.
#[derive(Debug)]
pub(crate) enum Fragment<'a> {
    /// Text that must stay on one line, unless it contains a line break itself.
    Solid {
        text: Cow<'a, str>,
        /// True if a backslash can escape the first character.
        escapable: bool,
    },
    Space,
    SoftBreak,
    HardBreak {
        /// True if there must be a space before the backslash. Without it, the
        /// backslash could change a literal character into a delimiter.
        needs_space: bool,
    },
}

/// Returns the display width of `text`, using a fast path for printable ASCII.
#[inline]
pub(crate) fn display_width(text: &str) -> usize {
    if text.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        text.len()
    } else {
        text.width()
    }
}

/// Appends the content on one line to `output`. Returns `false` if this is not
/// possible (leaving `output` unchanged).
pub(crate) fn single_line_into(output: &mut String, fragments: &[Fragment<'_>]) -> bool {
    let mut cap = 0;
    for fragment in fragments {
        match fragment {
            Fragment::HardBreak { .. } => return false,
            Fragment::Solid { text, .. } => {
                if text.contains('\n') {
                    return false;
                }
                cap += text.len();
            }
            Fragment::Space | Fragment::SoftBreak => cap += 1,
        }
    }
    output.reserve(cap);
    let start = output.len();
    let mut need_space = false;
    for fragment in fragments {
        match fragment {
            Fragment::Solid { text, .. } => {
                if need_space && output.len() > start {
                    output.push(' ');
                }
                need_space = false;
                output.push_str(text);
            }
            Fragment::Space | Fragment::SoftBreak => {
                need_space = true;
            }
            Fragment::HardBreak { .. } => unreachable!(),
        }
    }
    true
}

/// Reusable scratch buffers for [`lines_into`].
#[derive(Default)]
pub(crate) struct LayoutScratch {
    line: String,
    word_buf: String,
}

/// Appends the content as the lines of a paragraph to `output`.
///
/// `at_line_start` is false if there is other text before the content on its
/// first line. Then the first line cannot start a different block.
pub(crate) fn lines_into(
    output: &mut String,
    fragments: &[Fragment<'_>],
    wrap: Wrap,
    syntax: Syntax,
    at_line_start: bool,
    scratch: &mut LayoutScratch,
) {
    // A new line break could change this text into a link definition or a fence.
    let wrap = match wrap {
        Wrap::Width(_) if at_line_start && is_fragile(fragments) => Wrap::Preserve,
        _ => wrap,
    };
    let output_start = output.len();
    scratch.line.clear();
    let word_buf = &mut scratch.word_buf;
    let mut layout = Layout {
        output,
        output_start,
        line: &mut scratch.line,
        current_width: 0,
        track_width: matches!(wrap, Wrap::Width(_)),
        line_escapable: false,
        syntax,
        at_line_start,
    };
    let mut break_pending = false;
    let mut index = 0;
    while index < fragments.len() {
        match &fragments[index] {
            Fragment::Solid { text, escapable } => {
                let escapable = *escapable;
                let text: &str = if matches!(fragments.get(index + 1), Some(Fragment::Solid { .. }))
                {
                    word_buf.clear();
                    word_buf.push_str(text);
                    index += 1;
                    while let Some(Fragment::Solid { text, .. }) = fragments.get(index) {
                        word_buf.push_str(text);
                        index += 1;
                    }
                    word_buf.as_str()
                } else {
                    index += 1;
                    text.as_ref()
                };
                let mut known_single_line_width = None;
                let breaks = !layout.line.is_empty()
                    && match wrap {
                        Wrap::Preserve => break_pending,
                        Wrap::Never => false,
                        Wrap::Width(width) => {
                            let first_width = if let Some(nl) = text.find('\n') {
                                display_width(&text[..nl])
                            } else {
                                let w = display_width(text);
                                known_single_line_width = Some(w);
                                w
                            };
                            layout.line_width() + 1 + first_width > width
                                && !layout.is_html_tag()
                                && !interrupts_paragraph(text, syntax)
                                && !interrupts_paragraph_with_x(text, syntax)
                        }
                    };
                if breaks {
                    layout.escape_line_end();
                    layout.end_line();
                } else if !layout.line.is_empty() {
                    layout.line.push(' ');
                    layout.current_width += 1;
                }
                if layout.line.is_empty() {
                    layout.line_escapable = escapable;
                }
                if let Some(w) = known_single_line_width {
                    layout.line.push_str(text);
                    layout.current_width += w;
                } else {
                    layout.push(text);
                }
                break_pending = false;
            }
            Fragment::Space => {
                index += 1;
            }
            Fragment::SoftBreak => {
                break_pending = true;
                index += 1;
            }
            Fragment::HardBreak { needs_space } => {
                let needs_space = *needs_space;
                layout.escape_line_end();
                if break_pending && wrap == Wrap::Preserve {
                    layout.end_line();
                } else if needs_space {
                    layout.line.push(' ');
                    layout.current_width += 1;
                }
                layout.line.push('\\');
                layout.current_width += 1;
                layout.end_line();
                break_pending = false;
                index += 1;
            }
        }
    }
    layout.end_line();
    if at_line_start {
        escape_link_definition_at(layout.output, output_start);
    }
}

/// Returns true if a line break after the first words could change them into a
/// link definition or a code fence.
fn is_fragile(fragments: &[Fragment<'_>]) -> bool {
    let is_start = matches!(
        fragments.first(),
        Some(Fragment::Solid { text, .. }) if text.starts_with(['[', '\\', '`'])
    );
    if !is_start {
        return false;
    }
    let mut start = String::new();
    for fragment in fragments {
        match fragment {
            Fragment::Solid { text, .. } => start.push_str(text),
            _ => start.push(' '),
        }
    }
    let start = start.strip_prefix('\\').unwrap_or(&start);
    start.starts_with("```") || has_definition_label(start)
}

struct Layout<'a> {
    /// The complete lines.
    output: &'a mut String,
    /// Byte offset in `output` where this paragraph starts.
    output_start: usize,
    line: &'a mut String,
    /// Display width of the portion of `line` after its last `\n`.
    current_width: usize,
    /// True if `current_width` needs to be maintained (for `Wrap::Width`).
    track_width: bool,
    /// True if a backslash can escape the first character of the line.
    line_escapable: bool,
    syntax: Syntax,
    /// True if the first line is at the start of a block.
    at_line_start: bool,
}

impl Layout<'_> {
    /// Returns true if no complete line has been written to `output` yet.
    #[inline]
    fn is_first_line(&self) -> bool {
        self.output.len() == self.output_start
    }

    /// Returns the width of the line before the next word. This includes the
    /// escape that the line needs with that word.
    fn line_width(&self) -> usize {
        let is_escaped = self.line_escapable && self.is_block_start_with_x();
        self.current_width + usize::from(is_escaped)
    }

    /// Returns true if `line` would not be a part of the paragraph.
    fn is_block_start(&self, line: &str) -> bool {
        if self.is_first_line() {
            self.at_line_start && starts_block(line, self.syntax)
        } else {
            interrupts_paragraph(line, self.syntax)
        }
    }

    /// Returns true if `format!("{} x", self.line)` would not be a part of the
    /// paragraph.
    fn is_block_start_with_x(&self) -> bool {
        if self.is_first_line() {
            self.at_line_start && starts_block_with_x(self.line, self.syntax)
        } else {
            interrupts_paragraph_with_x(self.line, self.syntax)
        }
    }

    /// Adds text to the line. The text can contain line breaks.
    fn push(&mut self, text: &str) {
        if !text.contains('\n') {
            self.line.push_str(text);
            if self.track_width {
                self.current_width += display_width(text);
            }
            return;
        }
        for (index, line) in text.split('\n').enumerate() {
            if index > 0 {
                self.line.push('\n');
                let content = line.trim_start();
                let is_indented = line.len() - content.len() >= INDENT.len();
                if !is_indented && interrupts_paragraph(content, self.syntax) {
                    self.line.push_str(INDENT);
                    self.line.push_str(content);
                    if self.track_width {
                        self.current_width = INDENT.len() + display_width(content);
                    }
                    continue;
                }
                self.current_width = 0;
            }
            self.line.push_str(line);
            if self.track_width {
                self.current_width += display_width(line);
            }
        }
    }

    /// Returns true if the first line could become an HTML block.
    fn is_html_tag(&self) -> bool {
        self.is_first_line() && self.line.starts_with('<') && self.line.ends_with('>')
    }

    /// Escapes a backslash at the end of the line. Without the escape, it would
    /// make a hard line break, or escape the backslash of a hard line break.
    fn escape_line_end(&mut self) {
        let backslashes = self.line.len() - self.line.trim_end_matches('\\').len();
        if backslashes % 2 == 1 {
            self.line.push('\\');
            self.current_width += 1;
        }
    }

    fn end_line(&mut self) {
        if self.line.is_empty() {
            return;
        }
        let is_block_start = self.is_block_start(self.line);
        let is_first = self.is_first_line();
        if !is_first {
            self.output.push('\n');
        }
        // A backslash has no effect if backticks close a code span.
        let can_escape = self.line_escapable && (is_first || !self.line.starts_with('`'));
        if is_block_start && can_escape {
            push_escaped_line_start(self.output, self.line);
        } else {
            if is_block_start && !is_first {
                self.output.push_str(INDENT);
            }
            self.output.push_str(self.line);
        }
        self.line.clear();
        self.current_width = 0;
    }
}
