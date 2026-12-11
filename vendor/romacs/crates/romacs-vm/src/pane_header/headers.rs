//! The root frame's pane headers: one marked band atop each pane, rendered
//! from its own window's state and kept per window (`HeaderRecord`) under
//! the key of what it shows (`HeaderKey`), so a change in one pane's buffer
//! never expands another's header again; their palettes merged into the
//! frame's one (`PaneHeaders::faces`).
use super::render::{BarState, HeaderBand};
use super::spec::{BarItem, Builtin, HeaderLook};
use crate::{Known, Result, Value, Vm, frame::PaneHeaderStyle, window::HeaderPlacement};
use romacs_layout_input::{Face, FaceHandle, FaceRun, HeaderShape, PaneHeaderSnapshot, PaneHeaders, PlacedWindowSnapshot, TextSlice};

/// Where point and the region are (`Vm::header_motion`): point, the
/// start, the buffer's text, the active mark's position and the height.
pub(super) type Motion = (i64, i64, u64, Option<i64>, u32);

/// A value's content as `Vm::content_key` gives it.
type Content = (u64, u64);

/// What a pane header's expansion depends on (`Vm::header_key`): its look,
/// segments, icons and faces, its columns, what asked its buffer's mode
/// lines to update, and its buffer as the built-in segments read it. Not
/// point nor the buffer's text, unless its segments show where point is.
/// Every part is content or a stable identity, none a moving object's
/// handle: a collection alone expands no header again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HeaderKey {
    look: HeaderLook,
    spec: super::spec::SpecKey,
    icons: u64,
    faces: (u64, u64),
    columns: usize,
    stamp: u64,
    buffer: (u64, u64, [bool; 3]),
    mode: (Content, Content, (u64, u64, Content)),
    vars: Vec<Content>,
    frame_wide: (usize, bool, bool),
    motion: Option<Motion>,
    /// Where its window's header line goes; where on its right, its
    /// format's content and, for a format that reads more than itself,
    /// where point is and the buffer's text (`Vm::header_line_motion`).
    header_line: (HeaderPlacement, Content, Option<Motion>),
}

/// A window's pane header as last expanded: its renderer's state, the key
/// it was expanded under, its band in its own faces, its hairline's face
/// and its width and height (`Vm::pane_header_for`).
#[derive(Default)]
pub(crate) struct HeaderRecord {
    pub(super) state: BarState,
    key: Option<HeaderKey>,
    pub(super) band: Option<(HeaderBand, Option<FaceHandle>)>,
    pub(super) width: u32,
    pub(super) height: u32,
}

/// Where a pane header goes: its window's id, look and box, and the
/// columns its text fits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HeaderPlace {
    pub(super) id: u64,
    pub(super) look: HeaderLook,
    pub(super) rect: (u32, u32, u32, u32),
    pub(super) columns: usize,
}

impl Vm {
    /// The pane headers of top-level frame FRAME over its WINDOWS, as
    /// placed: none while it shows none. Each window's is expanded again
    /// only when its key moved.
    pub(crate) fn pane_headers_snapshot(&mut self, frame: u64, windows: &[PlacedWindowSnapshot]) -> Result<Option<PaneHeaders>> {
        let top = self.frame_of_id(frame)?;
        let style = self.frame(top)?.pane_header.style;
        if style == PaneHeaderStyle::None || !self.window_system_open() {
            self.pane_headers.0.clear();
            return Ok(None);
        }
        let plan = self.pane_header_plan(top, windows, style)?;
        self.pane_headers.0.retain(|id, _| plan.iter().any(|place| place.id == *id));
        let accent = if style == PaneHeaderStyle::Strip { self.display_face("romacs-pane-focus").ok().map(|f| f.foreground) } else { None };
        let mut out = PaneHeaders { faces: vec![], headers: Vec::with_capacity(plan.len()) };
        for place in plan {
            let (band, rule) = self.pane_header_for(place)?;
            out.headers.push(merge_header(&mut out.faces, &band, rule, place, accent.or(band.faces.first().map(|f| f.foreground))));
        }
        Ok(Some(out))
    }

