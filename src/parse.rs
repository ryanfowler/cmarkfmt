//! Converts Markdown text into a document tree.
//!
//! The parser drops some information: link reference definitions, the spelling
//! of escapes and entities, and table cells without a column. This module gets
//! that information from the input text.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Range;

use pulldown_cmark::{
    BlockQuoteKind, CodeBlockKind, CowStr, Event, LinkType, Options, Parser, Tag,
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
    let parser = Parser::new_ext(text, options(syntax));
    let definitions = parser
        .reference_definitions()
        .iter()
        .map(|(label, definition)| {
            let block = link_definition_owned(label, &definition.dest, definition.title.as_deref());
            (definition.span.start, (definition.span.end, block))
        })
        .collect();
    let events = flat_events(parser)?;
    let total = events.len();
    let mut builder = Builder {
        text,
        events,
        definitions,
        column: 0,
        need_values,
    };
    let mut blocks = builder.blocks(0..total, 0..text.len());
    // All definitions should be in the tree now. If the position of one is
    // unexpected, keep it at the end of the document.
    blocks.extend(builder.definitions.into_values().map(|(_, kind)| Block {
        kind,
        blank_before: true,
    }));
    Ok(blocks)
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

/// A parser event stored in a flat pre-order array.
///
/// For `Event::Start(_)`, its children occupy `(index + 1)..end` and its next
/// sibling starts at `end`. For leaf events, `end == index + 1`.
struct FlatEvent<'a> {
    event: Event<'a>,
    range: Range<usize>,
    end: usize,
}

