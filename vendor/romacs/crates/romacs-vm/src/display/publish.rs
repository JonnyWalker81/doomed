//! Window publication, shown-window cache keys, invalidation reads,
//! shortcut reuse, fresh band refresh, and full window rebuilds.
use super::{Bands, Graph, ShownText, redisplay::Pass, shown_rows};
use crate::{Result, Value, Vm, data::Object};
use romacs_face::BoundedDatum;
use romacs_layout_input::{BandStretches, Face, FaceHandle, TextSlice, WindowSnapshot};

/// The buffer-local variables a window's text, faces, start or mode line
/// read, besides its buffer's text and the window itself.
pub(super) const DISPLAY_VARIABLES: [&str; 39] = [
    "mode-line-format", "header-line-format", "truncate-lines", "word-wrap", "tab-width",
    // HOST(delayed-variable): the window record's display variables, read through variable_value,
    // which checks the fence
    "truncate-partial-width-windows", "mark-active", "transient-mark-mode", "line-spacing",
    "buffer-invisibility-spec", "selective-display", "scroll-margin", "face-remapping-alist",
    "cursor-type", "show-trailing-whitespace", "buffer-display-table", "fontification-functions",
    "display-line-numbers", "display-line-numbers-width", "display-line-numbers-current-absolute",
    "fringe-indicator-alist", "indicate-empty-lines", "indicate-buffer-boundaries", "auto-hscroll-mode",
    "hscroll-margin",
    // Where underlines go (`buffer_underline_rules').
    "underline-minimum-offset", "x-underline-at-descent-line", "x-use-underline-position-properties",
    // What the iterator shows a character as (`Look`) and what text reads its
    // properties by. The prefixes rows start with are watched by frame.el
    // (`set-buffer-redisplay'), which republishes the windows showing a
    // buffer whose own value changed, and every window for a default one.
    "ctl-arrow", "nobreak-char-display", "nobreak-char-ascii-display", "display-raw-bytes-as-hex",
    "unibyte-display-via-language-environment", "word-wrap-by-category", "char-property-alias-alist", "default-text-properties",
    "standard-display-table", "glyphless-char-display", "char-width-table",
];

/// NAME's index in `DISPLAY_VARIABLES`.
const fn display_variable(name: &str) -> usize {
    let mut i = 0;
    while i < DISPLAY_VARIABLES.len() {
        let (a, b) = (DISPLAY_VARIABLES[i].as_bytes(), name.as_bytes());
        let mut same = a.len() == b.len();
        let mut k = 0;
        while same && k < a.len() { same = a[k] == b[k]; k += 1; }
        if same { return i; }
        i += 1;
    }
    panic!("no such display variable")
}

/// The display variables whose lists rows read, changed in place as their
/// values are (`remove-from-invisibility-spec' deletes from its list). The
/// remapping's table is keyed on its contents, and the cursor is read again
/// at each reuse.
const ROW_LISTS: [usize; 3] = [display_variable("buffer-invisibility-spec"), display_variable("char-property-alias-alist"), display_variable("default-text-properties")];
/// The display variables that name char tables rows read.
const ROW_TABLES: [usize; 4] = [display_variable("buffer-display-table"), display_variable("standard-display-table"), display_variable("glyphless-char-display"), display_variable("char-width-table")];
const MARK_ACTIVE: usize = 6;
const TRANSIENT_MARK_MODE: usize = 7;

