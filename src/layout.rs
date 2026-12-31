//! Puts inline content on lines.

use unicode_width::UnicodeWidthStr;

use crate::escape::{
    DELIMITERS, escape_line_start, escape_link_definition_at, has_definition_label,
    interrupts_paragraph, interrupts_paragraph_with_x, starts_block, starts_block_with_x,
};
use crate::output::Output;
use crate::{Syntax, Wrap};

/// A line with this indentation always continues a paragraph.
const INDENT: &str = "    ";

/// Returns true if all bytes in `text` are printable ASCII (`0x20..=0x7e`).
#[inline]
pub(crate) fn is_ascii_printable(text: &str) -> bool {
    text.as_bytes()
        .iter()
        .fold(true, |ok, &b| ok & (0x20..=0x7e).contains(&b))
}

/// Returns the display width of `text`, using a fast path for printable ASCII.
#[inline]
pub(crate) fn display_width(text: &str) -> usize {
    if is_ascii_printable(text) {
        text.len()
    } else {
        text.width()
    }
}

/// Returns true if a line break after the first words of a paragraph could change
/// them into a link definition or a code fence. `text` is the paragraph on one
/// line.
pub(crate) fn is_fragile(text: &str) -> bool {
    if !text.starts_with(['[', '\\', '`']) {
        return false;
    }
    let text = text.strip_prefix('\\').unwrap_or(text);
    text.starts_with("```") || has_definition_label(text)
}

/// The most recent part of the content.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Last {
    Start,
    Text,
    Space,
    HardBreak,
}

/// Appends the lines of a paragraph, a heading, or a table cell to the output.
///
/// Parts of the text without a space between them are one word, which stays on
/// one line. The writer usually appends text directly to the output. It corrects
/// the start of a line after the line is complete.
pub(crate) struct LineWriter<'o> {
    output: &'o mut Output,
    /// The position in `output` where the content starts.
    start: usize,
    /// The position in `output` where the current line starts.
    line_start: usize,
    /// True if there can be no more text on the line at `line_start`.
    is_line_complete: bool,
    /// The part of the current word that is not in `output` yet.
    word: &'o mut String,
    /// True if the next text of the current word must go into `word`.
    is_buffered: bool,
    /// True if `word` contains a line break.
    word_has_newline: bool,
    /// True if the start of the current word is already in `output`.
    is_word_started: bool,
    /// True if a backslash can escape the first character of the current word.
    word_escapable: bool,
    /// True if a backslash can escape the first character of the line.
    line_escapable: bool,
    last: Last,
    /// If there is text after the last hard line break, this shows if a backslash
    /// can escape the most recent text.
    last_text_escapable: Option<bool>,
    /// True if there is a line break in the input before the next word.
    break_pending: bool,
    /// The display width of the last line of `output`. This is correct only for
    /// [`Wrap::Width`].
    width: usize,
    is_single_line: bool,
    wrap: Wrap,
    syntax: Syntax,
    at_line_start: bool,
}

impl<'o> LineWriter<'o> {
    /// `at_line_start` is false if there is other text before the content on its
    /// first line. Then the first line cannot start a different block. `buffer`
    /// is memory for temporary text.
    pub(crate) fn new(
        output: &'o mut Output,
        buffer: &'o mut String,
        wrap: Wrap,
        syntax: Syntax,
        at_line_start: bool,
    ) -> Self {
        buffer.clear();
        let start = output.text.len();
        LineWriter {
            output,
            start,
            line_start: start,
            is_line_complete: false,
            word: buffer,
            is_buffered: false,
            word_has_newline: false,
            is_word_started: false,
            word_escapable: false,
            line_escapable: false,
            last: Last::Start,
            last_text_escapable: None,
            break_pending: false,
            width: 0,
            is_single_line: true,
            wrap,
            syntax,
            at_line_start,
        }
    }

    /// Returns true if a line break is possible at each space. Then the caller
    /// must not put spaces in text.
    pub(crate) fn needs_words(&self) -> bool {
        matches!(self.wrap, Wrap::Width(_))
    }

    /// Returns true if a word is currently in progress.
    pub(crate) fn in_word(&self) -> bool {
        self.last == Last::Text
    }

    /// If a non-empty line is in progress under `Wrap::Width`, returns the
    /// maximum length of a printable-ASCII chunk that strictly fits after a
    /// space (`self.width + 1 + len < max_width`).
    #[inline]
    pub(crate) fn remaining_width(&self) -> Option<usize> {
        let Wrap::Width(max_width) = self.wrap else {
            return None;
        };
        if self.is_line_complete || self.line_start == self.output.text.len() {
            return None;
        }
        self.width
            .checked_add(2)
            .and_then(|needed| max_width.checked_sub(needed))
    }

