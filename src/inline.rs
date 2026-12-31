//! Converts inline content into fragments of Markdown.

use std::borrow::Cow;

use pulldown_cmark::LinkType;

use crate::Emphasis;
use crate::escape::{DelimiterSet, TextSurvey, code_span, escape_delimiters, push_link_target};
use crate::layout::Fragment;
use crate::tree::{Inline, Link, SpanKind, siblings};

/// The characters that can be a delimiter in one of the syntaxes.
const DELIMITERS: [char; 5] = ['*', '_', '~', '^', '$'];

#[derive(Clone, Copy)]
pub(crate) struct Style {
    pub(crate) emphasis: Emphasis,
    /// True to use the delimiters of the input.
    pub(crate) keep_markers: bool,
    /// True if the content is in a table cell, where `|` needs an escape.
    pub(crate) in_table: bool,
    /// True if single spaces inside text must be split into separate fragments
    /// (needed for `Wrap::Width`).
    pub(crate) split_words: bool,
}

/// Converts all inline content of a paragraph, a heading, or a table cell,
/// reusing `fragments`. `links` are the links of the tree.
pub(crate) fn fragments_into<'a>(
    content: &'a [Inline<'a>],
    links: &'a [Link<'a>],
    mut style: Style,
    fragments: &mut Vec<Fragment<'a>>,
) {
    fragments.clear();
    let mut delimiters = DelimiterSet::default();
    let mut survey = TextSurvey::default();
    survey_content(content, &mut delimiters, &mut survey);
    // Many Markdown tools make a link from a plain URL. A new delimiter or a
    // new escape can damage the URL.
    if survey.can_have_url() && !style.keep_markers && has_fragile_url(content) {
        style.keep_markers = true;
    }
    if style.keep_markers {
        delimiters = DelimiterSet::default();
    }
    let mut writer = Writer {
        links,
        style,
        delimiters,
        needs_escapes: delimiters.intersects(survey.delimiters()),
        has_single_spaces: survey.has_single_spaces(),
        fragments,
    };
    writer.inlines(content, None);
}

#[inline]
fn contains_url(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 3 {
        return false;
    }
    let mut i = 0;
    let limit = bytes.len() - 2;
    while i < limit {
        match bytes[i] {
            b':' if bytes[i + 1] == b'/' && bytes[i + 2] == b'/' => return true,
            b'w' if i + 3 < bytes.len()
                && bytes[i + 1] == b'w'
                && bytes[i + 2] == b'w'
                && bytes[i + 3] == b'.' =>
            {
                return true;
            }
            _ => i += 1,
        }
    }
    false
}

