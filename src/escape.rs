//! Rules that prevent text from getting a different meaning.

use std::borrow::Cow;
use std::collections::BTreeSet;

use pulldown_cmark::Parser;

use crate::Syntax;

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
    let is_marker = |rest: &str| rest.is_empty() || rest.starts_with([' ', '\t']);
    let Some(first) = line.chars().next() else {
        return false;
    };
    match first {
        '#' => {
            let rest = line.trim_start_matches('#');
            line.len() - rest.len() <= 6 && is_marker(rest)
        }
        '>' => true,
        '-' | '+' | '*' if is_marker(&line[1..]) => true,
        '-' | '*' | '_' => is_thematic_break(line),
        '0'..='9' => {
            let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
            line.len() - rest.len() <= 9 && rest.starts_with(['.', ')']) && is_marker(&rest[1..])
        }
        '`' => {
            let rest = line.trim_start_matches('`');
            line.len() - rest.len() >= 3 && !rest.contains('`')
        }
        '~' => line.starts_with("~~~"),
        '<' => starts_html_block(line),
        '[' => syntax != Syntax::CommonMark && line.starts_with("[^") && line.contains("]:"),
        ':' => syntax == Syntax::Extended,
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

/// Escapes the colon of a paragraph that would be a link definition.
///
/// The label can be a link, so an escape of the bracket is not always possible.
pub(crate) fn escape_link_definition(paragraph: &mut String) {
    let Some(len) = label_len(paragraph) else {
        return;
    };
    if paragraph[len..].starts_with(':')
        && Parser::new(paragraph)
            .reference_definitions()
            .iter()
            .any(|(_, definition)| definition.span.start == 0)
    {
        paragraph.insert(len, '\\');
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
    let line = line.trim_end();
    let consists_of = |chars: &[char]| line.chars().all(|c| chars.contains(&c));
    match line.chars().next() {
        // An empty item cannot interrupt a paragraph.
        Some('*' | '+') if line.len() == 1 => false,
        Some('0'..='9') => {
            // Only a list that starts at 1 can interrupt a paragraph.
            let number = line.trim_start_matches('0');
            starts_block(line, syntax) && number.starts_with("1") && number[2..].starts_with(' ')
        }
        Some('=') => consists_of(&['=']),
        Some('-' | ':' | '|') if line.contains('-') && consists_of(&['-', ':', '|', ' ']) => true,

        _ => starts_block(line, syntax),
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
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let (number, rest) = line.split_at(digits);
    let marker = rest.chars().next().unwrap_or_default();
    if !matches!(marker, '~' | '*' | '_') {
        return format!("{number}\\{rest}");
    }
    // The other characters of the run could be a delimiter.
    let tail = rest.trim_start_matches(marker);
    let run = &rest[..rest.len() - tail.len()];
    format!("{}{tail}", run.replace(marker, &format!("\\{marker}")))
}

/// Escapes each character in `delimiters` that could open or close a span.
///
/// `text` is Markdown source, so existing escapes do not change. `before` and
/// `after` are the characters next to the text.
pub(crate) fn escape_delimiters<'a>(
    text: &'a str,
    delimiters: &str,
    before: char,
    after: char,
) -> Cow<'a, str> {
    if !text.contains(|c| delimiters.contains(c)) {
        return Cow::Borrowed(text);
    }
    let mut output = String::with_capacity(text.len() + 8);
    let mut previous = before;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let len = match c {
            '\\' => 1 + rest[1..].chars().next().map_or(0, char::len_utf8),
            _ if delimiters.contains(c) => rest.len() - rest.trim_start_matches(c).len(),
            _ => c.len_utf8(),
        };
        let (token, tail) = rest.split_at(len);
        let next = tail.chars().next().unwrap_or(after);
        let is_between = |test: fn(char) -> bool| test(previous) && test(next);
        let is_literal = c == '\\'
            || !delimiters.contains(c)
            || (c != '`' && is_between(char::is_whitespace))
            || (c == '_' && is_between(char::is_alphanumeric));
        if is_literal {
            output.push_str(token);
        } else {
            for c in token.chars() {
                output.push('\\');
                output.push(c);
            }
        }
        previous = token.chars().last().unwrap_or(c);
        rest = tail;
    }
    Cow::Owned(output)
}

/// Returns a code span that contains `text`. If `fence_len` is `None`, the
/// fence is as short as possible.
pub(crate) fn code_span(text: &str, fence_len: Option<usize>) -> String {
    let runs: BTreeSet<usize> = text.split(|c| c != '`').map(str::len).collect();
    let shortest = || (1..).find(|len| !runs.contains(len)).unwrap_or(1);
    let fence = "`".repeat(fence_len.unwrap_or_else(shortest));
    let is_blank = text.chars().all(|c| c == ' ');
    let is_padded = text.starts_with(' ') && text.ends_with(' ') && !is_blank;
    if is_padded || text.starts_with('`') || text.ends_with('`') {
        format!("{fence} {text} {fence}")
    } else {
        format!("{fence}{text}{fence}")
    }
}

/// Returns the shortest fence of `marker` characters that `text` cannot close.
pub(crate) fn code_fence(text: &str, marker: char) -> String {
    let longest = text
        .lines()
        .map(|line| {
            let line = line.trim_start();
            line.len() - line.trim_start_matches(marker).len()
        })
        .max()
        .unwrap_or(0);
    marker.to_string().repeat(3.max(longest + 1))
}

/// Returns the destination and the title of a link.
pub(crate) fn link_target(dest: &str, title: &str) -> String {
    let mut output = destination(dest);
    if !title.is_empty() {
        let quote = if title.contains('"') && !title.contains('\'') {
            '\''
        } else {
            '"'
        };
        output.push(' ');
        output.push(quote);
        push_escaped(&mut output, title, &[quote]);
        output.push(quote);
    }
    output
}

fn destination(dest: &str) -> String {
    let mut output = String::with_capacity(dest.len() + 2);
    if can_be_bare(dest) {
        push_escaped(&mut output, dest, &[]);
    } else {
        output.push('<');
        push_escaped(&mut output, dest, &['<', '>']);
        output.push('>');
    }
    output
}

fn can_be_bare(dest: &str) -> bool {
    let mut depth = 0;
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
    depth == 0 && !dest.is_empty() && !dest.starts_with('<')
}

/// Appends text to a destination or a title. Escapes the characters in
/// `special` and all text that looks like an escape or an entity.
fn push_escaped(output: &mut String, text: &str, special: &[char]) {
    for (index, c) in text.char_indices() {
        let rest = &text[index + c.len_utf8()..];
        match c {
            // A line break could start a new block or end the paragraph.
            '\n' => output.push_str("&#10;"),
            '\r' => output.push_str("&#13;"),
            '&' if starts_with_entity_name(rest) => output.push_str("&amp;"),
            '\\' if rest
                .chars()
                .next()
                .is_none_or(|next| next.is_ascii_punctuation() || next == '\n') =>
            {
                output.push_str("\\\\");
            }
            _ => {
                if special.contains(&c) {
                    output.push('\\');
                }
                output.push(c);
            }
        }
    }
}

fn starts_with_entity_name(text: &str) -> bool {
    let name = text.strip_prefix('#').unwrap_or(text);
    let len = name.bytes().take_while(u8::is_ascii_alphanumeric).count();
    len > 0 && name[len..].starts_with(';')
}
