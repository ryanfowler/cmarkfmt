//! Rules that prevent text from getting a different meaning.

use std::borrow::Cow;
use std::collections::BTreeSet;

use pulldown_cmark::Parser;

use crate::Syntax;
use crate::document::contains_byte;
use crate::output::Output;

/// The characters that can be a delimiter in one of the syntaxes.
pub(crate) const DELIMITERS: [char; 5] = ['*', '_', '~', '^', '$'];

/// The parser permits 32 levels of parentheses in a destination.
const MAX_PARENTHESES: usize = 30;

/// Tags that start an HTML block (types 1 and 6 in the CommonMark
/// specification).
#[rustfmt::skip]
const BLOCK_TAGS: &[&str] = &[
    "address", "article", "aside", "base", "basefont", "blockquote", "body", "caption", "center",
    "col", "colgroup", "dd", "details", "dialog", "dir", "div", "dl", "dt", "fieldset",
    "figcaption", "figure", "footer", "form", "frame", "frameset", "h1", "h2", "h3", "h4", "h5",
    "h6", "head", "header", "hr", "html", "iframe", "legend", "li", "link", "main", "menu",
    "menuitem", "nav", "noframes", "ol", "optgroup", "option", "p", "param", "pre", "script",
    "search", "section", "source", "style", "summary", "table", "tbody", "td", "template",
    "textarea", "tfoot", "th", "thead", "title", "tr", "track", "ul",
];

/// Returns true if `line` can be the first line of a block that is not a
/// paragraph.
pub(crate) fn starts_block(line: &str, syntax: Syntax) -> bool {
    starts_block_inner(line, syntax, false)
}

/// Returns true if `format!("{line} x")` can be the first line of a block that
/// is not a paragraph, without allocating.
pub(crate) fn starts_block_with_x(line: &str, syntax: Syntax) -> bool {
    starts_block_inner(line, syntax, true)
}

fn starts_block_inner(line: &str, syntax: Syntax, trailing_x: bool) -> bool {
    let is_marker = |rest: &str| rest.is_empty() || rest.starts_with([' ', '\t']);
    let Some(&first) = line.as_bytes().first() else {
        return false;
    };
    match first {
        b'#' => {
            let rest = line.trim_start_matches('#');
            line.len() - rest.len() <= 6 && is_marker(rest)
        }
        b'>' => true,
        b'-' | b'+' | b'*' if is_marker(&line[1..]) => true,
        b'-' | b'*' | b'_' => !trailing_x && is_thematic_break(line),
        b'0'..=b'9' => {
            let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
            line.len() - rest.len() <= 9 && rest.starts_with(['.', ')']) && is_marker(&rest[1..])
        }
        b'`' => {
            let rest = line.trim_start_matches('`');
            line.len() - rest.len() >= 3 && !rest.contains('`')
        }
        b'~' => line.starts_with("~~~"),
        b'<' => starts_html_block(line),
        b'[' => syntax != Syntax::CommonMark && line.starts_with("[^") && line.contains("]:"),
        b':' => syntax == Syntax::Extended,
        _ => false,
    }
}

/// Returns true if `text` starts with a label and a colon. The colon can have a
/// backslash from [`escape_link_definition`].
pub(crate) fn has_definition_label(text: &str) -> bool {
    label_len(text).is_some_and(|len| {
        let rest = &text[len..];
        rest.starts_with(':') || rest.starts_with("\\:")
    })
}

/// Escapes the colon of a paragraph at `output.text[start..]` that would be a
/// link definition.
///
/// The label can be a link, so an escape of the bracket is not always possible.
pub(crate) fn escape_link_definition_at(output: &mut Output, start: usize) {
    let paragraph = &output.text[start..];
    let Some(len) = label_len(paragraph) else {
        return;
    };
    if paragraph[len..].starts_with(':')
        && Parser::new(&output.without_prefix(start))
            .reference_definitions()
            .iter()
            .any(|(_, definition)| definition.span.start == 0)
    {
        output.text.insert(start + len, '\\');
    }
}

/// Returns the length of the link label at the start of `text`.
fn label_len(text: &str) -> Option<usize> {
    let mut is_escaped = false;
    for (index, c) in text.strip_prefix('[')?.char_indices() {
        match c {
            _ if is_escaped => is_escaped = false,
            '\\' => is_escaped = true,
            '[' => return None,
            // The index does not include the first bracket.
            ']' => return Some(index + 2),
            _ => {}
        }
    }
    None
}