/// Returns true if there is a plain URL that contains or touches a delimiter.
fn has_fragile_url(content: &[Inline<'_>]) -> bool {
    let mut nodes = siblings(content).peekable();
    while let Some((inline, children)) = nodes.next() {
        let is_fragile = match inline {
            Inline::Text { source, .. } if contains_url(source) => {
                let touches_span = matches!(nodes.peek(), Some((Inline::Span { .. }, _)));
                let last = source
                    .rsplit(char::is_whitespace)
                    .next()
                    .unwrap_or_default();
                touches_span && contains_url(last)
                    || source
                        .split_whitespace()
                        .any(|word| contains_url(word) && word.contains(DELIMITERS))
            }
            Inline::Span { .. } => {
                has_fragile_url(children)
                    || siblings(children).any(|(inline, _)| {
                        matches!(inline, Inline::Text { source, .. } if contains_url(source))
                    })
            }
            _ => false,
        };
        if is_fragile {
            return true;
        }
    }
    false
}

/// Finds the delimiters that are active in the content, and the properties of its
/// text. Literal characters need an escape only if they can match one of these
/// delimiters.
fn survey_content(content: &[Inline<'_>], delimiters: &mut DelimiterSet, survey: &mut TextSurvey) {
    // This includes the children of spans and links.
    for inline in content {
        match inline {
            Inline::Text { source, .. } => survey.add(source),
            Inline::Span { kind, .. } => match kind {
                SpanKind::Emphasis | SpanKind::Strong => delimiters.insert_emphasis(),
                SpanKind::Strikethrough | SpanKind::Subscript => delimiters.insert_tilde(),
                SpanKind::Superscript => delimiters.insert_caret(),
            },
            Inline::Code { .. } => delimiters.insert_backtick(),
            _ => {}
        }
    }
}

struct Writer<'a, 'b> {
    links: &'a [Link<'a>],
    style: Style,
    delimiters: DelimiterSet,
    /// True if there is a character in the text that is also in `delimiters`.
    needs_escapes: bool,
    /// True if the text has no tabs, no newlines, and no adjacent spaces.
    has_single_spaces: bool,
    fragments: &'b mut Vec<Fragment<'a>>,
}

impl<'a> Writer<'a, '_> {
    /// Writes `content`. `next` is the character after the content.
    fn inlines(&mut self, content: &'a [Inline<'a>], next: Option<char>) {
        let mut nodes = siblings(content).peekable();
        while let Some((inline, children)) = nodes.next() {
            let next = nodes
                .peek()
                .map_or(next, |(inline, _)| self.first_char(inline));
            self.inline(inline, children, next);
        }
    }

    fn inline(&mut self, inline: &'a Inline<'a>, content: &'a [Inline<'a>], next: Option<char>) {
        match inline {
            Inline::Text { source, .. } => self.text(source, next),
            Inline::Code { text, fence_len } => {
                let fence_len = self.style.keep_markers.then_some(*fence_len as usize);
                self.verbatim(Cow::Owned(code_span(text, fence_len)));
            }
            Inline::Html(html) => self.verbatim(Cow::Borrowed(html)),
            Inline::Math { display, text } => {
                let delimiter = if *display { "$$" } else { "$" };
                self.verbatim(Cow::Owned(format!("{delimiter}{text}{delimiter}")));
            }
            Inline::FootnoteReference(label) => self.verbatim(Cow::Owned(format!("[^{label}]"))),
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
                kind, delimiter, ..
            } => {
                // Next to a word, a delimiter is not valid if it also touches a
                // different delimiter. Thus, nested spans keep their markers.
                let touches_word = [self.last_char(), next]
                    .into_iter()
                    .flatten()
                    .any(|neighbor| !is_word_boundary(neighbor));
                let is_span = |inline| matches!(inline, Some(&Inline::Span { .. }));
                let touches_span = || {
                    is_span(content.first())
                        || is_span(siblings(content).last().map(|(inline, _)| inline))
                };
                let keep_markers = self.style.keep_markers;
                self.style.keep_markers |= touches_word && touches_span();

                let delimiter = self.delimiter(*kind, delimiter, next);
                let first_delim = delimiter.chars().next();
                self.solid(delimiter.clone(), false);
                self.inlines(content, first_delim);
                self.solid(delimiter, false);
                self.style.keep_markers = keep_markers;
            }
            Inline::Link { index, .. } => self.link(&self.links[*index as usize], content),
        }
    }

    fn text(&mut self, source: &'a str, next: Option<char>) {
        if !self.needs_escapes && self.has_single_spaces && !self.style.split_words {
            // Only the spaces at the ends can be next to a line break.
            let without_start = source.strip_prefix(' ').unwrap_or(source);
            if without_start.len() < source.len() {
                self.fragments.push(Fragment::Space);
            }
            let text = without_start.strip_suffix(' ').unwrap_or(without_start);
            if !text.is_empty() {
                self.solid(Cow::Borrowed(text), true);
            }
            if text.len() < without_start.len() {
                self.fragments.push(Fragment::Space);
            }
            return;
        }
        // The start and the end of a paragraph are the same as whitespace.
        let before = self.last_char().unwrap_or(' ');
        let after = next.unwrap_or(' ');
        match escape_delimiters(source, self.delimiters, before, after) {
            Cow::Borrowed(text) => {
                let bytes = text.as_bytes();
                let mut start = 0;
                let mut i = 0;
                if self.style.split_words {
                    while i < bytes.len() {
                        if matches!(bytes[i], b' ' | b'\t' | b'\n') {
                            if i > start {
                                self.solid(Cow::Borrowed(&text[start..i]), true);
                            }
                            self.fragments.push(Fragment::Space);
                            i += 1;
                            start = i;
                        } else {
                            i += 1;
                        }
                    }
                } else {
                    while i < bytes.len() {
                        let split_here = match bytes[i] {
                            b'\t' | b'\n' => true,
                            b' ' => {
                                i == start
                                    || i + 1 == bytes.len()
                                    || matches!(bytes[i + 1], b' ' | b'\t' | b'\n')
                            }
                            _ => false,
                        };
                        if split_here {
                            if i > start {
                                self.solid(Cow::Borrowed(&text[start..i]), true);
                            }
                            self.fragments.push(Fragment::Space);
                            i += 1;
                            start = i;
                        } else {
                            i += 1;
                        }
                    }
                }
                if i > start {
                    self.solid(Cow::Borrowed(&text[start..i]), true);
                }
            }
            Cow::Owned(text) => {
                let mut is_first = true;
                for word in text.split([' ', '\t', '\n']) {
                    if !is_first {
                        self.fragments.push(Fragment::Space);
                    }
                    is_first = false;
                    if !word.is_empty() {
                        self.solid(Cow::Owned(word.to_owned()), true);
                    }
                }
            }
        }
    }

    /// Writes text that can have line breaks between its words.
    fn words(&mut self, source: &'a str) {
        for (index, line) in source.split('\n').enumerate() {
            if index > 0 {
                self.fragments.push(Fragment::SoftBreak);
            }
            for (index, word) in line.split_ascii_whitespace().enumerate() {
                if index > 0 {
                    self.fragments.push(Fragment::Space);
                }
                self.solid(Cow::Borrowed(word), false);
            }
        }
    }

    fn link(&mut self, link: &'a Link<'a>, content: &'a [Inline<'a>]) {
        let open = if link.image { "![" } else { "[" };
        match link.kind {
            LinkType::Autolink | LinkType::Email | LinkType::WikiLink { .. } => {
                self.solid(Cow::Borrowed(&link.source), false)
            }

            // The text of these links is also the label. A change to the text
            // can break the reference, so use the text of the input. Only the
            // whitespace can change.
            LinkType::Collapsed | LinkType::CollapsedUnknown => {
                self.words(&link.source);
                self.solid(Cow::Borrowed("[]"), false);
            }
            LinkType::Shortcut | LinkType::ShortcutUnknown => self.words(&link.source),
            LinkType::Inline | LinkType::Reference | LinkType::ReferenceUnknown => {
                self.solid(Cow::Borrowed(open), false);
                self.inlines(content, Some(']'));
                if link.kind == LinkType::Inline {
                    let mut suffix = String::with_capacity(link.dest.len() + link.title.len() + 6);
                    suffix.push_str("](");
                    if !link.dest.is_empty() || !link.title.is_empty() {
                        push_link_target(&mut suffix, &link.dest, &link.title);
                    }
                    suffix.push(')');
                    self.verbatim(Cow::Owned(suffix));
                } else {
                    self.solid(Cow::Owned(format!("][{}]", link.label)), false);
                }
            }
        }
    }

    /// Selects the delimiter for a span. `next` is the character after it.
    fn delimiter(&self, kind: SpanKind, source: &'a str, next: Option<char>) -> Cow<'a, str> {
        if self.style.keep_markers {
            return Cow::Borrowed(source);
        }
        let preferred = match kind {
            SpanKind::Strikethrough => return Cow::Borrowed("~~"),
            SpanKind::Superscript | SpanKind::Subscript => return Cow::Borrowed(source),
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
            Some('*') if source.len() == 1 => Cow::Borrowed("*"),
            Some('*') if source.len() == 2 => Cow::Borrowed("**"),
            Some('_') if source.len() == 1 => Cow::Borrowed("_"),
            Some('_') if source.len() == 2 => Cow::Borrowed("__"),
            Some(marker) => Cow::Owned(marker.to_string().repeat(source.len())),
            None => Cow::Borrowed(source),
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
            Fragment::Solid { text, .. } => text.chars().next_back(),
            _ => Some(' '),
        }
    }

    /// Predicts the first character of the output for `inline`.
    fn first_char(&self, inline: &Inline<'_>) -> Option<char> {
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
            // This is `!` for an image.
            Inline::Link { index, .. } => self.links[*index as usize].source.chars().next(),
        }
    }

    /// Writes text whose escapes the parser has removed.
    fn verbatim(&mut self, text: Cow<'a, str>) {
        let text = if self.style.in_table && text.contains('|') {
            Cow::Owned(text.replace('|', "\\|"))
        } else {
            text
        };
        self.solid(text, false);
    }

    fn solid(&mut self, text: Cow<'a, str>, escapable: bool) {
        self.fragments.push(Fragment::Solid { text, escapable });
    }
}

/// Returns true if `_` can open or close emphasis next to `c`.
fn is_word_boundary(c: char) -> bool {
    c.is_whitespace()
        || c.is_ascii_punctuation()
        || matches!(c, '\u{2010}'..='\u{2027}' | '\u{2030}'..='\u{205e}')
}