    /// Appends a pre-validated chunk of printable-ASCII words separated by
    /// single spaces that strictly fits on the current non-empty line, followed
    /// by a space.
    #[inline]
    pub(crate) fn push_ascii_chunk_and_space(&mut self, chunk: &str, escapable: bool) {
        debug_assert!(self.last != Last::Text);
        debug_assert!(!self.is_buffered && !self.word_has_newline);
        debug_assert!(!self.is_line_complete && self.line_start < self.output.text.len());
        debug_assert!(!chunk.is_empty());
        debug_assert!(is_ascii_printable(chunk));
        debug_assert!(!chunk.starts_with(' ') && !chunk.ends_with(' '));
        if let Wrap::Width(max_width) = self.wrap {
            debug_assert!(self.width + 1 + chunk.len() < max_width);
        }
        self.output.text.push(' ');
        self.output.text.push_str(chunk);
        self.width += 1 + chunk.len();
        self.word_escapable = escapable;
        self.break_pending = false;
        self.last_text_escapable = Some(escapable);
        self.last = Last::Space;
    }

    /// Appends a complete word that contains no line breaks, followed by a
    /// space. The caller must ensure there is no word already in progress.
    /// `word_width` must equal `display_width(word)` when `needs_words()` is
    /// true.
    #[inline]
    pub(crate) fn push_word_and_space(&mut self, word: &str, word_width: usize, escapable: bool) {
        debug_assert!(self.last != Last::Text);
        debug_assert!(!word.is_empty());
        debug_assert!(!word.contains('\n'));
        debug_assert!(!self.is_buffered && !self.word_has_newline);
        if let Wrap::Width(max_width) = self.wrap {
            debug_assert_eq!(word_width, display_width(word));
            if !self.is_line_complete && self.line_start < self.output.text.len() {
                let needed = self.width + 1 + word_width;
                if needed < max_width {
                    self.output.text.push(' ');
                    self.output.text.push_str(word);
                    self.width = needed;
                    self.word_escapable = escapable;
                    self.break_pending = false;
                    self.last_text_escapable = Some(escapable);
                    self.last = Last::Space;
                    return;
                }
            }
            self.word_escapable = escapable;
            self.start_word(self.is_too_wide(word, word_width));
            self.output.text.push_str(word);
            self.width += word_width;
        } else {
            self.word_escapable = escapable;
            self.start_word(self.break_pending && self.wrap == Wrap::Preserve);
            self.output.text.push_str(word);
        }
        self.last_text_escapable = Some(escapable);
        self.last = Last::Space;
    }

    /// Returns the last character, or `None` if there is no content yet.
    pub(crate) fn last_char(&self) -> Option<char> {
        match self.last {
            Last::Start => None,
            Last::Text if self.word.is_empty() => self.output.text.chars().next_back(),
            Last::Text => self.word.chars().next_back(),
            Last::Space | Last::HardBreak => Some(' '),
        }
    }

    /// Adds text to the current word. The caller must append the text to the
    /// returned string. The text must not be empty or contain a line break.
    ///
    /// `escapable` is true if a backslash can escape the first character.
    pub(crate) fn text(&mut self, escapable: bool) -> &mut String {
        if self.last != Last::Text {
            self.last = Last::Text;
            self.word_escapable = escapable;
            // The decision about a line break needs the complete word.
            self.is_buffered = self.needs_words();
            self.is_word_started = !self.is_buffered;
            if self.is_word_started {
                self.start_word(self.break_pending && self.wrap == Wrap::Preserve);
            }
        }
        self.last_text_escapable = Some(escapable);
        if self.is_buffered {
            self.word
        } else {
            &mut self.output.text
        }
    }

    /// Adds text that a backslash cannot escape, and that can contain line
    /// breaks. The text must not be empty.
    pub(crate) fn verbatim(&mut self, text: &str) {
        let has_line_break = text.contains('\n');
        self.text(false);
        if has_line_break {
            self.is_single_line = false;
            // A change to one of the new lines needs the end of the word.
            self.is_buffered = true;
            self.word_has_newline = true;
        }
        self.text(false).push_str(text);
    }

    /// Adds a space, at which a line break is possible.
    pub(crate) fn space(&mut self) {
        self.end_word();
        self.last = Last::Space;
    }

    /// Adds a line break that has the same meaning as a space.
    pub(crate) fn soft_break(&mut self) {
        self.space();
        self.break_pending = true;
    }

    /// Adds a hard line break. `after_space` is true if the input has a space
    /// before it.
    pub(crate) fn hard_break(&mut self, after_space: bool) {
        self.end_word();
        self.is_single_line = false;
        // Without a space, the backslash could change a literal character into a
        // delimiter.
        let needs_space = (after_space || self.last == Last::Space)
            && self.last_text_escapable == Some(true)
            && self.output.text.ends_with(DELIMITERS);
        self.escape_line_end();
        if self.break_pending && self.wrap == Wrap::Preserve {
            self.end_line();
        } else if needs_space {
            self.output.text.push(' ');
        }
        self.start_line();
        self.output.text.push('\\');
        self.end_line();
        self.break_pending = false;
        self.last_text_escapable = None;
        self.last = Last::HardBreak;
    }

    /// Completes the content. Returns true if it has no line breaks that must
    /// stay.
    pub(crate) fn finish(mut self) -> bool {
        self.end_word();
        self.end_line();
        if self.at_line_start {
            escape_link_definition_at(self.output, self.start);
        }
        self.is_single_line
    }

