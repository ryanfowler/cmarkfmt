//! Converts inline content into fragments of Markdown.

use pulldown_cmark::LinkType;

use crate::Emphasis;
use crate::escape::{code_span, escape_delimiters, link_target};
use crate::layout::Fragment;
use crate::tree::{Inline, Link, SpanKind};

/// The characters that can be a delimiter in one of the syntaxes.
const DELIMITERS: [char; 5] = ['*', '_', '~', '^', '$'];

#[derive(Clone, Copy)]
pub(crate) struct Style {
    pub(crate) emphasis: Emphasis,
    /// True to use the delimiters of the input.
    pub(crate) keep_markers: bool,
    /// True if the content is in a table cell, where `|` needs an escape.
    pub(crate) in_table: bool,
}

/// Converts all inline content of a paragraph, a heading, or a table cell.
pub(crate) fn fragments(content: &[Inline], mut style: Style) -> Vec<Fragment> {
    // Many Markdown tools make a link from a plain URL. A new delimiter or a
    // new escape can damage the URL.
    style.keep_markers |= has_fragile_url(content);
    let mut delimiters = String::new();
    if !style.keep_markers {
        collect_delimiters(content, &mut delimiters);
    }
    let mut writer = Writer {
        style,
        delimiters,
        fragments: Vec::new(),
    };
    writer.inlines(content, None);
    writer.fragments
}

/// Returns true if there is a plain URL that contains or touches a delimiter.
fn has_fragile_url(content: &[Inline]) -> bool {
    let is_url = |word: &str| word.contains("://") || word.contains("www.");
    content
        .iter()
        .enumerate()
        .any(|(index, inline)| match inline {
            Inline::Text { source, .. } => {
                let touches_span = matches!(content.get(index + 1), Some(Inline::Span { .. }));
                let last = source
                    .rsplit(char::is_whitespace)
                    .next()
                    .unwrap_or_default();
                touches_span && is_url(last)
                    || source
                        .split_whitespace()
                        .any(|word| is_url(word) && word.contains(DELIMITERS))
            }
            Inline::Span { content, .. } => {
                has_fragile_url(content)
                    || content.iter().any(
                        |inline| matches!(inline, Inline::Text { source, .. } if is_url(source)),
                    )
            }
            _ => false,
        })
}

/// Finds the delimiters that are active in the content. Literal characters
/// need an escape only if they can match one of these.
fn collect_delimiters(content: &[Inline], delimiters: &mut String) {
    for inline in content {
        match inline {
            Inline::Span { kind, content, .. } => {
                let active = match kind {
                    SpanKind::Emphasis | SpanKind::Strong => "*_",
                    SpanKind::Strikethrough | SpanKind::Subscript => "~",
                    SpanKind::Superscript => "^",
                };
                if !delimiters.contains(active) {
                    delimiters.push_str(active);
                }
                collect_delimiters(content, delimiters);
            }
            Inline::Link(link) => collect_delimiters(&link.content, delimiters),
            Inline::Code { .. } if !delimiters.contains('`') => delimiters.push('`'),
            _ => {}
        }
    }
}

struct Writer {
    style: Style,
    delimiters: String,
    fragments: Vec<Fragment>,
}

impl Writer {
    /// Writes `content`. `next` is the character after the content.
    fn inlines(&mut self, content: &[Inline], next: Option<char>) {
        for (index, inline) in content.iter().enumerate() {
            let next = content
                .get(index + 1)
                .map_or(next, |inline| self.first_char(inline));
            self.inline(inline, next);
        }
    }

    fn inline(&mut self, inline: &Inline, next: Option<char>) {
        match inline {
            Inline::Text { source, .. } => self.text(source, next),
            Inline::Code { text, fence_len } => {
                let fence_len = self.style.keep_markers.then_some(*fence_len);
                self.verbatim(&code_span(text, fence_len));
            }
            Inline::Html(html) => self.verbatim(html),
            Inline::Math { display, text } => {
                let delimiter = if *display { "$$" } else { "$" };
                self.verbatim(&format!("{delimiter}{text}{delimiter}"));
            }
            Inline::FootnoteReference(label) => self.verbatim(&format!("[^{label}]")),
            Inline::SoftBreak => self.fragments.push(Fragment::SoftBreak),
            Inline::HardBreak { after_space } => {
                let mut after_space = *after_space;
                let mut needs_space = false;
                for fragment in self.fragments.iter().rev() {
                    match fragment {
                        Fragment::Space | Fragment::SoftBreak => after_space = true,
                        Fragment::Solid { text, escapable } => {
                            needs_space = after_space && *escapable && text.ends_with(DELIMITERS);
                            break;
                        }
                        Fragment::HardBreak { .. } => break,
                    }
                }
                self.fragments.push(Fragment::HardBreak { needs_space });
            }
            Inline::Span {
                kind,
                delimiter,
                content,
            } => {
                // Next to a word, a delimiter is not valid if it also touches a
                // different delimiter. Thus, nested spans keep their markers.
                let touches_word = [self.last_char(), next]
                    .into_iter()
                    .flatten()
                    .any(|neighbor| !is_word_boundary(neighbor));
                let touches_span = [content.first(), content.last()]
                    .into_iter()
                    .flatten()
                    .any(|inline| matches!(inline, Inline::Span { .. }));
                let keep_markers = self.style.keep_markers;
                self.style.keep_markers |= touches_word && touches_span;

                let delimiter = self.delimiter(*kind, delimiter, next);
                self.solid(delimiter.clone(), false);
                self.inlines(content, delimiter.chars().next());
                self.solid(delimiter, false);
                self.style.keep_markers = keep_markers;
            }
            Inline::Link(link) => self.link(link),
        }
    }

