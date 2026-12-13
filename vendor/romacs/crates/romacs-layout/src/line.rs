//! A display line as a snapshot gives it: one piece of a window's
//! published text between the newlines that end rows, with everything the
//! snapshot says about it, offsets counted from its own start and faces
//! named by content. It is the key the line cache compares and the input
//! rows are wrapped from, so two lines that are equal here lay out alike
//! in one context, whichever window, snapshot or face table they came in.
use crate::faces::{Faces, Realized, Shows, Table};
use crate::faces::Fonts;
use romacs_layout_input::cluster::{cluster_end, is_composition_joiner};
use romacs_layout_input::{FaceRun, InlineImage, LineNumbers, Slice, Stretch, TextView, WindowSnapshot};
use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

/// The bytes START to END of a line in the face SLOT of the line names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Run {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) slot: u16,
}

/// One line. Its faces are numbered in order of first appearance, slot 0
/// the default face; a character outside every run shows in slot 0.
#[derive(Debug)]
pub(crate) struct LineText {
    /// Its characters, without the newline that ends it.
    pub(crate) text: Box<str>,
    /// Ordered and disjoint; neighbours in one slot are one run.
    pub(crate) runs: Box<[Run]>,
    pub(crate) faces: Box<[Rc<Realized>]>,
    /// The bytes of raw-byte characters.
    pub(crate) raw: Box<[usize]>,
    pub(crate) stretches: Box<[Stretch]>,
    /// Each with its byte counted from the line's start.
    pub(crate) images: Box<[InlineImage]>,
    pub(crate) flips: Box<[usize]>,
    /// The line numbers' labels inside it, past its first byte: where a
    /// buffer line starts that a hidden newline joined to this one, and
    /// how many glyphs its label has. A row from there on starts after a
    /// gutter that wide.
    pub(crate) labels: Box<[(usize, u16)]>,
    /// The columns of `wrap-prefix' a row continuing it starts after,
    /// from each byte on (the first at 0): `WindowSnapshot::wrap_prefixes'
    /// inside it. Empty where none applies.
    pub(crate) wraps: Box<[(usize, u16)]>,
    /// The face its last row paints past its text in.
    pub(crate) extend: Option<u16>,
    /// The face of the newline that ends it; none for the line the text
    /// ends in, whose last row ends as the text does.
    pub(crate) newline: Option<u16>,
    /// What each slot draws, the newline's escape included.
    pub(crate) shows: Box<[Shows]>,
    /// Whether rows of it can be kept across an edit (`simple`).
    pub(crate) simple: bool,
    /// Whether a face of it has a box.
    pub(crate) boxed: bool,
    /// Whether a slot of it but the default shows no character: its face
    /// may show none in a window either, and then answers no metrics.
    pub(crate) ghostly: bool,
}

/// A character no simple line holds: one that reorders (right to left
/// scripts and the bidi controls) or one that can bind a composed sequence
/// (a joiner, a variation selector, a tag, a skin tone, a regional
/// indicator). With none of the second kind no character of a line
/// composes with another (`cluster::joins`), so each character's glyph is
/// its own and a row reads nothing behind its first byte.
fn complex(ch: char) -> bool {
    is_composition_joiner(ch) || matches!(ch as u32,
        0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF
        | 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069
        | 0x1F3FB..=0x1F3FF | 0x1F1E6..=0x1F1FF)
}

impl LineText {
    /// The slot of the character at BYTE.
    pub(crate) fn slot_at(&self, byte: usize) -> u16 {
        let at = self.runs.partition_point(|run| run.end <= byte);
        self.runs.get(at).filter(|run| run.start <= byte).map_or(0, |run| run.slot)
    }

    pub(crate) fn is_raw(&self, byte: usize) -> bool {
        !self.raw.is_empty() && self.raw.binary_search(&byte).is_ok()
    }


    pub(crate) fn stretch_at(&self, byte: usize) -> Option<Stretch> {
        if self.stretches.is_empty() { return None; }
        self.stretches.binary_search_by_key(&byte, |s| s.byte).ok().map(|i| self.stretches[i])
    }

    pub(crate) fn image_at(&self, byte: usize) -> Option<InlineImage> {
        if self.images.is_empty() { return None; }
        self.images.binary_search_by_key(&byte, |i| i.byte).ok().map(|i| self.images[i])
    }