    fn line(&self) -> &str {
        if self.is_line_complete {
            ""
        } else {
            &self.output.text[self.line_start..]
        }
    }

    fn is_first_line(&self) -> bool {
        self.line_start == self.start
    }

    /// Prepares `output` for the next word.
    fn start_word(&mut self, needs_break: bool) {
        if self.line().is_empty() {
            self.line_escapable = self.word_escapable;
        } else if needs_break {
            self.escape_line_end();
            self.end_line();
            self.line_escapable = self.word_escapable;
        } else {
            self.output.text.push(' ');
            self.width += 1;
        }
        self.start_line();
        self.break_pending = false;
    }

    /// Moves the buffered part of the current word to `output`.
    fn end_word(&mut self) {
        if !self.is_buffered {
            return;
        }
        let word = std::mem::take(self.word);
        let has_newline = std::mem::replace(&mut self.word_has_newline, false);
        if has_newline {
            if !self.is_word_started {
                let first_line = word.split('\n').next().unwrap_or_default();
                let first_width = if self.needs_words() {
                    display_width(first_line)
                } else {
                    0
                };
                self.start_word(self.is_too_wide(&word, first_width));
            }
            self.push_lines(&word);
        } else {
            debug_assert!(self.needs_words());
            let word_width = display_width(&word);
            if !self.is_word_started {
                self.start_word(self.is_too_wide(&word, word_width));
            }
            self.output.text.push_str(&word);
            self.width += word_width;
        }
        *self.word = word;
        self.word.clear();
        self.is_buffered = false;
    }

    /// Returns true if `word` must go on the next line. `first_line_width` is
    /// the display width of the first line of `word`.
    fn is_too_wide(&self, word: &str, first_line_width: usize) -> bool {
        let Wrap::Width(max_width) = self.wrap else {
            return false;
        };
        if self.line().is_empty() {
            return false;
        }
        let needed = self.width + 1 + first_line_width;
        if needed < max_width {
            return false;
        }
        // Only at the exact width limit can a 1-column line-start escape push
        // the line over `max_width`.
        if needed == max_width && !(self.line_escapable && self.is_block_start_with_x()) {
            return false;
        }
        !self.is_html_tag()
            && !interrupts_paragraph(word, self.syntax)
            && !interrupts_paragraph_with_x(word, self.syntax)
    }

    /// Returns true if the first line could become an HTML block.
    fn is_html_tag(&self) -> bool {
        self.is_first_line() && self.line().starts_with('<') && self.line().ends_with('>')
    }

    /// Returns true if the current line would not be a part of the paragraph.
    fn is_block_start(&self) -> bool {
        if self.is_first_line() {
            self.at_line_start && starts_block(self.line(), self.syntax)
        } else {
            interrupts_paragraph(self.line(), self.syntax)
        }
    }

    /// Returns true if the current line with ` x` after it would not be a part of
    /// the paragraph.
    fn is_block_start_with_x(&self) -> bool {
        if self.is_first_line() {
            self.at_line_start && starts_block_with_x(self.line(), self.syntax)
        } else {
            interrupts_paragraph_with_x(self.line(), self.syntax)
        }
    }

    /// Appends text that can contain line breaks to the current line. Inline
    /// content has no empty lines.
    fn push_lines(&mut self, text: &str) {
        for (index, line) in text.split('\n').enumerate() {
            let mut line = line;
            if index > 0 {
                self.output.new_line();
                self.width = 0;
                let content = line.trim_start();
                let is_indented = line.len() - content.len() >= INDENT.len();
                if !is_indented && interrupts_paragraph(content, self.syntax) {
                    self.output.text.push_str(INDENT);
                    self.width = INDENT.len();
                    line = content;
                }
            }
            self.output.text.push_str(line);
            if self.needs_words() {
                self.width += display_width(line);
            }
        }
    }

    /// Escapes a backslash at the end of the line. Without the escape, it would
    /// make a hard line break, or escape the backslash of a hard line break.
    fn escape_line_end(&mut self) {
        let line = self.line();
        let backslashes = line.len() - line.trim_end_matches('\\').len();
        if backslashes % 2 == 1 {
            self.output.text.push('\\');
        }
    }

    /// Starts a new line if the current line is complete.
    fn start_line(&mut self) {
        if self.is_line_complete {
            self.output.new_line();
            self.line_start = self.output.text.len();
            self.is_line_complete = false;
        }
    }

    /// Completes the current line, unless it is empty.
    fn end_line(&mut self) {
        if self.line().is_empty() {
            return;
        }
        if self.is_block_start() {
            // A backslash has no effect if backticks close a code span.
            let can_escape =
                self.line_escapable && (self.is_first_line() || !self.line().starts_with('`'));
            if can_escape {
                let line = escape_line_start(self.line());
                self.output.text.truncate(self.line_start);
                self.output.text.push_str(&line);
            } else if !self.is_first_line() {
                self.output.text.insert_str(self.line_start, INDENT);
            }
        }
        self.is_line_complete = true;
        self.width = 0;
    }
}
