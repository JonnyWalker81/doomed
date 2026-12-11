//! pulldown-cmark's events as spans by [`Kind`].
use super::{FrontMatter, Kind};
use pulldown_cmark::{BrokenLink, CodeBlockKind, CowStr, Event, HeadingLevel, LinkType, Options, Parser, Tag};
use std::ops::Range;

/// KIND over START..END, DEPTH its element's nesting: where spans
/// overlap, the deeper one's face comes first. Markup is deepest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub start: usize,
    pub end: usize,
    pub kind: Kind,
    pub depth: u32,
}

/// A document's spans; the line starts of its top-level blocks (ascending),
/// from which [`super::restart`] picks; its code blocks; and its link
/// reference definitions, each where it starts and the label it defines
/// ([`label_key`]).
#[derive(Debug, Default)]
pub(crate) struct Parsed {
    pub spans: Vec<Span>,
    pub tops: Vec<usize>,
    /// Byte offset of the Markdown body, unknown while a leading YAML fence is open.
    pub body_start: Option<usize>,
    pub codes: Vec<Code>,
    pub labels: Vec<(usize, String)>,
    /// Each link's range and destination (empty when its definition is
    /// outside the text).
    pub links: Vec<(Range<usize>, String)>,
    /// Ascending, disjoint byte ranges of labelled link syntax (opening `[`
    /// and closing `](dest)` / `][ref]` / `]`) that descriptive link display
    /// hides.
    pub link_hide: Vec<Range<usize>>,
}

/// A code block's text, and the language its fence names (its info
/// string's first word), if any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Code {
    pub language: Option<String>,
    pub body: Range<usize>,
    /// Whether a fence opens it: neither indented nor front matter.
    pub fenced: bool,
}

/// Markup's depth: above every element's.
const MARKUP: u32 = u32::MAX;

/// The dialect: `CommonMark`, with GFM's tables, strikethrough, task lists
/// and quote alerts.
pub(crate) fn options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_GFM
}

/// How an element's markup is found when it closes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Frame {
    /// Its markup is what its children leave of its range at either end:
    /// `#`s, `*`s, `[`, `](url)`. A link's or image's trailing part is
    /// its destination.
    Around(Kind),
    /// A link element, recording whether its syntax uses brackets (`[...]`)
    /// rather than an autolink (`<...>` / bare URL).
    Link { bracketed: bool },
    /// A fenced code block: fence lines around its text.
    Fenced,
    /// An indented code block: its text alone.
    Indented,
    /// A table: pipes outside its cells, and its delimiter row.
    Table,
    /// A block quote, its markers found as it opens.
    Quote,
    /// Nothing more at its close.
    Plain,
}

/// An element open while its events arrive.
struct Open {
    frame: Frame,
    range: Range<usize>,
    /// The first child's start and the last child's end, once there is one.
    children: Option<(usize, usize)>,
    /// A table's cells, and where its header row ends.
    cells: Vec<Range<usize>>,
    head_end: Option<usize>,
    first_row: Option<usize>,
}

/// TEXT's spans and top-level block starts.
pub(crate) fn spans(text: &str) -> Parsed {
    spans_with(text, true, &|_| false)
}

/// TEXT's spans, a reference to a label KNOWN says is defined (elsewhere
/// in the document TEXT is part of) taken as a link.
pub(crate) fn spans_with(text: &str, document_start: bool, known: &dyn Fn(&str) -> bool) -> Parsed {
    let front = if document_start { FrontMatter::read(text) } else { FrontMatter::Absent };
    let offset = front.end();
    let mut out = Parsed { body_start: Some(offset), ..Parsed::default() };
    match front {
        FrontMatter::Yaml { body, end } => {
            out.tops.push(0);
            markup(&mut out.spans, 0, body.start);
            markup(&mut out.spans, body.end, end);
            out.codes.push(Code { language: Some("yaml".into()), body, fenced: false });
        }
        FrontMatter::Unclosed => out.body_start = None,
        FrontMatter::Absent => {}
    }
    let mut open: Vec<Open> = Vec::new();
    let resolve = |link: BrokenLink<'_>| known(&label_key(&link.reference)).then_some((CowStr::Borrowed(""), CowStr::Borrowed("")));
    let mut parser = Parser::new_with_broken_link_callback(&text[offset..], options(), Some(resolve)).into_offset_iter();
    for (event, range) in parser.by_ref() {
        let range = offset + range.start..offset + range.end;
        record_event(text, event, range, &mut open, &mut out);
    }
    for (label, definition) in parser.reference_definitions().iter() {
        let span = offset + definition.span.start..offset + definition.span.end;
        out.spans.push(Span { start: span.start, end: span.end, kind: Kind::Url, depth: 0 });
        out.labels.push((span.start, label_key(label)));
    }
    out.tops.dedup();
    out.labels.sort();
    normalize_ranges(&mut out.link_hide);
    out
}

