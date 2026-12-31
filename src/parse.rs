//! Converts Markdown text into a document tree.
//!
//! The parser drops some information: link reference definitions, the spelling
//! of escapes and entities, and table cells without a column. This module gets
//! that information from the input text.

use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};
use std::ops::Range;

use pulldown_cmark::{
    BlockQuoteKind, CodeBlockKind, CowStr, Event, LinkType, OffsetIter, Options, Parser, Tag,
};

use crate::tree::*;
use crate::{Error, Syntax};

/// The later stages are recursive. This limit keeps their stack small.
const MAX_DEPTH: usize = 100;

/// Characters that can occur between a line start and the content of a block.
const PREFIX: [char; 3] = [' ', '\t', '>'];

/// Parses text in which all line endings are `\n`.
///
/// When `need_values` is false, `Inline::Text.value` is left empty (only
/// verification reads it).
pub(crate) fn parse<'a>(
    text: &'a str,
    syntax: Syntax,
    need_values: bool,
) -> Result<Vec<Block<'a>>, Error> {
    let mut blocks = Vec::new();
    for_each_block(text, syntax, need_values, |block| blocks.push(block))?;
    Ok(blocks)
}

/// Does the same as [`parse`], but gives each block to `consume` as soon as it is
/// complete. Thus, the complete tree does not have to be in memory.
///
/// If there is an error, `consume` can already have received some blocks.
pub(crate) fn for_each_block<'a>(
    text: &'a str,
    syntax: Syntax,
    need_values: bool,
    mut consume: impl FnMut(Block<'a>),
) -> Result<(), Error> {
    let parser = Parser::new_ext(text, options(syntax));
    let definitions = parser
        .reference_definitions()
        .iter()
        .map(|(label, definition)| {
            let block = link_definition_owned(label, &definition.dest, definition.title.as_deref());
            (definition.span.start, (definition.span.end, block))
        })
        .collect();
    let mut builder = Builder {
        text,
        events: Events::new(parser),
        definitions,
        column: 0,
        need_values,
    };
    let mut position = 0;
    let mut blocks = Vec::new();
    while builder.next_block(&mut position, &mut blocks) {
        blocks.drain(..).for_each(&mut consume);
    }
    if builder.events.is_too_deep {
        return Err(Error::NestingTooDeep { limit: MAX_DEPTH });
    }
    builder.definitions_in(position..text.len(), &mut blocks);
    // All definitions should be in the tree now. If the position of one is
    // unexpected, keep it at the end of the document.
    blocks.extend(builder.definitions.into_values().map(|(_, kind)| Block {
        kind,
        blank_before: true,
    }));
    blocks.into_iter().for_each(consume);
    Ok(())
}

fn options(syntax: Syntax) -> Options {
    let gfm = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_HEADING_ATTRIBUTES
        | Options::ENABLE_MATH
        | Options::ENABLE_GFM;
    match syntax {
        Syntax::CommonMark => Options::empty(),
        Syntax::Gfm => gfm,
        Syntax::Extended => {
            gfm | Options::ENABLE_DEFINITION_LIST
                | Options::ENABLE_WIKILINKS
                | Options::ENABLE_SUPERSCRIPT
                | Options::ENABLE_SUBSCRIPT
        }
    }
}

/// The events of a document in order. The caller can look at the next events
/// before it takes them.
///
/// If the nesting is too deep, the events end early. Thus, a caller must accept
/// that the end of a node is not there.
struct Events<'a> {
    parser: OffsetIter<'a>,
    /// Events that the parser has already returned.
    lookahead: VecDeque<(Event<'a>, Range<usize>)>,
    /// The number of nodes that the parser has opened and not closed.
    depth: usize,
    is_too_deep: bool,
}

impl<'a> Events<'a> {
    fn new(parser: Parser<'a>) -> Self {
        Events {
            parser: parser.into_offset_iter(),
            lookahead: VecDeque::new(),
            depth: 0,
            is_too_deep: false,
        }
    }

    fn read(&mut self) -> Option<(Event<'a>, Range<usize>)> {
        if self.is_too_deep {
            return None;
        }
        let next = self.parser.next()?;
        match next.0 {
            Event::Start(_) if self.depth == MAX_DEPTH => {
                self.is_too_deep = true;
                return None;
            }
            Event::Start(_) => self.depth += 1,
            Event::End(_) => self.depth -= 1,
            _ => {}
        }
        Some(next)
    }

