//! G1a's single VM-owned frame/window. Only owned data leaves this module.
use crate::{coordinates::ByteOffset, *};
#[cfg(test)]
#[path = "display_tests.rs"]
mod tests;
#[path = "mode_line.rs"]
mod mode_line;
/// Each pane header's last expansion, by its window's id
/// (`Vm::pane_headers_snapshot`).
#[derive(Default)]
pub(crate) struct HeaderParts(std::collections::HashMap<u64, pane_header::HeaderRecord>);
impl HeaderParts {
    pub(crate) fn is_empty(&self) -> bool { self.0.is_empty() }
}
#[path = "pane_header/mod.rs"]
mod pane_header;
#[path = "mini_window.rs"]
mod mini_window;
pub(super) use mini_window::Segment;
#[path = "display_check.rs"]
mod display_check;
#[path = "shown_rows.rs"]
mod shown_rows;
#[path = "display_trigger.rs"]
mod display_trigger;
mod bands;
mod faces;
mod frame;
mod measure;
mod options;
mod publish;
mod redisplay;
mod shown_text;

pub use display_trigger::{DisplayAcceptance, Staleness};
pub(crate) use faces::{FaceOverlay, FaceTable, TableRef, WindowFaces, overlay_layers};
pub(crate) use mini_window::{buffer_of, shown_end};
pub(crate) use shown_text::{Laid, ShownText};

use bands::Bands;
#[cfg(test)]
use bands::shown_band;
use faces::{Graph, decorated, face_of_attrs};
use measure::ElementFaces;
use publish::{DISPLAY_VARIABLES, Shown, ShownKey};
#[cfg(test)]
use publish::TableEdits;
use shown_text::{laid, line_numbers, shown_byte};

use romacs_face::{Attribute, AttrsBuilder, Base, BoundedDatum, Slot as FaceSlot, Value as FaceValue};
use romacs_layout_input::{FaceHandle, FaceRun, TextSlice, WindowSnapshot};

#[cfg(test)]
thread_local! {
    static BUSY_COLOR_RESOLUTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(romacs_snapshot::Snapshot)]