fn record_event(text: &str, event: Event<'_>, range: Range<usize>, open: &mut Vec<Open>, out: &mut Parsed) {
    let depth = u32::try_from(open.len()).unwrap_or(u32::MAX - 1);
    match event {
        Event::Start(tag) => {
            note_child(open, &range);
            if let Tag::Link { dest_url, .. } = &tag {
                out.links.push((range.clone(), dest_url.to_string()));
            }
            if depth == 0 {
                out.tops.push(line_start(text, range.start));
            }
            let frame = start(text, &tag, &range, depth, open, &mut out.spans);
            open.push(Open { frame, range, children: None, cells: Vec::new(), head_end: None, first_row: None });
        }
        Event::End(_) => {
            if let Some(element) = open.pop() {
                close(text, &element, out);
            }
        }
        Event::Code(_) => {
            note_child(open, &range);
            out.spans.push(Span { start: range.start, end: range.end, kind: Kind::Code, depth });
            let ticks = text[range.clone()].bytes().take_while(|&b| b == b'`').count();
            if range.len() >= 2 * ticks {
                markup(&mut out.spans, range.start, range.start + ticks);
                markup(&mut out.spans, range.end - ticks, range.end);
            }
        }
        Event::InlineHtml(_) => {
            note_child(open, &range);
            out.spans.push(Span { start: range.start, end: range.end, kind: Kind::Html, depth });
        }
        Event::TaskListMarker(_) => {
            note_child(open, &range);
            out.spans.push(Span { start: range.start, end: range.end, kind: Kind::Task, depth });
        }
        Event::Rule => {
            if depth == 0 {
                out.tops.push(line_start(text, range.start));
            }
            out.spans.push(Span { start: range.start, end: range.end, kind: Kind::Rule, depth });
        }
        _ => note_child(open, &range),
    }
}

/// The spans an element opening at RANGE adds at once, and how its markup
/// is found when it closes.
fn start(text: &str, tag: &Tag<'_>, range: &Range<usize>, depth: u32, open: &mut [Open], spans: &mut Vec<Span>) -> Frame {
    let element = |kind| Span { start: range.start, end: range.end, kind, depth };
    match tag {
        Tag::Heading { level, .. } => {
            let kind = Kind::Heading(heading_level(*level));
            spans.push(element(kind));
            Frame::Around(kind)
        }
        Tag::Emphasis | Tag::Strong | Tag::Strikethrough | Tag::Link { .. } | Tag::Image { .. } => {
            let (kind, frame) = inline_frame(tag);
            spans.push(element(kind));
            frame
        }
        Tag::CodeBlock(kind) => {
            spans.push(code_block(text, kind, range, depth));
            if matches!(kind, CodeBlockKind::Fenced(_)) { Frame::Fenced } else { Frame::Indented }
        }
        Tag::BlockQuote(_) => {
            spans.push(element(Kind::Quote));
            let nesting = 1 + open.iter().filter(|o| o.frame == Frame::Quote).count();
            quote_markers(text, range, nesting, spans);
            Frame::Quote
        }
        Tag::Item => {
            let marker = list_marker(&text[range.clone()]);
            if marker > 0 {
                spans.push(Span { start: range.start, end: range.start + marker, kind: Kind::ListMarker, depth });
            }
            Frame::Plain
        }
        Tag::Table(_) => {
            spans.push(element(Kind::Table));
            Frame::Table
        }
        Tag::TableHead => {
            spans.push(element(Kind::TableHeader));
            if let Some(table) = open_table(open) {
                table.head_end = Some(range.end);
            }
            Frame::Plain
        }
        Tag::TableRow => {
            if let Some(table) = open_table(open) {
                table.first_row.get_or_insert(range.start);
            }
            Frame::Plain
        }
        Tag::TableCell => {
            if let Some(table) = open_table(open) {
                table.cells.push(range.clone());
            }
            Frame::Plain
        }
        Tag::HtmlBlock => {
            spans.push(element(Kind::Html));
            Frame::Plain
        }
        _ => Frame::Plain,
    }
}