    /// Takes the next event.
    fn next(&mut self) -> Option<(Event<'a>, Range<usize>)> {
        self.lookahead.pop_front().or_else(|| self.read())
    }

    /// Returns the event after `index` other events.
    fn peek(&mut self, index: usize) -> Option<&(Event<'a>, Range<usize>)> {
        while self.lookahead.len() <= index {
            let next = self.read()?;
            self.lookahead.push_back(next);
        }
        self.lookahead.get(index)
    }

    /// Takes the next event if it is inline content in the current node.
    fn next_inline(&mut self) -> Option<(Event<'a>, Range<usize>)> {
        let next = self.next()?;
        if is_inline(&next.0) {
            return Some(next);
        }
        self.lookahead.push_front(next);
        None
    }

    /// Takes the next event if it is in the current node. If it is not, takes
    /// the end of the node.
    fn next_child(&mut self) -> Option<(Event<'a>, Range<usize>)> {
        self.next()
            .filter(|(event, _)| !matches!(event, Event::End(_)))
    }
}

struct Builder<'a> {
    text: &'a str,
    /// The events that are not in the tree yet. A method that converts the
    /// children of a node also takes the end of that node.
    events: Events<'a>,
    /// Link reference definitions that are not in the tree yet. The key is the
    /// start position. The value holds the end position.
    definitions: BTreeMap<usize, (usize, BlockKind<'a>)>,
    /// The column at which the current block starts.
    column: usize,
    /// True if `Inline::Text.value` must be populated.
    need_values: bool,
}