/// Returns true if `line` can end the paragraph before it, or can change that
/// paragraph into a heading or a table.
pub(crate) fn interrupts_paragraph(line: &str, syntax: Syntax) -> bool {
    let Some(&first) = line.as_bytes().first() else {
        return false;
    };
    // Most lines start with an ASCII letter or other byte that cannot interrupt
    // a paragraph; reject them before trimming trailing whitespace.
    if !matches!(
        first,
        b'0'..=b'9'
            | b'#'
            | b'>'
            | b'-'
            | b'+'
            | b'*'
            | b'_'
            | b'`'
            | b'~'
            | b'<'
            | b'['
            | b':'
            | b'='
            | b'|'
    ) {
        return false;
    }
    let line = line.trim_end();
    let consists_of = |bytes: &[u8]| line.bytes().all(|b| bytes.contains(&b));
    match first {
        // An empty item cannot interrupt a paragraph.
        b'*' | b'+' if line.len() == 1 => false,
        b'0'..=b'9' => {
            // Only a list that starts at 1 can interrupt a paragraph.
            let number = line.trim_start_matches('0');
            starts_block(line, syntax) && number.starts_with('1') && number[2..].starts_with(' ')
        }
        b'=' => consists_of(b"="),
        b'-' | b':' | b'|' if line.contains('-') && consists_of(b"-:| ") => true,

        _ => starts_block(line, syntax),
    }
}

/// Returns true if `format!("{line} x")` can end the paragraph before it,
/// without allocating.
pub(crate) fn interrupts_paragraph_with_x(line: &str, syntax: Syntax) -> bool {
    match line.as_bytes().first() {
        Some(b'0'..=b'9') => {
            let number = line.trim_start_matches('0');
            starts_block_with_x(line, syntax)
                && number.starts_with('1')
                && (number[2..].is_empty() || number[2..].starts_with(' '))
        }
        Some(b'=') => false,
        _ => starts_block_with_x(line, syntax),
    }
}

/// Returns true if the first line of a block quote would make it an alert.
pub(crate) fn is_alert_label(content: &str) -> bool {
    let line = content.split('\n').next().unwrap_or_default();
    line.strip_prefix("[!")
        .and_then(|rest| rest.strip_suffix(']'))
        .is_some_and(|label| label.chars().all(|c| c.is_ascii_alphabetic()))
}

pub(crate) fn is_thematic_break(line: &str) -> bool {
    ['-', '*', '_'].into_iter().any(|marker| {
        line.chars().all(|c| c == marker || c == ' ')
            && line.chars().filter(|&c| c == marker).count() >= 3
    })
}

fn starts_html_block(line: &str) -> bool {
    let rest = &line[1..];
    if rest.starts_with(['!', '?']) {
        return true;
    }
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let len = rest.bytes().take_while(u8::is_ascii_alphanumeric).count();
    let (name, rest) = rest.split_at(len);
    let ends =
        rest.is_empty() || rest.starts_with([' ', '\t', '\n', '>']) || rest.starts_with("/>");
    ends && BLOCK_TAGS.contains(&name.to_ascii_lowercase().as_str())
}

/// Adds a backslash to text that [`starts_block`] or [`interrupts_paragraph`].
pub(crate) fn escape_line_start(line: &str) -> String {
    let mut output = String::with_capacity(line.len() + 2);
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let (number, rest) = line.split_at(digits);
    let marker = rest.chars().next().unwrap_or_default();
    if !matches!(marker, '~' | '*' | '_') {
        output.push_str(number);
        output.push('\\');
        output.push_str(rest);
        return output;
    }
    // The other characters of the run could be a delimiter.
    let tail = rest.trim_start_matches(marker);
    for _ in 0..rest.len() - tail.len() {
        output.push('\\');
        output.push(marker);
    }
    output.push_str(tail);
    output
}

/// A set of the inline delimiter characters `*`, `_`, `~`, `^`, and `` ` ``.
#[derive(Clone, Copy, Default)]
pub(crate) struct DelimiterSet(u8);

impl DelimiterSet {
    const STAR: u8 = 1 << 0;
    const UNDERSCORE: u8 = 1 << 1;
    const TILDE: u8 = 1 << 2;
    const CARET: u8 = 1 << 3;
    const BACKTICK: u8 = 1 << 4;
    const ALL: u8 = (1 << 5) - 1;

    pub(crate) fn insert_emphasis(&mut self) {
        self.0 |= Self::STAR | Self::UNDERSCORE;
    }

    pub(crate) fn insert_tilde(&mut self) {
        self.0 |= Self::TILDE;
    }