    pub(crate) fn flipped(&self, byte: usize) -> bool {
        !self.flips.is_empty() && self.flips.binary_search(&byte).is_ok()
    }

    pub(crate) fn len(&self) -> usize { self.text.len() }

    /// The bytes this line holds in the cache, about.
    pub(crate) fn bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.text.len() + self.runs.len() * std::mem::size_of::<Run>()
            + self.faces.len() * (std::mem::size_of::<usize>() + std::mem::size_of::<Shows>())
            + self.shows.iter().map(|shows| shows.wide.len() * 4).sum::<usize>()
            + (self.raw.len() + self.flips.len()) * std::mem::size_of::<usize>()
            + self.stretches.len() * std::mem::size_of::<Stretch>() + self.images.len() * std::mem::size_of::<InlineImage>()
    }
}

/// A line read off a snapshot, not yet owned: what `LineText` holds, in
/// buffers a pass reuses, and INDEXES, the table index each slot has in
/// the snapshot it was read from.
#[derive(Default)]
pub(crate) struct LineView {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) runs: Vec<Run>,
    pub(crate) faces: Vec<Rc<Realized>>,
    pub(crate) indexes: Vec<u32>,
    /// Each table index's slot plus one, 0 for none: `indexes` inverted.
    slot_of: Vec<u16>,
    pub(crate) raw: Vec<usize>,
    pub(crate) stretches: Vec<Stretch>,
    pub(crate) images: Vec<InlineImage>,
    pub(crate) flips: Vec<usize>,
    pub(crate) labels: Vec<(usize, u16)>,
    pub(crate) wraps: Vec<(usize, u16)>,
    pub(crate) extend: Option<u16>,
    pub(crate) newline: Option<u16>,
}

/// Reusable scratch buffers for reading lines off a `TextView`.
#[derive(Default)]
pub(crate) struct ViewScratch {
    pub(crate) runs: Vec<FaceRun>,
    pub(crate) stretches: Vec<Stretch>,
    pub(crate) images: Vec<InlineImage>,
    pub(crate) flips: Vec<usize>,
}

/// Inputs for reading one line range off a `TextView`.
#[derive(Clone, Copy)]
pub(crate) struct ViewSpan<'a> {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) has_newline: bool,
    pub(crate) line_numbers: Option<&'a LineNumbers>,
    pub(crate) wrap_prefixes: &'a [(usize, u16)],
}

impl LineView {
    /// Reset per-line lists while keeping allocated capacities, and seed slot 0.
    fn reset(&mut self, start: usize, end: usize, has_newline: bool, table: &mut Table, faces: &mut Faces, fonts: &mut Fonts<'_>) -> Result<(), String> {
        self.start = start;
        self.end = end;
        self.raw.clear();
        self.flips.clear();
        self.labels.clear();
        self.wraps.clear();
        self.runs.clear();
        self.faces.clear();
        for &index in &self.indexes { self.slot_of[index as usize] = 0; }
        self.indexes.clear();
        self.stretches.clear();
        self.images.clear();
        self.extend = None;
        self.slot(0, table, faces, fonts)?;
        self.newline = has_newline.then_some(0);
        Ok(())
    }

    /// Clip RUN to `self.start..reach` and append or merge it into `self.runs`.
    fn push_run(&mut self, run: &FaceRun, reach: usize, has_newline: bool, table: &mut Table, faces: &mut Faces, fonts: &mut Fonts<'_>) -> Result<(), String> {
        let (from, to) = (run.bytes.start.max(self.start), run.bytes.end.min(reach));
        if from >= to { return Ok(()); }
        let slot = self.slot(run.face.0, table, faces, fonts)?;
        if has_newline && to > self.end { self.newline = Some(slot); }
        let (from, to) = (from - self.start, to.min(self.end) - self.start);
        match self.runs.last_mut() {
            _ if from == to => {}
            Some(last) if last.slot == slot && last.end == from => last.end = to,
            _ if slot == 0 => {}
            _ => self.runs.push(Run { start: from, end: to, slot }),
        }
        Ok(())
    }

