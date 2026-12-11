//! The display elements of a window a host lays out (VM2-WTPS1). A
//! window's snapshot publishes the elements GNU's iterator delivers
//! (`Leaf::shown_elements`): its buffer characters, `display' strings and
//! spaces, overlay strings and ellipses, with invisible text left out, each
//! in the face GNU shows it in. The host paints them one glyph each, a TAB
//! and a space as stretches, and its layout answers every motion and
//! measurement question over them. An escape or control sequence and a
//! display table's glyphs publish each glyph, in its own face; a glyphless
//! character publishes a stretch of the pixels GNU gives it
//! (produce_glyphless_glyph), painted blank where GNU draws its box.
use super::*;
use super::display_elements::{Elem, Glyphless, Method, Shape, Source, View, R};
use romacs_layout_input::{InlineImage, Stretch, StretchWidth};

/// What a window shows, as `Leaf::shown_elements' delivers it: the
/// elements, and beside them the images (`ShownKind::Image') and the
/// decorated stretches, trees' and ruled spaces' (`ShownKind::Tree'), each at byte 0.
pub(crate) type Elements = (Vec<Shown>, Vec<InlineImage>, Vec<Stretch>);

/// The face a display element shows in: the buffer's at a position (GNU
/// face_at_buffer_position), or a string's own at STRPOS over that
/// (face_at_string_position, the buffer text's face as its base), over the
/// text's alone for an OVERLAY's string (face_for_overlay_string).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FaceKey { Buffer(i64),
    /// A string's character, or with GLYPH (else nil) a display vector
    /// glyph of it, in that glyph's face over the string's (merge_faces).
    String { string: Value, strpos: usize, charpos: i64, overlay: bool, glyph: Value },
    /// A display-table glyph's face over the buffer's (merge_faces).
    Glyph { face: Value, charpos: i64 } }

/// One element as a host shows it: its character, the face it shows in,
/// the buffer position it is at, what it is there and whether it REPLACES
/// the buffer's text there (the text itself, or what its `display' shows;
/// not an overlay string's), so point can show on it, and whether it is
/// word-wrap WHITESPACE (IT_DISPLAYING_WHITESPACE).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Shown { pub c: char, pub face: FaceKey, pub charpos: i64, pub kind: ShownKind, pub replaces: bool, pub whitespace: bool }

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ShownKind {
    /// The buffer's own character at CHARPOS.
    Buffer,
    /// A string's character or an ellipsis glyph at CHARPOS; CURSOR when
    /// its `cursor' property asks for point there.
    Other { cursor: bool },
    /// A `(space ...)' a placeholder space stands for.
    Stretch(StretchWidth),
    /// A `:relative-width' FACTOR space, as wide as the host draws C.
    Relative { factor: f64, c: char },
    /// An image a placeholder space stands for: the elements' image AT.
    Image(u32),
    /// A `(tree ...)' or a ruled `(space ...)' a placeholder space stands
    /// for: the elements' decorated stretch AT.
    Tree(u32),
    /// LEN of the buffer's characters from CHARPOS, at BYTE, each shown as
    /// itself in the buffer's face (`Source::plain_run'): printable ASCII,
    /// TABs and newlines.
    Run { byte: usize, len: usize },
}

/// How the host shows ELEM: None where it shows nothing of it (outside
/// the text area), else the character it paints, or `Err' where it does
/// not show what GNU does.
fn host_char(source: &mut Source<'_, '_>, e: &Elem) -> R<Option<Option<char>>> {
    if !e.text_area { return Ok(None); }
    let _ = source;
    Ok(Some(match (e.shape, e.method) {
        // A character, an escape's or a display table's glyph as it is.
        (Shape::Glyph { c, .. }, Method::Buffer | Method::String | Method::Vector { .. }) => char::from_u32(c),
        (Shape::Tab, Method::Buffer | Method::String | Method::Vector { .. }) => Some('\t'),
        // A glyphless character's box: a stretch of its width.
        (Shape::Stretch { .. } | Shape::Align { .. } | Shape::Glyphless { .. } | Shape::Image { .. } | Shape::Tree { .. }, _) => Some(' '),
        // Measured as the glyph it is relative to.
        (Shape::RelativeStretch { c, .. }, _) => char::from_u32(c),
        _ => None,
    }))
}