pub(super) struct DisplayState {
    /// What lies beneath the default face: its attributes are all absolute.
    base: Base,
    /// A face's function `:height' as its value over the default height when
    /// it was set (VM2-FACEFN1): realising a face runs no Lisp.
    pub(super) face_heights: std::collections::BTreeMap<String, i64>,
    /// Every face table, by id, with the ref that counts its holders: the
    /// caches below and display code in progress hold the others.
    /// A few at a time (the plain one, eight remapped, each terminal's and
    /// those held), so found by a scan of their refs.
    tables: Vec<(TableRef, FaceTable)>,
    /// Tables a cache let go while something still held them.
    retired: Vec<u64>,
    /// The faces shown so far, until a face changes.
    face_table: Option<TableRef>,
    /// Comment ink and glass background, cached until the theme faces change.
    #[snapshot(fresh)]
    busy_badge_colors: Option<[[u8; 3]; 2]>,
    /// Terminal 16 base ANSI colours (`ansi-color-*'), cached until faces change.
    #[snapshot(fresh)]
    terminal_ansi_colors: Option<[[u8; 3]; 16]>,
    /// Face tables realized through a buffer's `face-remapping-alist', the
    /// latest first: the face revision, the alist's value, the values of
    /// the window parameters its `:filtered' faces test, and the table.
    remapped: Vec<(u64, BoundedDatum, Vec<Option<romacs_face::Datum>>, TableRef)>,
    /// Each terminal's own table, by session: what its programs colour
    /// stays out of every other buffer's.
    terminal_tables: std::collections::HashMap<u64, TableRef>,
    /// The last face table's id.
    table_ids: u64,
    pub(super) font_selection_order: romacs_layout_input::FontSelectionState,
    pub(crate) font_alternatives: romacs_layout_input::FontAlternativeState,
    /// The alternative families' alist as last found naming
    /// FONT_ALTERNATIVES' families (`Vm::font_alternatives_moved'): its
    /// value, and each cons of its spines with the car and cdr it then
    /// held, as bits.
    alternative_cells: Option<(u64, Vec<(u64, u64, u64)>)>,
    pub(super) fontsets: crate::fontsets::Registry,
    /// Last publication **per window**, keyed by the window's stable id. One
    /// shared snapshot made every window compare against whichever window
    /// published last, so alternating between two windows bumped the version
    /// every time and repainted the whole frame for nothing.
    ///
    /// Pruned in `delete_window_value`: ids are monotonic and never reused, so
    /// an unpruned map would grow for the life of the VM once windows start
    /// churning.
    #[snapshot(fresh)]
    previous: std::collections::BTreeMap<u64, WindowSnapshot>,
    /// Per window id, what its last full snapshot read (`ShownKey`), for
    /// GNU's redisplay shortcuts (`Vm::reuse_shown`).
    #[snapshot(fresh)]
    shown: std::collections::BTreeMap<u64, Shown>,
    /// Per window id, the window laid out from its start under a key
    /// (`Vm::window_layout`): by its last paint, or since by redisplay or a
    /// motion, painted or not. A face change misses by the key's face
    /// revision; dropped when the window publishes again, as what its bands
    /// then paint may change the layout under the same key.
    #[snapshot(fresh)]
    laid: std::collections::BTreeMap<u64, (ShownKey, Laid)>,
    /// The window being redisplayed in full, and the rows its text was
    /// converted in so far, by id, under what the conversion read
    /// (`shown_rows`): its next question reads them again. Empty outside.
    converting: Option<u64>,
    #[snapshot(fresh)]
    walks: std::collections::BTreeMap<u64, shown_rows::Walk>,
    /// `shown' when a frame last skipped the hooks (`Vm::defer_parse'), until
    /// the hooks run: they are told what changed since they last ran.
    #[snapshot(fresh)]
    hooked: Option<std::collections::BTreeMap<u64, Shown>>,
    /// The last overlay revision given (`Vm::overlay_changed`): overlays
    /// are display state no buffer modification tick counts, and each
    /// buffer's windows read its own revision.
    pub(super) overlays: u64,
    /// The last overlay revision `Vm::overlays_only_face` read, and its
    /// answer: a revision names one buffer's overlays as they were.
    #[snapshot(fresh)]
    pub(crate) only_face: Option<(u64, bool)>,
    /// Per window id, how its last publication's display text maps to
    /// buffer text, when overlay strings were spliced in.
    #[snapshot(fresh)]
    segments: std::collections::BTreeMap<u64, Vec<mini_window::Segment>>,
    /// Per window id, the buffer byte its last publication's text starts at.
    #[snapshot(fresh)]
    bases: std::collections::BTreeMap<u64, usize>,
    /// Advances when what fonts faces realize may change.
    pub(crate) face_revision: u64,
    /// The row height measured for the pane headers' faces at a face
    /// revision (`Vm::refit_pane_headers`).
    #[snapshot(fresh)]
    pub(super) header_fit: Option<(u64, Vec<romacs_layout_input::Face>, u32)>,
    /// The row height measured for a floating pane header's face
    /// (`romacs-pane-header-float`) at a face revision, apart from the
    /// ordinary headers' (`Vm::float_header_height`).
    #[snapshot(fresh)]
    pub(super) float_fit: Option<(u64, romacs_layout_input::Face, u32)>,
    /// Advanced by `force-mode-line-update' and `set-buffer-modified-p':
    /// GNU's `update_mode_lines'; every pane header is expanded again.
    pub(crate) mode_line_epoch: u64,
    /// The slots of `DISPLAY_VARIABLES` and the `special_changes` they
    /// were resolved under (`Vm::display_variable_slots`).
    variable_slots: Option<(u64, [usize; DISPLAY_VARIABLES.len()])>,
    /// Advances when a frame parameter is stored: what a frame's pane
    /// chrome, a layer's look and a child frame's place read
    /// (`Vm::display_stale').
    pub(crate) frame_revision: u64,
    /// Advances at each explicit invalidation (`DisplayState::invalidate'):
    /// `force-window-update', realized faces freed, a frame made, deleted,
    /// shown, hidden or restacked. Unlike `version', which every buffer's
    /// edit and every publication moves, a quiet timer leaves it.
    pub(crate) invalidations: u64,
    pub version: u64,
    /// Whether a host has applied a layout: batch never does (VM2-POSVIS1).
    pub(super) hosted: bool,
    pub(super) width: u32,
    pub(super) height: u32,
    building_band: bool,
    pub(super) formatting_band: u32,
    /// Unsupported `%`-specifiers already logged once (`mode_line.rs`).
    pub(super) unsupported_mode_specs: Vec<u32>,
    // CELL(Plain)
    diagnostics: std::cell::RefCell<Vec<String>>,
    /// Every evaluator entry a mode-line expansion made (`Vm::mode_line_evals').
    pub(super) mode_line_evals: u64,
    /// The in-place writes to strings' characters and properties: every
    /// `aset', fill and clear of one, and every property change.
    pub(crate) string_writes: u64,
    /// The mutable values the window's conversion read (`Vm::note_read'):
    /// display specifications, glyph vectors and face lists, which nothing
    /// in a window's key moves when Lisp changes one in place.
    pub(crate) read: Vec<Value>,
    /// It read what no copy compares: a form's or a variable's value.
    pub(crate) read_unknown: bool,
    /// The redisplay trigger's lists, kept empty between checks so a
    /// check allocates nothing (`Vm::display_stale`).
    #[snapshot(fresh)]
    trigger: display_trigger::TriggerLists,
    /// It read a string's characters and properties (`Vm::note_string').
    pub(crate) read_strings: bool,
    /// The strings it read, by object index, and whether it read one it
    /// could not name (then any string's write counts).
    #[snapshot(fresh)]
    pub(crate) read_string_indices: Vec<usize>,
    pub(crate) read_strings_unknown: bool,
    /// The latest string writes, oldest first: the count of writes after
    /// each and the string's object index (`usize::MAX` when not known).
    #[snapshot(fresh)]
    string_log: std::collections::VecDeque<(u64, usize)>,
    /// What redisplay did, counted (`romacs--display-stats`).
    pub(super) stats: crate::display_stats::DisplayStats,
    /// The latest overlay changes, oldest first: the revision a buffer's
    /// overlays had before and after each, and the bytes it touched
    /// (`Vm::overlay_buffer_changed`). What lets a window carry the rows
    /// of its last conversion past an overlay change elsewhere
    /// (`Vm::overlays_changed_since`).
    #[snapshot(fresh)]
    pub(crate) overlay_log: std::collections::VecDeque<OverlayChange>,
    /// Per window id, the rows its last publication was converted in,
    /// carried to its next full redisplay (`Vm::carry_walk`).
    #[snapshot(fresh)]
    carried: std::collections::BTreeMap<u64, shown_rows::Carried>,
    /// Per window id, the causes the reuse check has told of it
    /// (`Vm::check_reuse`), a bit each.
    check_told: std::collections::BTreeMap<u64, u16>,
}