    /// Fill this view from `text_view` over `span`. Returns the decoded text.
    pub(crate) fn read_from_view<'a>(
        &mut self,
        text_view: &'a dyn TextView,
        span: ViewSpan<'_>,
        scratch: &mut ViewScratch,
        slices: &mut Vec<Slice<'a>>,
        table: &mut Table,
        kept: &mut crate::window::Kept<'_, '_>,
    ) -> Result<Cow<'a, str>, String> {
        let ViewSpan { start, end, has_newline, line_numbers, wrap_prefixes } = span;
        self.reset(start, end, has_newline, table, kept.faces, kept.fonts)?;
        slices.clear();
        text_view.slices(start..end, slices);
        let text = crate::query::slices_to_text(slices, &mut self.raw);
        let reach = if has_newline { end + 1 } else { end };
        scratch.runs.clear();
        text_view.face_runs(start..reach, &mut scratch.runs);
        for run in &scratch.runs { self.push_run(run, reach, has_newline, table, kept.faces, kept.fonts)?; }
        scratch.stretches.clear();
        text_view.stretches(start..end, &mut scratch.stretches);
        self.stretches.extend(scratch.stretches.iter().map(|s| Stretch { byte: s.byte - start, ..*s }));
        scratch.images.clear();
        text_view.images(start..end, &mut scratch.images);
        self.images.extend(scratch.images.iter().map(|i| InlineImage { byte: i.byte - start, ..*i }));
        scratch.flips.clear();
        text_view.wrap_flips(start..end, &mut scratch.flips);
        self.flips.extend(scratch.flips.iter().map(|&b| b - start));
        if let Some(numbers) = line_numbers {
            let first = numbers.labels.partition_point(|label| label.0 <= start);
            for label in &numbers.labels[first..] {
                if label.0 > end { break; }
                self.labels.push((label.0 - start, u16::try_from(label.1.len()).unwrap_or(u16::MAX)));
            }
        }
        self.read_wraps(wrap_prefixes);
        Ok(text)
    }

    /// The wrap prefixes of PREFIXES (`WindowSnapshot::wrap_prefixes`)
    /// that govern this line's bytes: the one at its start, then those
    /// inside it.
    pub(crate) fn read_wraps(&mut self, prefixes: &[(usize, u16)]) {
        if prefixes.is_empty() { return; }
        let first = prefixes.partition_point(|prefix| prefix.0 <= self.start);
        if let Some(&(_, columns)) = first.checked_sub(1).map(|at| &prefixes[at]) && columns > 0 { self.wraps.push((0, columns)); }
        for &(byte, columns) in prefixes[first..].iter().take_while(|prefix| prefix.0 <= self.end) {
            self.wraps.push((byte - self.start, columns));
        }
    }

    /// The slot table index INDEX has in this line, given one if new.
    fn slot(&mut self, index: u32, table: &mut Table, faces: &mut Faces, fonts: &mut Fonts<'_>) -> Result<u16, String> {
        let at = index as usize;
        if self.slot_of.len() <= at { self.slot_of.resize(at + 1, 0); }
        if let Some(slot) = self.slot_of[at].checked_sub(1) { return Ok(slot); }
        let slot = u16::try_from(self.indexes.len()).ok().filter(|&slot| slot < u16::MAX).ok_or("too many faces in one line")?;
        self.slot_of[at] = slot + 1;
        self.faces.push(table.get(index as usize, faces, fonts)?);
        self.indexes.push(index);
        Ok(slot)
    }

    /// What tells this line from every line that lays out otherwise,
    /// hashed with TEXT, its characters.
    pub(crate) fn hash(&self, text: &str) -> u64 {
        let mut hasher = rustc_hash::FxHasher::default();
        hasher.write(text.as_bytes());
        self.runs.hash(&mut hasher);
        for face in &self.faces { hasher.write_usize(Rc::as_ptr(face) as usize); }
        (self.extend, self.newline, self.raw.len(), self.stretches.len(), self.images.len(), self.flips.len()).hash(&mut hasher);
        for byte in self.raw.iter().chain(&self.flips) { hasher.write_usize(*byte); }
        for stretch in &self.stretches { hasher.write_usize(stretch.byte); }
        self.labels.hash(&mut hasher);
        self.wraps.hash(&mut hasher);
        for image in &self.images { hasher.write_usize(image.byte); }
        hasher.finish()
    }

    /// Whether LINE is this line, its characters TEXT.
    pub(crate) fn is(&self, text: &str, line: &LineText) -> bool {
        *line.text == *text && *line.runs == *self.runs && (line.extend, line.newline) == (self.extend, self.newline)
            && line.faces.len() == self.faces.len() && line.faces.iter().zip(&self.faces).all(|(a, b)| Rc::ptr_eq(a, b))
            && *line.raw == *self.raw && *line.stretches == *self.stretches && *line.images == *self.images && *line.flips == *self.flips && *line.labels == *self.labels && *line.wraps == *self.wraps
    }

    /// This line, owned, its characters TEXT.
    pub(crate) fn own(&self, text: &str) -> LineText {
        let mut line = LineText {
            text: text.into(), runs: self.runs.as_slice().into(), faces: self.faces.as_slice().into(), raw: self.raw.as_slice().into(),
            stretches: self.stretches.as_slice().into(), images: self.images.as_slice().into(), flips: self.flips.as_slice().into(), labels: self.labels.as_slice().into(), wraps: self.wraps.as_slice().into(),
            extend: self.extend, newline: self.newline, shows: Box::default(), simple: true, boxed: self.faces.iter().any(|face| face.boxed().is_some()),
            ghostly: false,
        };
        (line.shows, line.simple) = shows(&line);
        line.ghostly = line.shows.iter().skip(1).any(|shows| !shows.used);
        line
    }
}