impl<'a> Builder<'a> {
    /// Converts the children of a block container. `range` is the byte range of
    /// the children in `self.text`.
    fn blocks(&mut self, range: Range<usize>) -> Vec<Block<'a>> {
        let mut blocks = Vec::new();
        let mut position = range.start;
        while self.next_block(&mut position, &mut blocks) {}
        self.events.next();
        self.definitions_in(position..range.end, &mut blocks);
        blocks
    }

    /// Converts the next child of a block container and the definitions around
    /// it. Returns false if there are no more children.
    ///
    /// `position` is the end of the previous child.
    fn next_block(&mut self, position: &mut usize, blocks: &mut Vec<Block<'a>>) -> bool {
        let Some((event, range)) = self.events.peek(0) else {
            return false;
        };
        if matches!(event, Event::End(_)) {
            return false;
        }
        let has_inlines = is_inline(event);
        let is_text = matches!(event, Event::Text(_));
        let start = range.start;
        let source_start = self.source_start(is_text, start);
        self.definitions_in(*position..source_start, blocks);
        self.column = self.column_of(start);
        let blank_before = self.is_after_blank_line(start);
        if has_inlines {
            // The text of a tight list item is not in a paragraph node.
            let (content, end) = self.inlines(start);
            *position = (*position).max(self.source_end(&content, end));
            if !content.is_empty() {
                let kind = BlockKind::Paragraph {
                    content,
                    tight: true,
                };
                blocks.push(Block { kind, blank_before });
            }
            return true;
        }
        let Some((event, range)) = self.events.next() else {
            return false;
        };
        *position = (*position).max(range.end);
        let mut after = Vec::new();
        let kind = match event {
            Event::Start(Tag::List(first_number)) => {
                // The parser can put a definition after a list in the range of
                // the list.
                let (list, end) = self.list(first_number, &mut after);
                *position = end.unwrap_or(*position);
                BlockKind::List(list)
            }
            Event::Start(tag) => self.block(tag, range),
            _ => BlockKind::Rule,
        };
        blocks.push(Block { kind, blank_before });
        blocks.append(&mut after);
        true
    }

    /// Converts a block that is not a list.
    fn block(&mut self, tag: Tag<'a>, range: Range<usize>) -> BlockKind<'a> {
        let Range { start, end } = range;
        match tag {
            Tag::Heading {
                level,
                id,
                classes,
                attrs,
            } => {
                let (content, content_end) = self.children(start);
                let tail = &self.text[content_end..end];
                let attributes = tail
                    .find('{')
                    .zip(tail.rfind('}'))
                    .filter(|(open, close)| open < close)
                    .map(|(open, close)| collapse_whitespace(&tail[open..=close]))
                    // In rare cases, there is text after the attributes.
                    .or_else(|| {
                        heading_attributes(id.as_deref(), &classes, &attrs).map(Cow::Owned)
                    });
                BlockKind::Heading(Heading {
                    level: level as usize,
                    content,
                    closed: attributes.is_none() && tail.contains('#'),
                    attributes,
                })
            }
            Tag::BlockQuote(kind) => {
                let alert = kind.map(alert_label);
                let content = match alert {
                    Some(_) => self.after(start..end, "]"),
                    None => start,
                };
                BlockKind::Quote {
                    alert,
                    blocks: self.blocks(content..end),
                }
            }
            Tag::CodeBlock(kind) => {
                let info = matches!(kind, CodeBlockKind::Fenced(_)).then(|| {
                    let line = self.text[start..end].lines().next().unwrap_or_default();
                    let fence = line.chars().next().unwrap_or('`');
                    Cow::Borrowed(line.trim_start_matches(fence).trim_matches([' ', '\t']))
                });
                BlockKind::Code {
                    info,
                    text: self.plain_text(),
                }
            }
            Tag::HtmlBlock => {
                let trimmed = match self.plain_text() {
                    Cow::Borrowed(s) => Cow::Borrowed(s.trim_end_matches('\n')),
                    Cow::Owned(mut s) => {
                        s.truncate(s.trim_end_matches('\n').len());
                        Cow::Owned(s)
                    }
                };
                BlockKind::Html(trimmed)
            }
            Tag::FootnoteDefinition(label) => {
                let content = self.after(start..end, "]:");
                BlockKind::Footnote {
                    label: cow_str(label),
                    blocks: self.blocks(content..end),
                }
            }
            Tag::DefinitionList => BlockKind::DefinitionList(self.definition_list()),
            Tag::Table(alignments) => {
                let mut rows = Vec::new();
                while let Some((_, range)) = self.events.next_child() {
                    rows.push(self.row(range.end));
                }
                BlockKind::Table(Table { alignments, rows })
            }
            _ => BlockKind::Paragraph {
                content: self.children(start).0,
                tight: false,
            },
        }
    }

    fn definition_list(&mut self) -> Vec<DefinitionPart<'a>> {
        let mut parts = Vec::new();
        while let Some((event, range)) = self.events.next_child() {
            parts.push(match event {
                Event::Start(Tag::DefinitionListTitle) => {
                    DefinitionPart::Term(self.children(range.start).0)
                }
                _ => {
                    let content = self.after(range.clone(), ":");
                    DefinitionPart::Definition {
                        blocks: self.blocks(content..range.end),
                        blank_before: self.is_after_blank_line(range.start),
                    }
                }
            });
        }
        parts
    }

    /// Converts the items of a list. Also returns the end of the last item.
    ///
    /// The parser can put a definition between two items. Such definitions go
    /// into `after`.
    fn list(
        &mut self,
        first_number: Option<u64>,
        after: &mut Vec<Block<'a>>,
    ) -> (List<'a>, Option<usize>) {
        let mut constant = false;
        let mut items: Vec<Item<'a>> = Vec::new();
        // The parser puts paragraphs in the items of a loose list only. If the
        // list has no text, the blank lines show if the list is loose.
        let mut tight = None;
        let mut has_blank_line = false;
        let mut previous_end = None;
        while let Some((_, range)) = self.events.next_child() {
            if let Some(previous_end) = previous_end {
                self.definitions_in(previous_end..range.start, after);
                if items.len() == 1 && first_number.is_some() {
                    constant = self.item_number(range.clone()) == first_number;
                }
                if tight.is_none() {
                    has_blank_line |= self.is_after_blank_line(range.start);
                }
            }
            previous_end = Some(range.end);
            let item = self.item(range);
            if tight.is_none() {
                tight = item.blocks.iter().find_map(|block| match block.kind {
                    BlockKind::Paragraph { tight, .. } => Some(tight),
                    _ => None,
                });
                has_blank_line |= item.blocks.iter().skip(1).any(|block| block.blank_before);
            }
            items.push(item);
        }
        let list = List {
            numbering: first_number.map(|start| Numbering { start, constant }),
            loose: tight.map_or(has_blank_line, |tight| !tight),
            items,
        };
        (list, previous_end)
    }

    fn item(&mut self, range: Range<usize>) -> Item<'a> {
        let Range { start, end } = range;
        let checkbox = self.checkbox();
        let content = match checkbox {
            Some((_, end)) => end,
            None => {
                let marker = self.text[start..end]
                    .trim_start_matches(is_prefix)
                    .trim_start_matches(|c: char| c.is_ascii_digit());
                // The rest of the marker is one ASCII character.
                (end - marker.len() + 1).min(end)
            }
        };
        Item {
            checked: checkbox.map(|(checked, _)| checked),
            blocks: self.blocks(content..end),
        }
    }

    /// Finds the checkbox of the item whose children are the next events.
    /// Returns its state and its end.
    fn checkbox(&mut self) -> Option<(bool, usize)> {
        // The checkbox can be in the first paragraph of the item. A checkbox in
        // a nested list is not a part of this item.
        let mut index = 0;
        loop {
            match self.events.peek(index)? {
                (Event::TaskListMarker(checked), range) => return Some((*checked, range.end)),
                (Event::Start(Tag::List(_)), _) => return None,
                (Event::Start(_), _) => index += 1,
                _ => return None,
            }
        }
    }

    fn item_number(&self, range: Range<usize>) -> Option<u64> {
        let text = self.text[range].trim_start_matches(is_prefix);
        let len = text.bytes().take_while(u8::is_ascii_digit).count();
        text[..len].parse().ok()
    }

    /// Converts the cells of a table row. `end` is the end of the row.
    fn row(&mut self, end: usize) -> Row<'a> {
        let mut cells = Vec::new();
        let mut cells_end = end;
        while let Some((_, range)) = self.events.next_child() {
            cells_end = range.end.min(end);
            cells.push(self.children(range.start).0);
        }
        let extra = match self.text[cells_end..end].trim().strip_prefix('|') {
            Some(extra) => {
                let mut extra = split_cells(extra);
                if extra.last().is_some_and(|cell| cell.is_empty()) {
                    extra.pop();
                }
                extra
            }
            None => Vec::new(),
        };
        Row { cells, extra }
    }

    /// Converts all children of a node that has only inline content. Also
    /// returns the end of the last child, or `start` if there are no children.
    fn children(&mut self, start: usize) -> (Vec<Inline<'a>>, usize) {
        let inlines = self.inlines(start);
        self.events.next();
        inlines
    }

    /// Converts the next inline events, up to a block or the end of the current
    /// node. Also returns the end of the last one, or `start` if there are none.
    fn inlines(&mut self, start: usize) -> (Vec<Inline<'a>>, usize) {
        let mut inlines = Vec::new();
        let mut previous_end = start;
        let mut is_first = true;
        // The range of the last inline, if it is text that is a part of the input.
        let mut last_text: Option<Range<usize>> = None;
        while let Some((event, Range { start, end })) = self.events.next_inline() {
            let after_gap = is_first || previous_end < start;
            is_first = false;
            previous_end = end;
            if let Event::Text(value) = event {
                let start = self.source_start(after_gap, start);
                let source = &self.text[start..end];
                if let Some(Inline::Text {
                    source: last_source,
                    value: last_value,
                }) = inlines.last_mut()
                {
                    match &mut last_text {
                        Some(range) if range.end == start => {
                            range.end = end;
                            *last_source = Cow::Borrowed(&self.text[range.clone()]);
                        }
                        _ => {
                            last_text = None;
                            last_source.to_mut().push_str(source);
                        }
                    }
                    if self.need_values {
                        last_value.to_mut().push_str(&value);
                    }
                } else {
                    last_text = Some(start..end);
                    inlines.push(Inline::Text {
                        source: Cow::Borrowed(source),
                        value: if self.need_values {
                            cow_str(value)
                        } else {
                            Cow::Borrowed("")
                        },
                    });
                }
                continue;
            }
            let source = &self.text[start..end];
            inlines.push(match event {
                Event::Code(text) => Inline::Code {
                    text: cow_str(text),
                    fence_len: source.len() - source.trim_start_matches('`').len(),
                },
                Event::InlineMath(text) => Inline::Math {
                    display: false,
                    text: self.multiline(source, cow_str(text), "$"),
                },
                Event::DisplayMath(text) => Inline::Math {
                    display: true,
                    text: self.multiline(source, cow_str(text), "$$"),
                },
                Event::Html(html) | Event::InlineHtml(html) => {
                    Inline::Html(self.multiline(source, cow_str(html), ""))
                }
                Event::FootnoteReference(label) => Inline::FootnoteReference(cow_str(label)),
                Event::SoftBreak => Inline::SoftBreak,
                Event::HardBreak => Inline::HardBreak {
                    after_space: self.text[start..].starts_with(' '),
                },
                Event::Start(tag) => self.inline_container(tag, start..end),
                // `item` reads the checkbox. The other events cannot occur here.
                Event::Text(_) | Event::End(_) | Event::Rule | Event::TaskListMarker(_) => continue,
            });
        }
        (inlines, previous_end)
    }

    fn inline_container(&mut self, tag: Tag<'a>, range: Range<usize>) -> Inline<'a> {
        let source = &self.text[range.clone()];
        let (content, _) = self.children(range.start);
        let is_image = matches!(tag, Tag::Image { .. });
        let (kind, max_delimiter) = match tag {
            Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }
            | Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            } => {
                let mut source = self.multiline(source, Cow::Borrowed(source), "");
                let mut dest = cow_str(dest_url);
                // The parser puts the line breaks of a wikilink, and the
                // indentation after them, in the destination.
                let is_wikilink = matches!(link_type, LinkType::WikiLink { .. });
                if is_wikilink && source.contains('\n') {
                    source = Cow::Owned(collapse_whitespace(&source).into_owned());
                    dest = Cow::Owned(collapse_whitespace(&dest).into_owned());
                }
                return Inline::Link(Link {
                    image: is_image,
                    kind: link_type,
                    dest,
                    title: cow_str(title),
                    label: collapse_whitespace_cow(id),
                    source,
                    content,
                });
            }
            Tag::Strong => (SpanKind::Strong, 2),
            Tag::Strikethrough => (SpanKind::Strikethrough, 2),
            Tag::Superscript => (SpanKind::Superscript, 1),
            Tag::Subscript => (SpanKind::Subscript, 1),
            _ => (SpanKind::Emphasis, 1),
        };
        // All delimiters are ASCII characters.
        let bytes = source.as_bytes();
        let delimiter_len = bytes
            .iter()
            .take(max_delimiter)
            .take_while(|&byte| byte == &bytes[0])
            .count();
        Inline::Span {
            kind,
            delimiter: &source[..delimiter_len],
            content,
        }
    }

    /// Returns the text of a node without the indentation of its container.
    ///
    /// `value` is the text from the parser. It can contain that indentation if
    /// `source`, which is the complete node, has more than one line.
    fn multiline(&self, source: &str, value: Cow<'a, str>, delimiter: &str) -> Cow<'a, str> {
        if !source.contains('\n') {
            return value;
        }
        Cow::Owned(self.strip_multiline_indent(source, delimiter))
    }

    fn strip_multiline_indent(&self, source: &str, delimiter: &str) -> String {
        let source = source.strip_prefix(delimiter).unwrap_or(source);
        let source = source.strip_suffix(delimiter).unwrap_or(source);
        let mut output = String::with_capacity(source.len());
        for (index, line) in source.split('\n').enumerate() {
            if index == 0 {
                output.push_str(line);
                continue;
            }
            output.push('\n');
            let prefix = line
                .bytes()
                .take(self.column)
                .take_while(|&byte| matches!(byte, b' ' | b'\t' | b'>'))
                .count();
            output.push_str(&line[prefix..]);
        }
        output
    }

    /// Returns the indentation of the lines after the first line of a block.
    /// `position` is the start of the block.
    fn column_of(&self, position: usize) -> usize {
        let before = &self.text[..position];
        let markers = &before[before.rfind('\n').map_or(0, |index| index + 1)..];
        // The indentation of a footnote does not depend on its label.
        match markers.split_once("[^") {
            Some((outer, footnote)) => {
                let inner = footnote.split_once("]:").map_or("", |(_, inner)| inner);
                let inner = inner.strip_prefix(' ').unwrap_or(inner);
                outer.chars().count() + 4 + inner.chars().count()
            }
            None => markers.chars().count(),
        }
    }

    /// Returns the start of a node, which includes the backslash of an escape.
    ///
    /// The range of an escaped character excludes the backslash. The caller
    /// must set `can_be_escaped` only if the node is text, and if the previous
    /// character is not in another node.
    fn source_start(&self, can_be_escaped: bool, start: usize) -> usize {
        if can_be_escaped && self.text.as_bytes()[..start].ends_with(b"\\") {
            start - 1
        } else {
            start
        }
    }

    /// Returns the end of inline content, which includes the `[]` of a collapsed
    /// link. `end` is the end from the parser, which excludes these characters.
    fn source_end(&self, content: &[Inline<'_>], end: usize) -> usize {
        let is_collapsed = matches!(
            content.last(),
            Some(Inline::Link(Link {
                kind: LinkType::Collapsed,
                ..
            }))
        );
        if is_collapsed && self.text[end..].starts_with("[]") {
            end + 2
        } else {
            end
        }
    }

    /// Adds the link reference definitions in `range`, which is a part of the
    /// text without nodes.
    fn definitions_in(&mut self, range: Range<usize>, blocks: &mut Vec<Block<'a>>) {
        let mut position = range.start;
        while position < range.end {
            let rest = &self.text[position..range.end];
            let content = rest.trim_start_matches(is_prefix);
            if content.is_empty() {
                return;
            }
            position = range.end - content.len();
            let blank_before = self.is_after_blank_line(position);
            let (end, kind) = match self.definitions.remove(&position) {
                Some(definition) => definition,
                None => self.ignored_text(position..range.end),
            };
            position = end.max(position + 1);
            blocks.push(Block { kind, blank_before });
        }
    }

    /// Reads text that the parser ignores. This is usually a definition whose
    /// label is already defined.
    fn ignored_text(&self, range: Range<usize>) -> (usize, BlockKind<'a>) {
        let mut text = String::new();
        let mut end = range.start;
        for line in self.text[range].split_inclusive('\n') {
            let content = line.trim_start_matches(PREFIX).trim_end();
            if !text.is_empty() && (content.is_empty() || content.starts_with('[')) {
                break;
            }
            end += line.len();
            text.push_str(content);
            text.push('\n');
        }

        let parser = Parser::new(&text);
        let mut definitions = parser.reference_definitions().iter();
        let kind = match (definitions.next(), definitions.next()) {
            (Some((label, definition)), None)
                if text[..definition.span.start].trim().is_empty()
                    && text[definition.span.end..].trim().is_empty() =>
            {
                link_definition_owned(label, &definition.dest, definition.title.as_deref())
            }
            _ => BlockKind::Ignored(Cow::Owned(text.trim_end().to_owned())),
        };
        (end, kind)
    }

    /// Returns the position after the first occurrence of `pattern`.
    fn after(&self, range: Range<usize>, pattern: &str) -> usize {
        let start = range.start;
        self.text[range]
            .find(pattern)
            .map_or(start, |index| start + index + pattern.len())
    }

    fn is_after_blank_line(&self, position: usize) -> bool {
        let Some(line_start) = self.text[..position].rfind('\n') else {
            return false;
        };
        let before = &self.text[..line_start];
        let previous = &before[before.rfind('\n').map_or(0, |index| index + 1)..];
        previous.trim_start_matches(PREFIX).is_empty()
    }

    /// Joins the content of a code block or an HTML block.
    fn plain_text(&mut self) -> Cow<'a, str> {
        let mut output = Cow::Borrowed("");
        let mut has_html = false;
        while let Some((event, _)) = self.events.next_child() {
            let text = match event {
                Event::Html(html) => {
                    // A text node before the first HTML node is the indentation
                    // of the block.
                    if !has_html {
                        output = Cow::Borrowed("");
                    }
                    has_html = true;
                    html
                }
                Event::Text(text) => text,
                _ => continue,
            };
            if output.is_empty() {
                output = cow_str(text);
            } else {
                output.to_mut().push_str(&text);
            }
        }
        output
    }
}