/// What a window's last full snapshot read, besides its point, its cursor
/// and its mode line's Lisp: while this is unchanged, so are the window's
/// text, faces and start (GNU redisplay's test that a window needs no
/// redrawing). A moving collection renames every Value in it, so a
/// collection counts as a change.
#[derive(Clone, PartialEq, romacs_snapshot::Snapshot)]
pub(super) struct ShownKey {
    pub(super) collections: u64,
    pub(super) overlays: u64,
    pub(super) hosted: bool,
    pub(super) buffer: Value,
    /// `Window::shows' and the selected window's id: what stands for the
    /// Values above across a collection, which moves them.
    pub(super) shows: u64,
    pub(super) selected_id: u64,
    pub(super) selected: Value,
    pub(super) modiff: u64,
    /// The accessible region (GNU's clip_changed): narrowing edits nothing.
    pub(super) accessible: (usize, usize),
    pub(super) start: i64,
    pub(super) mark: Value,
    /// Whether the native highlight draws the region (`native_region_asked'):
    /// a highlight function's answer changes it with no edit.
    pub(super) native_region: bool,
    /// A terminal's session and output revision: its colors restyle the
    /// buffer's faces with no modification of its own.
    pub(super) terminal: Option<(u64, Option<u64>)>,
    pub(super) geometry: (u32, u32, u32, i64, u32),
    /// The least hscroll and whether an explicit scroll holds automatic
    /// hscrolling: under `auto-hscroll-mode' `current-line' they decide
    /// how far rows other than point's are scrolled.
    pub(super) min_hscroll: i64,
    pub(super) suspended: bool,
    /// The window's fringe and margin widths, whether the fringes are
    /// outside the margins, and whether its frame draws pane chrome, which
    /// paints the fringes in the window background: what its chrome places.
    pub(super) chrome: ([u32; 2], [u32; 2], bool, bool),
    pub(super) root: (u32, u32),
    pub(super) metrics: (u32, u32),
    /// What fonts faces realize (`DisplayState::face_revision`).
    pub(super) faces: u64,
    /// The face table the window's buffer shows in (its remapping's).
    pub(super) table: u64,
    pub(super) variables: [Value; DISPLAY_VARIABLES.len()],
    /// The char tables its variables name and their parents, and the edits
    /// of each: one is changed in place (`Vm::table_edits').
    pub(super) tables: TableEdits,
    /// The header line format the window wants (window_wants_header_line):
    /// its parameter's or its buffer's, nil when it shows none.
    pub(super) header: Value,
}

/// The fields of a window's `ShownKey` that cost a read each: the
/// redisplay trigger compares them before it builds the rest, which reads
/// every display variable, so a window showing other text is found stale
/// without them.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct KeyHead {
    collections: u64,
    overlays: u64,
    hosted: bool,
    buffer: Value,
    shows: u64,
    selected_id: u64,
    selected: Value,
    modiff: u64,
    accessible: (usize, usize),
    start: i64,
}

impl KeyHead {
    /// Whether KEY was built with this head.
    fn heads(&self, key: &ShownKey) -> bool {
        *self == KeyHead {
            collections: key.collections, overlays: key.overlays, hosted: key.hosted, buffer: key.buffer,
            shows: key.shows, selected_id: key.selected_id, selected: key.selected, modiff: key.modiff,
            accessible: key.accessible, start: key.start,
        }
    }
}

/// The most char tables a key holds the edits of: more read as changed.
const TABLE_EDITS: usize = 16;

/// A key's char tables' edits (`Vm::table_edits'), held inline: the
/// redisplay trigger builds a key at each check, and allocates nothing.
/// Keys with more tables than it holds are never equal, so such a window
/// is laid out again.
#[derive(Clone, Default, romacs_snapshot::Snapshot)]
pub(super) struct TableEdits {
    len: usize,
    edits: [(u64, u64); TABLE_EDITS],
}

impl TableEdits {
    fn push(&mut self, edit: (u64, u64)) {
        if let Some(slot) = self.edits.get_mut(self.len) { *slot = edit; }
        self.len += 1;
    }
    /// The edits held, None past what it holds.
    fn held(&self) -> Option<&[(u64, u64)]> {
        self.edits.get(..self.len)
    }
}

impl PartialEq for TableEdits {
    fn eq(&self, other: &Self) -> bool {
        self.held().is_some_and(|edits| Some(edits) == other.held())
    }
}

impl ShownKey {
    /// OTHER shows what this showed (GNU's test that a window's current
    /// matrix is up to date: its buffer's text, overlays and narrowing,
    /// its start, size, scroll and faces), whatever Lisp ran between.
    pub(super) fn same_size(&self, other: &Self) -> bool {
        self.geometry == other.geometry
    }
    /// OTHER shows the same buffer from the same start in the same size and
    /// scroll: its text, and so where it ends, may have changed.
    pub(super) fn same_view(&self, other: &Self) -> bool {
        (self.shows, self.start, self.geometry) == (other.shows, other.start, other.geometry)
    }
    pub(super) fn same_display(&self, other: &Self) -> bool {
        (self.shows, self.modiff, self.accessible, self.start, self.overlays, self.geometry, self.min_hscroll, self.suspended)
            == (other.shows, other.modiff, other.accessible, other.start, other.overlays, other.geometry, other.min_hscroll, other.suspended)
            && (self.chrome, self.root, self.metrics, self.faces) == (other.chrome, other.root, other.metrics, other.faces)
    }
}