    pub(crate) fn insert_caret(&mut self) {
        self.0 |= Self::CARET;
    }

    pub(crate) fn insert_backtick(&mut self) {
        self.0 |= Self::BACKTICK;
    }

    pub(crate) fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns true if the sets have a common character.
    pub(crate) fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// Returns true if `text` contains any byte in this set.
    pub(crate) fn any_in(self, text: &str) -> bool {
        if self.0 == 0 {
            return false;
        }
        let has_star = self.0 & Self::STAR != 0;
        let has_under = self.0 & Self::UNDERSCORE != 0;
        let has_tilde = self.0 & Self::TILDE != 0;
        let has_caret = self.0 & Self::CARET != 0;
        let has_tick = self.0 & Self::BACKTICK != 0;
        text.as_bytes().chunks(64).any(|chunk| {
            chunk.iter().fold(false, |found, &b| {
                found
                    | (has_star & (b == b'*'))
                    | (has_under & (b == b'_'))
                    | (has_tilde & (b == b'~'))
                    | (has_caret & (b == b'^'))
                    | (has_tick & (b == b'`'))
            })
        })
    }

    #[inline]
    pub(crate) fn contains_byte(self, byte: u8) -> bool {
        self.0 & TEXT_CLASSES[byte as usize] & Self::ALL != 0
    }

    #[inline]
    pub(crate) fn contains(self, c: char) -> bool {
        c.is_ascii() && self.contains_byte(c as u8)
    }
}

/// Finds the properties of text that make more work necessary. One pass finds
/// all of them, because most text has none.
#[derive(Clone, Copy, Default)]
pub(crate) struct TextSurvey {
    /// The classes of the characters.
    classes: u8,
    /// The classes that two adjacent characters have.
    pairs: u8,
    /// True if any text outside a link has two adjacent URL bytes (`/` or `w`).
    can_have_url: bool,
}

/// Classes that are not delimiters.
const SPACE: u8 = 1 << 5;
const LINE_SPACE: u8 = 1 << 6;
/// The repeated characters in `://` and `www.`.
const URL: u8 = 1 << 7;

/// The classes of each byte. The low bits are a [`DelimiterSet`].
const TEXT_CLASSES: [u8; 256] = {
    let mut classes = [0; 256];
    classes[b'*' as usize] = DelimiterSet::STAR;
    classes[b'_' as usize] = DelimiterSet::UNDERSCORE;
    classes[b'~' as usize] = DelimiterSet::TILDE;
    classes[b'^' as usize] = DelimiterSet::CARET;
    classes[b'`' as usize] = DelimiterSet::BACKTICK;
    classes[b' ' as usize] = SPACE;
    classes[b'\t' as usize] = LINE_SPACE;
    classes[b'\n' as usize] = LINE_SPACE;
    classes[b'/' as usize] = URL;
    classes[b'w' as usize] = URL;
    classes
};

impl TextSurvey {
    /// Adds the properties of `text`. Set `check_url` to false for text inside
    /// a link, which cannot be a plain URL.
    pub(crate) fn add(&mut self, text: &str, check_url: bool) {
        let mut classes = self.classes;
        let mut pairs = self.pairs;
        let mut previous = 0;
        let mut url_pair = 0;
        for &byte in text.as_bytes() {
            let class = TEXT_CLASSES[byte as usize];
            classes |= class;
            let pair = class & previous;
            pairs |= pair & !URL;
            url_pair |= pair;
            previous = class;
        }
        self.classes = classes;
        self.pairs = pairs;
        if check_url && url_pair & URL != 0 {
            self.can_have_url = true;
        }
    }

    /// Returns the delimiter characters in the text.
    pub(crate) fn delimiters(self) -> DelimiterSet {
        DelimiterSet(self.classes & DelimiterSet::ALL)
    }

    /// Returns true if there can be a plain URL in the text.
    pub(crate) fn can_have_url(self) -> bool {
        self.can_have_url
    }

    /// Returns true if the text has no tabs, no newlines, and no adjacent spaces.
    pub(crate) fn has_single_spaces(self) -> bool {
        self.classes & LINE_SPACE == 0 && self.pairs & SPACE == 0
    }
}