/// `Send`, as a `Vm` moving to another thread needs its display state to be.
const _: fn() = || { fn send<T: Send>() {} send::<DisplayState>(); };

impl DisplayState {
    /// A face changed: what faces realize may differ.
    pub(super) fn faces_changed(&mut self) {
        self.busy_badge_colors = None;
        self.terminal_ansi_colors = None;
        let caches: Vec<TableRef> = self.face_table.take().into_iter()
            .chain(self.remapped.drain(..).map(|(.., table)| table))
            .chain(self.terminal_tables.drain().map(|(_, table)| table))
            .collect();
        for table in caches {
            self.release(table);
        }
        self.face_revision += 1;
    }
    /// The table TABLE names: kept while TABLE lives.
    pub(super) fn table(&self, table: &TableRef) -> &FaceTable {
        match self.tables.iter().find(|(own, _)| std::sync::Arc::ptr_eq(&own.id, &table.id)) {
            Some((_, found)) => found,
            None => unreachable!("a face table stays while its ref lives (`release`, `reap`)"),
        }
    }
    /// TABLE, a new one, owned from now on; retired tables no one holds go.
    fn adopt(&mut self, table: FaceTable) -> TableRef {
        self.reap();
        let held = TableRef { id: std::sync::Arc::new(table.id) };
        self.tables.push((held.clone(), table));
        held
    }
    /// A cache lets TABLE go: the table goes too unless something else
    /// holds it, and then once nothing does (`reap`).
    fn release(&mut self, table: TableRef) {
        let id = table.id();
        drop(table);
        self.retired.push(id);
        self.reap();
    }
    /// Drop the retired tables nothing holds any longer.
    fn reap(&mut self) {
        let tables = &mut self.tables;
        self.retired.retain(|id| {
            let held = tables.iter().any(|(own, _)| own.id() == *id && own.held());
            if !held { tables.retain(|(own, _)| own.id() != *id); }
            held
        });
    }
    pub(super) fn set_font_alternative_families(&mut self, names: Vec<Vec<String>>) {
        self.font_alternatives.set_family_alist(names);
        self.face_revision += 1;
        self.previous.clear();
        self.invalidate();
    }
    /// free_all_realized_faces: republish every window with fresh faces.
    pub(super) fn free_realized_faces(&mut self) {
        self.previous.clear();
        self.invalidate();
    }
    pub(super) fn set_font_selection_order(&mut self, order: [romacs_layout_input::FontSelectionAttribute; 4]) {
        if self.font_selection_order.set_order(order) {
            self.face_revision += 1;
            self.previous.clear();
            self.invalidate();
        }
    }
    /// What the frame shows may have changed in a way no window's record
    /// holds: the display version moves, and the redisplay trigger's
    /// count of invalidations (`Vm::display_stale').
    pub(super) fn invalidate(&mut self) {
        self.version = self.version.wrapping_add(1);
        self.invalidations += 1;
    }
    /// Whether no window's layout is recorded: an image holds none, as
    /// what a layout found is this process's (`world_quiescent`).
    pub(crate) fn laid_empty(&self) -> bool {
        self.laid.is_empty() && self.walks.is_empty()
    }
    /// A layout record of no window: what an image must refuse.
    #[cfg(test)]
    pub(crate) fn record_laid_for_test(&mut self) {
        let key = ShownKey { collections: 0, overlays: 0, hosted: false, buffer: Value::NIL, shows: 0, selected_id: 0, selected: Value::NIL,
            modiff: 0, accessible: (0, 0), start: 0, mark: Value::NIL, native_region: false, terminal: None, geometry: (0, 0, 0, 0, 0), min_hscroll: 0,
            suspended: false, chrome: ([0; 2], [0; 2], false, false), root: (0, 0), metrics: (0, 0), faces: 0, table: 0,
            variables: [Value::NIL; DISPLAY_VARIABLES.len()], tables: TableEdits::default(), header: Value::NIL };
        self.laid.insert(0, (key, Laid { end: 0, visible_end: 0, body_height: 0.0 }));
    }
    /// Republish window ID in full next time (force-window-update).
    pub(super) fn repaint_window(&mut self, id: u64) {
        self.previous.remove(&id);
        self.invalidate();
    }
    /// Forget a deleted window's last publication. Ids are monotonic and never
    /// reused, so without this the map grows for the life of the VM.
    pub(super) fn forget_window(&mut self, id: u64) {
        self.previous.remove(&id);
        self.shown.remove(&id);
        self.laid.remove(&id);
        self.walks.remove(&id);
        self.segments.remove(&id);
        self.bases.remove(&id);
        self.check_told.remove(&id);
        for (_, table) in &self.tables { table.showing(id, None); }
    }
    /// How window ID's last publication maps display bytes to buffer bytes.
    pub(super) fn segments(&self, id: u64) -> Option<&[mini_window::Segment]> {
        self.segments.get(&id).map(Vec::as_slice)
    }
    /// The buffer byte window ID's last publication starts at.
    pub(super) fn base(&self, id: u64) -> usize {
        self.bases.get(&id).copied().unwrap_or(0)
    }
    /// The buffer bytes window ID's last publication showed, in order,
    /// contiguous ones joined: what it hid (a fold) lies between them.
    #[expect(clippy::single_range_in_vec_init, reason = "text shown whole is one span")]
    pub(super) fn published_spans(&self, id: u64) -> Vec<std::ops::Range<usize>> {
        let Some(shown) = self.shown.get(&id) else { return Vec::new() };
        let Some(segments) = self.segments(id) else { return vec![self.base(id)..self.base(id) + shown.len] };
        // The walk ends its segments with one past the text published.
        let mut text: Vec<_> = segments.iter().filter(|s| !s.string && s.display < shown.len).map(|s| s.buffer..s.buffer + s.len).collect();
        text.sort_by_key(|r| r.start);
        text.into_iter().fold(Vec::new(), |mut spans: Vec<std::ops::Range<usize>>, r| {
            match spans.last_mut() {
                Some(last) if last.end >= r.start => last.end = last.end.max(r.end),
                _ => spans.push(r),
            }
            spans
        })
    }
    /// The byte window ID's last published text shows buffer byte BYTE at,
    /// or None where that text does not show it.
    pub(super) fn published_byte(&self, id: u64, byte: usize) -> Option<usize> {
        match self.segments(id) {
            None => byte.checked_sub(self.base(id)),
            // Half open, as the echo area maps its text: a byte at a
            // string's position is the text after the string.
            Some(segments) => segments.iter().find(|s| !s.string && s.buffer <= byte && byte < s.buffer + s.len)
                .map(|s| s.display + (byte - s.buffer)),
        }
    }
    /// Window END.id's last publication was painted as END reports, ending
    /// at buffer byte BYTE.
    pub(super) fn painted_rows(&mut self, end: &romacs_layout_input::WindowEnd, byte: usize) {
        let base = self.base(end.id);
        let segments = self.segments.get(&end.id).cloned();
        if let Some(shown) = self.shown.get(&end.id) && !shown.mini {
            self.laid.insert(end.id, (shown.key.clone(), laid(end, byte, base, shown.len, shown.at_zv, segments.as_deref())));
        }
    }
    /// What lies beneath the default face before any frame sets it: every
    /// attribute absolute.
    fn initial_base() -> Base {
        let mut attrs = AttrsBuilder::default();
        for a in Attribute::ALL {
            let v = match a {
                Attribute::Family => FaceValue::Str("Liberation Mono".into()),
                Attribute::Foundry => FaceValue::Str("unspecified".into()),
                Attribute::Foreground | Attribute::DistantForeground => {
                    FaceValue::Str("#ffffff".into())
                }
                Attribute::Background => FaceValue::Str("#000000".into()),
                Attribute::Height => FaceValue::Height(romacs_face::Height::Absolute(150)),
                Attribute::Width | Attribute::Weight | Attribute::Slant => {
                    FaceValue::Symbol("normal".into())
                }
                _ => FaceValue::Bool(false),
            };
            attrs.set(a, FaceSlot::Set(v));
        }
        Base::new(attrs.build()).expect("absolute frame base")
    }
    pub fn new() -> Self {
        Self {
            font_selection_order: romacs_layout_input::FontSelectionState::default(),
            font_alternatives: romacs_layout_input::FontAlternativeState::default(),
            alternative_cells: None,
            base: Self::initial_base(),
            face_heights: Default::default(),
            fontsets: Default::default(),
            tables: Default::default(),
            retired: vec![],
            face_table: None,
            busy_badge_colors: None, terminal_ansi_colors: None,
            remapped: vec![],
            terminal_tables: Default::default(),
            table_ids: 0,
            previous: std::collections::BTreeMap::new(),
            shown: std::collections::BTreeMap::new(),
            laid: std::collections::BTreeMap::new(),
            converting: None,
            walks: std::collections::BTreeMap::new(),
            hooked: None,
            overlays: 0,
            only_face: None,
            segments: std::collections::BTreeMap::new(),
            bases: std::collections::BTreeMap::new(),
            face_revision: 0,
            header_fit: None,
            float_fit: None,
            mode_line_epoch: 0,
            frame_revision: 0,
            invalidations: 0,
            variable_slots: None,
            version: 0,
            hosted: false,
            width: 0,
            height: 0,
            building_band: false,
            formatting_band: 0,
            unsupported_mode_specs: vec![],
            diagnostics: Default::default(),
            mode_line_evals: 0,
            string_writes: 0,
            read: vec![],
            read_unknown: false,
            trigger: Default::default(),
            read_strings: false,
            read_string_indices: vec![],
            read_strings_unknown: false,
            string_log: std::collections::VecDeque::new(),
            stats: crate::display_stats::DisplayStats::default(),
            overlay_log: std::collections::VecDeque::new(),
            carried: std::collections::BTreeMap::new(),
            check_told: std::collections::BTreeMap::new(),
        }
    }
}