    /// Where top-level frame TOP's pane headers go over its WINDOWS in
    /// STYLE: atop each window that wants one (`window_tab_line_height`),
    /// across its pane's box; a pill in the body's corner of each
    /// `float` pane but the active one (`float_place`). The frame-wide
    /// state is the active pane's header's, else the most recently used
    /// pane's that has one, never a floating pill's.
    pub(crate) fn pane_header_plan(&mut self, top: Value, windows: &[PlacedWindowSnapshot], style: PaneHeaderStyle) -> Result<Vec<HeaderPlace>> {
        let (active, focused) = self.active_pane_window(top)?;
        let (active, focused) = (self.window(active)?.id, focused && self.panes_focused(top)?.is_some());
        let mut places = Vec::with_capacity(windows.len());
        for placed in windows {
            let Some(v) = self.live_window(placed.snapshot.id) else { continue };
            let tab = self.window_tab_line_height(v)?;
            if tab == 0 {
                if placed.snapshot.id != active && let Some(place) = self.float_place(v, placed)? { places.push((place, 0)); }
                continue;
            }
            let (left, right) = placed.snapshot.chrome.insets();
            let width = left + placed.snapshot.width + right;
            let look = HeaderLook { active: placed.snapshot.id == active, focused, host: false, shape: style.shape() };
            let columns = romacs_layout_input::band_columns(width, self.window_state.column);
            let place = HeaderPlace { id: placed.snapshot.id, look, rect: (placed.x - left, placed.y - tab, width, tab), columns };
            places.push((place, self.window(v)?.use_time));
        }
        let hosts = || places.iter().filter(|(p, _)| !p.look.floating());
        let host = hosts().find(|(p, _)| p.look.active).or_else(|| hosts().max_by_key(|(_, used)| *used)).map(|(p, _)| p.id);
        Ok(places.into_iter().map(|(mut p, _)| { p.look.host = Some(p.id) == host; p.look.focused &= p.look.active; p }).collect())
    }

    /// PLACE's header: its window's record's band, expanded again only
    /// when what it shows moved (`header_key`).
    fn pane_header_for(&mut self, place: HeaderPlace) -> Result<(HeaderBand, Option<FaceHandle>)> {
        let mut record = self.pane_headers.0.remove(&place.id).unwrap_or_default();
        let outcome = self.refresh_header(place, &mut record);
        self.pane_headers.0.insert(place.id, record);
        outcome
    }

    fn refresh_header(&mut self, place: HeaderPlace, record: &mut HeaderRecord) -> Result<(HeaderBand, Option<FaceHandle>)> {
        let window = self.live_window(place.id).ok_or("pane header of a deleted window")?;
        record.state.look = Some(place.look);
        let key = self.header_key(window, &mut record.state, place.columns)?;
        // A resize within the same columns paints the right side elsewhere:
        // a click places by the width painted now.
        (record.width, record.height) = (place.rect.2, place.rect.3);
        if record.key.as_ref() == Some(&key) && let Some(band) = &record.band { return Ok(band.clone()); }
        let band = self.render_header_band(&mut record.state, window, place.columns)?;
        self.display_state.stats.headers_built += 1;
        (record.key, record.band) = (Some(key), Some(band.clone()));
        Ok(band)
    }

    /// Whether the pane headers of top-level frame TOP over its WINDOWS
    /// still show what SHOWN painted: the same places, and each window's
    /// key the one its header was expanded under. Runs no Lisp.
    pub(crate) fn pane_headers_current(&mut self, top: Value, windows: &[PlacedWindowSnapshot], shown: Option<&PaneHeaders>) -> Result<bool> {
        let style = self.frame(top)?.pane_header.style;
        if style == PaneHeaderStyle::None || !self.window_system_open() { return Ok(shown.is_none()); }
        let plan = self.pane_header_plan(top, windows, style)?;
        let Some(shown) = shown else { return Ok(plan.is_empty()) };
        if plan.len() != shown.headers.len() { return Ok(false); }
        for (place, header) in plan.into_iter().zip(&shown.headers) {
            if (place.id, place.rect) != (header.window, (header.x, header.y, header.width, header.height)) { return Ok(false); }
            let (Some(window), Some(mut record)) = (self.live_window(place.id), self.pane_headers.0.remove(&place.id)) else { return Ok(false) };
            record.state.look = Some(place.look);
            let key = self.header_key(window, &mut record.state, place.columns);
            let same = key.as_ref().is_ok_and(|key| record.key.as_ref() == Some(key));
            self.pane_headers.0.insert(place.id, record);
            if !same { key?; return Ok(false); }
        }
        Ok(true)
    }