/// What each slot of LINE draws, as `face_text` collected it for a whole
/// window: each character as it shows (a TAB, a stretch or an image as a
/// space, a control character as its escape's glyphs, a composed
/// sequence's characters all in its first one's face), and the newline
/// that ends the line as the escape it would show as; and whether the
/// line is simple.
fn shows(line: &LineText) -> (Box<[Shows]>, bool) {
    let mut shows = vec![Shows::default(); line.faces.len()];
    let mut simple = true;
    // Runs in order, with the default face between them.
    let mut at = 0;
    let mut inside = 0usize;
    let mut pieces = line.runs.iter().copied().chain(std::iter::once(Run { start: line.len(), end: line.len(), slot: 0 }));
    let mut piece = pieces.next();
    while at < line.len() {
        let (end, slot) = match piece {
            Some(run) if run.start <= at => { piece = pieces.next(); (run.end, run.slot) }
            Some(run) => (run.start, 0),
            None => (line.len(), 0),
        };
        if end <= at { continue; }
        let (from, to) = (at, end);
        at = end;
        let slice = &line.text.as_bytes()[from..to];
        let target = &mut shows[slot as usize];
        // Plain ASCII of a face whose font has one advance draws nothing
        // that is bound: it only uses the face.
        let ascii = slice.is_ascii();
        if ascii && line.raw.is_empty() && !line.faces[slot as usize].binds_ascii() {
            target.used = true;
        } else if ascii && inside <= from && !has_raw(&line.raw, from..to) {
            ascii_shows(target, slice);
        } else {
            simple &= chars_shows(&line.text, &line.raw, from..to, target, &mut inside);
        }
    }
    if let Some(slot) = line.newline { escape(&mut shows[slot as usize], '\n', false); }
    for shows in &mut shows {
        shows.wide.sort_unstable();
        shows.wide.dedup();
    }
    (shows.into(), simple)
}

/// CH as its escape shows it, added to SHOWS: a TAB as the space it
/// stretches, a control character as `^' and its letter unless RAW, any
/// other as `\' and its octal code.
fn escape(shows: &mut Shows, ch: char, raw: bool) {
    match ch {
        '\t' => shows.add_char(' '),
        '\u{0}'..='\u{1f}' | '\u{7f}' if !raw => { shows.add_char('^'); shows.add_char(char::from((ch as u8) ^ 0x40)); }
        _ => {
            shows.add_char('\\');
            for shift in [6, 3, 0] { shows.add_char(char::from_digit((ch as u32 >> shift) & 7, 8).unwrap_or('0')); }
        }
    }
}

/// Whether one of RAW, sorted bytes, lies in BYTES.
fn has_raw(raw: &[usize], bytes: std::ops::Range<usize>) -> bool {
    raw.get(raw.partition_point(|&byte| byte < bytes.start)).is_some_and(|&byte| byte < bytes.end)
}

/// The ASCII characters of BYTES, none of them raw, added to SHOWS as
/// `chars_shows` adds them: each distinct one once, since what a slot
/// shows is a set, whatever the order and the repeats. A pass over the
/// bytes and one per character found, not one per character.
fn ascii_shows(shows: &mut Shows, bytes: &[u8]) {
    let mut seen = [false; 128];
    for &byte in bytes { seen[usize::from(byte & 0x7f)] = true; }
    for byte in (0u8..128).filter(|&byte| seen[usize::from(byte)]) {
        let ch = char::from(byte);
        if ch.is_ascii_control() { escape(shows, ch, false); } else { shows.add_char(ch); }
    }
}

