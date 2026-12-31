//! Converts Markdown text into a document tree.
//!
//! The parser drops some information: link reference definitions, the spelling
//! of escapes and entities, and table cells without a column. This module gets
//! that information from the input text.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::ops::Range;

use pulldown_cmark::{
    BlockQuoteKind, CodeBlockKind, CowStr, Event, LinkType, OffsetIter, Options, Parser, Tag,
};

use crate::document::contains_byte;
use crate::tree::*;
use crate::{Error, Syntax};

/// The later stages are recursive. This limit keeps their stack small.
const MAX_DEPTH: usize = 100;

/// Characters that can occur between a line start and the content of a block.
const PREFIX: [char; 3] = [' ', '\t', '>'];

/// Parses text in which all line endings are `\n`.
///
/// When `need_values` is false, `Tree::values` is left empty (only verification
/// reads it).
pub(crate) fn parse(text: &str, syntax: Syntax, need_values: bool) -> Result<Tree<'_>, Error> {
    let mut builder = Builder::new(text, syntax, need_values);
    while builder.next_block() {}
    builder.finish()?;
    Ok(builder.tree)
}

/// Does the same as [`parse`], but gives the tree to `consume` in parts. Each
/// part has some of the top-level blocks. Thus, the complete tree does not have
/// to be in memory.
///
/// If there is an error, `consume` can already have received some parts.
pub(crate) fn parse_in_parts<'a>(
    text: &'a str,
    syntax: Syntax,
    mut consume: impl FnMut(&mut Tree<'a>),
) -> Result<(), Error> {
    let mut builder = Builder::new(text, syntax, false);
    while builder.next_block() {
        consume(&mut builder.tree);
        builder.tree.clear();
    }
    builder.finish()?;
    consume(&mut builder.tree);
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

type EventAndRange<'a> = (Event<'a>, Range<usize>);

/// The events of a document in order. The caller can look at the next events
/// before it takes them.
///
/// If the nesting is too deep, the events end early. Thus, a caller must accept
/// that the end of a node is not there.
///
/// An event is large, and most documents have many. Thus, these functions look
/// at an event through a reference, and do not move it to a different type.
struct Events<'a> {
    parser: OffsetIter<'a>,
    /// Events that the parser has already returned. This is usually empty.
    lookahead: VecDeque<EventAndRange<'a>>,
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

    #[inline(always)]
    fn read(&mut self) -> Option<EventAndRange<'a>> {
        if self.is_too_deep {
            return None;
        }
        let next = self.parser.next();
        match &next {
            Some((Event::Start(_), _)) if self.depth == MAX_DEPTH => {
                self.is_too_deep = true;
                return None;
            }
            Some((Event::Start(_), _)) => self.depth += 1,
            Some((Event::End(_), _)) => self.depth -= 1,
            _ => {}
        }
        next
    }

    /// Takes the next event.
    #[inline(always)]
    fn next(&mut self) -> Option<EventAndRange<'a>> {
        if self.lookahead.is_empty() {
            return self.read();
        }
        self.lookahead.pop_front()
    }

    /// Returns the event after `index` other events.
    fn peek(&mut self, index: usize) -> Option<&EventAndRange<'a>> {
        while self.lookahead.len() <= index {
            let next = self.read()?;
            self.lookahead.push_back(next);
        }
        self.lookahead.get(index)
    }

    /// Puts an event back at the front of the stream.
    #[inline]
    fn unread(&mut self, event: EventAndRange<'a>) {
        self.lookahead.push_front(event);
    }

    /// Takes the next event if it is in the current node. If it is not, takes
    /// the end of the node.
    #[inline(always)]
    fn next_child(&mut self) -> Option<EventAndRange<'a>> {
        let next = self.next();
        match &next {
            Some((Event::End(_), _)) => None,
            _ => next,
        }
    }
}