/// Kind and frame for an inline wrapping tag (`Emphasis`, `Strong`,
/// `Strikethrough`, `Link`, or `Image`).
fn inline_frame(tag: &Tag<'_>) -> (Kind, Frame) {
    match tag {
        Tag::Emphasis => (Kind::Emphasis, Frame::Around(Kind::Emphasis)),
        Tag::Strong => (Kind::Strong, Frame::Around(Kind::Strong)),
        Tag::Strikethrough => (Kind::Strike, Frame::Around(Kind::Strike)),
        Tag::Link { link_type, .. } => {
            (Kind::Link, Frame::Link { bracketed: !matches!(link_type, LinkType::Autolink | LinkType::Email) })
        }
        _ => (Kind::Image, Frame::Around(Kind::Image)),
    }
}

/// A code block's span: a fenced one's through its closing fence's line
/// break, so a band that extends to the window's edge (`:extend') reaches
/// it on that line too.
fn code_block(text: &str, kind: &CodeBlockKind<'_>, range: &Range<usize>, depth: u32) -> Span {
    let rest = &text[range.end..];
    let line_break = if !matches!(kind, CodeBlockKind::Fenced(_)) || text[range.clone()].ends_with('\n') {
        0
    } else if rest.starts_with("\r\n") {
        2
    } else {
        usize::from(rest.starts_with('\n'))
    };
    Span { start: range.start, end: range.end + line_break, kind: Kind::CodeBlock, depth }
}

/// The innermost table open.
fn open_table(open: &mut [Open]) -> Option<&mut Open> {
    open.iter_mut().rev().find(|o| o.frame == Frame::Table)
}

/// The markup an element adds as it closes, and a code block's record.
fn close(text: &str, element: &Open, out: &mut Parsed) {
    let Range { start, end } = element.range.clone();
    let spans = &mut out.spans;
    match element.frame {
        Frame::Around(kind) => close_around(text, kind, false, start, end, element.children, out),
        Frame::Link { bracketed } => close_around(text, Kind::Link, bracketed, start, end, element.children, out),
        Frame::Fenced => {
            let first_line = line_end(text, start).min(end);
            let (body_start, body_end) = element.children.unwrap_or((first_line, first_line));
            // The opening fence is markup but for its language.
            let fence_end = body_start.max(first_line);
            match fence_info(&text[start..first_line]) {
                Some(info) => {
                    markup(spans, start, start + info.start);
                    spans.push(Span { start: start + info.start, end: start + info.end, kind: Kind::Language, depth: MARKUP });
                    markup(spans, start + info.end, fence_end);
                }
                None => markup(spans, start, fence_end),
            }
            markup(spans, body_end.max(body_start), end);
            let language = fence_info(&text[start..first_line])
                .and_then(|info| text[start..first_line][info].split_whitespace().next().map(str::to_owned));
            out.codes.push(Code { language, body: body_start..body_end.max(body_start), fenced: true });
        }
        Frame::Table => {
            let inside = |at: usize| element.cells.iter().any(|cell| cell.contains(&at));
            for (at, _) in text[start..end].match_indices('|') {
                if !inside(start + at) {
                    markup(spans, start + at, start + at + 1);
                }
            }
            if let Some(head_end) = element.head_end {
                let rows = element.first_row.unwrap_or(end);
                markup(spans, head_end, rows);
            }
        }
        Frame::Indented => out.codes.push(Code { language: None, body: start..end, fenced: false }),
        Frame::Quote | Frame::Plain => {}
    }
}

/// A child element or text at RANGE: its parent's markup ends there.
fn note_child(open: &mut [Open], range: &Range<usize>) {
    if let Some(parent) = open.last_mut() {
        let (first, last) = parent.children.unwrap_or((range.start, range.end));
        parent.children = Some((first.min(range.start), last.max(range.end)));
    }
}