#[derive(Clone, romacs_snapshot::Snapshot)]
pub(super) struct Shown {
    pub(super) view_generation: u64,
    pub(super) text_revision: Option<u64>,
    pub(super) key: ShownKey,
    pub(super) point: i64,
    pub(super) mini: bool,
    /// The published text's length, and whether it reaches ZV.
    pub(super) len: usize,
    pub(super) at_zv: bool,
    /// The face table its handles index: a remapping changes the table with
    /// no change of face.
    pub(super) table: u64,
    /// The key the recorded end was laid out under when redisplay recorded
    /// it since the last paint (`record_end_laid'), else KEY's.
    pub(super) ended: Option<ShownKey>,
    /// Where its elements show the buffer's positions, for point to move
    /// over without converting them again (`reuse_shown').
    pub(super) elements: Option<shown_rows::Elements>,
    /// The lists and vectors its conversion read, as data
    /// (`read_as_published'); none where one could not be copied.
    pub(super) read: Option<Vec<(Value, BoundedDatum)>>,
    /// The in-place writes to strings (`DisplayState::string_writes') when
    /// it showed one, before, after or in place of text.
    pub(super) strings: Option<u64>,
    /// The strings it showed, by object index (sorted), when it could name
    /// each: a write to another string since STRINGS changes nothing it
    /// shows (`DisplayState::strings_unwritten_since').
    pub(super) string_ids: Option<Vec<usize>>,
    /// The image cache's removals (`ImageCache::removals') when it showed
    /// an image or its placeholder: a flushed image is decoded again.
    pub(super) images: Option<u64>,
    /// The last `window-start` reported to `window-scroll-functions` (or painted).
    pub(super) reported_start: i64,
}

/// A reused window's bands as painted (`Vm::fresh_bands'): their text,
/// stretches and faces, and the faces its table gained past its last
/// publication's list.
struct FreshBands {
    mode_line: Option<TextSlice>,
    header_line: Option<TextSlice>,
    band_stretches: BandStretches,
    header_line_rule: Option<[u8; 3]>,
    mode_line_face: FaceHandle,
    header_line_face: FaceHandle,
    added: Vec<Face>,
}

impl FreshBands {
    /// SNAPSHOT, a reused window's last publication, painting these bands.
    fn apply(self, snapshot: &mut WindowSnapshot) {
        (snapshot.mode_line, snapshot.header_line, snapshot.band_stretches, snapshot.header_line_rule) = (self.mode_line, self.header_line, self.band_stretches, self.header_line_rule);
        (snapshot.mode_line_face, snapshot.header_line_face) = (self.mode_line_face, self.header_line_face);
        snapshot.faces.extend(self.added);
    }
}

