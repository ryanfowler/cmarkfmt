//! The text of the output, and the prefix of its lines.

/// The output of the renderer.
///
/// In a nested block, each line starts with a prefix, for example `> `. The
/// output adds the prefix to each new line, so that the text is written only one
/// time at all depths.
#[derive(Default)]
pub(crate) struct Output {
    /// The text. It must not get a line break other than from the methods below.
    pub(crate) text: String,
    /// The prefix of each new line. It has only spaces and `>` characters.
    prefix: String,
}

impl Output {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Output {
            text: String::with_capacity(capacity),
            prefix: String::new(),
        }
    }

    /// Calls `write` with a longer prefix. If it adds no text, removes the spaces
    /// before that text.
    pub(crate) fn nested(&mut self, prefix: &str, write: impl FnOnce(&mut Self)) {
        let outer_len = self.prefix.len();
        self.prefix.push_str(prefix);
        let start = self.text.len();
        write(self);
        if self.text.len() == start {
            self.trim_line();
        }
        self.prefix.truncate(outer_len);
    }

    /// Starts a new line. The caller must add text to it.
    pub(crate) fn new_line(&mut self) {
        self.text.push('\n');
        self.text.push_str(&self.prefix);
    }

    /// Adds an empty line, and starts a new line after it.
    pub(crate) fn blank_line(&mut self) {
        self.text.push('\n');
        self.text.push_str(self.prefix.trim_end());
        self.new_line();
    }

    /// Adds text that can contain line breaks. An empty line gets no trailing
    /// spaces.
    pub(crate) fn push_lines(&mut self, text: &str) {
        if self.prefix.is_empty() {
            self.text.push_str(text);
            return;
        }
        for (index, line) in text.split('\n').enumerate() {
            if index > 0 {
                self.new_line();
            }
            if line.is_empty() {
                self.trim_line();
            }
            self.text.push_str(line);
        }
    }

    /// Returns the text from `start` without the prefixes of its lines.
    pub(crate) fn without_prefix(&self, start: usize) -> String {
        let line_start = format!("\n{}", self.prefix);
        self.text[start..].replace(&line_start, "\n")
    }

    fn trim_line(&mut self) {
        self.text.truncate(self.text.trim_end_matches(' ').len());
    }
}