fn face_key(e: &Elem) -> FaceKey {
    if let Some(face) = e.ellipsis.filter(|&f| f != Value::NIL) { return FaceKey::Glyph { face, charpos: e.charpos }; }
    // A glyph's own face over the text's or the string's.
    if let Some(face) = e.face.filter(|_| e.object == Value::NIL) { return FaceKey::Glyph { face, charpos: e.charpos }; }
    match e.strpos {
        Some(strpos) if e.object != Value::NIL => FaceKey::String { string: e.object, strpos, charpos: e.charpos, overlay: !e.from_display,
            glyph: e.face.unwrap_or(Value::NIL) },
        _ => FaceKey::Buffer(e.charpos),
    }
}

/// SHAPE's stretch as the host lays it out, with the rule it draws.
fn stretch_width(shape: Shape) -> Option<(StretchWidth, Option<romacs_layout_input::RuleStyle>)> {
    match shape {
        Shape::Stretch { width, zero_ok, rule } => Some((StretchWidth::Width { width, zero_ok }, rule)),
        Shape::Align { target, rule } => Some((StretchWidth::AlignTo(target), rule)),
        _ => None,
    }
}

/// STRETCH put in the decorated stretches' side table, TREES: the kind
/// that names it there.
fn side(trees: &mut Vec<Stretch>, stretch: Stretch) -> ShownKind {
    trees.push(stretch);
    ShownKind::Tree(trees.len() as u32 - 1)
}

/// produce_glyphless_glyph: the pixels E, a glyphless character, takes
/// on a window-system frame: THIN_SPACE_WIDTH, its columns of the face's
/// base width for an empty box, or the wider of its code's (or acronym's)
/// two halves in `glyphless-char', with the box's bars and spaces, and no
/// less than the base width. Without a host, its columns.
fn glyphless_pixels(source: &mut Source<'_, '_>, e: &Elem) -> R<i64> {
    let Shape::Glyphless { width, c, how } = e.shape else { return Ok(0) };
    if !source.leaf().vm.has_layout_host() {
        let column = source.leaf().vm.window_state.column as i64;
        return Ok(width * column);
    }
    let window = source.window();
    let measure = |source: &mut Source<'_, '_>, text: &str, face: FaceKey| -> R<i64> {
        if text.is_empty() { return Ok(0); }
        let shown: Vec<(char, FaceKey)> = text.chars().map(|ch| (ch, face)).collect();
        let measured = source.leaf().vm.host_measure_elements(window, &shown).map_err(Fault::Error)?;
        Ok(measured.glyphs.iter().map(|&(w, _)| i64::from(w)).sum())
    };
    let base = measure(source, "x", face_key(e))?;
    let text = match how {
        Glyphless::ThinSpace => return Ok(1),
        Glyphless::EmptyBox => return Ok(base * source.width(c).clamp(1, 4)),
        Glyphless::HexCode => if c < 0x10000 { format!("{c:04X}") } else { format!("{c:06X}") },
        Glyphless::Acronym(string) => source.leaf().vm.str_view(string).map(|v| v.chars().map_while(char::from_u32).take_while(char::is_ascii).take(6).collect()).unwrap_or_default(),
    };
    let glyph = source.leaf().intern("glyphless-char");
    let face = FaceKey::Glyph { face: glyph, charpos: e.charpos };
    let upper = text.chars().count().div_ceil(2);
    let (top, bottom): (String, String) = (text.chars().take(upper).collect(), text.chars().skip(upper).collect());
    let boxed = measure(source, &top, face)?.max(measure(source, &bottom, face)?) + 4;
    Ok(boxed.max(base))
}

