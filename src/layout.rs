//! Puts inline content on lines.

use unicode_width::UnicodeWidthStr;

use crate::escape::{
    escape_line_start, escape_link_definition, has_definition_label, interrupts_paragraph,
    starts_block,
};

use crate::{Syntax, Wrap};

/// A line with this indentation always continues a paragraph.
const INDENT: &str = "    ";

/// A part of the inline content of a block.
#[derive(Debug)]
pub(crate) enum Fragment {
    /// Text that must stay on one line, unless it contains a line break itself.
    Solid {
        text: String,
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

/// Returns the content on one line. Returns `None` if this is not possible.
pub(crate) fn single_line(fragments: &[Fragment]) -> Option<String> {
    let is_multiline = |fragment: &Fragment| match fragment {
        Fragment::HardBreak { .. } => true,
        Fragment::Solid { text, .. } => text.contains('\n'),
        _ => false,
    };
    if fragments.iter().any(is_multiline) {
        return None;
    }
    // The syntax has an effect only at the start of a line.
    Some(lines(fragments, Wrap::Never, Syntax::CommonMark, false))
}

/// Returns the content as the lines of a paragraph.
///
/// `at_line_start` is false if there is other text before the content on its
/// first line. Then the first line cannot start a different block.
pub(crate) fn lines(
    fragments: &[Fragment],
    wrap: Wrap,
    syntax: Syntax,
    at_line_start: bool,
) -> String {
    // A new line break could change this text into a link definition or a fence.
    let wrap = match wrap {
        Wrap::Width(_) if at_line_start && is_fragile(fragments) => Wrap::Preserve,
        _ => wrap,
    };
    let mut layout = Layout {
        output: String::new(),
        line: String::new(),
        line_escapable: false,
        syntax,
        at_line_start,
    };
    let mut break_pending = false;
    for word in words(fragments) {
        match word {
            Word::Text { text, escapable } => {
                let breaks = !layout.line.is_empty()
                    && match wrap {
                        Wrap::Preserve => break_pending,
                        Wrap::Never => false,
                        Wrap::Width(width) => {
                            let first = text.split('\n').next().unwrap_or_default();
                            layout.line_width() + 1 + first.width() > width
                                && !layout.is_html_tag()
                                && !interrupts_paragraph(&text, syntax)
                                && !interrupts_paragraph(&format!("{text} x"), syntax)
                        }
                    };
                if breaks {
                    layout.escape_line_end();
                    layout.end_line();
                } else if !layout.line.is_empty() {
                    layout.line.push(' ');
                }
                if layout.line.is_empty() {
                    layout.line_escapable = escapable;
                }
                layout.push(&text);
                break_pending = false;
            }
            Word::SoftBreak => break_pending = true,
            Word::HardBreak { needs_space } => {
                layout.escape_line_end();
                if break_pending && wrap == Wrap::Preserve {
                    layout.end_line();
                } else if needs_space {
                    layout.line.push(' ');
                }
                layout.line.push('\\');
                layout.end_line();
                break_pending = false;
            }
        }
    }
    layout.end_line();
    if at_line_start {
        escape_link_definition(&mut layout.output);
    }
    layout.output
}

/// Returns true if a line break after the first words could change them into a
/// link definition or a code fence.
fn is_fragile(fragments: &[Fragment]) -> bool {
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

enum Word {
    Text { text: String, escapable: bool },
    SoftBreak,
    HardBreak { needs_space: bool },
}

/// Joins fragments that have no space between them.
fn words(fragments: &[Fragment]) -> Vec<Word> {
    let mut words = Vec::new();
    let mut joins = false;
    for fragment in fragments {
        match fragment {
            Fragment::Solid { text, escapable } => {
                match words.last_mut() {
                    Some(Word::Text { text: last, .. }) if joins => last.push_str(text),
                    _ => words.push(Word::Text {
                        text: text.clone(),
                        escapable: *escapable,
                    }),
                }
                joins = true;
                continue;
            }
            Fragment::Space => {}
            Fragment::SoftBreak => words.push(Word::SoftBreak),
            Fragment::HardBreak { needs_space } => words.push(Word::HardBreak {
                needs_space: *needs_space,
            }),
        }
        joins = false;
    }
    words
}

struct Layout {
    /// The complete lines.
    output: String,
    line: String,
    /// True if a backslash can escape the first character of the line.
    line_escapable: bool,
    syntax: Syntax,
    /// True if the first line is at the start of a block.
    at_line_start: bool,
}

impl Layout {
    /// Returns the width of the line before the next word. This includes the
    /// escape that the line needs with that word.
    fn line_width(&self) -> usize {
        let width = self.line.rsplit('\n').next().unwrap_or_default().width();
        let is_escaped = self.line_escapable && self.is_block_start(&format!("{} x", self.line));
        width + usize::from(is_escaped)
    }

    /// Returns true if `line` would not be a part of the paragraph.
    fn is_block_start(&self, line: &str) -> bool {
        if self.output.is_empty() {
            self.at_line_start && starts_block(line, self.syntax)
        } else {
            interrupts_paragraph(line, self.syntax)
        }
    }

    /// Adds text to the line. The text can contain line breaks.
    fn push(&mut self, text: &str) {
        for (index, line) in text.split('\n').enumerate() {
            if index > 0 {
                self.line.push('\n');
                let content = line.trim_start();
                let is_indented = line.len() - content.len() >= INDENT.len();
                if !is_indented && interrupts_paragraph(content, self.syntax) {
                    self.line.push_str(INDENT);
                    self.line.push_str(content);
                    continue;
                }
            }
            self.line.push_str(line);
        }
    }

    /// Returns true if the first line could become an HTML block.
    fn is_html_tag(&self) -> bool {
        self.output.is_empty() && self.line.starts_with('<') && self.line.ends_with('>')
    }

    /// Escapes a backslash at the end of the line. Without the escape, it would
    /// make a hard line break, or escape the backslash of a hard line break.
    fn escape_line_end(&mut self) {
        let backslashes = self.line.len() - self.line.trim_end_matches('\\').len();
        if backslashes % 2 == 1 {
            self.line.push('\\');
        }
    }

    fn end_line(&mut self) {
        let is_block_start = self.is_block_start(&self.line);
        let line = std::mem::take(&mut self.line);
        if line.is_empty() {
            return;
        }
        let is_first = self.output.is_empty();
        if !is_first {
            self.output.push('\n');
        }
        // A backslash has no effect if backticks close a code span.
        let can_escape = self.line_escapable && (is_first || !line.starts_with('`'));
        if is_block_start && can_escape {
            self.output.push_str(&escape_line_start(&line));
            return;
        }
        if is_block_start && !is_first {
            self.output.push_str(INDENT);
        }
        self.output.push_str(&line);
    }
}