impl Vm {
    pub(super) fn snapshot_window_inner(
        &mut self,
        root: usize,
        slot: usize,
        width: u32,
        height: u32,
    ) -> Result<WindowSnapshot> {
        match crate::display_stats::timed(crate::display_stats::Phase::Reuse, || self.reuse_shown(root, slot, width, height))? {
            Some(snapshot) => {
                self.display_state.stats.reused += 1; crate::display_stats::tally(crate::display_stats::Tally::Reused);
                self.check_reuse(self.var(root), height, &snapshot);
                Ok(self.publish_window(snapshot))
            }
            None => self.rebuild_keeping_rows(root, slot, width, height),
        }
    }
    /// The window in ROOT redisplayed in full (`rebuild_window`), the rows
    /// its questions convert kept while it runs and no longer (`shown_rows`).
    fn rebuild_keeping_rows(&mut self, root: usize, slot: usize, width: u32, height: u32) -> Result<WindowSnapshot> {
        let id = self.window(self.var(root))?.id;
        let outer = self.display_state.converting.replace(id);
        self.display_state.walks.remove(&id);
        self.display_state.read.clear();
        self.display_state.read_unknown = false;
        self.display_state.read_strings = false;
        self.display_state.read_string_indices.clear();
        self.display_state.read_strings_unknown = false;
        // The rows its last publication read, where they stand (`carried_walk`).
        let had = self.display_state.carried.contains_key(&id);
        match self.carried_walk(self.var(root))? {
            Some(walk) => { crate::display_stats::tally(crate::display_stats::Tally::Carried); self.display_state.walks.insert(id, walk); }
            None if had => crate::display_stats::tally(crate::display_stats::Tally::Dropped),
            None => {}
        }
        let built = self.rebuild_window(root, slot, width, height);
        self.display_state.walks.remove(&id);
        self.display_state.converting = outer;
        built
    }
    /// The window in ROOT redisplayed in full: its point kept visible, its
    /// text fontified and read, its bands expanded, and the record made
    /// that the next redisplay reuses it by.
    fn rebuild_window(&mut self, root: usize, slot: usize, width: u32, height: u32) -> Result<WindowSnapshot> {
        self.display_state.stats.rebuilt += 1; crate::display_stats::tally(crate::display_stats::Tally::Rebuilt);
        // GNU's redisplay_window: point kept visible and the text laid
        // out, then the mode lines (display_mode_lines), whose Lisp comes
        // after the text, so the rows the layout converted serve the
        // publication too (`shown_rows').
        self.redisplay_and_build_mode_line(root, slot, height, Pass::Layout)?;
        let w = self.window(self.var(root))?;
        if !w.live() { return Err("window deleted during snapshot".into()); }
        self.set_var(slot, w.buffer);
        let (mut shown, mut elements) = self.window_text_published(root, height)?;
        // What the text read, as it read it: the bands' Lisp may change it in place.
        let before = self.shown_key(self.var(root), width, height)?;
        let mut reads = self.reads_of(&before, shown.images.iter().any(|image| image.surface == 0));
        let invalidations = self.display_state.invalidations;
        let bands = self.redisplay_and_build_mode_line(root, slot, height, Pass::Bands)?;
        let window = self.var(root);
        let w = self.window(window)?;
        if !w.live() { return Err("window deleted during snapshot".into()); }
        self.set_var(slot, w.buffer);
        // The bands' Lisp changed what the window shows, or collected and
        // moved what its conversion noted: the text is converted again.
        if self.display_state.invalidations != invalidations || self.shown_key(window, width, height)? != before {
            (shown, elements) = self.window_text_published(root, height)?;
            let key = self.shown_key(self.var(root), width, height)?;
            reads = self.reads_of(&key, shown.images.iter().any(|image| image.surface == 0));
        }
        let window = self.var(root);
        let band_face = self.mode_line_face_name(window)?;
        let header_face = self.header_line_face_name(window)?;
        let w = self.window(window)?;
        let (id, buffer, mini, view_generation) = (w.id, w.buffer, w.mini, w.shows);
        // The mini-window shows its overlay strings (icomplete's candidates).
        let segments = if mini { self.splice_mini_window(window, buffer, &mut shown)? } else { shown.segments.take() };
        self.display_state.bases.insert(id, shown.base);
        match segments {
            Some(segments) => { self.display_state.segments.insert(id, segments); }
            None => { self.display_state.segments.remove(&id); }
        }
        // No version bump here: this runs once per WINDOW, and
        // `display_state.width/height` is frame-wide, so each window's own
        // dimensions looked like a frame resize and every `frame_snapshot`
        // republished all windows as changed. A genuine resize is still
        // caught because width and height are compared per window below.
        self.display_state.width = width;
        self.display_state.height = height;
        let (at_zv, table_id, marks, snapshot) = self.assemble_window_snapshot(root, (width, height), shown, bands, (&band_face, &header_face))?;
        let len = snapshot.text.utf8.len();
        let snapshot = self.publish_window(snapshot);
        let point = self.window_point_value(window)?.as_integer()?;
        let key = self.shown_key(window, width, height)?;
        // The string writes and image removals are counted from after the
        // bands, whose Lisp makes strings (`propertize') at every
        // expansion: as GNU's mode lines come after the text, what they
        // change in place shows when the text is redisplayed for its own
        // reasons. Lists the text read are compared as it read them.
        let (read, strings, images) = reads;
        let strings = strings.map(|_| self.display_state.string_writes);
        let images = images.map(|_| self.images.removals());
        let string_ids = (!self.display_state.read_strings_unknown).then(|| {
            let mut ids = std::mem::take(&mut self.display_state.read_string_indices);
            ids.sort_unstable();
            ids.dedup();
            ids
        });
        // The frame on screen names what it named until a frame built with
        // this snapshot is submitted.
        self.display_state.shown.insert(id, Shown { view_generation, text_revision: self.text_revision(self.var(slot)), reported_start: key.start, key, point, mini, len, at_zv, table: table_id, ended: None, read, strings, string_ids, images, elements: marks.and(elements) });
        self.display_state.laid.remove(&id);
        Ok(snapshot)
    }
    /// Assemble a `WindowSnapshot` from its converted `ShownText` and expanded
    /// `Bands`; runs no Lisp.
    fn assemble_window_snapshot(
        &mut self,
        root: usize,
        (width, height): (u32, u32),
        shown: ShownText,
        bands: Bands,
        (band_face, header_face): (&str, &str),
    ) -> Result<(bool, u64, Option<shown_rows::Published>, WindowSnapshot)> {
        let window = self.var(root);
        let w = self.window(window)?;
        let (id, buffer) = (w.id, w.buffer);
        let ShownText { text: TextSlice { utf8, face_runs, raw, extends }, start_byte, point_byte, faces, base, range: _, at_zv, table, merged: _, segments: _, stretches, images, wrap_flips, wrap_prefixes, line_numbers, marks } = shown;
        let (mode_line, header_line, band_stretches) = self.band_slices(root, &table, bands, band_face, header_face)?;
        let header_line_rule = self.header_line_rule(window, &table, header_line.is_some())?;
        // Before FACES is published: what it asks for is realised as it asks.
        let chrome = self.text_chrome(window, &table, base, at_zv)?;
        let snapshot = WindowSnapshot {
            id, width, height, start_byte, point_byte,
            buffer_version: self.display_state.version,
            text: TextSlice { extends, utf8, face_runs, raw },
            mode_line,
            mode_line_face: self.named(self.face_table(&table), band_face).ok_or("mode-line face required")?,
            header_line,
            header_line_face: self.named(self.face_table(&table), header_face).ok_or("header-line face required")?,
            vscroll_px: self.window(window)?.vscroll_px,
            hscroll: self.window_hscroll_px(window, buffer)?,
            faces: faces.published(self.face_table(&table)),
            tab_width: self.buffer_tab_width(buffer)?,
            wrap: self.window_line_wrap(window, buffer)?,
            cursor_off: self.window(window)?.cursor_off,
            cursor: self.window_cursor_kinds(window, buffer)?,
            stretches, images, wrap_flips, line_numbers, wrap_prefixes, chrome,
            underline_rules: self.buffer_underline_rules(buffer),
            band_stretches, header_line_rule,
        };
        Ok((at_zv, table.id(), marks, snapshot))
    }
    /// Record SNAPSHOT as its window's last publication.
    fn publish_window(&mut self, mut snapshot: WindowSnapshot) -> WindowSnapshot {
        // The owned last publication also covers mutation paths with specialised
        // fast dispatch (point moves, regexp, yank), without retaining GC handles.
        // Keyed per window: one shared snapshot made each window compare
        // against whichever window published last, so alternating between
        // two unchanged windows repainted the frame every time.
        let id = snapshot.id;
        if let Some(previous) = self.display_state.previous.get(&id) {
            // A table grows as other windows show faces: that changes nothing here.
            let changed = !previous.lays_out_like(&snapshot) || previous.cursor_off != snapshot.cursor_off;
            if changed {
                self.display_state.version += 1;
            }
        } else {
            // A window's first publication is itself a change.
            self.display_state.version += 1;
        }
        snapshot.buffer_version = self.display_state.version;
        self.display_state.previous.insert(id, snapshot.clone());
        snapshot
    }
    /// The slots of `DISPLAY_VARIABLES`, resolved by name once while no
    /// slot names another symbol (`Vm::special_changes`): every
    /// `shown_key` reads them all.
    fn display_variable_slots(&mut self) -> [usize; DISPLAY_VARIABLES.len()] {
        if let Some((key, slots)) = self.display_state.variable_slots && key == self.special_changes { return slots; }
        let slots = DISPLAY_VARIABLES.map(|name| self.slot(name));
        self.display_state.variable_slots = Some((self.special_changes, slots));
        slots
    }
    /// WINDOW's `KeyHead`.
    pub(super) fn key_head(&mut self, window: Value) -> Result<KeyHead> {
        let w = self.window(window)?;
        let (buffer, start, shows) = (w.buffer, w.start, w.shows);
        let start = self.marker_position_value(start)?.integer_value().unwrap_or(1);
        let modiff = self.buffer_state(buffer)?.modiff;
        let object = self.object(buffer)?;
        let accessible = crate::text_access::TextRef::of(object).map_or((0, 0), |text| {
            let r = text.accessible();
            (r.start.0, r.end.0)
        });
        let selected = self.selected_window_value()?;
        Ok(KeyHead {
            collections: self.gc.stats.collections,
            overlays: self.overlay_store(buffer).map_or(0, |store| store.overlay_revision),
            hosted: self.display_state.hosted,
            buffer,
            shows,
            selected_id: self.window(selected).map_or(0, |w| w.id),
            selected,
            modiff,
            accessible,
            start,
        })
    }
    /// Whether window ID's published key was built with HEAD.
    fn key_headed(&self, id: u64, head: &KeyHead) -> bool {
        self.display_state.shown.get(&id).is_some_and(|shown| head.heads(&shown.key))
    }
    /// What WINDOW's snapshot reads besides point, cursor and mode line.
    pub(super) fn shown_key(&mut self, window: Value, width: u32, height: u32) -> Result<ShownKey> {
        let head = self.key_head(window)?;
        self.shown_key_from(head, window, width, height)
    }
    /// Window ID's key, None as soon as its head differs from the one it
    /// was published with: the redisplay trigger's read, which then needs
    /// no display variable.
    pub(super) fn shown_key_if_headed(&mut self, id: u64, window: Value, width: u32, height: u32) -> Result<Option<ShownKey>> {
        let head = self.key_head(window)?;
        if !self.key_headed(id, &head) { return Ok(None); }
        self.shown_key_from(head, window, width, height).map(Some)
    }
    /// WINDOW's key from its HEAD.
    fn shown_key_from(&mut self, head: KeyHead, window: Value, width: u32, height: u32) -> Result<ShownKey> {
        let w = self.window(window)?;
        let (x, hscroll, vscroll) = (w.x, w.hscroll, w.vscroll_px);
        let (min_hscroll, suspended) = (w.min_hscroll, w.suspend_auto_hscroll);
        let root = self.frame(self.top_frame(w.frame)).map_or(Value::UNBOUND, |f| f.root);
        let root = self.window(root).map_or((0, 0), |r| (r.x, r.width));
        let buffer = head.buffer;
        let mark = match self.buffer_mark_value(buffer) {
            Some(marker) => self.marker_position_value(marker)?,
            None => Value::NIL,
        };
        let terminal = self.terminal_binding_for_buffer(buffer).map(|b| (b.session, b.revision));
        if terminal.is_some() { self.warm_terminal_ansi(); }
        let slots = self.display_variable_slots();
        let saved = self.buffer_cell();
        self.set_buffer_cell(buffer);
        let variables = slots.map(|slot| self.variable_value(slot).unwrap_or(Value::UNBOUND));
        self.set_buffer_cell(saved);
        let header = crate::window::Windows::new(self).header_line_format(window).map_err(crate::forwarded::fault_text)?;
        let KeyHead { collections, overlays, hosted, shows, selected_id, selected, modiff, accessible, start, .. } = head;
        Ok(ShownKey {
            collections,
            overlays,
            hosted,
            buffer,
            shows,
            selected_id,
            selected,
            modiff,
            accessible,
            start,
            mark,
            native_region: self.native_region_asked(window)?,
            terminal,
            geometry: (x, width, height, hscroll, vscroll),
            min_hscroll,
            suspended,
            chrome: {
                let top = self.top_frame(self.window(window)?.frame);
                let pane = self.frame_parameter_of(top, "romacs-pane-chrome")?.is_some_and(|v| v != Value::NIL);
                let w = self.window(window)?;
                (self.window_fringe_widths(window)?, [w.left_margin, w.right_margin], w.fringes_outside_margins, pane)
            },
            root,
            metrics: (self.window_state.line, self.window_state.column),
            faces: self.display_state.face_revision,
            table: self.display_faces_for(window, buffer)?.id(),
            tables: self.table_edits(&variables),
            variables,
            header,
        })
    }
    /// The char tables VARIABLES, a key's, name and the tables they inherit
    /// from, each with its edits.
    fn table_edits(&self, variables: &[Value]) -> TableEdits {
        let mut edits = TableEdits::default();
        for index in ROW_TABLES {
            let mut table = variables[index];
            // `set-char-table-parent' refuses a cycle.
            while let Some(Object::CharTable(t)) = self.object_if(table) {
                edits.push(t.edits());
                table = t.parent();
            }
        }
        edits
    }
    /// Note VALUE, a list or vector a window's conversion read, for the
    /// window to be reused only while it is as it was (`read_as_published').
    pub(crate) fn note_read(&mut self, value: Value) {
        let mutable = self.cons_pair(value).is_ok() || matches!(self.object_if(value), Some(Object::Vector(_)));
        if mutable && self.display_state.converting.is_some() {
            self.display_state.read.push(value);
        }
    }
    /// Note that a window's conversion read a form's or a variable's value:
    /// it is not reused.
    pub(crate) fn note_unknown(&mut self) {
        if self.display_state.converting.is_some() { self.display_state.read_unknown = true; }
    }
    /// Note that a window's conversion showed a string: the window is reused
    /// only until some string is written in place. A window that shows none
    /// is reused whatever other code writes.
    pub(crate) fn note_string(&mut self, string: Option<Value>) {
        if self.display_state.converting.is_none() { return; }
        self.display_state.read_strings = true;
        match string.and_then(Value::object_index_if) {
            Some(index) => self.display_state.read_string_indices.push(index),
            None => self.display_state.read_strings_unknown = true,
        }
    }
    /// VALUE, a list or a vector of glyphs, as data: none where it is too
    /// large or holds what no copy compares.
    fn read_copy(&self, value: Value) -> Option<BoundedDatum> {
        match self.object_if(value) {
            Some(Object::Vector(items)) => {
                let items = items.iter().map(|item| BoundedDatum::from_graph(&Graph(self), item.0).ok().map(|d| (*d).clone())).collect::<Option<Vec<_>>>()?;
                BoundedDatum::new(&romacs_face::Datum::List(items)).ok()
            }
            _ => BoundedDatum::from_graph(&Graph(self), value.0).ok(),
        }
    }
    /// Copies of what the conversion under way read (`note_read') and of the
    /// lists KEY's variables name, with their values: none where one has no
    /// copy, and the window is not reused.
    fn read_copies(&mut self, key: &ShownKey) -> Option<Vec<(Value, BoundedDatum)>> {
        let lists: Vec<Value> = ROW_LISTS.iter().map(|&index| key.variables[index]).filter(|&value| self.cons_pair(value).is_ok()).collect();
        let mut read = std::mem::take(&mut self.display_state.read);
        read.sort_unstable_by_key(|value| value.0);
        read.dedup();
        if std::mem::take(&mut self.display_state.read_unknown) { return None; }
        read.into_iter().chain(lists).map(|value| Some((value, self.read_copy(value)?))).collect()
    }
    /// What the conversion that published SNAPSHOT under KEY read that changes
    /// in place: copies of its lists (`read_copies'), and the string writes and
    /// image removals so far where it showed a string or an image.
    fn reads_of(&mut self, key: &ShownKey, placeholders: bool) -> (Option<Vec<(Value, BoundedDatum)>>, Option<u64>, Option<u64>) {
        let strings = self.display_state.read_strings.then_some(self.display_state.string_writes);
        let images = placeholders.then(|| self.images.removals());
        (self.read_copies(key), strings, images)
    }
    /// The window in ROOT's text for its publication (`window_text`), and
    /// where its elements show the buffer's positions, from the walk it
    /// was read from: later questions (the bands' Lisp's) keep others.
    fn window_text_published(&mut self, root: usize, height: u32) -> Result<(ShownText, Option<shown_rows::Elements>)> {
        let window = self.var(root);
        let shown = crate::display_stats::timed(crate::display_stats::Phase::Text, || self.window_text(window, height, None))?;
        let id = self.window(window)?.id;
        let elements = shown.marks.and_then(|published| self.display_state.walks.get(&id).map(|walk| walk.elements_of(published)));
        self.carry_walk(window, shown.range.clone())?;
        Ok((shown, elements))
    }
    /// What the window's last conversion read in lists, vectors and strings
    /// is as it was. Their values are not rooted: a collection that could have moved
    /// or freed one moved the key (`ShownKey::collections').
    pub(crate) fn read_as_published(&self, id: u64) -> bool {
        self.display_state.shown.get(&id).is_some_and(|shown| shown.strings.is_none_or(|writes| writes == self.display_state.string_writes
                || shown.string_ids.as_ref().is_some_and(|ids| self.display_state.strings_unwritten_since(writes, ids)))
            && shown.images.is_none_or(|removals| removals == self.images.removals())
            && shown.read.as_ref().is_some_and(|read| read.iter().all(|(value, copy)| self.read_copy(*value).as_ref() == Some(copy))))
    }
    /// GNU redisplay's shortcut for the window in ROOT when nothing it shows
    /// changed since its last full snapshot (`ShownKey`) and point is where
    /// it was or inside rows the last layout showed whole: its text, faces
    /// and start stand, and only its mode line is evaluated again, so a
    /// blink or a cursor motion draws only the cursor and the mode line
    /// (try_cursor_movement). None when a full redisplay is due.
    fn reuse_shown(&mut self, root: usize, slot: usize, width: u32, height: u32) -> Result<Option<WindowSnapshot>> {
        let window = self.var(root);
        let w = self.window(window)?;
        let (id, mini, forced, cursor_off) = (w.id, w.mini, w.force_start, w.cursor_off);
        if forced || !self.display_state.previous.contains_key(&id) || !shown_rows::display_caches() {
            return Ok(None);
        }
        let Some(shown_point) = self.display_state.shown.get(&id).map(|s| s.point) else {
            return Ok(None);
        };
        let key = self.shown_key(window, width, height)?;
        if self.display_state.shown.get(&id).is_none_or(|s| s.key != key || s.reported_start != key.start) || !self.read_as_published(id) {
            return Ok(None);
        }
        let point = self.window_point_value(window)?.as_integer()?;
        let mut snapshot = self.display_state.previous[&id].clone();
        snapshot.cursor_off = cursor_off;
        // The frame's `cursor-type' is no part of the key.
        let buffer = self.window(window)?.buffer;
        snapshot.cursor = self.window_cursor_kinds(window, buffer)?;
        if mini {
            // No mode line: a mini-window with point unmoved is as it was.
            return Ok((point == shown_point).then_some(snapshot));
        }
        if point != shown_point {
            let region = key.variables[MARK_ACTIVE] != Value::NIL && key.variables[TRANSIENT_MARK_MODE] != Value::NIL;
            // Line numbers count by what they show there.
            if region || snapshot.line_numbers.is_some() {
                return Ok(None);
            }
            // Point's row must be one the last paint showed whole, and its
            // cursor in the text area: the point-visibility step's checks.
            let Ok(b) = self.shown_text(key.buffer) else { return Ok(None) };
            let byte_of = |pos: i64| b.byte_of_char(crate::coordinates::CharOffset((pos - 1).max(0) as usize)).map(|at| at.0);
            let point_byte = byte_of(point)?;
            let (start_byte, offset) = if self.display_state.segments(id).is_some() {
                // Display elements place the cursor: on an element at point.
                let shown = self.display_state.shown.get(&id).and_then(|shown| shown.elements.as_ref());
                let Some(offset) = shown.and_then(|elements| elements.at_point(point)) else { return Ok(None) };
                (byte_of(key.start)?, offset)
            } else {
                let base = self.display_state.base(id);
                (base + snapshot.start_byte, point_byte.wrapping_sub(base))
            };
            if offset > snapshot.text.utf8.len() || !self.point_on_visible_rows(window, start_byte, point_byte)?
                || self.hscroll_window(window, Some((&snapshot, offset)))? {
                return Ok(None);
            }
            snapshot.point_byte = offset;
        }
        let Some(bands) = self.fresh_bands(root, slot, width, height, &key)? else { return Ok(None) };
        bands.apply(&mut snapshot);
        let Some(shown) = self.display_state.shown.get_mut(&id) else { return Ok(None) };
        shown.point = point;
        Ok(Some(snapshot))
    }
    /// The bands of the window in ROOT expanded again over its last full
    /// snapshot's record KEY, as reuse paints them (`reuse_shown'), with
    /// the faces they ask for; None when their Lisp changed what the window
    /// shows or what the record rests on, so a full redisplay is due.
    fn fresh_bands(&mut self, root: usize, slot: usize, width: u32, height: u32, key: &ShownKey) -> Result<Option<FreshBands>> {
        let id = self.window(self.var(root))?.id;
        // Face and font changes, `force-window-update' and new faces advance
        // the display version and drop the records this reuse rests on.
        let version = self.display_state.version;
        let bands = self.redisplay_and_build_mode_line(root, slot, height, Pass::Bands)?;
        // The band's Lisp may have changed what the window shows, or
        // collected and moved the window: only ROOT's traced copy is current.
        if self.gc.stats.collections != key.collections || self.display_state.version != version
            || !self.display_state.previous.contains_key(&id) {
            return Ok(None);
        }
        let window = self.var(root);
        if self.shown_key(window, width, height)? != *key {
            return Ok(None);
        }
        let (face, header_face) = (self.mode_line_face_name(window)?, self.header_line_face_name(window)?);
        let table = self.window_faces(window)?;
        // A remapping changes the table with no change of face: the
        // reused text's handles index the table it was published with.
        if self.display_state.shown.get(&id).map(|shown| shown.table) != Some(table.id()) { return Ok(None); }
        let (mode_line, header_line, band_stretches) = self.band_slices(root, &table, bands, &face, &header_face)?;
        let header_line_rule = self.header_line_rule(window, &table, header_line.is_some())?;
        let ft = self.face_table(&table);
        let mode_line_face = self.named(ft, &face).ok_or("mode-line face required")?;
        let header_line_face = self.named(ft, &header_face).ok_or("header-line face required")?;
        // The bands may have asked for faces the published list predates.
        let known = self.display_state.previous.get(&id).map_or(0, |p| p.faces.len());
        let added = ft.faces.borrow().get(known..).unwrap_or(&[]).to_vec();
        Ok(Some(FreshBands { mode_line, header_line, band_stretches, header_line_rule, mode_line_face, header_line_face, added }))
    }
}
