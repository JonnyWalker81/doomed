//! Each window's pane header, painted in its tab-line slot: a marked band
//! per window, all of them in faces published once from their shared
//! palette, each row owned by its window (`GlyphRowRole::TabLine`).
use crate::bars::{Marked, band_chars, band_pills, bind_band_chars, paint_band_glyphs, paint_ground, publish_band_faces};
use crate::{Backend, Store, color, faces, validate_runs};
use romacs_display_protocol::frame_glyphs::{GlyphRowRole, RuleStyle};
use romacs_display_protocol::{DisplayWindowId, FaceId, FrameGlyph, FrameGlyphBuffer, Rect};
use romacs_layout_input::{Face, FaceHandle, FaceRun, HeaderShape, PaneHeaderSnapshot, PaneHeaders, TextSlice};

/// How far the hairline across a header's right-align room stays from
/// either end of it.
const HAIRLINE_INSET: f32 = 8.0;

/// The shortest hairline drawn: a shorter one reads as a stray dash.
const HAIRLINE_LEAST: f32 = 56.0;

/// One header laid out: its characters' range in the shared list, their
/// places, and each one's pill face slot.
type Laid = (std::ops::Range<usize>, Vec<Option<(f32, f32)>>, Vec<Option<usize>>);

/// Every header's characters `(byte, shown, face)` in one list, as
/// `band_chars` collects them, with what `publish_band_faces` reads of them.
struct Collected { chars: Vec<(usize, char, usize)>, laid: Vec<Laid>, pill_keys: Vec<(usize, [u8; 3])>, glyphless: bool }

/// Paint HEADERS into FRAME. Every face is painted on its band's
/// background, so the palette is realised once per distinct header
/// background (the active one, the inactive one), and all of it published
/// at once.
pub(crate) fn paint_pane_headers(frame: &mut FrameGlyphBuffer, headers: &PaneHeaders, store: &mut Store) -> Result<(), String> {
    validate(headers)?;
    if headers.headers.is_empty() { return Ok(()); }
    let Store { backend: Backend::Fonts(resolver), faces: cache, .. } = store else { return Err("a layout in character cells has no fonts".into()); };
    let mut fonts = faces::Fonts::Resolver(resolver);
    let (palette, offsets) = grounded(headers);
    let realized: Vec<_> = palette.iter().map(|f| cache.realize(f, headers.faces.first(), &mut fonts)).collect::<Result<_, _>>()?;
    let texts: Vec<TextSlice> = headers.headers.iter().zip(&offsets).map(|(header, &offset)| shifted(&header.text, offset)).collect();
    let mut bands = vec![];
    for ((header, text), &offset) in headers.headers.iter().zip(&texts).zip(&offsets) {
        let bounds = bounds(header);
        let band = Marked { text, faces: &palette, face: offset + header.face.0 as usize, marks: &header.marks, bounds, accent: header.accent,
                            shape: header.shape };
        bands.push((band, DisplayWindowId::new(i64::try_from(header.window).map_err(|e| e.to_string())?)));
    }
    let mut collected = Collected { chars: vec![], laid: vec![], pill_keys: vec![], glyphless: false };
    for (band, window) in &bands { lay_out(frame, band, *window, &realized, &mut collected, (cache, &mut fonts)); }
    let Collected { chars, laid, pill_keys, glyphless } = collected;
    let mut pills = vec![];
    let (base, glyphless) = publish_band_faces(frame, &realized, &chars, &pill_keys, &mut pills, glyphless, (cache, &mut fonts))?;
    let all_pills: Vec<Option<usize>> = laid.iter().flat_map(|(_, _, char_pill)| char_pill.iter().copied()).collect();
    bind_band_chars(frame, base, &pills, &realized, &chars, &all_pills, (cache, &mut fonts));
    for (((band, window), (range, places, char_pill)), (header, offset)) in bands.iter().zip(&laid).zip(headers.headers.iter().zip(offsets)) {
        frame.set_draw_context(*window, GlyphRowRole::TabLine, Some(band.bounds));
        paint_band_glyphs(frame, band, &chars[range.clone()], places, char_pill, &pills, (base, &realized, &glyphless))?;
        if let Some(rule) = header.rule {
            let index = offset + rule.0 as usize;
            match header.shape {
                HeaderShape::Pill => hairline(frame, band, places, FaceId::new(base + u32::try_from(index).map_err(|e| e.to_string())?)),
                HeaderShape::Strip => edge(frame, band, band.faces[index].foreground),
                HeaderShape::Float => {}
            }
        }
    }
    Ok(())
}

/// An error unless each header's faces are in the palette and its text one row.
fn validate(headers: &PaneHeaders) -> Result<(), String> {
    let len = headers.faces.len();
    for header in &headers.headers {
        validate_runs(&header.text, len)?;
        let valid = (header.face.0 as usize) < len && header.rule.is_none_or(|rule| (rule.0 as usize) < len);
        if !valid || header.text.utf8.chars().any(char::is_control) { return Err("invalid pane header".into()); }
    }
    Ok(())
}