fn cow_str(text: CowStr<'_>) -> Cow<'_, str> {
    match text {
        CowStr::Borrowed(text) => Cow::Borrowed(text),
        text => Cow::Owned(text.into_string()),
    }
}

/// Returns true for a character that can occur between two blocks.
fn is_prefix(c: char) -> bool {
    c == '\n' || PREFIX.contains(&c)
}

fn is_inline(event: &Event<'_>) -> bool {
    match event {
        Event::Start(tag) => matches!(
            tag,
            Tag::Emphasis
                | Tag::Strong
                | Tag::Strikethrough
                | Tag::Superscript
                | Tag::Subscript
                | Tag::Link { .. }
                | Tag::Image { .. }
        ),
        Event::End(_) | Event::Rule => false,
        _ => true,
    }
}

fn link_definition_owned(label: &str, dest: &str, title: Option<&str>) -> BlockKind<'static> {
    BlockKind::LinkDefinition {
        label: Cow::Owned(collapse_whitespace(label).into_owned()),
        dest: Cow::Owned(dest.to_owned()),
        title: Cow::Owned(title.unwrap_or_default().to_owned()),
    }
}

fn heading_attributes(
    id: Option<&str>,
    classes: &[CowStr],
    attributes: &[(CowStr, Option<CowStr>)],
) -> Option<String> {
    let id = id.map(|id| format!("#{id}"));
    let classes = classes.iter().map(|class| format!(".{class}"));
    let attributes = attributes.iter().map(|(name, value)| match value {
        Some(value) => format!("{name}={value}"),
        None => name.to_string(),
    });
    let all: Vec<_> = id.into_iter().chain(classes).chain(attributes).collect();
    (!all.is_empty()).then(|| format!("{{{}}}", all.join(" ")))
}