/// The characters of TEXT at BYTES, added one by one to SHOWS: a raw byte
/// (one of RAW, sorted) or a control character as its escape, a composed
/// sequence's characters whole. INSIDE is the end of the last sequence
/// added, whose characters past BYTES' start are not added again. Whether
/// they are all simple.
fn chars_shows(text: &str, raw: &[usize], bytes: std::ops::Range<usize>, shows: &mut Shows, inside: &mut usize) -> bool {
    let mut simple = true;
    for (offset, ch) in text[bytes.clone()].char_indices() {
        let byte = bytes.start + offset;
        if byte < *inside { continue; }
        let raw = raw.binary_search(&byte).is_ok();
        if ch.is_ascii() {
            if raw || ch.is_ascii_control() { escape(shows, ch, raw); } else { shows.add_char(ch); }
            continue;
        }
        simple &= !complex(ch);
        if !raw && let Some(cluster) = cluster_end(text, byte) {
            shows.add_text(&text[byte..cluster]);
            *inside = cluster;
            simple = false;
        } else if raw || ch.is_control() {
            escape(shows, ch, true);
        } else {
            shows.add_char(ch);
        }
    }
    simple
}

/// A window's published text cut into lines, each read with what the
/// snapshot's sorted lists say inside it: the lists are walked once, in
/// step with the text.
pub(crate) struct Lines<'a> {
    snapshot: &'a WindowSnapshot,
    at: usize,
    run: usize,
    raw: usize,
    stretch: usize,
    image: usize,
    flip: usize,
    label: usize,
    extend: usize,
    done: bool,
}

impl<'a> Lines<'a> {
    /// The first byte of the line `next` reads.
    pub(crate) fn at(&self) -> usize { self.at }

    /// The lines of SNAPSHOT's text from the one starting at FROM, a line start.
    pub(crate) fn from(snapshot: &'a WindowSnapshot, from: usize) -> Self {
        let text = &snapshot.text;
        Lines { snapshot, at: from, done: false,
            run: text.face_runs.partition_point(|run| run.bytes.end <= from),
            raw: text.raw.partition_point(|&byte| (byte as usize) < from),
            stretch: snapshot.stretches.partition_point(|s| s.byte < from),
            image: snapshot.images.partition_point(|i| i.byte < from),
            flip: snapshot.wrap_flips.partition_point(|&byte| (byte as usize) < from),
            label: snapshot.line_numbers.as_ref().map_or(0, |numbers| numbers.labels.partition_point(|label| label.0 <= from)),
            extend: text.extends.partition_point(|e| (e.byte as usize) < from) }
    }