/// HEADERS' palette once per distinct header background, each copy all on
/// that background, and where each header's copy starts.
fn grounded(headers: &PaneHeaders) -> (Vec<Face>, Vec<usize>) {
    let mut grounds: Vec<[u8; 3]> = vec![];
    let offsets = headers.headers.iter().map(|header| {
        let ground = headers.faces[header.face.0 as usize].background;
        let at = grounds.iter().position(|&g| g == ground).unwrap_or_else(|| { grounds.push(ground); grounds.len() - 1 });
        at * headers.faces.len()
    }).collect();
    let palette = grounds.iter().flat_map(|&background| headers.faces.iter().map(move |f| Face { background, ..f.clone() })).collect();
    (palette, offsets)
}

/// Paint BAND's ground and pills as WINDOW's tab line and collect its
/// characters into COLLECTED; a floating band's pills alone, over the
/// pane's body.
fn lay_out(frame: &mut FrameGlyphBuffer, band: &Marked, window: DisplayWindowId, realized: &[std::rc::Rc<faces::Realized>],
           collected: &mut Collected, (cache, fonts): (&mut faces::Faces, &mut faces::Fonts<'_>)) {
    let (start, mut advances) = (collected.chars.len(), vec![]);
    collected.glyphless |= band_chars(band, realized, &mut collected.chars, &mut advances, cache, fonts);
    let places = band.marks.places(band.text, band.bounds.width, band.shape.pad(), &advances);
    frame.set_draw_context(window, GlyphRowRole::TabLine, Some(band.bounds));
    if band.shape != HeaderShape::Float { paint_ground(frame, band); }
    let mut char_pill = vec![None; collected.chars.len() - start];
    let own = band_pills(frame, band, &collected.chars[start..], &places, &mut char_pill);
    let keys = &mut collected.pill_keys;
    for slot in char_pill.iter_mut().flatten() {
        let key = own[*slot];
        *slot = keys.iter().position(|k| *k == key).unwrap_or_else(|| { keys.push(key); keys.len() - 1 });
    }
    collected.laid.push((start..collected.chars.len(), places, char_pill));
}

/// HEADER's rectangle in the frame.
#[expect(clippy::cast_precision_loss, reason = "a frame is far under 2^24 px")]
fn bounds(header: &PaneHeaderSnapshot) -> Rect {
    Rect::new(header.x as f32, header.y as f32, header.width as f32, header.height as f32)
}

/// TEXT with its face runs moved OFFSET faces along: into its copy of the palette.
fn shifted(text: &TextSlice, offset: usize) -> TextSlice {
    let offset = u32::try_from(offset).unwrap_or(0);
    let face_runs = text.face_runs.iter().map(|run| FaceRun { bytes: run.bytes.clone(), face: FaceHandle(run.face.0 + offset) }).collect();
    TextSlice { face_runs, ..text.clone() }
}

/// A hairline in FACE's foreground across BAND's right-align room, as
/// PLACES lay it out, short of either end by `HAIRLINE_INSET`, on the
/// midline of its text box, where its pill's is; none under
/// `HAIRLINE_LEAST` long.
fn hairline(frame: &mut FrameGlyphBuffer, band: &Marked, places: &[Option<(f32, f32)>], face: FaceId) {
    let [_, _, _, right_marker, _] = band.marks.zones(band.text);
    let Some((x, width)) = places.get(right_marker.start).copied().flatten().filter(|_| !right_marker.is_empty()) else { return };
    if width - 2.0 * HAIRLINE_INSET < HAIRLINE_LEAST { return; }
    let (text_box, background) = (band.text_box(), band.faces[band.face].background);
    frame.add_stretch(text_box.x + x + HAIRLINE_INSET, text_box.y, width - 2.0 * HAIRLINE_INSET, text_box.height, color(background), face, false);
    if let Some(FrameGlyph::Stretch { rule, .. }) = frame.glyphs.last_mut() { *rule = Some(RuleStyle::Hairline); }
}

/// A 1 px line in COLOUR along BAND's bottom edge, across its width: a
/// strip ruled off the body, and off a column header line, below it.
fn edge(frame: &mut FrameGlyphBuffer, band: &Marked, colour: [u8; 3]) {
    let bounds = band.bounds;
    frame.add_background(bounds.x, bounds.y + bounds.height - 1.0, bounds.width, 1.0, color(colour));
}

/// A 1 px line along BOUNDS' bottom edge, across its width, in SNAPSHOT's
/// header line rule colour when ROLE is its header line: a column header
/// under a pane header ruled off the body.
pub(crate) fn column_header_rule(frame: &mut FrameGlyphBuffer, snapshot: &romacs_layout_input::WindowSnapshot, role: GlyphRowRole, bounds: Rect) {
    let Some(colour) = snapshot.header_line_rule.filter(|_| role == GlyphRowRole::HeaderLine) else { return };
    frame.add_background(bounds.x, bounds.y + bounds.height - 1.0, bounds.width, 1.0, color(colour));
}

#[cfg(test)]
#[path = "pane_headers_tests.rs"]
mod tests;