struct Builder<'a> {
    text: &'a str,
    /// The events that are not in the tree yet. A method that converts the
    /// children of a node also takes the end of that node.
    events: Events<'a>,
    tree: Tree<'a>,
    /// The link reference definitions in the order of the input. A definition
    /// that is already in the tree is `None`.
    definitions: Vec<(Range<usize>, Option<BlockKind<'a>>)>,
    /// The end of the previous child of the current block container.
    position: usize,
    /// The position at which the current block starts.
    block_start: usize,
    /// True if `Tree::values` must be populated.
    need_values: bool,
}

impl<'a> Builder<'a> {
    fn new(text: &'a str, syntax: Syntax, need_values: bool) -> Self {
        let parser = Parser::new_ext(text, options(syntax));
        let mut definitions: Vec<_> = parser
            .reference_definitions()
            .iter()
            .map(|(label, definition)| {
                let range = definition.span.clone();
                // The usual form is `[label]: destination`.
                let label_start = range.start + 1;
                let dest_start = label_start + label.len() + "]: ".len();
                let kind = BlockKind::LinkDefinition(Box::new(LinkDefinition {
                    label: match slice_or_copy(text, label_start, label) {
                        Cow::Borrowed(label) => collapse_whitespace(label),
                        Cow::Owned(label) => Cow::Owned(collapse_whitespace(&label).into_owned()),
                    },
                    dest: slice_or_copy(text, dest_start, &definition.dest),
                    title: definition.title.as_deref().unwrap_or_default().to_owned(),
                }));
                (range, Some(kind))
            })
            .collect();
        definitions.sort_unstable_by_key(|(range, _)| range.start);
        Builder {
            text,
            events: Events::new(parser),
            tree: Tree::default(),
            definitions,
            position: 0,
            block_start: 0,
            need_values,
        }
    }

    /// Adds the definitions after the last top-level block.
    fn finish(&mut self) -> Result<(), Error> {
        if self.events.is_too_deep {
            return Err(Error::NestingTooDeep { limit: MAX_DEPTH });
        }
        self.definitions_in(self.position..self.text.len());
        // All definitions should be in the tree now. If the position of one is
        // unexpected, keep it at the end of the document.
        for kind in std::mem::take(&mut self.definitions)
            .into_iter()
            .filter_map(|(_, kind)| kind)
        {
            self.push(kind, true);
        }
        Ok(())
    }

    /// Adds a block without children. Returns its index.
    fn push(&mut self, kind: BlockKind<'a>, blank_before: bool) -> usize {
        self.tree.blocks.push(Block {
            kind,
            blank_before,
            descendants: 0,
        });
        self.tree.blocks.len() - 1
    }

    /// Makes all blocks after the block at `index` the descendants of that block.
    fn close(&mut self, index: usize) {
        self.tree.blocks[index].descendants = to_u32(self.tree.blocks.len() - index - 1);
    }

    /// Converts the children of a block container. `range` is the byte range of
    /// the children in `self.text`.
    fn blocks(&mut self, range: Range<usize>) {
        let outer_position = std::mem::replace(&mut self.position, range.start);
        while self.next_block() {}
        self.definitions_in(self.position..range.end);
        self.position = outer_position;
    }

    /// Converts the next child of a block container and the definitions around
    /// it. If there are no more children, takes the end of the container and
    /// returns false.
    fn next_block(&mut self) -> bool {
        let Some((event, range)) = self.events.next_child() else {
            return false;
        };
        let is_text = matches!(event, Event::Text(_));
        let start = range.start;
        let source_start = self.source_start(is_text, start);
        self.definitions_in(self.position..source_start);
        self.block_start = start;
        let blank_before = self.is_after_blank_line(start);
        if is_inline(&event) {
            // The text of a tight list item is not in a paragraph node.
            let (content, end) = self.inlines((event, range));
            self.position = self.position.max(end);
            if content.start < content.end {
                let tight = true;
                self.push(BlockKind::Paragraph { content, tight }, blank_before);
            }
            return true;
        }
        self.position = self.position.max(range.end);
        match event {
            Event::Start(Tag::List(first_number)) => self.list(first_number, blank_before),
            Event::Start(tag) => self.block(tag, range, blank_before),
            _ => {
                self.push(BlockKind::Rule, blank_before);
            }
        }
        true
    }

