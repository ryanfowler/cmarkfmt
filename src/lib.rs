//! A safe, deterministic Markdown formatter.
//!
//! ```
//! let output = cmarkfmt::format("Title\n===\n* It *needs* to be formatted.")?;
//! assert_eq!(output, "# Title\n\n- It _needs_ to be formatted.\n");
//! # Ok::<(), cmarkfmt::Error>(())
//! ```
//!
//! Use a [`Formatter`] to change the style.
//!
//! # Verification
//!
//! Use [`Formatter::verify`] to make sure that the output has the same meaning
//! as the input. This is optional, because it makes formatting slower.

mod document;
mod escape;
mod inline;
mod layout;
mod output;
mod parse;
mod render;
mod semantics;
mod table;
mod tree;

use std::fmt;
use std::sync::Arc;

use document::Document;
use render::{DocumentWriter, Renderer};
use semantics::Token;
use tree::Tree;

/// The maximum number of times that verification renders one document.
const MAX_PASSES: usize = 5;

/// Formats Markdown with the default style.
pub fn format(input: &str) -> Result<String, Error> {
    Formatter::new().format(input)
}

/// The Markdown syntax that the formatter recognizes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Syntax {
    /// CommonMark without extensions.
    CommonMark,
    /// GitHub Flavored Markdown, with front matter and heading attributes.
    ///
    /// This includes tables, task lists, strikethrough, footnotes, alerts, and
    /// math.
    #[default]
    Gfm,
    /// [`Syntax::Gfm`] with definition lists, wikilinks, superscript, and
    /// subscript.
    ///
    /// In this syntax, `~text~` is subscript and not strikethrough.
    Extended,
}

/// How the formatter breaks the lines of a paragraph.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Wrap {
    /// Keep the line breaks of the input.
    #[default]
    Preserve,
    /// Put each paragraph on one line. Hard line breaks stay.
    Never,
    /// Fill each line up to this number of columns.
    ///
    /// A line can be longer if it has no safe position for a line break.
    Width(usize),
}

/// The marker for emphasis.
///
/// The formatter uses the other marker where the preferred one is not valid,
/// for example inside a word.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Emphasis {
    /// `*text*`
    Asterisk,
    /// `_text_`
    #[default]
    Underscore,
}

/// The marker for the items of a bullet list.
///
/// If one bullet list directly follows another, the second list gets a
/// different marker. Otherwise the two lists would become one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Bullet {
    /// `- item`
    #[default]
    Dash,
    /// `* item`
    Asterisk,
    /// `+ item`
    Plus,
}

/// The line ending of the output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineEnding {
    /// `\n`
    #[default]
    Lf,
    /// `\r\n`
    CrLf,
    /// The line ending of the first line in the input.
    Auto,
}

/// The reason why the formatter cannot format a document.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The elements of the document are nested too deeply.
    ///
    /// The limit prevents stack overflow on malicious input.
    NestingTooDeep {
        /// The maximum permitted depth.
        limit: usize,
    },
    /// The formatted document would not have the same meaning as the input.
    ///
    /// Only [`Formatter::verify`] finds this problem. It is a defect in the
    /// formatter. The input is not at fault.
    MeaningChanged,
    /// The output changes each time that it is formatted again.
    ///
    /// Only [`Formatter::verify`] finds this problem. It is a defect in the
    /// formatter. The input is not at fault.
    Unstable,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NestingTooDeep { limit } => {
                write!(f, "the document is nested more than {limit} levels deep")
            }
            Error::MeaningChanged => {
                f.write_str("formatting would change the meaning of the document")
            }
            Error::Unstable => f.write_str("the formatted document is not stable"),
        }
    }
}

impl std::error::Error for Error {}

type CodeFormatter = Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

/// Formats Markdown with a configurable style.
///
/// ```
/// use cmarkfmt::{Bullet, Formatter, Wrap};
///
/// let formatter = Formatter::new()
///     .bullet(Bullet::Asterisk)
///     .wrap(Wrap::Width(12));
/// assert_eq!(formatter.format("- one two three")?, "* one two\n  three\n");
/// # Ok::<(), cmarkfmt::Error>(())
/// ```
#[derive(Clone, Default)]
pub struct Formatter {
    syntax: Syntax,
    wrap: Wrap,
    emphasis: Emphasis,
    bullet: Bullet,
    line_ending: LineEnding,
    verify: bool,
    code_formatter: Option<CodeFormatter>,
}

impl Formatter {
    /// Creates a formatter with the default style.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the Markdown syntax.
    pub fn syntax(mut self, syntax: Syntax) -> Self {
        self.syntax = syntax;
        self
    }

    /// Sets how to break the lines of a paragraph.
    pub fn wrap(mut self, wrap: Wrap) -> Self {
        self.wrap = wrap;
        self
    }

    /// Sets the preferred emphasis marker.
    pub fn emphasis(mut self, emphasis: Emphasis) -> Self {
        self.emphasis = emphasis;
        self
    }

    /// Sets the preferred bullet list marker.
    pub fn bullet(mut self, bullet: Bullet) -> Self {
        self.bullet = bullet;
        self
    }

    /// Sets the line ending of the output.
    pub fn line_ending(mut self, line_ending: LineEnding) -> Self {
        self.line_ending = line_ending;
        self
    }

    /// Sets whether to verify the output. The default is `false`.
    ///
    /// Verification parses the output and compares its meaning with the input.
    /// If the meaning is different, [`Formatter::format`] returns
    /// [`Error::MeaningChanged`]. Verification also makes sure that the output
    /// is stable. Formatting takes more than twice as long.
    pub fn verify(mut self, verify: bool) -> Self {
        self.verify = verify;
        self
    }