    /// Read the next line into VIEW, its faces realised through TABLE;
    /// false after the line the text ends in.
    pub(crate) fn next(&mut self, view: &mut LineView, table: &mut Table, faces: &mut Faces, fonts: &mut Fonts<'_>) -> Result<bool, String> {
        if self.done { return Ok(false); }
        let snapshot = self.snapshot;
        let text = &snapshot.text;
        let (start, bytes) = (self.at, text.utf8.as_bytes());
        let newline = text.utf8[start..].find('\n').map(|at| start + at);
        let end = newline.unwrap_or(bytes.len());
        // The newline is the line's: its face draws its escape.
        let reach = newline.map_or(end, |at| at + 1);
        view.reset(start, end, newline.is_some(), table, faces, fonts)?;
        if let Some(numbers) = &snapshot.line_numbers {
            while let Some(label) = numbers.labels.get(self.label).filter(|label| label.0 <= end) {
                if label.0 > start { view.labels.push((label.0 - start, u16::try_from(label.1.len()).unwrap_or(u16::MAX))); }
                self.label += 1;
            }
        }
        view.read_wraps(&snapshot.wrap_prefixes);
        while let Some(run) = text.face_runs.get(self.run).filter(|run| run.bytes.start < reach) {
            view.push_run(run, reach, newline.is_some(), table, faces, fonts)?;
            if run.bytes.end > reach { break; }
            self.run += 1;
        }
        let relative = |byte: usize| byte - start;
        while let Some(&byte) = text.raw.get(self.raw).filter(|&&byte| (byte as usize) < end) { view.raw.push(relative(byte as usize)); self.raw += 1; }
        while let Some(stretch) = snapshot.stretches.get(self.stretch).filter(|s| s.byte < end) { view.stretches.push(Stretch { byte: relative(stretch.byte), ..*stretch }); self.stretch += 1; }
        while let Some(image) = snapshot.images.get(self.image).filter(|i| i.byte < end) { view.images.push(InlineImage { byte: image.byte - start, ..*image }); self.image += 1; }
        while let Some(&byte) = snapshot.wrap_flips.get(self.flip).filter(|&&byte| (byte as usize) < end) { view.flips.push(relative(byte as usize)); self.flip += 1; }
        // xdisp.c extend_face_to_end_of_line: the newline's entry; the row
        // ending at point-max takes the last one, when it is there.
        while text.extends.get(self.extend).is_some_and(|e| (e.byte as usize) < end) { self.extend += 1; }
        let extend = match newline {
            Some(at) => text.extends.get(self.extend).filter(|e| e.byte as usize == at),
            None => text.extends.last().filter(|e| e.byte as usize == bytes.len()),
        };
        view.extend = match extend {
            Some(extend) => Some(view.slot(extend.face.0, table, faces, fonts)?),
            None => None,
        };
        // Past the newline, the lists' entries on it belong to no line.
        if let Some(at) = newline {
            while text.raw.get(self.raw).is_some_and(|&byte| byte as usize <= at) { self.raw += 1; }
            while snapshot.stretches.get(self.stretch).is_some_and(|s| s.byte <= at) { self.stretch += 1; }
            while snapshot.images.get(self.image).is_some_and(|i| i.byte <= at) { self.image += 1; }
            while snapshot.wrap_flips.get(self.flip).is_some_and(|&byte| byte as usize <= at) { self.flip += 1; }
            self.at = at + 1;
        } else {
            self.done = true;
        }
        Ok(true)
    }
}

/// Add what SLICE, a band's text in DEFAULT where no run names a face,
/// shows in each face to SHOWN: each character, a composed sequence's
/// all in its first one's face.
pub(crate) fn slice_shows(slice: &romacs_layout_input::TextSlice, default: usize, shown: &mut [Shows]) {
    let mut inside = 0;
    for (byte, ch) in slice.utf8.char_indices() {
        if byte < inside { continue; }
        let at = slice.face_runs.partition_point(|run| run.bytes.end <= byte);
        let face = slice.face_runs.get(at).filter(|run| run.bytes.contains(&byte)).map_or(default, |run| run.face.0 as usize);
        let raw = slice.is_raw(byte);
        if !ch.is_ascii() && !raw && let Some(end) = cluster_end(&slice.utf8, byte) {
            shown[face].add_text(&slice.utf8[byte..end]);
            inside = end;
        } else if raw || ch.is_control() {
            shown[face].add_char('\\');
            for shift in [6, 3, 0] { shown[face].add_char(char::from_digit((ch as u32 >> shift) & 7, 8).unwrap_or('0')); }
        } else {
            shown[face].add_char(ch);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The set pass over ASCII shows what the character walk shows, for
    /// every ASCII character, controls, TAB and DEL among them, repeated
    /// and in any order.
    #[test]
    fn ascii_set_shows_what_the_character_walk_does() {
        let every: String = (0u8..128).map(char::from).collect();
        for text in ["plain words, plain words", "tabs\tand\u{1}controls\u{7f}~{}|\u{1b}[0m", every.as_str()] {
            let (mut walked, mut set) = (Shows::default(), Shows::default());
            assert!(chars_shows(text, &[], 0..text.len(), &mut walked, &mut 0));
            ascii_shows(&mut set, text.as_bytes());
            assert_eq!(walked, set, "{text:?}");
        }
    }

    /// A raw byte inside an ASCII span shows as its escape: the span is
    /// walked, not taken as a set of plain characters.
    #[test]
    fn a_raw_byte_keeps_its_span_on_the_walk() {
        let raw = [3];
        assert!(has_raw(&raw, 0..4) && !has_raw(&raw, 0..3) && !has_raw(&raw, 4..8));
        let (mut walked, mut set) = (Shows::default(), Shows::default());
        chars_shows("abcd", &raw, 0..4, &mut walked, &mut 0);
        ascii_shows(&mut set, b"abcd");
        assert_ne!(walked, set, "the raw `d' shows as an octal escape");
        assert!(walked.ascii & (1 << u32::from(b'\\')) != 0);
    }
}