    /// Converts a block that is not a list.
    fn block(&mut self, tag: Tag<'a>, range: Range<usize>, blank_before: bool) {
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
                let kind = BlockKind::Heading {
                    level: level as u8,
                    content,
                    closed: attributes.is_none() && tail.contains('#'),
                    attributes,
                };
                self.push(kind, blank_before);
            }
            Tag::BlockQuote(kind) => {
                let alert = kind.map(alert_label);
                let content = match alert {
                    Some(_) => self.after(start..end, "]"),
                    None => start,
                };
                let quote = self.push(BlockKind::Quote { alert }, blank_before);
                self.blocks(content..end);
                self.close(quote);
            }
            Tag::CodeBlock(kind) => {
                let info = matches!(kind, CodeBlockKind::Fenced(_)).then(|| {
                    let line = self.text[start..end].lines().next().unwrap_or_default();
                    let fence = line.chars().next().unwrap_or('`');
                    line.trim_start_matches(fence).trim_matches([' ', '\t'])
                });
                let text = self.plain_text();
                self.push(BlockKind::Code { info, text }, blank_before);
            }
            Tag::HtmlBlock => {
                let trimmed = match self.plain_text() {
                    Cow::Borrowed(s) => Cow::Borrowed(s.trim_end_matches('\n')),
                    Cow::Owned(mut s) => {
                        s.truncate(s.trim_end_matches('\n').len());
                        Cow::Owned(s)
                    }
                };
                self.push(BlockKind::Html(trimmed), blank_before);
            }
            Tag::FootnoteDefinition(label) => {
                let content = self.after(start..end, "]:");
                let label = cow_str(label);
                let footnote = self.push(BlockKind::Footnote { label }, blank_before);
                self.blocks(content..end);
                self.close(footnote);
            }
            Tag::DefinitionList => {
                let list = self.push(BlockKind::DefinitionList, blank_before);
                self.definition_list();
                self.close(list);
            }
            Tag::Table(alignments) => {
                let table = self.push(BlockKind::Table { alignments }, blank_before);
                while let Some((_, range)) = self.events.next_child() {
                    self.row(range.end);
                }
                self.close(table);
            }
            _ => {
                let (content, _) = self.children(start);
                let tight = false;
                self.push(BlockKind::Paragraph { content, tight }, blank_before);
            }
        }
    }

    fn definition_list(&mut self) {
        while let Some((event, range)) = self.events.next_child() {
            if let Event::Start(Tag::DefinitionListTitle) = event {
                let (content, _) = self.children(range.start);
                self.push(BlockKind::Term(content), false);
                continue;
            }
            let content = self.after(range.clone(), ":");
            let blank_before = self.is_after_blank_line(range.start);
            let definition = self.push(BlockKind::Definition, blank_before);
            self.blocks(content..range.end);
            self.close(definition);
        }
    }

    /// Converts a list and the definitions between its items.
    fn list(&mut self, first_number: Option<u64>, blank_before: bool) {
        let list = self.push(BlockKind::Rule, blank_before);
        let mut constant = false;
        // The parser puts paragraphs in the items of a loose list only. If the
        // list has no text, the blank lines show if the list is loose.
        let mut tight = None;
        let mut has_blank_line = false;
        // The parser can put a definition between two items, or after the last
        // item in the range of the list. These definitions go after the list.
        let mut after = Vec::new();
        let mut item_count = 0;
        while let Some((_, range)) = self.events.next_child() {
            if item_count > 0 {
                let block_count = self.tree.blocks.len();
                self.definitions_in(self.position..range.start);
                after.extend(self.tree.blocks.drain(block_count..));
                if item_count == 1 && first_number.is_some() {
                    constant = self.item_number(range.clone()) == first_number;
                }
                if tight.is_none() {
                    has_blank_line |= self.is_after_blank_line(range.start);
                }
            }
            item_count += 1;
            self.position = range.end;
            let item = self.item(range);
            if tight.is_none() {
                for (index, (block, _)) in siblings(&self.tree.blocks[item + 1..]).enumerate() {
                    has_blank_line |= index > 0 && block.blank_before;
                    if let BlockKind::Paragraph {
                        tight: is_tight, ..
                    } = block.kind
                    {
                        tight = Some(is_tight);
                        break;
                    }
                }
            }
        }
        self.tree.blocks[list].kind = BlockKind::List {
            numbering: first_number.map(|start| Numbering { start, constant }),
            loose: tight.map_or(has_blank_line, |tight| !tight),
        };
        self.close(list);
        self.tree.blocks.append(&mut after);
    }

    /// Converts a list item. Returns the index of the block.
    fn item(&mut self, range: Range<usize>) -> usize {
        let Range { start, end } = range;
        let marker = self.text[start..end]
            .trim_start_matches(is_prefix)
            .trim_start_matches(|c: char| c.is_ascii_digit());
        // The rest of the marker is one ASCII character.
        let mut content = (end - marker.len() + 1).min(end);
        // Do not look for `[` in the text, because the range of an item from the
        // parser can start before its marker.
        let checkbox = self.checkbox();
        if let Some((_, end)) = checkbox {
            content = end;
        }
        let checked = checkbox.map(|(checked, _)| checked);
        let item = self.push(BlockKind::Item { checked }, false);
        self.blocks(content..end);
        self.close(item);
        item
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

    /// Converts a table row and its cells. `end` is the end of the row.
    fn row(&mut self, end: usize) {
        let row = self.push(BlockKind::Row { extra: Vec::new() }, false);
        let mut cells_end = end;
        while let Some((_, range)) = self.events.next_child() {
            cells_end = range.end.min(end);
            let (content, _) = self.children(range.start);
            self.push(BlockKind::Cell(content), false);
        }
        self.close(row);
        let after_cells = self.text[cells_end..end].trim().strip_prefix('|');
        if let Some(text) = after_cells.filter(|text| !text.is_empty()) {
            let mut extra = split_cells(text);
            if extra.last().is_some_and(|cell| cell.is_empty()) {
                extra.pop();
            }
            self.tree.blocks[row].kind = BlockKind::Row { extra };
        }
    }

    /// Converts all children of a node that has only inline content, consuming
    /// the closing `Event::End`. Also returns the end of the last child, or
    /// `start` if there are no children.
    fn children(&mut self, start: usize) -> (Content, usize) {
        let first = self.tree.inlines.len();
        let end = self.inline_siblings::<true>(None, start);
        (self.content_from(first), end)
    }

    /// Converts `first` and the next inline events, up to a block or the end of
    /// the current node. Also returns the end of the last one in the input, which
    /// includes the `[]` of a collapsed link.
    fn inlines(&mut self, first: EventAndRange<'a>) -> (Content, usize) {
        let first_index = self.tree.inlines.len();
        let start = first.1.start;
        let end = self.inline_siblings::<false>(Some(first), start);
        let content = self.content_from(first_index);
        let is_collapsed = matches!(
            siblings(self.tree.content(content)).last(),
            Some((&Inline::Link { index, .. }, _))
                if self.tree.links[index as usize].kind == LinkType::Collapsed
        );
        // The range from the parser excludes these characters.
        if is_collapsed && self.text[end..].starts_with("[]") {
            (content, end + 2)
        } else {
            (content, end)
        }
    }

    /// Returns the content that starts with the inline at `first`.
    fn content_from(&self, first: usize) -> Content {
        Content {
            start: to_u32(first),
            end: to_u32(self.tree.inlines.len()),
        }
    }

    /// Adds `first` and the next inline events, up to a block or the end of the
    /// current node. If `CONSUME_END` is true, consumes the closing `Event::End`
    /// directly without pushing it to lookahead. Returns the end of the last
    /// inline, or `start` if there are none.
    fn inline_siblings<const CONSUME_END: bool>(
        &mut self,
        mut first: Option<EventAndRange<'a>>,
        start: usize,
    ) -> usize {
        let mut previous_end = start;
        let mut is_first = true;
        let mut is_after_text = false;
        // The range of the previous inline, if it is text that is a part of the
        // input.
        let mut last_text: Option<Range<usize>> = None;
        loop {
            let next = if !CONSUME_END && first.is_some() {
                first.take()
            } else {
                self.events.next()
            };
            let Some((event, Range { start, end })) = next else {
                break;
            };
            match event {
                Event::End(tag) => {
                    if !CONSUME_END {
                        self.events.unread((Event::End(tag), start..end));
                    }
                    break;
                }
                Event::Rule => {
                    self.events.unread((Event::Rule, start..end));
                    break;
                }
                Event::Start(tag) if !is_inline_tag(&tag) => {
                    self.events.unread((Event::Start(tag), start..end));
                    break;
                }
                event => {
                    let after_gap = is_first || previous_end < start;
                    is_first = false;
                    previous_end = end;
                    let source = &self.text[start..end];
                    // Each arm adds its own node, because a common variable for
                    // the node makes this loop slower.
                    let inlines = &mut self.tree.inlines;
                    let mut is_text = false;
                    match event {
                        Event::Text(value) => {
                            let start = self.source_start(after_gap, start);
                            self.text(start..end, value, is_after_text, &mut last_text);
                            is_text = true;
                        }
                        Event::Code(text) => {
                            let fence_len = source.len() - source.trim_start_matches('`').len();
                            inlines.push(Inline::Code {
                                text: cow_str(text),
                                fence_len: to_u32(fence_len),
                            });
                        }
                        Event::SoftBreak => inlines.push(Inline::SoftBreak),
                        Event::HardBreak => inlines.push(Inline::HardBreak {
                            after_space: self.text[start..].starts_with(' '),
                        }),
                        Event::Start(tag) => self.inline_container(tag, start..end),
                        Event::InlineMath(text) => {
                            let display = false;
                            let text = self.multiline(source, cow_str(text), "$");
                            self.tree.inlines.push(Inline::Math { display, text });
                        }
                        Event::DisplayMath(text) => {
                            let display = true;
                            let text = self.multiline(source, cow_str(text), "$$");
                            self.tree.inlines.push(Inline::Math { display, text });
                        }
                        Event::Html(html) | Event::InlineHtml(html) => {
                            let html = self.multiline(source, cow_str(html), "");
                            self.tree.inlines.push(Inline::Html(html));
                        }
                        Event::FootnoteReference(label) => {
                            inlines.push(Inline::FootnoteReference(cow_str(label)));
                        }
                        // `item` reads the checkbox. The other events are handled above.
                        Event::TaskListMarker(_) | Event::End(_) | Event::Rule => {
                            is_text = is_after_text;
                        }
                    }
                    is_after_text = is_text;
                }
            }
        }
        previous_end
    }

    /// Adds text. `range` is its position in the input, and `value` is the text
    /// that a reader sees.
    ///
    /// If `is_after_text` is true, the previous node is also text, and this
    /// function extends that node. `last_text` is the position of the previous
    /// text, if the text is a part of the input.
    #[inline]
    fn text(
        &mut self,
        range: Range<usize>,
        value: CowStr<'a>,
        is_after_text: bool,
        last_text: &mut Option<Range<usize>>,
    ) {
        let source = &self.text[range.clone()];
        if is_after_text
            && let Some(Inline::Text { source: last, .. }) = self.tree.inlines.last_mut()
        {
            match last_text {
                Some(last_text) if last_text.end == range.start => {
                    last_text.end = range.end;
                    *last = Cow::Borrowed(&self.text[last_text.clone()]);
                }
                _ => {
                    *last_text = None;
                    last.to_mut().push_str(source);
                }
            }
            if self.need_values
                && let Some(last) = self.tree.values.last_mut()
            {
                last.to_mut().push_str(&value);
            }
            return;
        }
        *last_text = Some(range);
        self.tree.inlines.push(Inline::Text {
            source: Cow::Borrowed(source),
            value: to_u32(self.tree.values.len()),
        });
        if self.need_values {
            self.tree.values.push(cow_str(value));
        }
    }

    fn inline_container(&mut self, tag: Tag<'a>, range: Range<usize>) {
        let source = &self.text[range.clone()];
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
                let mut source = Cow::Borrowed(source);
                let has_target = matches!(
                    link_type,
                    LinkType::Inline | LinkType::Reference | LinkType::ReferenceUnknown
                );
                // The output of a link with a target does not contain its source.
                if !has_target {
                    source = self.multiline(&source, source.clone(), "");
                }
                let mut dest = cow_str(dest_url);
                // The parser puts the line breaks of a wikilink, and the
                // indentation after them, in the destination.
                let is_wikilink = matches!(link_type, LinkType::WikiLink { .. });
                if is_wikilink && source.contains('\n') {
                    source = Cow::Owned(collapse_whitespace(&source).into_owned());
                    dest = Cow::Owned(collapse_whitespace(&dest).into_owned());
                }
                let index = to_u32(self.tree.links.len());
                self.tree.links.push(Link {
                    image: is_image,
                    kind: link_type,
                    dest,
                    title: cow_str(title),
                    label: collapse_whitespace_cow(id),
                    source,
                });
                return self.with_children(range.start, |descendants| Inline::Link {
                    index,
                    descendants,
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
        let delimiter = &source[..delimiter_len];
        self.with_children(range.start, |descendants| Inline::Span {
            kind,
            delimiter,
            descendants,
        });
    }

    /// Adds an inline and its children, which are the next events. `node` makes
    /// the inline from the number of its descendants.
    fn with_children(&mut self, start: usize, node: impl FnOnce(u32) -> Inline<'a>) {
        let index = self.tree.inlines.len();
        self.tree.inlines.push(Inline::SoftBreak);
        let (content, _) = self.children(start);
        self.tree.inlines[index] = node(content.end - content.start);
    }

    /// Returns the text of a node without the indentation of its container.
    ///
    /// `value` is the text from the parser. It can contain that indentation if
    /// `source`, which is the complete node, has more than one line.
    fn multiline(&self, source: &str, value: Cow<'a, str>, delimiter: &str) -> Cow<'a, str> {
        if !contains_byte(source, b'\n') {
            return value;
        }
        Cow::Owned(self.strip_multiline_indent(source, delimiter))
    }

    fn strip_multiline_indent(&self, source: &str, delimiter: &str) -> String {
        let column = self.column_of(self.block_start);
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
                .take(column)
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

    /// Adds the link reference definitions in `range`, which is a part of the
    /// text without nodes.
    fn definitions_in(&mut self, range: Range<usize>) {
        let mut position = range.start;
        while position < range.end {
            let rest = &self.text[position..range.end];
            let Some(len) = rest.bytes().position(|byte| !is_prefix_byte(byte)) else {
                return;
            };
            position += len;
            let blank_before = self.is_after_blank_line(position);
            let (end, kind) = self
                .take_definition(position)
                .unwrap_or_else(|| self.ignored_text(position..range.end));
            position = end.max(position + 1);
            self.push(kind, blank_before);
        }
    }

    /// Removes the definition that starts at `position`. Also returns its end.
    fn take_definition(&mut self, position: usize) -> Option<(usize, BlockKind<'a>)> {
        let index = self
            .definitions
            .binary_search_by_key(&position, |(range, _)| range.start)
            .ok()?;
        let (range, kind) = &mut self.definitions[index];
        Some((range.end, kind.take()?))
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
                BlockKind::LinkDefinition(Box::new(LinkDefinition {
                    label: Cow::Owned(collapse_whitespace(label).into_owned()),
                    dest: Cow::Owned(definition.dest.to_string()),
                    title: definition.title.as_deref().unwrap_or_default().to_owned(),
                }))
            }
            _ => BlockKind::Ignored(text.trim_end().to_owned()),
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
        // Usually, only a few bytes are necessary to find the result.
        let mut before = self.text.as_bytes()[..position].iter().rev();
        before.any(|&byte| byte == b'\n')
            && before
                .find(|&&byte| !matches!(byte, b' ' | b'\t' | b'>'))
                .is_none_or(|&byte| byte == b'\n')
    }

    /// Joins the content of a code block or an HTML block.
    fn plain_text(&mut self) -> Cow<'a, str> {
        let mut output = Cow::Borrowed("");
        // The position of `output`, if it is a part of the input.
        let mut position: Option<Range<usize>> = None;
        let mut has_html = false;
        while let Some((event, range)) = self.events.next_child() {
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
            let is_input = matches!(
                text,
                CowStr::Borrowed(s)
                    if s.len() == range.len()
                        && std::ptr::eq(s.as_ptr(), self.text.as_bytes()[range.start..].as_ptr())
            ) || self.text.as_bytes()[range.clone()] == *text.as_bytes();
            match &mut position {
                _ if output.is_empty() => {
                    output = cow_str(text);
                    position = is_input.then_some(range);
                }
                Some(position) if is_input && position.end == range.start => {
                    position.end = range.end;
                    output = Cow::Borrowed(&self.text[position.clone()]);
                }
                _ => {
                    position = None;
                    output.to_mut().push_str(&text);
                }
            }
        }
        output
    }
}

/// Returns the part of `text` at `start` if it is equal to `value`, or a copy of
/// `value`. A part of the text needs no memory allocation.
fn slice_or_copy<'a>(text: &'a str, start: usize, value: &str) -> Cow<'a, str> {
    match text.get(start..start + value.len()) {
        Some(slice) if slice == value => Cow::Borrowed(slice),
        _ => Cow::Owned(value.to_owned()),
    }
}