/// Returns true if `text` contains only printable ASCII (`0x20..=0x7e`) and
/// has no adjacent spaces.
#[inline]
pub(crate) fn is_single_spaced_ascii(text: &str) -> bool {
    let bytes = text.as_bytes();
    let Some(&last) = bytes.last() else {
        return true;
    };
    if !(0x20..=0x7e).contains(&last) {
        return false;
    }
    let end = bytes.len() - 1;
    let mut i = 0;
    while i < end {
        let chunk_end = (i + 64).min(end);
        let ok = bytes[i..chunk_end]
            .iter()
            .zip(&bytes[i + 1..chunk_end + 1])
            .fold(true, |ok, (&a, &b)| {
                ok & (0x20..=0x7e).contains(&a) & !((a == b' ') & (b == b' '))
            });
        if !ok {
            return false;
        }
        i = chunk_end;
    }
    true
}

/// Returns true if `text` has no tabs, no newlines, and no adjacent spaces.
#[inline]
pub(crate) fn has_single_spaces(text: &str) -> bool {
    let bytes = text.as_bytes();
    let Some(&last) = bytes.last() else {
        return true;
    };
    if last == b'\t' || last == b'\n' {
        return false;
    }
    let end = bytes.len() - 1;
    let mut i = 0;
    while i < end {
        let chunk_end = (i + 64).min(end);
        let bad = bytes[i..chunk_end]
            .iter()
            .zip(&bytes[i + 1..chunk_end + 1])
            .fold(false, |bad, (&a, &b)| {
                bad | (a == b'\t') | (a == b'\n') | ((a == b' ') & (b == b' '))
            });
        if bad {
            return false;
        }
        i = chunk_end;
    }
    true
}

/// Escapes each character in `delimiters` that could open or close a span.
///
/// `text` is Markdown source, so existing escapes do not change. `before` and
/// `after` are the characters next to the text.
pub(crate) fn escape_delimiters<'a>(
    text: &'a str,
    delimiters: DelimiterSet,
    before: char,
    after: char,
) -> Cow<'a, str> {
    if !delimiters.any_in(text) {
        return Cow::Borrowed(text);
    }
    let mut output: Option<String> = None;
    let mut previous = before;
    let mut pos = 0;
    let bytes = text.as_bytes();
    while pos < bytes.len() {
        let first_byte = bytes[pos];
        if first_byte == b'\\' {
            let len = 1 + text[pos + 1..].chars().next().map_or(0, char::len_utf8);
            let token = &text[pos..pos + len];
            if let Some(out) = &mut output {
                out.push_str(token);
            }
            previous = token.chars().next_back().unwrap_or('\\');
            pos += len;
            continue;
        }
        if delimiters.contains_byte(first_byte) {
            let c = first_byte as char;
            let len = bytes[pos..]
                .iter()
                .take_while(|&&b| b == first_byte)
                .count();
            let token = &text[pos..pos + len];
            let next = text[pos + len..].chars().next().unwrap_or(after);
            let is_between = |test: fn(char) -> bool| test(previous) && test(next);
            let is_literal = (c != '`' && is_between(char::is_whitespace))
                || (c == '_' && is_between(char::is_alphanumeric));
            if is_literal {
                if let Some(out) = &mut output {
                    out.push_str(token);
                }
            } else {
                let out = output.get_or_insert_with(|| {
                    let mut buf = String::with_capacity(text.len() + 8);
                    buf.push_str(&text[..pos]);
                    buf
                });
                for _ in 0..len {
                    out.push('\\');
                    out.push(c);
                }
            }
            previous = c;
            pos += len;
            continue;
        }
        let plain_len = bytes[pos..]
            .iter()
            .position(|&b| b == b'\\' || delimiters.contains_byte(b))
            .unwrap_or(bytes.len() - pos);
        let token = &text[pos..pos + plain_len];
        if let Some(out) = &mut output {
            out.push_str(token);
        }
        previous = token.chars().next_back().unwrap();
        pos += plain_len;
    }
    match output {
        Some(out) => Cow::Owned(out),
        None => Cow::Borrowed(text),
    }
}

/// Appends a code span that contains `text`. If `fence_len` is `None`, the fence
/// is as short as possible.
pub(crate) fn push_code_span(output: &mut String, text: &str, fence_len: Option<usize>) {
    let fence_len = fence_len.unwrap_or_else(|| shortest_backtick_fence(text));
    let is_padded =
        text.starts_with(' ') && text.ends_with(' ') && !text.bytes().all(|b| b == b' ');
    let pad = is_padded || text.starts_with('`') || text.ends_with('`');
    for _ in 0..fence_len {
        output.push('`');
    }
    if pad {
        output.push(' ');
    }
    output.push_str(text);
    if pad {
        output.push(' ');
    }
    for _ in 0..fence_len {
        output.push('`');
    }
}

