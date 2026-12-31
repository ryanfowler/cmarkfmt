//! Converts inline content into Markdown.

use std::borrow::Cow;

use pulldown_cmark::LinkType;

use crate::Emphasis;
use crate::escape::{
    DELIMITERS, DelimiterSet, TextSurvey, escape_delimiters, has_single_spaces,
    is_single_spaced_ascii, push_code_span, push_link_target,
};
use crate::layout::{LineWriter, display_width};
use crate::tree::{Inline, Link, Node, SpanKind, siblings};

#[derive(Clone, Copy)]
pub(crate) struct Style {
    pub(crate) emphasis: Emphasis,
    /// True to use the delimiters of the input.
    pub(crate) keep_markers: bool,
    /// True if the content is in a table cell, where `|` needs an escape.
    pub(crate) in_table: bool,
}

/// Writes all inline content of a paragraph, a heading, or a table cell to
/// `lines`. `links` are the links of the tree.
///
/// Returns true if the content has no line breaks that must stay.
pub(crate) fn write(
    content: &[Inline<'_>],
    links: &[Link<'_>],
    mut style: Style,
    lines: LineWriter<'_>,
) -> bool {
    let mut delimiters = active_delimiters(content);
    let (needs_escapes, has_single_spaces) = if delimiters.is_empty() {
        (false, None)
    } else {
        let mut survey = TextSurvey::default();
        survey_text(content, !style.keep_markers, &mut survey);
        // Many Markdown tools make a link from a plain URL. A new delimiter or
        // a new escape can damage the URL.
        if survey.can_have_url() && !style.keep_markers && has_fragile_url(content) {
            style.keep_markers = true;
        }
        if style.keep_markers {
            delimiters = DelimiterSet::default();
        }
        (
            delimiters.intersects(survey.delimiters()),
            Some(survey.has_single_spaces()),
        )
    };
    let mut writer = Writer {
        links,
        style,
        delimiters,
        needs_escapes,
        has_single_spaces,
        lines,
    };
    writer.inlines(content, None);
    writer.lines.finish()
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

/// Surveys all text in `content`. Text inside links is excluded from plain-URL
/// detection because links cannot be plain URLs.
fn survey_text(content: &[Inline<'_>], check_url: bool, survey: &mut TextSurvey) {
    for (inline, children) in siblings(content) {
        match inline {
            Inline::Text { source, .. } => survey.add(source, check_url),
            Inline::Span { .. } => survey_text(children, check_url, survey),
            Inline::Link { .. } => survey_text(children, false, survey),
            _ => {}
        }
    }
}

/// Finds the delimiters that are active in the content. Literal characters need
/// an escape only if they can match one of these delimiters.
fn active_delimiters(content: &[Inline<'_>]) -> DelimiterSet {
    let mut delimiters = DelimiterSet::default();
    // This includes the children of spans and links.
    for inline in content {
        match inline {
            Inline::Span { kind, .. } => match kind {
                SpanKind::Emphasis | SpanKind::Strong => delimiters.insert_emphasis(),
                SpanKind::Strikethrough | SpanKind::Subscript => delimiters.insert_tilde(),
                SpanKind::Superscript => delimiters.insert_caret(),
            },
            Inline::Code { .. } => delimiters.insert_backtick(),
            _ => {}
        }
    }
    delimiters
}

struct Writer<'a, 'o> {
    links: &'a [Link<'a>],
    style: Style,
    delimiters: DelimiterSet,
    /// True if there is a character in the text that is also in `delimiters`.
    needs_escapes: bool,
    /// Whether the surveyed text has no tabs, newlines, or adjacent spaces, or
    /// `None` if no survey was run and each text node checks itself.
    has_single_spaces: Option<bool>,
    lines: LineWriter<'o>,
}

impl<'a> Writer<'a, '_> {
    /// Writes `content`. `next` is the character after the content.
    fn inlines(&mut self, content: &[Inline<'_>], next: Option<char>) {
        let mut rest = content;
        while let Some((inline, after)) = rest.split_first() {
            let (children, after) = after.split_at(inline.descendants());
            rest = after;
            let next_inline = rest.first();
            self.inline(inline, children, next_inline, next);
        }
    }

    fn inline(
        &mut self,
        inline: &Inline<'_>,
        content: &[Inline<'_>],
        next_inline: Option<&Inline<'_>>,
        outer_next: Option<char>,
    ) {
        match inline {
            Inline::Text { source, .. } => self.text(source, next_inline, outer_next),
            Inline::Code { text, fence_len } => {
                let fence_len = self.style.keep_markers.then_some(*fence_len as usize);
                self.pipe_escaped(|output| push_code_span(output, text, fence_len));
            }
            Inline::Html(html) => self.verbatim(html),
            Inline::Math { display, text } => {
                let delimiter = if *display { "$$" } else { "$" };
                self.lines.text(false).push_str(delimiter);
                if !text.is_empty() {
                    self.verbatim(text);
                }
                self.lines.text(false).push_str(delimiter);
            }
            Inline::FootnoteReference(label) => {
                self.lines.text(false).push_str("[^");
                if !label.is_empty() {
                    self.verbatim(label);
                }
                self.lines.text(false).push(']');
            }
            Inline::SoftBreak => self.lines.soft_break(),
            Inline::HardBreak { after_space } => self.lines.hard_break(*after_space),
            Inline::Span {
                kind, delimiter, ..
            } => {
                let next = next_inline.map_or(outer_next, |inline| self.first_char(inline));
                // Next to a word, a delimiter is not valid if it also touches a
                // different delimiter. Thus, nested spans keep their markers.
                let touches_word = [self.lines.last_char(), next]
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
                self.lines.text(false).push_str(&delimiter);
                self.inlines(content, first_delim);
                self.lines.text(false).push_str(&delimiter);
                self.style.keep_markers = keep_markers;
            }
            Inline::Link { index, .. } => self.link(&self.links[*index as usize], content),
        }
    }

    fn text(&mut self, source: &str, next_inline: Option<&Inline<'_>>, outer_next: Option<char>) {
        let text = if self.needs_escapes {
            // The start and the end of a paragraph are the same as whitespace.
            let before = self.lines.last_char().unwrap_or(' ');
            let after = next_inline
                .map_or(outer_next, |inline| self.first_char(inline))
                .unwrap_or(' ');
            escape_delimiters(source, self.delimiters, before, after)
        } else {
            Cow::Borrowed(source)
        };
        let is_ws = |b: u8| matches!(b, b' ' | b'\t' | b'\n');
        if !self.lines.needs_words() {
            if self
                .has_single_spaces
                .unwrap_or_else(|| has_single_spaces(&text))
            {
                // Only the spaces at the ends can be next to a line break.
                let without_start = text.strip_prefix(' ').unwrap_or(&text);
                if without_start.len() < text.len() {
                    self.lines.space();
                }
                let inner = without_start.strip_suffix(' ').unwrap_or(without_start);
                if !inner.is_empty() {
                    self.lines.text(true).push_str(inner);
                }
                if inner.len() < without_start.len() {
                    self.lines.space();
                }
                return;
            }
            let bytes = text.as_bytes();
            let mut start = 0;
            while start < bytes.len() && is_ws(bytes[start]) {
                start += 1;
            }
            if start > 0 {
                self.lines.space();
            }
            let mut end = bytes.len();
            while end > start && is_ws(bytes[end - 1]) {
                end -= 1;
            }
            if start < end {
                let inner = &text[start..end];
                let out = self.lines.text(true);
                if has_single_spaces(inner) {
                    out.push_str(inner);
                } else {
                    push_collapsed_spaces(out, inner);
                }
            }
            if end < bytes.len() {
                self.lines.space();
            }
            return;
        }
        let bytes = text.as_bytes();
        let single_spaced_ascii = bytes.len() >= 16 && is_single_spaced_ascii(&text);
        let mut i = 0;
        while i < bytes.len() {
            if is_ws(bytes[i]) {
                self.lines.space();
                i += 1;
                while i < bytes.len() && is_ws(bytes[i]) {
                    i += 1;
                }
                continue;
            }
            if single_spaced_ascii
                && !self.lines.in_word()
                && let Some(rem) = self.lines.remaining_width()
                && rem > 0
            {
                let limit = i.saturating_add(rem).min(bytes.len() - 1);
                if limit > i
                    && let Some(rel) = bytes[i..=limit].iter().rposition(|&b| b == b' ')
                    && rel > 0
                {
                    let sp = i + rel;
                    self.lines.push_ascii_chunk_and_space(&text[i..sp], true);
                    i = sp + 1;
                    continue;
                }
            }
            let start = i;
            let mut ascii = true;
            while i < bytes.len() && !is_ws(bytes[i]) {
                ascii &= (0x20..=0x7e).contains(&bytes[i]);
                i += 1;
            }
            let word = &text[start..i];
            if i < bytes.len() {
                if !self.lines.in_word() {
                    let word_width = if ascii {
                        word.len()
                    } else {
                        display_width(word)
                    };
                    self.lines.push_word_and_space(word, word_width, true);
                } else {
                    self.lines.text(true).push_str(word);
                    self.lines.space();
                }
                i += 1;
                while i < bytes.len() && is_ws(bytes[i]) {
                    i += 1;
                }
            } else {
                self.lines.text(true).push_str(word);
            }
        }
    }

    /// Writes text that can have line breaks between its words.
    fn words(&mut self, source: &str) {
        for (index, line) in source.split('\n').enumerate() {
            if index > 0 {
                self.lines.soft_break();
            }
            for (index, word) in line.split_ascii_whitespace().enumerate() {
                if index > 0 {
                    self.lines.space();
                }
                self.lines.text(false).push_str(word);
            }
        }
    }

    fn link(&mut self, link: &Link<'_>, content: &[Inline<'_>]) {
        let open = if link.image { "![" } else { "[" };
        match link.kind {
            LinkType::Autolink | LinkType::Email | LinkType::WikiLink { .. } => {
                self.lines.verbatim(&link.source);
            }

            // The text of these links is also the label. A change to the text
            // can break the reference, so use the text of the input. Only the
            // whitespace can change.
            LinkType::Collapsed | LinkType::CollapsedUnknown => {
                self.words(&link.source);
                self.lines.text(false).push_str("[]");
            }
            LinkType::Shortcut | LinkType::ShortcutUnknown => self.words(&link.source),
            LinkType::Inline | LinkType::Reference | LinkType::ReferenceUnknown => {
                self.lines.text(false).push_str(open);
                self.inlines(content, Some(']'));
                if link.kind == LinkType::Inline {
                    self.pipe_escaped(|output| {
                        output.push_str("](");
                        if !link.dest.is_empty() || !link.title.is_empty() {
                            push_link_target(output, &link.dest, &link.title);
                        }
                        output.push(')');
                    });
                } else {
                    let output = self.lines.text(false);
                    output.push_str("][");
                    output.push_str(&link.label);
                    output.push(']');
                }
            }
        }
    }

    /// Selects the delimiter for a span. `next` is the character after it.
    fn delimiter<'s>(&self, kind: SpanKind, source: &'s str, next: Option<char>) -> Cow<'s, str> {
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
        let previous = self.lines.last_char();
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
    fn verbatim(&mut self, text: &str) {
        if self.style.in_table && text.contains('|') {
            self.lines.verbatim(&text.replace('|', "\\|"));
        } else {
            self.lines.verbatim(text);
        }
    }

    /// Does the same as [`Writer::verbatim`] for text that `append` adds to its
    /// argument. The text must not contain a line break.
    fn pipe_escaped(&mut self, append: impl FnOnce(&mut String)) {
        let output = self.lines.text(false);
        let start = output.len();
        append(output);
        if self.style.in_table && output[start..].contains('|') {
            let escaped = output[start..].replace('|', "\\|");
            output.truncate(start);
            output.push_str(&escaped);
        }
    }
}

/// Appends `text` to `out`, collapsing runs of `' '`, `'\t'`, and `'\n'` into
/// a single `' '`. Single spaces are copied in-place with surrounding text.
fn push_collapsed_spaces(out: &mut String, text: &str) {
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let needs_collapse = b == b'\t'
            || b == b'\n'
            || (b == b' ' && i + 1 < bytes.len() && matches!(bytes[i + 1], b' ' | b'\t' | b'\n'));
        if !needs_collapse {
            i += 1;
            continue;
        }
        if i > start {
            out.push_str(&text[start..i]);
        }
        out.push(' ');
        i += 1;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n') {
            i += 1;
        }
        start = i;
    }
    if start < bytes.len() {
        out.push_str(&text[start..]);
    }
}

/// Returns true if `_` can open or close emphasis next to `c`.
fn is_word_boundary(c: char) -> bool {
    c.is_whitespace()
        || c.is_ascii_punctuation()
        || matches!(c, '\u{2010}'..='\u{2027}' | '\u{2030}'..='\u{205e}')
}