    /// What WINDOW's header shows under STATE's look at COLUMNS depends on
    /// (`HeaderKey`), its spec brought up to date first.
    fn header_key(&mut self, window: Value, state: &mut BarState, columns: usize) -> Result<HeaderKey> {
        self.sync_bar_spec(state)?;
        self.sync_bar_icons(state)?;
        let look = state.look.unwrap_or_default();
        let buf = self.window(window)?.buffer;
        let table = self.window_faces(window)?;
        let vars = state.spec.iter().filter_map(|item| match item { BarItem::Var { slot, .. } => Some(*slot), _ => None })
            .map(|slot| self.bar_var(slot, buf).map(|v| self.content_key(v))).collect::<Result<Vec<_>>>()?;
        let frame_wide = if look.host { self.frame_wide_facts(buf)? } else { (0, false, false) };
        let motion = self.header_motion(window, &state.spec)?;
        let header_line = self.header_line_facts(window)?;
        Ok(HeaderKey {
            look, spec: state.spec_epoch, icons: state.icon_epoch, faces: (self.display_state.face_revision, table.id()), columns,
            stamp: self.mode_line_stamp(buf), buffer: self.header_buffer_facts(buf)?,
            mode: (self.bar_known(Known::ModeName, buf).map(|v| self.content_key(v))?, self.bar_known(Known::VcMode, buf).map(|v| self.content_key(v))?, self.buffer_process_key(buf)),
            vars, frame_wide, motion, header_line,
        })
    }

    /// WINDOW's header line as its pane header shows it: its placement;
    /// where on the header's right (`EmbedHeaderLine`), its format's
    /// content and what it reads (`header_line_motion`).
    fn header_line_facts(&mut self, window: Value) -> Result<(HeaderPlacement, Content, Option<Motion>)> {
        let placement = self.window_header_placement(window)?;
        if placement != HeaderPlacement::EmbedHeaderLine { return Ok((placement, (0, 0), None)); }
        let format = self.raw_header_line_format(window)?;
        Ok((placement, self.content_key(format), self.header_line_motion(window, format)?))
    }

    /// Where WINDOW's point, region and text are, for a header line FORMAT
    /// that reads more than itself (an `:eval', a `%' construct, a
    /// variable), as a band expanded at each redisplay would follow them;
    /// none for a string of its own text alone (`literal_format`).
    pub(super) fn header_line_motion(&mut self, window: Value, format: Value) -> Result<Option<Motion>> {
        if self.str_view(format).is_some_and(|s| super::embed::literal_format(s.bytes())) { return Ok(None); }
        self.window_motion(window).map(Some)
    }

    /// BUF's identity as a header shows it: the buffer's stable id, its
    /// name's hash, and whether it is modified, read-only and narrowed.
    fn header_buffer_facts(&mut self, buf: Value) -> Result<(u64, u64, [bool; 3])> {
        let read_only = self.bar_known_on(Known::BufferReadOnly, buf)?;
        let text = self.text(buf)?;
        let (state, accessible, len) = (text.state(), text.accessible(), text.len_bytes());
        let narrowed = accessible.start.0 > 0 || accessible.end.0 < len;
        let (name, flags) = (super::name_hash(state.name.as_deref()), [state.modified(), read_only, narrowed]);
        Ok((self.assign_busy_buffer_id(buf).unwrap_or(0), name, flags))
    }

    /// The frame-wide state the host's header shows: the recursive edit's
    /// depth, a macro recording and overwrite mode.
    fn frame_wide_facts(&mut self, buf: Value) -> Result<(usize, bool, bool)> {
        Ok((self.effective_recursive_depth(), self.bar_known_on(Known::DefiningKbdMacro, buf)?, self.bar_known_on(Known::OverwriteMode, buf)?))
    }

    /// Where point and the region are, for a SPEC showing either: point,
    /// the start, the buffer's text, the active mark's position (moving it
    /// alone moves the selection's count) and the height.
    fn header_motion(&mut self, window: Value, spec: &[BarItem]) -> Result<Option<Motion>> {
        if !spec.iter().any(|i| matches!(i, BarItem::Builtin(Builtin::Position | Builtin::Selection, _))) { return Ok(None); }
        self.window_motion(window).map(Some)
    }