fn flat_events(parser: Parser<'_>) -> Result<Vec<FlatEvent<'_>>, Error> {
    let mut open: Vec<usize> = Vec::new();
    let mut events = Vec::new();
    for (event, range) in parser.into_offset_iter() {
        match event {
            Event::Start(_) => {
                if open.len() == MAX_DEPTH {
                    return Err(Error::NestingTooDeep { limit: MAX_DEPTH });
                }
                open.push(events.len());
                events.push(FlatEvent {
                    event,
                    range,
                    end: 0,
                });
            }
            Event::End(_) => {
                let start_idx = open.pop().expect("parser events are balanced");
                events[start_idx].end = events.len();
            }
            _ => {
                let next = events.len() + 1;
                events.push(FlatEvent {
                    event,
                    range,
                    end: next,
                });
            }
        }
    }
    Ok(events)
}

struct Builder<'a> {
    text: &'a str,
    events: Vec<FlatEvent<'a>>,
    /// Link reference definitions that are not in the tree yet. The key is the
    /// start position. The value holds the end position.
    definitions: BTreeMap<usize, (usize, BlockKind<'a>)>,
    /// The column at which the current block starts.
    column: usize,
    /// True if `Inline::Text.value` must be populated.
    need_values: bool,
}

impl<'a> Builder<'a> {
    /// Returns the index of the last direct child in `children`, if any.
    fn last_child(&self, children: Range<usize>) -> Option<usize> {
        let mut idx = children.start;
        let mut last = None;
        while idx < children.end {
            last = Some(idx);
            idx = self.events[idx].end;
        }
        last
    }

    /// Converts the direct children in `children` of a block container.
    /// `range` is its byte range in `self.text`.
    fn blocks(&mut self, children: Range<usize>, range: Range<usize>) -> Vec<Block<'a>> {
        let mut blocks = Vec::new();
        let mut position = range.start;
        let mut idx = children.start;
        let first_pos = if idx < children.end {
            self.events[idx].range.start
        } else {
            position
        };
        self.column = self.column_of(first_pos);
        while idx < children.end {
            let first_idx = idx;
            let first_start = self.events[first_idx].range.start;
            let first_source_start = self.source_start(first_idx);

            // The text of a tight list item is not in a paragraph node.
            let mut inline_end = first_idx;
            let mut last_inline_idx = first_idx;
            while inline_end < children.end && is_inline(&self.events[inline_end].event) {
                last_inline_idx = inline_end;
                inline_end = self.events[inline_end].end;
            }
            let has_inlines = inline_end > first_idx;
            let next_idx = if has_inlines {
                inline_end
            } else {
                self.events[first_idx].end
            };
            let group_last_idx = if has_inlines {
                last_inline_idx
            } else {
                first_idx
            };

            self.definitions_in(position..first_source_start, &mut blocks);
            position = position.max(self.source_end(group_last_idx));
            self.column = self.column_of(first_start);
            let mut after = Vec::new();
            let kind = if has_inlines {
                let content = self.inlines(first_idx..inline_end);
                idx = next_idx;
                if content.is_empty() {
                    continue;
                }
                BlockKind::Paragraph {
                    content,
                    tight: true,
                }
            } else {
                if matches!(self.events[first_idx].event, Event::Start(Tag::List(_))) {
                    // The parser can put a definition after a list, or between
                    // two of its items, in the range of the list.
                    let list_end = self.events[first_idx].end;
                    let mut item_idx = first_idx + 1;
                    let mut prev_end: Option<usize> = None;
                    while item_idx < list_end {
                        let item_range = self.events[item_idx].range.clone();
                        if let Some(prev) = prev_end {
                            self.definitions_in(prev..item_range.start, &mut after);
                        }
                        prev_end = Some(item_range.end);
                        item_idx = self.events[item_idx].end;
                    }
                    if let Some(last_end) = prev_end {
                        position = last_end;
                    }
                }
                let kind = self.block(first_idx);
                idx = next_idx;
                kind
            };
            blocks.push(Block {
                kind,
                blank_before: self.is_after_blank_line(first_start),
            });
            blocks.append(&mut after);
        }
        self.definitions_in(position..range.end, &mut blocks);
        blocks
    }

    fn block(&mut self, node_idx: usize) -> BlockKind<'a> {
        let Range { start, end } = self.events[node_idx].range;
        let children = (node_idx + 1)..self.events[node_idx].end;
        let Event::Start(tag) = &self.events[node_idx].event else {
            return BlockKind::Rule;
        };
        match tag {
            Tag::Heading {
                level,
                id,
                classes,
                attrs,
            } => {
                let level = *level as usize;
                let content_end = self
                    .last_child(children.clone())
                    .map_or(start, |child| self.events[child].range.end);
                let tail = &self.text[content_end..end];
                let attributes = tail
                    .find('{')
                    .zip(tail.rfind('}'))
                    .filter(|(open, close)| open < close)
                    .map(|(open, close)| collapse_whitespace(&tail[open..=close]))
                    // In rare cases, there is text after the attributes.
                    .or_else(|| heading_attributes(id.as_deref(), classes, attrs).map(Cow::Owned));
                let closed = attributes.is_none() && tail.contains('#');
                BlockKind::Heading(Heading {
                    level,
                    content: self.inlines(children),
                    closed,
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
                    blocks: self.blocks(children, content..end),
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
                    text: self.plain_text(children),
                }
            }
            Tag::HtmlBlock => {
                let html = self.plain_text(children);
                let trimmed = match html {
                    Cow::Borrowed(s) => Cow::Borrowed(s.trim_end_matches('\n')),
                    Cow::Owned(mut s) => {
                        let new_len = s.trim_end_matches('\n').len();
                        s.truncate(new_len);
                        Cow::Owned(s)
                    }
                };
                BlockKind::Html(trimmed)
            }
            Tag::List(first_number) => {
                let first_number = *first_number;
                BlockKind::List(self.list(children, first_number))
            }
            Tag::FootnoteDefinition(label) => {
                let label = cow_str(label);
                let content = self.after(start..end, "]:");
                BlockKind::Footnote {
                    label,
                    blocks: self.blocks(children, content..end),
                }
            }
            Tag::DefinitionList => {
                let mut parts = Vec::new();
                let mut child_idx = children.start;
                while child_idx < children.end {
                    let next_child = self.events[child_idx].end;
                    let child_children = (child_idx + 1)..next_child;
                    let part = match self.events[child_idx].event {
                        Event::Start(Tag::DefinitionListTitle) => {
                            DefinitionPart::Term(self.inlines(child_children))
                        }
                        _ => {
                            let child_range = self.events[child_idx].range.clone();
                            let content = self.after(child_range.clone(), ":");
                            DefinitionPart::Definition {
                                blocks: self.blocks(child_children, content..child_range.end),
                                blank_before: self.is_after_blank_line(child_range.start),
                            }
                        }
                    };
                    parts.push(part);
                    child_idx = next_child;
                }
                BlockKind::DefinitionList(parts)
            }
            Tag::Table(alignments) => {
                let alignments = alignments.clone();
                let mut rows = Vec::new();
                let mut row_idx = children.start;
                while row_idx < children.end {
                    let next_row = self.events[row_idx].end;
                    rows.push(self.row(row_idx));
                    row_idx = next_row;
                }
                BlockKind::Table(Table { alignments, rows })
            }
            _ => BlockKind::Paragraph {
                content: self.inlines(children),
                tight: false,
            },
        }
    }

    fn list(&mut self, children: Range<usize>, first_number: Option<u64>) -> List<'a> {
        let numbering = first_number.map(|start| {
            let second_idx = if children.start < children.end {
                let next = self.events[children.start].end;
                (next < children.end).then_some(next)
            } else {
                None
            };
            Numbering {
                start,
                constant: second_idx.is_some_and(|item| self.item_number(item) == Some(start)),
            }
        });
        let mut items = Vec::new();
        let mut item_idx = children.start;
        while item_idx < children.end {
            let next_item = self.events[item_idx].end;
            items.push(self.item(item_idx));
            item_idx = next_item;
        }

        // The parser puts paragraphs in the items of a loose list only. If the
        // list has no text, the blank lines show if the list is loose.
        let tight = items
            .iter()
            .flat_map(|item| &item.blocks)
            .find_map(|block| match block.kind {
                BlockKind::Paragraph { tight, .. } => Some(tight),
                _ => None,
            });
        let loose = match tight {
            Some(tight) => !tight,
            None => {
                let mut has_blank_between_items = false;
                if children.start < children.end {
                    let mut idx = self.events[children.start].end;
                    while idx < children.end {
                        if self.is_after_blank_line(self.events[idx].range.start) {
                            has_blank_between_items = true;
                            break;
                        }
                        idx = self.events[idx].end;
                    }
                }
                has_blank_between_items
                    || items
                        .iter()
                        .any(|item| item.blocks.iter().skip(1).any(|block| block.blank_before))
            }
        };
        List {
            numbering,
            loose,
            items,
        }
    }

    fn item(&mut self, node_idx: usize) -> Item<'a> {
        let Range { start, end } = self.events[node_idx].range;
        let children = (node_idx + 1)..self.events[node_idx].end;
        let marker = self.text[start..end]
            .trim_start_matches(is_prefix)
            .trim_start_matches(|c: char| c.is_ascii_digit());
        // The rest of the marker is one ASCII character.
        let mut content = (end - marker.len() + 1).min(end);

        // The checkbox can be in the first paragraph of the item. A checkbox in a
        // nested list is not a part of this item.
        let mut checkbox = None;
        let mut cur = (children.start < children.end).then_some(children.start);
        while let Some(cur_idx) = cur {
            if let Event::TaskListMarker(checked) = self.events[cur_idx].event {
                checkbox = Some((checked, self.events[cur_idx].range.end));
                break;
            }
            if matches!(self.events[cur_idx].event, Event::Start(Tag::List(_))) {
                break;
            }
            let first_child = cur_idx + 1;
            cur = (first_child < self.events[cur_idx].end).then_some(first_child);
        }
        if let Some((_, cb_end)) = checkbox {
            content = cb_end;
        }
        Item {
            checked: checkbox.map(|(checked, _)| checked),
            blocks: self.blocks(children, content..end),
        }
    }

    fn item_number(&self, node_idx: usize) -> Option<u64> {
        let text = self.text[self.events[node_idx].range.clone()].trim_start_matches(is_prefix);
        let len = text.bytes().take_while(u8::is_ascii_digit).count();
        text[..len].parse().ok()
    }

    fn row(&self, node_idx: usize) -> Row<'a> {
        let end = self.events[node_idx].range.end;
        let children = (node_idx + 1)..self.events[node_idx].end;
        let cells_end = self
            .last_child(children.clone())
            .map_or(end, |cell| self.events[cell].range.end.min(end));
        let extra_str = self.text[cells_end..end].trim();
        let extra = match extra_str.strip_prefix('|') {
            Some(extra_str) => {
                let mut extra = split_cells(extra_str);
                if extra.last().is_some_and(|cell| cell.is_empty()) {
                    extra.pop();
                }
                extra
            }
            None => Vec::new(),
        };
        let mut cells = Vec::new();
        let mut cell_idx = children.start;
        while cell_idx < children.end {
            let next_cell = self.events[cell_idx].end;
            cells.push(self.inlines((cell_idx + 1)..next_cell));
            cell_idx = next_cell;
        }
        Row { cells, extra }
    }

    fn inlines(&self, children: Range<usize>) -> Vec<Inline<'a>> {
        let mut inlines = Vec::new();
        let mut idx = children.start;
        let mut is_first = true;
        let mut previous_end = if idx < children.end {
            self.events[idx].range.start
        } else {
            0
        };
        // Byte range in `self.text` of the last `Inline::Text.source` when borrowed.
        let mut last_borrowed_range: Option<Range<usize>> = None;

        while idx < children.end {
            let next_idx = self.events[idx].end;
            let Range { start, end } = self.events[idx].range;
            let inline = match &self.events[idx].event {
                Event::Text(value) => {
                    let start = if is_first || previous_end < start {
                        self.source_start(idx)
                    } else {
                        start
                    };
                    let source = &self.text[start..end];
                    if let Some(Inline::Text {
                        source: last_source,
                        value: last_value,
                    }) = inlines.last_mut()
                    {
                        if let Some(prev_range) = &mut last_borrowed_range
                            && prev_range.end == start
                        {
                            prev_range.end = end;
                            *last_source = Cow::Borrowed(&self.text[prev_range.clone()]);
                        } else {
                            last_borrowed_range = None;
                            last_source.to_mut().push_str(source);
                        }
                        if self.need_values {
                            last_value.to_mut().push_str(value);
                        }
                        previous_end = end;
                        is_first = false;
                        idx = next_idx;
                        continue;
                    }
                    last_borrowed_range = Some(start..end);
                    Inline::Text {
                        source: Cow::Borrowed(source),
                        value: if self.need_values {
                            cow_str(value)
                        } else {
                            Cow::Borrowed("")
                        },
                    }
                }
                Event::Code(text) => {
                    last_borrowed_range = None;
                    let source = &self.text[start..end];
                    Inline::Code {
                        text: cow_str(text),
                        fence_len: source.len() - source.trim_start_matches('`').len(),
                    }
                }
                Event::InlineMath(text) => {
                    last_borrowed_range = None;
                    Inline::Math {
                        display: false,
                        text: self.multiline(idx, text, "$"),
                    }
                }
                Event::DisplayMath(text) => {
                    last_borrowed_range = None;
                    Inline::Math {
                        display: true,
                        text: self.multiline(idx, text, "$$"),
                    }
                }
                Event::Html(html) | Event::InlineHtml(html) => {
                    last_borrowed_range = None;
                    Inline::Html(self.multiline(idx, html, ""))
                }
                Event::FootnoteReference(label) => {
                    last_borrowed_range = None;
                    Inline::FootnoteReference(cow_str(label))
                }
                Event::SoftBreak => {
                    last_borrowed_range = None;
                    Inline::SoftBreak
                }
                Event::HardBreak => {
                    last_borrowed_range = None;
                    Inline::HardBreak {
                        after_space: self.text[start..].starts_with(' '),
                    }
                }
                Event::Start(tag) => {
                    last_borrowed_range = None;
                    self.inline_container(tag, idx)
                }
                Event::End(_) | Event::Rule | Event::TaskListMarker(_) => {
                    is_first = false;
                    idx = next_idx;
                    continue;
                }
            };
            previous_end = end;
            is_first = false;
            inlines.push(inline);
            idx = next_idx;
        }
        inlines
    }

    fn inline_container(&self, tag: &Tag<'a>, node_idx: usize) -> Inline<'a> {
        let source = &self.text[self.events[node_idx].range.clone()];
        let children = (node_idx + 1)..self.events[node_idx].end;
        let content = self.inlines(children);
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
                let mut source_cow = self.multiline_str(node_idx, source, "");
                let mut dest = cow_str(dest_url);
                // The parser puts the line breaks of a wikilink, and the
                // indentation after them, in the destination.
                let is_wikilink = matches!(link_type, LinkType::WikiLink { .. });
                if is_wikilink && source_cow.contains('\n') {
                    source_cow = Cow::Owned(collapse_whitespace(&source_cow).into_owned());
                    dest = Cow::Owned(collapse_whitespace(&dest).into_owned());
                }
                return Inline::Link(Link {
                    image: matches!(tag, Tag::Image { .. }),
                    kind: *link_type,
                    dest,
                    title: cow_str(title),
                    label: collapse_whitespace_cow(id),
                    source: source_cow,
                    content,
                });
            }
            Tag::Strong => (SpanKind::Strong, 2),
            Tag::Strikethrough => (SpanKind::Strikethrough, 2),
            Tag::Superscript => (SpanKind::Superscript, 1),
            Tag::Subscript => (SpanKind::Subscript, 1),
            _ => (SpanKind::Emphasis, 1),
        };
        let delim_len = match source.chars().next() {
            Some(first) => {
                let count = source
                    .chars()
                    .take(max_delimiter)
                    .take_while(|&c| c == first)
                    .count();
                count * first.len_utf8()
            }
            None => 0,
        };
        Inline::Span {
            kind,
            delimiter: &source[..delim_len],
            content,
        }
    }

    /// Returns the text of a node without the indentation of its container.
    ///
    /// `value` is the text from the parser. It can contain that indentation if
    /// it has more than one line.
    fn multiline(&self, node_idx: usize, value: &CowStr<'a>, delimiter: &str) -> Cow<'a, str> {
        let source = &self.text[self.events[node_idx].range.clone()];
        if !source.contains('\n') {
            return cow_str(value);
        }
        Cow::Owned(self.strip_multiline_indent(source, delimiter))
    }

    fn multiline_str(&self, node_idx: usize, value: &'a str, delimiter: &str) -> Cow<'a, str> {
        let source = &self.text[self.events[node_idx].range.clone()];
        if !source.contains('\n') {
            return Cow::Borrowed(value);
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
    /// must make sure that the previous character is not in another node.
    fn source_start(&self, node_idx: usize) -> usize {
        let node = &self.events[node_idx];
        let start = node.range.start;
        let is_text = matches!(node.event, Event::Text(_));
        if is_text && self.text[..start].ends_with('\\') {
            start - 1
        } else {
            start
        }
    }

    /// Returns the end of a node, which includes the `[]` of a collapsed link.
    ///
    /// The range of a collapsed link excludes these characters.
    fn source_end(&self, node_idx: usize) -> usize {
        let node = &self.events[node_idx];
        let end = node.range.end;
        let is_collapsed = matches!(
            node.event,
            Event::Start(
                Tag::Link {
                    link_type: LinkType::Collapsed,
                    ..
                } | Tag::Image {
                    link_type: LinkType::Collapsed,
                    ..
                }
            )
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
    fn plain_text(&self, children: Range<usize>) -> Cow<'a, str> {
        let slice = &self.events[children];
        let is_html = |node: &FlatEvent<'_>| matches!(node.event, Event::Html(_));
        let html_block = slice.iter().any(is_html);
        let mut iter = slice
            .iter()
            // A text node in an HTML block is the indentation before the block.
            .skip_while(|node| html_block && !is_html(node))
            .filter_map(|node| match &node.event {
                Event::Text(text) | Event::Html(text) => Some(text),
                _ => None,
            });
        let Some(first) = iter.next() else {
            return Cow::Borrowed("");
        };
        let Some(second) = iter.next() else {
            return cow_str(first);
        };
        let mut output = String::with_capacity(first.len() + second.len());
        output.push_str(first);
        output.push_str(second);
        for text in iter {
            output.push_str(text);
        }
        Cow::Owned(output)
    }
}

fn cow_str<'a>(s: &CowStr<'a>) -> Cow<'a, str> {
    match s {
        CowStr::Borrowed(s) => Cow::Borrowed(s),
        CowStr::Boxed(s) => Cow::Owned(s.as_ref().to_owned()),
        CowStr::Inlined(s) => Cow::Owned(s.as_ref().to_owned()),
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
        Event::Rule => false,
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

fn collapse_whitespace_cow<'a>(text: &CowStr<'a>) -> Cow<'a, str> {
    match text {
        CowStr::Borrowed(s) => collapse_whitespace(s),
        CowStr::Boxed(s) => Cow::Owned(collapse_whitespace(s).into_owned()),
        CowStr::Inlined(s) => Cow::Owned(collapse_whitespace(s).into_owned()),
    }
}