/// One overlay change (`DisplayState::overlay_log`): the revisions its
/// buffer's overlays went from and to, and the bytes it touched, every
/// byte when not known.
#[derive(Clone, Copy, Debug, romacs_snapshot::Snapshot)]
pub(crate) struct OverlayChange {
    pub(crate) before: u64,
    pub(crate) after: u64,
    pub(crate) bytes: (usize, usize),
}
/// The most overlay changes the log holds.
const OVERLAY_LOG: usize = 256;
/// The most string writes the log holds.
const STRING_LOG: usize = 256;

impl DisplayState {
    /// A string was written in place: its characters or its properties.
    /// INDEX is its object index, when known.
    pub(crate) fn string_written(&mut self, index: Option<usize>) {
        self.string_writes += 1;
        if self.string_log.len() == STRING_LOG { self.string_log.pop_front(); }
        self.string_log.push_back((self.string_writes, index.unwrap_or(usize::MAX)));
    }
    /// Whether none of the strings INDICES (sorted) was written since the
    /// writes numbered AT, as far as the log holds every write since.
    pub(crate) fn strings_unwritten_since(&self, at: u64, indices: &[usize]) -> bool {
        if at == self.string_writes { return true; }
        if self.string_log.front().is_none_or(|&(first, _)| first > at + 1) { return false; }
        self.string_log.iter().filter(|&&(n, _)| n > at).all(|&(_, i)| i != usize::MAX && indices.binary_search(&i).is_err())
    }
}