    /// Where WINDOW's point and region are (`Motion`).
    fn window_motion(&mut self, window: Value) -> Result<Motion> {
        let w = self.window(window)?;
        let (start, buf, height) = (w.start, w.buffer, w.height);
        let start = self.marker_position_value(start)?.integer_value().unwrap_or(1);
        let point = self.window_point_value(window)?.integer_value().unwrap_or(1);
        let modiff = self.text(buf)?.state().modiff;
        let mark = if self.bar_known_on(Known::MarkActive, buf)? {
            let marker = self.buffer_mark_value(buf);
            Some(marker.and_then(|m| self.marker_position_value(m).ok()?.integer_value()).unwrap_or(0))
        } else { None };
        Ok((point, start, modiff, mark, height))
    }

    /// Lay the frame out again once its ordinary headers' row, measured
    /// for their faces in HEADERS (`ordinary_faces`), and their shape's
    /// room (`HeaderShape::room`) take another height than the last:
    /// whether it did. A floating pill's face takes no part: its row is
    /// its own (`float_header_height`), over its pane's body.
    pub(crate) fn refit_pane_headers(&mut self, top: Value, headers: Option<&PaneHeaders>) -> Result<bool> {
        let Some(faces) = headers.map(ordinary_faces).filter(|faces| !faces.is_empty()) else { return Ok(false) };
        if !self.display_state.hosted || !self.has_layout_host() { return Ok(false); }
        let revision = self.display_state.face_revision;
        let measured = match &self.display_state.header_fit {
            Some((r, fit, height)) if *r == revision && *fit == faces => *height,
            _ => {
                let height = self.face_row_height(faces.clone(), (0..faces.len()).collect())?;
                self.display_state.header_fit = Some((revision, faces, height));
                height
            }
        };
        let height = measured + self.frame(top)?.pane_header.style.shape().room();
        if measured == 0 || height == self.top_geometry(top)?.header_height { return Ok(false); }
        self.top_geometry_mut(top)?.header_height = height;
        Ok(true)
    }
}

/// The faces HEADERS' ordinary (not floating) headers draw their text in,
/// each once: their band's own and their runs'.
fn ordinary_faces(headers: &PaneHeaders) -> Vec<Face> {
    let mut faces: Vec<Face> = vec![];
    let used = headers.headers.iter().filter(|h| h.shape != HeaderShape::Float)
        .flat_map(|h| std::iter::once(h.face).chain(h.text.face_runs.iter().map(|r| r.face)));
    for face in used.filter_map(|h| headers.faces.get(h.0 as usize)) {
        if !faces.contains(face) { faces.push(face.clone()); }
    }
    faces
}

/// BAND, a header's text in its own faces, placed at PLACE in the frame's
/// palette FACES (each face once): its runs and face moved there; a
/// floating one with no rule.
fn merge_header(faces: &mut Vec<Face>, band: &HeaderBand, rule: Option<FaceHandle>, place: HeaderPlace, focus: Option<[u8; 3]>) -> PaneHeaderSnapshot {
    let map: Vec<u32> = band.faces.iter().map(|face| {
        let at = faces.iter().position(|f| f == face).unwrap_or_else(|| { faces.push(face.clone()); faces.len() - 1 });
        u32::try_from(at).unwrap_or(u32::MAX)
    }).collect();
    let moved = |h: FaceHandle| FaceHandle(map.get(h.0 as usize).copied().unwrap_or(0));
    let face_runs = band.text.face_runs.iter().map(|r| FaceRun { bytes: r.bytes.clone(), face: moved(r.face) }).collect();
    let (x, y, width, height) = place.rect;
    let accent = (place.look.shape == HeaderShape::Strip && place.look.focused).then_some(focus).flatten();
    PaneHeaderSnapshot {
        window: place.id, x, y, width, height,
        text: TextSlice { face_runs, ..band.text.clone() },
        face: moved(band.face), marks: band.marks.clone(), shape: place.look.shape, rule: rule.filter(|_| !place.look.floating()).map(moved), accent,
    }
}