    /// Sets a function that formats the content of fenced code blocks.
    ///
    /// The function receives the language and the code. The language is the
    /// first word after the fence, and it can be empty. If the function returns
    /// `None`, the code does not change.
    ///
    /// ```
    /// let formatter = cmarkfmt::Formatter::new()
    ///     .code_formatter(|lang, code| (lang == "sql").then(|| code.to_uppercase()));
    /// assert_eq!(
    ///     formatter.format("```sql\nselect 1\n```")?,
    ///     "```sql\nSELECT 1\n```\n"
    /// );
    /// # Ok::<(), cmarkfmt::Error>(())
    /// ```
    pub fn code_formatter<F>(mut self, format: F) -> Self
    where
        F: Fn(&str, &str) -> Option<String> + Send + Sync + 'static,
    {
        self.code_formatter = Some(Arc::new(format));
        self
    }

    /// Formats a Markdown document.
    pub fn format(&self, input: &str) -> Result<String, Error> {
        let document = Document::new(input, self.syntax);
        let output = if self.verify {
            let mut tree = parse::parse(&document.body, self.syntax, true)?;
            self.format_code(&mut tree);
            self.render_verified(&document, &tree)?
        } else {
            self.render_input(&document)?
        };
        Ok(document.finish(output, self.line_ending))
    }

    /// Applies the code formatter to `tree`.
    fn format_code(&self, tree: &mut Tree<'_>) {
        if let Some(format) = &self.code_formatter {
            tree.format_code(&**format);
        }
    }

    fn renderer(&self, keep_markers: bool) -> Renderer {
        Renderer {
            syntax: self.syntax,
            wrap: self.wrap,
            emphasis: self.emphasis,
            bullet: self.bullet,
            keep_markers,
        }
    }

    /// Parses and renders one part of `document` at a time.
    fn render_input(&self, document: &Document<'_>) -> Result<String, Error> {
        let renderer = self.renderer(false);
        let mut writer =
            DocumentWriter::new(&renderer, document.has_front_matter(), document.body.len());
        parse::parse_in_parts(&document.body, self.syntax, |tree| {
            self.format_code(tree);
            writer.push(tree);
        })?;
        Ok(document.with_body(writer.finish()))
    }

    fn render(&self, document: &Document<'_>, tree: &Tree<'_>, keep_markers: bool) -> String {
        let renderer = self.renderer(keep_markers);
        let mut writer =
            DocumentWriter::new(&renderer, document.has_front_matter(), document.body.len());
        writer.push(tree);
        document.with_body(writer.finish())
    }

    /// Renders `tree` until the output has the same meaning and is stable.
    fn render_verified(&self, document: &Document<'_>, tree: &Tree<'_>) -> Result<String, Error> {
        // Fast path: if the first pass produces the exact normalized input (and
        // no code formatter modified `tree`), re-parsing and re-rendering would
        // yield the same tree and output.
        if self.code_formatter.is_none() && !document.has_front_matter() {
            let output = self.render(document, tree, false);
            if output == document.body.as_ref() {
                return Ok(output);
            }
            let meaning = semantics::tokens(tree, self.wrap);
            let actual = Document::new(&output, self.syntax);
            if actual.front_matter == document.front_matter
                && let Ok(next_tree) = parse::parse(&actual.body, self.syntax, true)
                && semantics::matches(&next_tree, self.wrap, &meaning)
            {
                return self.render_verified_passes(
                    document,
                    &next_tree,
                    &meaning,
                    &output,
                    MAX_PASSES - 1,
                );
            }
            // Fall back to `keep_markers = true` on pass 1.
            let output = self.render(document, tree, true);
            let actual = Document::new(&output, self.syntax);
            if actual.front_matter == document.front_matter
                && let Ok(next_tree) = parse::parse(&actual.body, self.syntax, true)
                && semantics::matches(&next_tree, self.wrap, &meaning)
            {
                return self.render_verified_passes(
                    document,
                    &next_tree,
                    &meaning,
                    &output,
                    MAX_PASSES - 1,
                );
            }
            return Err(Error::MeaningChanged);
        }
        let meaning = semantics::tokens(tree, self.wrap);
        // The second pass is usually the last.
        self.render_verified_passes(document, tree, &meaning, "", MAX_PASSES)
    }

    /// Renders `tree` up to `remaining` passes until the output has the same
    /// `meaning` and stops changing.
    fn render_verified_passes(
        &self,
        document: &Document<'_>,
        tree: &Tree<'_>,
        meaning: &[Token<'_>],
        previous: &str,
        remaining: usize,
    ) -> Result<String, Error> {
        if remaining == 0 {
            return Err(Error::Unstable);
        }
        // Normalized emphasis markers fail in some unusual combinations. The
        // markers of the input are always valid, so use them as a fallback.
        for keep_markers in [false, true] {
            let output = self.render(document, tree, keep_markers);
            if output == previous {
                return Ok(output);
            }
            let actual = Document::new(&output, self.syntax);
            if actual.front_matter == document.front_matter
                && let Ok(next_tree) = parse::parse(&actual.body, self.syntax, true)
                && semantics::matches(&next_tree, self.wrap, meaning)
            {
                return self.render_verified_passes(
                    document,
                    &next_tree,
                    meaning,
                    &output,
                    remaining - 1,
                );
            }
        }
        Err(Error::MeaningChanged)
    }
}

impl fmt::Debug for Formatter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Formatter")
            .field("syntax", &self.syntax)
            .field("wrap", &self.wrap)
            .field("emphasis", &self.emphasis)
            .field("bullet", &self.bullet)
            .field("line_ending", &self.line_ending)
            .field("verify", &self.verify)
            .field("code_formatter", &self.code_formatter.is_some())
            .finish()
    }
}