    fn text(&mut self, source: &str, next: Option<char>) {
        // The start and the end of a paragraph are the same as whitespace.
        let before = self.last_char().unwrap_or(' ');
        let after = next.unwrap_or(' ');
        let text = escape_delimiters(source, &self.delimiters, before, after).into_owned();
        let mut is_first = true;
        for word in text.split([' ', '\t', '\n']) {
            if !is_first {
                self.fragments.push(Fragment::Space);
            }
            is_first = false;
            if !word.is_empty() {
                self.solid(word.to_owned(), true);
            }
        }
    }

    /// Writes text that can have line breaks between its words.
    fn words(&mut self, source: &str) {
        for (index, line) in source.split('\n').enumerate() {
            if index > 0 {
                self.fragments.push(Fragment::SoftBreak);
            }
            for (index, word) in line.split_ascii_whitespace().enumerate() {
                if index > 0 {
                    self.fragments.push(Fragment::Space);
                }
                self.solid(word.to_owned(), false);
            }
        }
    }

    fn link(&mut self, link: &Link) {
        let open = if link.image { "![" } else { "[" };
        match link.kind {
            LinkType::Autolink | LinkType::Email | LinkType::WikiLink { .. } => {
                self.solid(link.source.clone(), false)
            }

            // The text of these links is also the label. A change to the text
            // can break the reference, so use the text of the input. Only the
            // whitespace can change.
            LinkType::Collapsed | LinkType::CollapsedUnknown => {
                self.words(&link.source);
                self.solid("[]".to_owned(), false);
            }
            LinkType::Shortcut | LinkType::ShortcutUnknown => self.words(&link.source),
            LinkType::Inline | LinkType::Reference | LinkType::ReferenceUnknown => {
                self.solid(open.to_owned(), false);
                self.inlines(&link.content, Some(']'));
                if link.kind == LinkType::Inline {
                    let target = if link.dest.is_empty() && link.title.is_empty() {
                        String::new()
                    } else {
                        link_target(&link.dest, &link.title)
                    };
                    self.verbatim(&format!("]({target})"));
                } else {
                    self.solid(format!("][{}]", link.label), false);
                }
            }
        }
    }

    /// Selects the delimiter for a span. `next` is the character after it.
    fn delimiter(&self, kind: SpanKind, source: &str, next: Option<char>) -> String {
        if self.style.keep_markers {
            return source.to_owned();
        }
        let preferred = match kind {
            SpanKind::Strikethrough => return "~~".to_owned(),
            SpanKind::Superscript | SpanKind::Subscript => return source.to_owned(),
            SpanKind::Strong => '*',
            SpanKind::Emphasis => self.preferred_emphasis(),
        };
        let other = if preferred == '*' { '_' } else { '*' };
        let previous = self.last_char();
        let is_valid = |marker: char| {
            [previous, next]
                .into_iter()
                .flatten()
                .all(|neighbor| neighbor != marker && (marker == '*' || is_word_boundary(neighbor)))
        };
        match [preferred, other]
            .into_iter()
            .find(|&marker| is_valid(marker))
        {
            Some(marker) => marker.to_string().repeat(source.len()),
            None => source.to_owned(),
        }
    }

    fn preferred_emphasis(&self) -> char {
        match self.style.emphasis {
            Emphasis::Asterisk => '*',
            Emphasis::Underscore => '_',
        }
    }

    fn last_char(&self) -> Option<char> {
        match self.fragments.last()? {
            Fragment::Solid { text, .. } => text.chars().last(),
            _ => Some(' '),
        }
    }

    /// Predicts the first character of the output for `inline`.
    fn first_char(&self, inline: &Inline) -> Option<char> {
        match inline {
            // `escape_delimiters` always escapes a delimiter next to a span.
            Inline::Text { source, .. } => source
                .chars()
                .next()
                .map(|c| if self.delimiters.contains(c) { '\\' } else { c }),
            Inline::Code { .. } => Some('`'),
            Inline::Html(_) => Some('<'),
            Inline::Math { .. } => Some('$'),
            Inline::FootnoteReference(_) => Some('['),
            Inline::SoftBreak => Some(' '),
            Inline::HardBreak { .. } => Some('\\'),
            Inline::Span {
                kind, delimiter, ..
            } => match kind {
                SpanKind::Strong => Some('*'),
                SpanKind::Emphasis => Some(self.preferred_emphasis()),
                _ => delimiter.chars().next(),
            },
            Inline::Link(link) if link.image => Some('!'),
            Inline::Link(link) => link.source.chars().next(),
        }
    }

    /// Writes text whose escapes the parser has removed.
    fn verbatim(&mut self, text: &str) {
        let text = if self.style.in_table {
            text.replace('|', "\\|")
        } else {
            text.to_owned()
        };
        self.solid(text, false);
    }

    fn solid(&mut self, text: String, escapable: bool) {
        self.fragments.push(Fragment::Solid { text, escapable });
    }
}

/// Returns true if `_` can open or close emphasis next to `c`.
fn is_word_boundary(c: char) -> bool {
    c.is_whitespace()
        || c.is_ascii_punctuation()
        || matches!(c, '\u{2010}'..='\u{2027}' | '\u{2030}'..='\u{205e}')
}