fn markup(spans: &mut Vec<Span>, start: usize, end: usize) {
    if start < end {
        spans.push(Span { start, end, kind: Kind::Markup, depth: MARKUP });
    }
}

/// Markup and link-hide spans for an `Around` or `Link` element closing over START..END.
fn close_around(text: &str, kind: Kind, bracketed: bool, start: usize, end: usize, children: Option<(usize, usize)>, out: &mut Parsed) {
    let trailing = if matches!(kind, Kind::Link | Kind::Image) { Kind::Url } else { Kind::Markup };
    match children {
        Some((first, last)) => {
            markup(&mut out.spans, start, first);
            if trailing == Kind::Url && end - last > 1 {
                out.spans.push(Span { start: last, end, kind: Kind::Url, depth: MARKUP });
            } else {
                markup(&mut out.spans, last, end);
            }
            if kind == Kind::Link && bracketed {
                record_link_hide(text, start, first, last, end, &mut out.link_hide);
            }
        }
        None if trailing == Kind::Url => out.spans.push(Span { start, end, kind: Kind::Url, depth: MARKUP }),
        None => markup(&mut out.spans, start, end),
    }
}

/// Record a labelled bracketed link's hideable opening `[` byte and closing
/// suffix (`](dest)`, `][ref]`, or `]`) when the suffix stays on one line.
fn record_link_hide(text: &str, start: usize, first: usize, last: usize, end: usize, out: &mut Vec<Range<usize>>) {
    if first < last
        && text.get(start..).is_some_and(|rest| rest.starts_with('['))
        && text.get(last..end).is_some_and(|suffix| suffix.starts_with(']') && !suffix.contains('\n'))
    {
        out.push(start..(start + 1));
        out.push(last..end);
    }
}

/// Sort RANGES ascending and merge touching or overlapping entries.
fn normalize_ranges(ranges: &mut Vec<Range<usize>>) {
    ranges.retain(|r| r.start < r.end);
    ranges.sort_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges.drain(..) {
        if let Some(last) = merged.last_mut()
            && range.start <= last.end
        {
            last.end = last.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    *ranges = merged;
}

/// The `>` markers of a block quote at RANGE, NESTING quotes deep (itself
/// counted): its own on its first line, which RANGE starts at, then on
/// each later line the NESTING markers that lead it, its own and its outer
/// quotes'. A `>` past those is the quote's text.
fn quote_markers(text: &str, range: &Range<usize>, nesting: usize, spans: &mut Vec<Span>) {
    let bytes = text.as_bytes();
    let mut line = range.start;
    let mut limit = 1;
    while line < range.end {
        let mut at = line;
        for _ in 0..limit {
            while at < range.end && matches!(bytes[at], b' ' | b'\t') {
                at += 1;
            }
            if at >= range.end || bytes[at] != b'>' {
                break;
            }
            markup(spans, at, at + 1);
            at += 1;
        }
        line = line_end(text, line);
        limit = nesting;
    }
}

/// The length of the list marker ITEM starts with: a bullet, or digits
/// with `.` or `)`.
fn list_marker(item: &str) -> usize {
    let bytes = item.as_bytes();
    match bytes.first() {
        Some(b'-' | b'*' | b'+') => 1,
        Some(b'0'..=b'9') => {
            let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
            if matches!(bytes.get(digits), Some(b'.' | b')')) { digits + 1 } else { 0 }
        }
        _ => 0,
    }
}

/// The info string of an opening fence LINE, as a range in it.
fn fence_info(line: &str) -> Option<Range<usize>> {
    let indent = line.len() - line.trim_start().len();
    let rest = &line[indent..];
    let fence = rest.bytes().take_while(|&b| b == b'`' || b == b'~').count();
    let after = &rest[fence..];
    let lead = after.len() - after.trim_start().len();
    let info = after.trim();
    (!info.is_empty()).then(|| {
        let start = indent + fence + lead;
        start..start + info.len()
    })
}

/// A link label as references match it: case folded, its runs of white
/// space one space.
pub(crate) fn label_key(label: &str) -> String {
    label.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

pub(crate) fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

/// The start of the line holding AT.
pub(crate) fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

/// The start of the line after the one holding AT, or TEXT's end.
pub(crate) fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |i| at + i + 1)
}
