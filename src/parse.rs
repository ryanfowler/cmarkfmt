//! Converts Markdown text into a document tree.
//!
//! The parser drops some information: link reference definitions, the spelling
//! of escapes and entities, and table cells without a column. This module gets
//! that information from the input text.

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
pub(crate) fn parse(text: &str, syntax: Syntax) -> Result<Vec<Block>, Error> {
    let parser = Parser::new_ext(text, options(syntax));
    let definitions = parser
        .reference_definitions()
        .iter()
        .map(|(label, definition)| {
            let block = link_definition(label, &definition.dest, definition.title.as_deref());
            (definition.span.start, (definition.span.end, block))
        })
        .collect();
    let nodes = nodes(parser)?;
    let mut builder = Builder {
        text,
        definitions,
        column: 0,
    };
    let mut blocks = builder.blocks(&nodes, 0..text.len());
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

/// A parser event with the events that it contains.
struct Node<'a> {
    event: Event<'a>,
    range: Range<usize>,
    children: Vec<Node<'a>>,
}

fn nodes(parser: Parser<'_>) -> Result<Vec<Node<'_>>, Error> {
    let mut open: Vec<Node> = Vec::new();
    let mut roots = Vec::new();
    for (event, range) in parser.into_offset_iter() {
        let node = match event {
            Event::Start(_) => {
                if open.len() == MAX_DEPTH {
                    return Err(Error::NestingTooDeep { limit: MAX_DEPTH });
                }
                open.push(Node {
                    event,
                    range,
                    children: Vec::new(),
                });
                continue;
            }
            Event::End(_) => open.pop().expect("parser events are balanced"),
            _ => Node {
                event,
                range,
                children: Vec::new(),
            },
        };
        match open.last_mut() {
            Some(parent) => parent.children.push(node),
            None => roots.push(node),
        }
    }
    Ok(roots)
}

struct Builder<'a> {
    text: &'a str,
    /// Link reference definitions that are not in the tree yet. The key is the
    /// start position. The value holds the end position.
    definitions: BTreeMap<usize, (usize, BlockKind)>,
    /// The column at which the current block starts.
    column: usize,
}