impl Vm {
    /// Note that BUFFER's overlays went from revision BEFORE to AFTER,
    /// touching BYTES (every byte when None).
    pub(crate) fn log_overlay_change(&mut self, before: u64, after: u64, bytes: Option<(usize, usize)>) {
        let log = &mut self.display_state.overlay_log;
        if log.len() == OVERLAY_LOG { log.pop_front(); }
        log.push_back(OverlayChange { before, after, bytes: bytes.unwrap_or((0, usize::MAX)) });
    }
    /// The bytes the changes to a buffer's overlays since revision FROM
    /// through revision TO touched, when the log holds each of them; None
    /// when it does not, or FROM names no shown state.
    pub(crate) fn overlays_changed_since(&self, from: u64, to: u64) -> Option<Vec<(usize, usize)>> {
        if from == to { return Some(vec![]); }
        if from == 0 { return None; }
        let mut at = from;
        let mut touched = vec![];
        for change in self.display_state.overlay_log.iter().filter(|c| c.before >= from) {
            if change.before != at { continue; }
            touched.push(change.bytes);
            at = change.after;
            if at == to { return Some(touched); }
        }
        None
    }
}

/// The cursor's colour: the frame's `cursor-color`, which SNAPSHOT carries.
#[must_use]
pub fn cursor_colour(snapshot: &romacs_layout_input::FrameSnapshot) -> romacs_display_protocol::Color {
    let [r, g, b] = snapshot.chrome.cursor.unwrap_or_default();
    romacs_display_protocol::Color::from_pixel(u32::from_be_bytes([0, r, g, b]))
}

/// ANIMATIONS on the rows ENDS laid their windows out in: an anchored one
/// (a working thread) on the row its anchor is laid on, and dropped where
/// no laid row shows it; any other as it is.
#[must_use]
pub fn placed_animations(
    animations: &[(u64, romacs_display_protocol::text_animation::TextAnimation)],
    ends: &[romacs_layout_input::WindowEnd],
) -> Vec<(u64, romacs_display_protocol::text_animation::TextAnimation)> {
    animations.iter().filter_map(|(id, animation)| {
        if animation.anchor.is_none() { return Some((*id, animation.clone())); }
        let end = ends.iter().find(|end| end.id == animation.window)?;
        let rows: Vec<(usize, f32, f32)> = end.rows.iter().map(|row| (row.start, row.y, row.height)).collect();
        animation.placed(&rows, end.end, end.origin_y).map(|placed| (*id, placed))
    }).collect()
}
