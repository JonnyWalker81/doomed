//! Marked bands: the pane headers, each one row of text made of named
//! segments (`BandMarks`), placed in zones by their painter and by the
//! VM alike.
use crate::{Face, FaceHandle, TextSlice};
use std::ops::Range;

/// The root frame's pane headers (GNU's per-window tab-line slot, above
/// the header line): one marked band per window that shows one, their faces
/// indexing the one palette FACES all of them share, realised once.
#[derive(Clone, Debug, PartialEq, romacs_snapshot::Snapshot)]
pub struct PaneHeaders {
    pub faces: Vec<Face>,
    pub headers: Vec<PaneHeaderSnapshot>,
}

/// One window's pane header: one row of TEXT, HEIGHT pixels tall at X, Y
/// and WIDTH wide in the frame (its pane's box, above the window's body),
/// on FACE's background, drawn as SHAPE says. RULE is the face of its
/// hairline: across the right-align marker's room (`Pill'), along its
/// bottom edge (`Strip'). ACCENT is the colour of the bar at its left edge
/// (`strip', the focused pane's). A `Float` header is inset in its pane's
/// top left corner, over the body, rather than above it.
#[derive(Clone, Debug, PartialEq, romacs_snapshot::Snapshot)]
pub struct PaneHeaderSnapshot {
    pub window: u64,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub text: TextSlice,
    pub face: FaceHandle,
    pub marks: BandMarks,
    pub shape: HeaderShape,
    pub rule: Option<FaceHandle>,
    pub accent: Option<[u8; 3]>,
}

/// How a pane header is drawn: its tab a rounded pill, a hairline across
/// the room before its right side (`Pill'), a flat band ruled off the
/// body below it (`Strip'), or an unfocused pane's lone corner pill over
/// its body, no ground, rule nor room of its own (`Float`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub enum HeaderShape { #[default] Pill, Strip, Float }

impl HeaderShape {
    /// Its room above and below its row of text, in pixels: its height is
    /// its row's and this.
    #[must_use]
    pub const fn room(self) -> u32 { match self { Self::Pill => 12, Self::Strip => 10, Self::Float => 8 } }

    /// Its room at either end (`BAND_PAD`): none for a floating pill,
    /// whose box is already inset in its pane and whose tab pads itself.
    #[must_use]
    pub const fn pad(self) -> f32 { match self { Self::Float => 0.0, Self::Pill | Self::Strip => BAND_PAD } }

    /// How far the box its row of text is centred in stays from its top and
    /// bottom: a pill's, which clears the pane's edge above by 4 px and the
    /// body below by 6 and holds the whole row, descenders too, with a
    /// pixel to spare; the band itself for a strip and a floating pill.
    #[must_use]
    pub const fn insets(self) -> (f32, f32) { match self { Self::Pill => (4.0, 6.0), Self::Strip | Self::Float => (0.0, 0.0) } }
}

impl PaneHeaderSnapshot {
    /// Where each character goes (`BandMarks::places`), inside the
    /// header's padding: the painter and the VM's clicks place by this.
    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "a header is far under 2^24 px wide")]
    pub fn places(&self, advances: &[f32]) -> Vec<Option<(f32, f32)>> {
        self.marks.places(&self.text, self.width as f32, self.shape.pad(), advances)
    }
}

/// What a marked band's painter reads of its text besides faces
/// (VM2-PANE-HEADER): the segments it is made of, each a pill on its own
/// background or not, and the characters drawn as icons (byte, the icon's
/// character). A segment named `right-align' splits the band: what comes
/// after it is laid out from the right edge.
#[derive(Clone, Debug, Default, PartialEq, romacs_snapshot::Snapshot)]
pub struct BandMarks {
    pub segments: Vec<Segment>,
    pub icons: Vec<(usize, char)>,
}