/// Converts an index or a count. The tree holds small integers to save memory.
fn to_u32(value: usize) -> u32 {
    value
        .try_into()
        .expect("the document has fewer than 2^32 nodes")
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

/// Returns true for an ASCII byte that can occur between two blocks.
#[inline]
fn is_prefix_byte(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'>' | b'\n')
}

#[inline]
fn is_inline_tag(tag: &Tag<'_>) -> bool {
    matches!(
        tag,
        Tag::Emphasis
            | Tag::Strong
            | Tag::Strikethrough
            | Tag::Superscript
            | Tag::Subscript
            | Tag::Link { .. }
            | Tag::Image { .. }
    )
}

fn is_inline(event: &Event<'_>) -> bool {
    match event {
        Event::Start(tag) => is_inline_tag(tag),
        Event::End(_) | Event::Rule => false,
        _ => true,
    }
}

fn heading_attributes(
    id: Option<&str>,
    classes: &[CowStr],
    attributes: &[(CowStr, Option<CowStr>)],
) -> Option<String> {
    if id.is_none() && classes.is_empty() && attributes.is_empty() {
        return None;
    }
    let id = id.map(|id| format!("#{id}"));
    let classes = classes.iter().map(|class| format!(".{class}"));
    let attributes = attributes.iter().map(|(name, value)| match value {
        Some(value) => format!("{name}={value}"),
        None => name.to_string(),
    });
    let all: Vec<_> = id.into_iter().chain(classes).chain(attributes).collect();
    Some(format!("{{{}}}", all.join(" ")))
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