impl Builder<'_> {
    /// Converts the nodes of a block container. `range` is its content.
    fn blocks(&mut self, nodes: &[Node], range: Range<usize>) -> Vec<Block> {
        let mut blocks = Vec::new();
        let mut position = range.start;
        let mut rest = nodes;
        self.column = self.column_of(nodes.first().map_or(position, |node| node.range.start));
        while let Some(first) = rest.first() {
            // The text of a tight list item is not in a paragraph node.
            let len = rest.iter().take_while(|node| is_inline(node)).count();
            let (group, tail) = rest.split_at(len.max(1));
            rest = tail;

            self.definitions_in(position..self.source_start(first), &mut blocks);
            position = position.max(self.source_end(&group[group.len() - 1]));
            self.column = self.column_of(first.range.start);
            let mut after = Vec::new();
            let kind = if len > 0 {
                let content = self.inlines(group);
                if content.is_empty() {
                    continue;
                }
                BlockKind::Paragraph {
                    content,
                    tight: true,
                }
            } else {
                if let Event::Start(Tag::List(_)) = first.event {
                    // The parser can put a definition after a list, or between
                    // two of its items, in the range of the list.
                    let items = &first.children;
                    for (item, next) in items.iter().zip(items.iter().skip(1)) {
                        self.definitions_in(item.range.end..next.range.start, &mut after);
                    }
                    position = items.last().map_or(position, |item| item.range.end);
                }
                self.block(first)
            };
            blocks.push(Block {
                kind,
                blank_before: self.is_after_blank_line(first.range.start),
            });
            blocks.append(&mut after);
        }
        self.definitions_in(position..range.end, &mut blocks);
        blocks
    }

    fn block(&mut self, node: &Node) -> BlockKind {
        let Range { start, end } = node.range;
        let children = &node.children;
        let Event::Start(tag) = &node.event else {
            return BlockKind::Rule;
        };
        match tag {
            Tag::Heading {
                level,
                id,
                classes,
                attrs,
            } => {
                let content_end = children.last().map_or(start, |child| child.range.end);
                let tail = &self.text[content_end..end];
                let attributes = tail
                    .find('{')
                    .zip(tail.rfind('}'))
                    .filter(|(open, close)| open < close)
                    .map(|(open, close)| collapse_whitespace(&tail[open..=close]))
                    // In rare cases, there is text after the attributes.
                    .or_else(|| heading_attributes(id.as_deref(), classes, attrs));
                BlockKind::Heading(Heading {
                    level: *level as usize,
                    content: self.inlines(children),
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
                    blocks: self.blocks(children, content..end),
                }
            }
            Tag::CodeBlock(kind) => {
                let info = matches!(kind, CodeBlockKind::Fenced(_)).then(|| {
                    let line = self.text[start..end].lines().next().unwrap_or_default();
                    let fence = line.chars().next().unwrap_or('`');
                    line.trim_start_matches(fence)
                        .trim_matches([' ', '\t'])
                        .to_owned()
                });
                BlockKind::Code {
                    info,
                    text: plain_text(children),
                }
            }
            Tag::HtmlBlock => {
                BlockKind::Html(plain_text(children).trim_end_matches('\n').to_owned())
            }
            Tag::List(first_number) => BlockKind::List(self.list(children, *first_number)),
            Tag::FootnoteDefinition(label) => {
                let content = self.after(start..end, "]:");
                BlockKind::Footnote {
                    label: label.to_string(),
                    blocks: self.blocks(children, content..end),
                }
            }
            Tag::DefinitionList => BlockKind::DefinitionList(
                children
                    .iter()
                    .map(|child| match child.event {
                        Event::Start(Tag::DefinitionListTitle) => {
                            DefinitionPart::Term(self.inlines(&child.children))
                        }
                        _ => {
                            let content = self.after(child.range.clone(), ":");
                            DefinitionPart::Definition {
                                blocks: self.blocks(&child.children, content..child.range.end),
                                blank_before: self.is_after_blank_line(child.range.start),
                            }
                        }
                    })
                    .collect(),
            ),
            Tag::Table(alignments) => BlockKind::Table(Table {
                alignments: alignments.clone(),
                rows: children.iter().map(|row| self.row(row)).collect(),
            }),
            _ => BlockKind::Paragraph {
                content: self.inlines(children),
                tight: false,
            },
        }
    }

    fn list(&mut self, nodes: &[Node], first_number: Option<u64>) -> List {
        let numbering = first_number.map(|start| Numbering {
            start,
            constant: nodes
                .get(1)
                .is_some_and(|item| self.item_number(item) == Some(start)),
        });
        let items: Vec<Item> = nodes.iter().map(|node| self.item(node)).collect();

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
                nodes
                    .iter()
                    .skip(1)
                    .any(|node| self.is_after_blank_line(node.range.start))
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

    fn item(&mut self, node: &Node) -> Item {
        let Range { start, end } = node.range;
        let marker = self.text[start..end]
            .trim_start_matches(is_prefix)
            .trim_start_matches(|c: char| c.is_ascii_digit());
        // The rest of the marker is one ASCII character.
        let mut content = (end - marker.len() + 1).min(end);

        // The checkbox can be in the first paragraph of the item. A checkbox in a
        // nested list is not a part of this item.
        let checkbox = std::iter::successors(node.children.first(), |node| {
            let is_list = matches!(node.event, Event::Start(Tag::List(_)));
            node.children.first().filter(|_| !is_list)
        })
        .find_map(|node| match node.event {
            Event::TaskListMarker(checked) => Some((checked, node.range.end)),
            _ => None,
        });
        if let Some((_, end)) = checkbox {
            content = end;
        }
        Item {
            checked: checkbox.map(|(checked, _)| checked),
            blocks: self.blocks(&node.children, content..end),
        }
    }

    fn item_number(&self, node: &Node) -> Option<u64> {
        let text = self.text[node.range.clone()].trim_start_matches(is_prefix);
        let len = text.bytes().take_while(u8::is_ascii_digit).count();
        text[..len].parse().ok()
    }

    fn row(&self, node: &Node) -> Row {
        let end = node.range.end;
        let cells_end = node
            .children
            .last()
            .map_or(end, |cell| cell.range.end.min(end));
        let extra = self.text[cells_end..end].trim();
        let extra = extra.strip_prefix('|').unwrap_or_default();
        let mut extra = split_cells(extra);
        if extra.last().is_some_and(String::is_empty) {
            extra.pop();
        }
        Row {
            cells: node
                .children
                .iter()
                .map(|cell| self.inlines(&cell.children))
                .collect(),
            extra,
        }
    }

    fn inlines(&self, nodes: &[Node]) -> Vec<Inline> {
        let mut inlines = Vec::new();
        let mut previous_end = nodes.first().map_or(0, |node| node.range.start);
        for (index, node) in nodes.iter().enumerate() {
            let Range { start, end } = node.range;
            let inline = match &node.event {
                Event::Text(value) => {
                    let start = if index == 0 || previous_end < start {
                        self.source_start(node)
                    } else {
                        start
                    };
                    let source = &self.text[start..end];
                    if let Some(Inline::Text {
                        source: last_source,
                        value: last_value,
                    }) = inlines.last_mut()
                    {
                        last_source.push_str(source);
                        last_value.push_str(value);
                        previous_end = end;
                        continue;
                    }
                    Inline::Text {
                        source: source.to_owned(),
                        value: value.to_string(),
                    }
                }
                Event::Code(text) => {
                    let source = &self.text[start..end];
                    Inline::Code {
                        text: text.to_string(),
                        fence_len: source.len() - source.trim_start_matches('`').len(),
                    }
                }
                Event::InlineMath(text) => Inline::Math {
                    display: false,
                    text: self.multiline(node, text, "$"),
                },
                Event::DisplayMath(text) => Inline::Math {
                    display: true,
                    text: self.multiline(node, text, "$$"),
                },
                Event::Html(html) | Event::InlineHtml(html) => {
                    Inline::Html(self.multiline(node, html, ""))
                }
                Event::FootnoteReference(label) => Inline::FootnoteReference(label.to_string()),
                Event::SoftBreak => Inline::SoftBreak,
                Event::HardBreak => Inline::HardBreak {
                    after_space: self.text[start..].starts_with(' '),
                },
                Event::Start(tag) => self.inline_container(tag, node),
                Event::End(_) | Event::Rule | Event::TaskListMarker(_) => continue,
            };
            previous_end = end;
            inlines.push(inline);
        }
        inlines
    }

    fn inline_container(&self, tag: &Tag, node: &Node) -> Inline {
        let source = &self.text[node.range.clone()];
        let content = self.inlines(&node.children);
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
                let mut source = self.multiline(node, source, "");
                let mut dest = dest_url.to_string();
                // The parser puts the line breaks of a wikilink, and the
                // indentation after them, in the destination.
                let is_wikilink = matches!(link_type, LinkType::WikiLink { .. });
                if is_wikilink && source.contains('\n') {
                    source = collapse_whitespace(&source);
                    dest = collapse_whitespace(&dest);
                }
                return Inline::Link(Link {
                    image: matches!(tag, Tag::Image { .. }),
                    kind: *link_type,
                    dest,
                    title: title.to_string(),
                    label: collapse_whitespace(id),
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
        let first = source.chars().next();
        Inline::Span {
            kind,
            delimiter: source
                .chars()
                .take(max_delimiter)
                .take_while(|&c| Some(c) == first)
                .collect(),
            content,
        }
    }

    /// Returns the text of a node without the indentation of its container.
    ///
    /// `value` is the text from the parser. It can contain that indentation if
    /// it has more than one line.
    fn multiline(&self, node: &Node, value: &str, delimiter: &str) -> String {
        let source = &self.text[node.range.clone()];
        if !source.contains('\n') {
            return value.to_owned();
        }
        let source = source.strip_prefix(delimiter).unwrap_or(source);
        let source = source.strip_suffix(delimiter).unwrap_or(source);
        let lines = source.split('\n').enumerate().map(|(index, line)| {
            if index == 0 {
                return line;
            }
            let prefix = line
                .bytes()
                .take(self.column)
                .take_while(|&byte| PREFIX.contains(&char::from(byte)))
                .count();
            &line[prefix..]
        });
        lines.collect::<Vec<_>>().join("\n")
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
    fn source_start(&self, node: &Node) -> usize {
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
    fn source_end(&self, node: &Node) -> usize {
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
    fn definitions_in(&mut self, range: Range<usize>, blocks: &mut Vec<Block>) {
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
    fn ignored_text(&self, range: Range<usize>) -> (usize, BlockKind) {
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
                link_definition(label, &definition.dest, definition.title.as_deref())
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
        let Some(line_start) = self.text[..position].rfind('\n') else {
            return false;
        };
        let before = &self.text[..line_start];
        let previous = &before[before.rfind('\n').map_or(0, |index| index + 1)..];
        previous.trim_start_matches(PREFIX).is_empty()
    }
}

/// Returns true for a character that can occur between two blocks.
fn is_prefix(c: char) -> bool {
    c == '\n' || PREFIX.contains(&c)
}

fn is_inline(node: &Node) -> bool {
    match &node.event {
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

/// Joins the content of a code block or an HTML block.
fn plain_text(nodes: &[Node]) -> String {
    let is_html = |node: &Node| matches!(node.event, Event::Html(_));
    let html_block = nodes.iter().any(is_html);
    nodes
        .iter()
        // A text node in an HTML block is the indentation before the block.
        .skip_while(|node| html_block && !is_html(node))
        .filter_map(|node| match &node.event {
            Event::Text(text) | Event::Html(text) => Some(text.as_ref()),
            _ => None,
        })
        .collect()
}

fn link_definition(label: &str, dest: &str, title: Option<&str>) -> BlockKind {
    BlockKind::LinkDefinition {
        label: collapse_whitespace(label),
        dest: dest.to_owned(),
        title: title.unwrap_or_default().to_owned(),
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
fn split_cells(text: &str) -> Vec<String> {
    let mut cells = vec![String::new()];
    let mut previous = None;
    for c in text.chars() {
        if c == '|' && previous != Some('\\') {
            cells.push(String::new());
        } else if let Some(cell) = cells.last_mut() {
            cell.push(c);
        }
        previous = Some(c);
    }
    cells.iter().map(|cell| collapse_whitespace(cell)).collect()
}

/// Replaces each run of ASCII whitespace with one space and trims the ends.
fn collapse_whitespace(text: &str) -> String {
    text.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}