/// One segment of a band: its bytes, its name, and its pill.
#[derive(Clone, Debug, PartialEq, romacs_snapshot::Snapshot)]
pub struct Segment {
    pub bytes: Range<usize>,
    pub name: String,
    pub pill: Option<Pill>,
}

/// A rounded background behind a segment's text: its colour, corner
/// radius in pixels, the colour of the text on it where the pill gives
/// its own (`romacs-pill-text'), and of its 1 px outline where it has one
/// (a floating header's, read over bright and dark content alike).
#[derive(Clone, Copy, Debug, PartialEq, romacs_snapshot::Snapshot)]
pub struct Pill {
    pub background: [u8; 3],
    pub radius: u32,
    pub foreground: Option<[u8; 3]>,
    pub border: Option<[u8; 3]>,
}

impl BandMarks {
    /// The bytes of the `right-align' marker, where the band splits.
    pub fn right_align(&self) -> Option<Range<usize>> { self.marker("right-align") }

    /// The bytes of the `centre-align' marker, where the band's centred zone
    /// starts.
    pub fn centre(&self) -> Option<Range<usize>> { self.marker("centre-align") }

    fn marker(&self, name: &str) -> Option<Range<usize>> {
        self.segments.iter().find(|s| s.name == name).map(|s| s.bytes.clone())
    }

    /// TEXT's characters by zone, as character index ranges: the left
    /// zone, the `centre-align' marker's, the centred zone, the `right-align'
    /// marker's, the right zone. A missing marker is empty, and so is the
    /// zone it starts.
    pub fn zones(&self, text: &TextSlice) -> [Range<usize>; 5] {
        let starts: Vec<usize> = text.utf8.char_indices().map(|(at, _)| at).collect();
        let n = starts.len();
        let span = |bytes: Option<Range<usize>>| bytes.map(|b| starts.partition_point(|&at| at < b.start)..starts.partition_point(|&at| at < b.end));
        let right = span(self.right_align()).unwrap_or(n..n);
        let centre = span(self.centre()).filter(|c| c.end <= right.start).unwrap_or(right.start..right.start);
        [0..centre.start, centre.clone(), centre.end..right.start, right.clone(), right.end..n]
    }
}

/// The width of a band's accent block at its left edge (a `strip' pane
/// header's on the focused pane), which no character covers.
pub const BAND_ACCENT: f32 = 3.0;

/// A band's room at either end, left of its first character and right of
/// its last (r0 review: 12 px outer padding).
pub const BAND_PAD: f32 = 12.0;

/// The least room between the centred zone and a side zone; a side that
/// would come closer pushes the centre away (modeline.md §14.2).
pub(crate) const BAND_ZONE_GAP: f32 = 24.0;

/// The characters a band WIDTH pixels wide fits in COLUMN-wide cells: its
/// width less its padding.
#[must_use]
#[expect(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a band is far under 2^24 px wide")]
pub fn band_columns(width: u32, column: u32) -> usize {
    ((width as f32 - 2.0 * BAND_PAD).max(0.0) / column.max(1) as f32) as usize
}