fn shortest_backtick_fence(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut mask: u64 = 0;
    let mut extra: Option<BTreeSet<usize>> = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            let len = i - start;
            if len <= 64 {
                mask |= 1u64 << (len - 1);
            } else {
                extra.get_or_insert_with(BTreeSet::new).insert(len);
            }
        } else {
            i += 1;
        }
    }
    let trailing = mask.trailing_ones() as usize;
    if trailing < 64 {
        return trailing + 1;
    }
    match extra {
        Some(runs) => (65..).find(|len| !runs.contains(len)).unwrap_or(65),
        None => 65,
    }
}

/// Returns the length of the shortest fence of `marker` characters that `text`
/// cannot close.
pub(crate) fn code_fence_len(text: &str, marker: char) -> usize {
    if !contains_byte(text, marker as u8) {
        return 3;
    }
    let longest = text
        .lines()
        .map(|line| {
            let line = line.trim_start();
            line.len() - line.trim_start_matches(marker).len()
        })
        .max()
        .unwrap_or(0);
    3.max(longest + 1)
}

/// Appends the destination and the title of a link to `output`.
pub(crate) fn push_link_target(output: &mut String, dest: &str, title: &str) {
    push_destination(output, dest);
    if !title.is_empty() {
        let quote = if title.contains('"') && !title.contains('\'') {
            b'\''
        } else {
            b'"'
        };
        output.push(' ');
        output.push(quote as char);
        push_escaped(output, title, &[quote]);
        output.push(quote as char);
    }
}

fn push_destination(output: &mut String, dest: &str) {
    // Most destinations need only this one pass.
    let is_simple = |byte: u8| SIMPLE_IN_DESTINATION[byte as usize];
    if !dest.is_empty() && dest.bytes().all(is_simple) {
        output.push_str(dest);
    } else if can_be_bare(dest) {
        push_escaped(output, dest, &[]);
    } else {
        output.push('<');
        push_escaped(output, dest, b"<>");
        output.push('>');
    }
}

/// The bytes that need no escape and no angle brackets in a destination.
const SIMPLE_IN_DESTINATION: [bool; 256] = {
    let mut simple = [false; 256];
    let mut byte = b'!';
    while byte <= b'~' {
        simple[byte as usize] = !matches!(byte, b'(' | b')' | b'<' | b'>' | b'&' | b'\\');
        byte += 1;
    }
    simple
};

fn can_be_bare(dest: &str) -> bool {
    if dest.is_empty() || dest.starts_with('<') {
        return false;
    }
    let mut depth = 0;
    if dest.is_ascii() {
        for &b in dest.as_bytes() {
            match b {
                b'(' if depth == MAX_PARENTHESES => return false,
                b'(' => depth += 1,
                b')' if depth == 0 => return false,
                b')' => depth -= 1,
                b if b <= 0x20 || b == 0x7f => return false,
                _ => {}
            }
        }
    } else {
        for c in dest.chars() {
            match c {
                '(' if depth == MAX_PARENTHESES => return false,
                '(' => depth += 1,
                ')' if depth == 0 => return false,
                ')' => depth -= 1,
                c if c.is_whitespace() || c.is_control() => return false,
                _ => {}
            }
        }
    }
    depth == 0
}

/// Appends text to a destination or a title. Escapes the ASCII bytes in
/// `special` and all text that looks like an escape or an entity.
fn push_escaped(output: &mut String, text: &str, special: &[u8]) {
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let replacement = match b {
            // A line break could start a new block or end the paragraph.
            b'\n' => Some("&#10;"),
            b'\r' => Some("&#13;"),
            b'&' if starts_with_entity_name(&text[i + 1..]) => Some("&amp;"),
            b'\\'
                if text[i + 1..]
                    .chars()
                    .next()
                    .is_none_or(|next| next.is_ascii_punctuation() || next == '\n') =>
            {
                Some("\\\\")
            }
            _ if special.contains(&b) => None,
            _ => {
                i += 1;
                continue;
            }
        };
        if i > start {
            output.push_str(&text[start..i]);
        }
        match replacement {
            Some(rep) => output.push_str(rep),
            None => {
                output.push('\\');
                output.push(b as char);
            }
        }
        i += 1;
        start = i;
    }
    if start < bytes.len() {
        output.push_str(&text[start..]);
    }
}

fn starts_with_entity_name(text: &str) -> bool {
    let name = text.strip_prefix('#').unwrap_or(text);
    let len = name.bytes().take_while(u8::is_ascii_alphanumeric).count();
    len > 0 && name[len..].starts_with(';')
}
