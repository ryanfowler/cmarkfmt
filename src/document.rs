//! The parts of a file that are not Markdown: the byte order mark, the line
//! endings, and the front matter.

use std::borrow::Cow;

use crate::{LineEnding, Syntax};

const BOM: char = '\u{feff}';

pub(crate) struct Document<'a> {
    has_bom: bool,
    uses_crlf: bool,
    /// The front matter with its delimiters, without a final newline.
    pub(crate) front_matter: Option<Cow<'a, str>>,
    /// The Markdown text. All line endings are `\n`.
    pub(crate) body: Cow<'a, str>,
    syntax: Syntax,
}

impl<'a> Document<'a> {
    pub(crate) fn new(input: &'a str, syntax: Syntax) -> Self {
        let text = input.strip_prefix(BOM);
        let has_bom = text.is_some();
        let text = text.unwrap_or(input);
        let uses_crlf = text
            .find(['\r', '\n'])
            .is_some_and(|at| text[at..].starts_with("\r\n"));
        let needs_newline = !text.is_empty() && !text.ends_with('\n');
        let (front_matter, body) = if !contains_byte(text, b'\r') && !needs_newline {
            match front_matter_len(text, syntax) {
                Some(len) => (
                    Some(Cow::Borrowed(text[..len].trim_end())),
                    Cow::Borrowed(&text[len..]),
                ),
                None => (None, Cow::Borrowed(text)),
            }
        } else {
            let mut body = normalize_newlines(text).into_owned();
            // The parser reads some elements differently without a final newline.
            if !body.is_empty() && !body.ends_with('\n') {
                body.push('\n');
            }
            let front_matter = front_matter_len(&body, syntax).map(|len| {
                let rest = body.split_off(len);
                let front_matter = std::mem::replace(&mut body, rest);
                Cow::Owned(front_matter.trim_end().to_owned())
            });
            (front_matter, Cow::Owned(body))
        };
        Document {
            has_bom,
            uses_crlf,
            front_matter,
            body,
            syntax,
        }
    }

    pub(crate) fn has_front_matter(&self) -> bool {
        self.front_matter.is_some()
    }

    /// Joins the front matter of this document and a formatted body.
    pub(crate) fn with_body(&self, body: String) -> String {
        match &self.front_matter {
            Some(front_matter) if body.is_empty() => format!("{front_matter}\n"),
            Some(front_matter) => format!("{front_matter}\n\n{body}"),
            // A blank first line prevents a paragraph from becoming front matter.
            None if front_matter_len(&body, self.syntax).is_some() => format!("\n{body}"),
            None => body,
        }
    }

    /// Restores the byte order mark and applies the line ending.
    pub(crate) fn finish(&self, output: String, line_ending: LineEnding) -> String {
        let crlf = match line_ending {
            LineEnding::Lf => false,
            LineEnding::CrLf => true,
            LineEnding::Auto => self.uses_crlf,
        };
        let mut output = if crlf {
            output.replace('\n', "\r\n")
        } else {
            output
        };
        if self.has_bom {
            output.insert(0, BOM);
        }
        output
    }
}

/// Does the same as `text.contains` for an ASCII byte, but is faster for ordinary
/// text.
///
/// The loop for one chunk has no exit, so the compiler can use vector
/// instructions for it.
pub(crate) fn contains_byte(text: &str, byte: u8) -> bool {
    text.as_bytes()
        .chunks(64)
        .any(|chunk| chunk.iter().fold(false, |found, &b| found | (b == byte)))
}

pub(crate) fn normalize_newlines(text: &str) -> Cow<'_, str> {
    if contains_byte(text, b'\r') {
        Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

/// Returns the length of the front matter, which includes its final newline.
///
/// The parser can find metadata blocks in the middle of a document. Other
/// Markdown tools do not, so the formatter finds front matter itself.
fn front_matter_len(text: &str, syntax: Syntax) -> Option<usize> {
    if syntax == Syntax::CommonMark {
        return None;
    }
    let mut lines = text.split_inclusive('\n');
    let first = lines.next()?;
    let closers: &[&str] = match first.trim_end() {
        "---" => &["---", "..."],
        "+++" => &["+++"],
        _ => return None,
    };
    let mut len = first.len();
    for (index, line) in lines.enumerate() {
        len += line.len();
        let line = line.trim_end();
        if closers.contains(&line) {
            return Some(len);
        }
        if index == 0 && line.is_empty() {
            return None;
        }
    }
    None
}