impl<'a> Leaf<'a> {
    /// The elements VIEW's window shows from FROM, a line start, through
    /// the last before TO (and the strings at TO, when it is ZV), as a
    /// snapshot publishes them for the host to paint.
    pub(super) fn shown_elements(&mut self, view: View, from: i64, to: i64) -> R<Elements> {
        let zv = view.zv;
        let cursor = self.intern("cursor");
        let mut source = Source::new(self, view, from)?;
        let (mut out, mut images, mut trees) = (vec![], vec![], vec![]);
        let mut index = 0;
        loop {
            if runs_allowed() && let Some((charpos, byte, len)) = source.plain_run(index, to)? {
                #[cfg(test)]
                RUN_CHARS.set(RUN_CHARS.get() + len);
                out.push(Shown { c: ' ', face: FaceKey::Buffer(charpos), charpos, kind: ShownKind::Run { byte, len }, replaces: true, whitespace: false });
                continue;
            }
            let Some(e) = source.slot(index)?.elem else { break };
            index += 1;
            if e.charpos > to || e.charpos == to && (to < zv || e.method == Method::Buffer) { break; }
            let Some(Some(c)) = host_char(&mut source, &e)? else { continue };
            // A space replaces when the buffer's display made it, not a string's.
            let (kind, replaces) = match stretch_width(e.shape) {
                Some((width, None)) => (ShownKind::Stretch(width), e.object == Value::NIL),
                // A ruled stretch travels as a tree's does, the rule on it.
                Some((width, rule)) => (side(&mut trees, Stretch { byte: 0, width, tree: None, rule }), e.object == Value::NIL),
                None if let Shape::Image { at, .. } = e.shape => {
                    images.push(source.image(at).0);
                    (ShownKind::Image(images.len() as u32 - 1), e.object == Value::NIL)
                }
                None if let Shape::Tree { width, at } = e.shape => {
                    let tree = Stretch { byte: 0, width: StretchWidth::Width { width, zero_ok: false }, tree: Some(source.tree(at)), rule: None };
                    (side(&mut trees, tree), e.object == Value::NIL)
                }
                None if let Shape::Glyphless { .. } = e.shape => {
                    let width = glyphless_pixels(&mut source, &e)?;
                    (ShownKind::Stretch(StretchWidth::Width { width, zero_ok: false }), e.object == Value::NIL)
                }
                None if let Shape::RelativeStretch { factor, .. } = e.shape => (ShownKind::Relative { factor, c }, e.object == Value::NIL),
                None if e.object == Value::NIL && e.ellipsis.is_none() && e.method == Method::Buffer => (ShownKind::Buffer, true),
                // An escape's or display table's glyphs stand for the
                // buffer's character: point shows on the first.
                None if e.object == Value::NIL && e.ellipsis.is_none() => (ShownKind::Other { cursor: false }, true),
                None => {
                    let asks = match e.strpos { Some(k) if e.object != Value::NIL && !e.from_display =>
                        source.leaf().vm.property_textget(e.object, k as i64, cursor)? != Value::NIL, _ => false };
                    (ShownKind::Other { cursor: asks }, e.from_display)
                }
            };
            out.push(Shown { c, face: face_key(&e), charpos: e.charpos, kind, replaces, whitespace: e.whitespace });
        }
        Ok((out, images, trees))
    }
}

#[cfg(test)]
thread_local! {
    /// Deliver no runs (`ShownKind::Run'): every character an element,
    /// for comparing the two.
    pub(crate) static NO_RUNS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The characters this thread's conversions took in runs.
    pub(crate) static RUN_CHARS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
/// Whether runs of plain characters may be delivered at once.
fn runs_allowed() -> bool {
    #[cfg(test)]
    return !NO_RUNS.get();
    #[cfg(not(test))]
    true
}