fn alert_label(kind: BlockQuoteKind) -> &'static str {
    match kind {
        BlockQuoteKind::Note => "NOTE",
        BlockQuoteKind::Tip => "TIP",
        BlockQuoteKind::Important => "IMPORTANT",
        BlockQuoteKind::Warning => "WARNING",
        BlockQuoteKind::Caution => "CAUTION",
    }
}

/// Splits text at each `|` that has no backslash before it.
fn split_cells(text: &str) -> Vec<Cow<'_, str>> {
    let mut cells = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut prev_backslash = false;
    while i < bytes.len() {
        if bytes[i] == b'|' && !prev_backslash {
            cells.push(collapse_whitespace(&text[start..i]));
            start = i + 1;
            prev_backslash = false;
        } else {
            prev_backslash = bytes[i] == b'\\';
        }
        i += 1;
    }
    cells.push(collapse_whitespace(&text[start..]));
    cells
}

/// Returns true if `text` already has collapsed ASCII whitespace (no leading or
/// trailing whitespace, no non-space ASCII whitespace, and no consecutive spaces).
fn is_whitespace_collapsed(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return true;
    }
    if bytes[0].is_ascii_whitespace() || bytes[bytes.len() - 1].is_ascii_whitespace() {
        return false;
    }
    let mut prev_space = false;
    for &b in bytes {
        if b == b' ' {
            if prev_space {
                return false;
            }
            prev_space = true;
        } else if b.is_ascii_whitespace() {
            return false;
        } else {
            prev_space = false;
        }
    }
    true
}

/// Replaces each run of ASCII whitespace with one space and trims the ends.
fn collapse_whitespace(text: &str) -> Cow<'_, str> {
    if is_whitespace_collapsed(text) {
        return Cow::Borrowed(text);
    }
    let mut output = String::with_capacity(text.len());
    for (index, part) in text.split_ascii_whitespace().enumerate() {
        if index > 0 {
            output.push(' ');
        }
        output.push_str(part);
    }
    Cow::Owned(output)
}

fn collapse_whitespace_cow(text: CowStr<'_>) -> Cow<'_, str> {
    match text {
        CowStr::Borrowed(text) => collapse_whitespace(text),
        text => Cow::Owned(collapse_whitespace(&text).into_owned()),
    }
}