impl BandMarks {
    /// Where each character of TEXT, a marked band WIDTH wide with PAD of
    /// room at either end, goes in text order, given ADVANCES, their
    /// advances: its x from the band's left edge and its advance, or None
    /// where the band clips it (modeline.md §14). The right zone, after
    /// the `right-align' marker, is flush with the right end and shows
    /// whole when it fits beside the left zone; where it does not, the
    /// left zone (the buffer's tab) shows first and the right zone a
    /// prefix after it. The centred zone, between the `centre-align' marker
    /// and that one, is centred on the band and held at least
    /// `BAND_ZONE_GAP' from either side, pushed as little as that
    /// needs; with no room for both gaps it follows the left zone, both
    /// clipped where the right zone starts. Each zone shows a prefix of
    /// its characters, and a marker's characters span the room before the
    /// zone it starts.
    pub fn places(&self, text: &TextSlice, width: f32, pad: f32, advances: &[f32]) -> Vec<Option<(f32, f32)>> {
        let inner = (width - 2.0 * pad).max(0.0);
        let [left, centre_marker, centre, right_marker, right] = self.zones(text);
        let sum = |range: &Range<usize>| -> f32 { advances[range.clone()].iter().sum() };
        let (left_w, centre_w, right_w) = (sum(&left), sum(&centre), sum(&right));
        let right_x = if right_marker.is_empty() { inner } else { (inner - right_w).max(left_w.min(inner)) };
        // The centred zone's start: centred on the whole band, then pushed
        // off either side; where both push, after the left zone.
        let centre_x = (!centre_marker.is_empty()).then(|| {
            let lo = if left_w > 0.0 { left_w + BAND_ZONE_GAP } else { 0.0 };
            let hi = if right_w > 0.0 { right_x - BAND_ZONE_GAP } else { inner } - centre_w;
            let ideal = width / 2.0 - pad - centre_w / 2.0;
            if lo <= hi { ideal.clamp(lo, hi) } else { left_w }
        });
        let mut places: Vec<Option<(f32, f32)>> = Vec::with_capacity(advances.len());
        let run = |range: Range<usize>, from: f32, limit: f32, places: &mut Vec<Option<(f32, f32)>>| -> f32 {
            let mut x = from;
            let mut end = from;
            for &advance in &advances[range] {
                let fits = x + advance <= limit + 0.001 && end == x;
                places.push(fits.then_some((x, advance)));
                if fits { end = x + advance; }
                x += advance;
            }
            end
        };
        let room = |range: Range<usize>, from: f32, to: f32, places: &mut Vec<Option<(f32, f32)>>| {
            for _ in range { places.push(Some((from, (to - from).max(0.0)))); }
        };
        let left_end = run(left, 0.0, right_x, &mut places);
        let mut end = left_end;
        if let Some(x) = centre_x {
            // The centre marker's room reaches the centred zone where that
            // shows; where it shows nothing, the right marker's room is all.
            let x = x.max(left_end);
            let marker = places.len()..places.len() + centre_marker.len();
            room(centre_marker, left_end, left_end, &mut places);
            let centre_end = run(centre, x, right_x, &mut places);
            if centre_end > x {
                places[marker].fill(Some((left_end, x - left_end)));
                end = centre_end;
            }
        }
        if !right_marker.is_empty() {
            room(right_marker, end, right_x, &mut places);
            run(right, right_x, inner, &mut places);
        }
        places.into_iter().map(|place| place.map(|(x, w)| (x + pad, w))).collect()
    }

    /// What a marked band of TEXT shows, placed by PLACES (`places'):
    /// each shown character, an icon's character where it is drawn as
    /// one, and for each marker's room as many spaces as COLUMN-wide cells
    /// fill it.
    pub fn shown_text(&self, text: &TextSlice, places: &[Option<(f32, f32)>], column: f32) -> String {
        let [_, centre_marker, _, right_marker, _] = self.zones(text);
        let mut icons = self.icons.iter().peekable();
        let mut shown = String::new();
        for (i, ((byte, ch), place)) in text.utf8.char_indices().zip(places).enumerate() {
            while icons.peek().is_some_and(|(at, _)| *at < byte) { icons.next(); }
            let Some((_, width)) = place else { continue };
            if centre_marker.contains(&i) || right_marker.contains(&i) {
                if i == centre_marker.start || i == right_marker.start {
                    shown.extend(std::iter::repeat_n(' ', (width / column.max(1.0)).floor() as usize));
                }
                continue;
            }
            shown.push(icons.peek().filter(|(at, _)| *at == byte).map_or(ch, |&&(_, icon)| icon));
        }
        shown
    }

    /// Whether the band has anything a marked painter draws.
    pub fn is_empty(&self) -> bool { self.segments.is_empty() && self.icons.is_empty() }
}
