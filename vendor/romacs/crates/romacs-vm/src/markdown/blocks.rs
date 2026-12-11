//! A document's block structure: what outline, navigation, table and list
//! commands, and agents, ask of it.
use super::spans::{heading_level, line_end, options};
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BlockKind {
    /// An ATX or setext heading of this level.
    Heading(u8),
    /// A code block, with its fence's language (None when indented or
    /// unnamed), its text's range, and each line's content range.
    Code { language: Option<String>, body: Range<usize>, lines: Vec<Range<usize>> },
    Table,
    /// A list item, ordered or not.
    Item { ordered: bool },
    Quote,
    Rule,
    Html,
}

/// A block of KIND over RANGE (bytes), DEPTH its nesting in containers
/// (lists, quotes): 0 at the top level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Block {
    pub kind: BlockKind,
    pub range: Range<usize>,
    pub depth: u32,
}

/// TEXT's blocks in document order, nested ones after their container.
pub(crate) fn blocks(text: &str) -> Vec<Block> {
    let offset = super::FrontMatter::read(text).end();
    let mut out = Vec::new();
    // The open elements: the index of their block in OUT, if they are one,
    // and, for a list, whether it is ordered.
    let mut open: Vec<(Option<usize>, bool)> = Vec::new();
    let mut depth = 0u32;
    for (event, range) in Parser::new_ext(&text[offset..], options()).into_offset_iter() {
        let range = offset + range.start..offset + range.end;
        match event {
            Event::Start(tag) => {
                let ordered = matches!(tag, Tag::List(Some(_)));
                let in_ordered = open.last().is_some_and(|&(_, o)| o);
                let index = block_kind(text, &tag, &range, in_ordered).map(|kind| {
                    out.push(Block { kind, range: range.clone(), depth });
                    out.len() - 1
                });
                if matches!(tag, Tag::Item | Tag::BlockQuote(_)) {
                    depth += 1;
                }
                open.push((index, ordered));
            }
            Event::End(_) => {
                if let Some((Some(index), _)) = open.pop()
                    && matches!(out[index].kind, BlockKind::Item { .. } | BlockKind::Quote)
                {
                    depth = depth.saturating_sub(1);
                }
            }
            Event::Rule => out.push(Block { kind: BlockKind::Rule, range, depth }),
            Event::Text(_) => {
                // A code block's text: its body runs from its first text to its last,
                // and each line keeps its parser-derived content range.
                if let Some(&(Some(index), _)) = open.last()
                    && let BlockKind::Code { body, lines, .. } = &mut out[index].kind
                {
                    if body.start == body.end {
                        *body = range.clone();
                    }
                    body.end = body.end.max(range.end);
                    body.start = body.start.min(range.start);
                    record_code_lines(text, lines, range);
                }
            }
            _ => {}
        }
    }
    out
}

fn block_kind(text: &str, tag: &Tag<'_>, range: &Range<usize>, in_ordered: bool) -> Option<BlockKind> {
    match tag {
        Tag::Heading { level, .. } => Some(BlockKind::Heading(heading_level(*level))),
        Tag::CodeBlock(kind) => Some(code(text, kind, range)),
        Tag::Table(_) => Some(BlockKind::Table),
        Tag::Item => Some(BlockKind::Item { ordered: in_ordered }),
        Tag::BlockQuote(_) => Some(BlockKind::Quote),
        Tag::HtmlBlock => Some(BlockKind::Html),
        _ => None,
    }
}

/// A code block opening at RANGE: its language, and an empty body at its
/// text's first possible place until its text arrives.
fn code(text: &str, kind: &CodeBlockKind<'_>, range: &Range<usize>) -> BlockKind {
    match kind {
        CodeBlockKind::Fenced(info) => {
            let language = info.split_whitespace().next().filter(|l| !l.is_empty()).map(str::to_owned);
            let first = line_end(text, range.start).min(range.end);
            BlockKind::Code { language, body: first..first, lines: Vec::new() }
        }
        CodeBlockKind::Indented => BlockKind::Code { language: None, body: range.start..range.start, lines: Vec::new() },
    }
}

/// Append RANGE's physical line segments to LINES, merging chunks on the same line.
fn record_code_lines(text: &str, lines: &mut Vec<Range<usize>>, range: Range<usize>) {
    let mut at = range.start;
    while at < range.end {
        let piece_end = text[at..range.end].find('\n').map_or(range.end, |i| at + i + 1);
        if let Some(last) = lines.last_mut()
            && !text[last.clone()].ends_with('\n')
            && (at <= last.end || !text[last.end..at].contains('\n'))
        {
            last.start = last.start.min(at);
            last.end = last.end.max(piece_end);
        } else {
            lines.push(at..piece_end);
        }
        at = piece_end;
    }
}
