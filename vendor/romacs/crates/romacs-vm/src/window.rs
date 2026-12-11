//! VM-owned windows. GNU window.c's prepared-size transactions, not Lisp policy.
//! Pure ID/dimension geometry lives in `romacs_core::window_geometry`; VM-side
//! responsibilities are split across submodules under `window/`.
use crate::{data::Object, prim::Fault, *};

#[path = "redisplay.rs"]
mod redisplay;
pub(crate) use redisplay::{line_start, newlines, shown_bytes};
#[path = "window_config.rs"]
mod config;
#[path = "window_change.rs"]
mod change;
mod frames;
mod layout;
mod metrics;
mod placement;
pub(crate) use placement::HeaderPlacement;
mod primitives;
mod selection;
mod tree;

pub(crate) use config::WindowConfiguration;
pub(crate) use metrics::{Place, TextArea};
pub(crate) use romacs_core::window_geometry::Part;

pub(crate) const ROOT: &str = "#:vm2-root-window";
const MINI: &str = "#:vm2-minibuffer-window";
const SELECTED: &str = "#:vm2-selected-window";

#[derive(Clone, romacs_snapshot::Snapshot)]
// GC_PUBLIC: window accessors
pub(super) struct Window {
    pub id: u64,
    pub frame: Value,
    pub combination_limit: Value,
    // A buffer is stored here only by `show` and `new`, reached through
    // `Vm::show_in_window` and `Vm::allocate_window`, which record it as
    // named (`BufferState::window_named`); any other write stores nil
    // but `Vm::showing`'s, which a question puts back before Lisp runs.
    pub buffer: Value,
    pub point: Value,
    pub start: Value,
    pub parent: Value,
    pub children: Vec<Value>,
    pub horizontal: bool,
    pub dead: bool,
    pub mini: bool,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub new_pixel: u32,
    pub left_margin: u32,
    pub right_margin: u32,
    /// GNU `w->left_fringe_width` and `w->right_fringe_width` in pixels,
    /// None for the frame's (-1), `w->fringes_outside_margins` and
    /// `w->fringes_persistent` (window.h), as `set-window-fringes` set them.
    pub fringes: [Option<u32>; 2],
    pub fringes_outside_margins: bool,
    pub fringes_persistent: bool,
    /// Per-window vertical scroll in pixels (GNU `w->vscroll`).
    pub vscroll_px: u32,
    /// Deferred scroll, applied after the frozen frame paints (D-ML1).
    pub pending_vscroll: Option<u32>,
    /// GNU `w->hscroll`, in columns.
    pub hscroll: i64,
    pub min_hscroll: i64,
    /// GNU `w->suspend_auto_hscroll` and `w->old_pointm`.
    pub suspend_auto_hscroll: bool,
    pub old_point: Value,
    pub parameters: Vec<(Value, Value)>,
    /// GNU `w->display_table` (`set-window-display-table`).
    pub display_table: Value,
    /// GNU `w->prev_buffers` and `w->next_buffers`: Lisp lists kept for
    /// window.el's buffer history (`window-prev-buffers`).
    pub prev_buffers: Value,
    pub next_buffers: Value,
    /// GNU `w->dedicated`: nil, t (strongly dedicated) or another value
    /// (weakly dedicated), as `set-window-dedicated-p` left it.
    pub dedicated: Value,
    /// GNU `w->new_total`, `w->new_normal`, `w->normal_lines` and
    /// `w->normal_cols` (window.h). Traced by `visit_values`.
    pub new_total: Value,
    pub new_normal: Value,
    pub normal_lines: Value,
    pub normal_cols: Value,
    /// GNU `w->use_time` (window.c:767).
    pub use_time: u64,
    /// GNU `w->cursor_off_p` (dispnew.c `internal-show-cursor`).
    pub cursor_off: bool,
    pub end_distance: usize,
    pub end_valid: bool,
    /// How many times the window's buffer changed.
    pub(crate) shows: u64,
    pub force_start: bool,
}

impl Window {
    /// BUFFER is what the window shows now. Private to the window module:
    /// elsewhere `Vm::show_in_window`, which records the buffer as named.
    fn show(&mut self, buffer: Value) {
        if self.buffer != buffer { self.shows += 1; }
        // Named by `Vm::show_in_window`, this function's only caller.
        self.buffer = buffer;
    }

    fn new(id: u64, buffer: Value) -> Self {
        Self {
            id,
            frame: Value::NIL,
            combination_limit: Value::NIL,
            // Named by `Vm::allocate_window`, this function's only caller.
            buffer,
            point: Value::NIL,
            start: Value::NIL,
            parent: Value::NIL,
            children: vec![],
            horizontal: false,
            dead: false,
            mini: false,
            x: 0,
            y: 0,
            width: 640,
            height: 460,
            new_pixel: 0,
            left_margin: 0,
            fringes: [None; 2],
            fringes_outside_margins: false,
            fringes_persistent: false,
            vscroll_px: 0,
            pending_vscroll: None,
            hscroll: 0,
            min_hscroll: 0,
            suspend_auto_hscroll: false,
            old_point: Value::NIL,
            right_margin: 0,
            parameters: vec![],
            display_table: Value::NIL,
            prev_buffers: Value::NIL,
            next_buffers: Value::NIL,
            dedicated: Value::NIL,
            new_total: Value::NIL,
            new_normal: Value::NIL,
            normal_lines: Value::NIL,
            normal_cols: Value::NIL,
            use_time: 0,
            cursor_off: false,
            end_distance: 0,
            end_valid: false,
            shows: 0,
            force_start: false,
        }
    }

    pub fn visit_values(&mut self, f: &mut impl FnMut(&mut Value)) {
        for v in [
            &mut self.frame,
            &mut self.combination_limit,
            &mut self.buffer,
            &mut self.point,
            &mut self.start,
            &mut self.old_point,
            &mut self.parent,
            &mut self.new_total,
            &mut self.new_normal,
            &mut self.normal_lines,
            &mut self.normal_cols,
            &mut self.prev_buffers,
            &mut self.next_buffers,
            &mut self.dedicated,
        ] {
            f(v);
        }
        for v in &mut self.children {
            f(v);
        }
        for (k, v) in &mut self.parameters {
            f(k);
            f(v);
        }
        f(&mut self.display_table);
    }

    pub fn storage_bytes(&self) -> usize {
        size_of::<Self>()
            + self.children.capacity() * size_of::<Value>()
            + self.parameters.capacity() * size_of::<(Value, Value)>()
    }

    pub fn live(&self) -> bool {
        !self.dead && self.children.is_empty() && self.buffer != Value::NIL
    }
}

#[derive(romacs_snapshot::Snapshot)]
pub(super) struct WindowState {
    next: u64,
    /// GNU `window_select_count` (window.c:136).
    select_count: u64,
    /// The canonical character height and width (`FRAME_LINE_HEIGHT`,
    /// `FRAME_COLUMN_WIDTH`) the host measured for the default face.
    pub line: u32,
    pub column: u32,
    /// The last frame identity or stacking rank handed out (`frame.rs`).
    pub next_frame: u64,
    /// The display's device pixels per logical pixel (a HiDPI output's scale).
    pub device_scale: f32,
    /// An owner's: its frames are laid out for its master's display, so
    /// they show fringes with no display open here (`owner/display.rs`).
    pub laid_for_display: bool,
}

impl Default for WindowState {
    fn default() -> Self {
        Self { next: 1, select_count: 0, line: 20, column: 10, next_frame: 1, device_scale: 1.0, laid_for_display: false }
    }
}

impl Vm {
    pub(super) fn window(&self, v: Value) -> Result<&Window> {
        match self.object_if(v) {
            Some(Object::Window(w)) => Ok(w),
            _ => Err("window required".into()),
        }
    }

    pub(super) fn window_mut(&mut self, v: Value) -> Result<&mut Window> {
        match v.object_index_if().and_then(|index| self.objects.get_entry_mut(index)) {
            Some(Object::Window(w)) => Ok(w),
            _ => Err("window required".into()),
        }
    }

    /// Whether WINDOW shows no `display-line-numbers` labels whatever its
    /// buffer asks: a mini-window, or a window of a floating child frame.
    pub(crate) fn window_hides_line_numbers(&self, window: Value) -> Result<bool> {
        let w = self.window(window)?;
        Ok(w.mini || self.frame(w.frame)?.parent != Value::NIL)
    }

    /// Whether a window of a shown frame shows BUFFER or shares its text.
    pub(super) fn buffer_text_is_displayed(&self, buffer: Value) -> Result<bool> {
        let family = self.text_family(buffer.index(0)? - 1);
        let mut pending = vec![self.window_root_peek(MINI)];
        for frame in self.frames().into_iter().filter(|&f| self.frame_shown(f)) {
            pending.push(self.frame(frame)?.root);
        }
        while let Some(value) = pending.pop() {
            let window = self.window(value)?;
            if window.dead { continue; }
            if window.live() && window.width > 0 && window.height > 0
                && (window.buffer == buffer || (!family.is_empty() && family.contains(&(window.buffer.index(0)? - 1))))
            {
                return Ok(true);
            }
            pending.extend(window.children.iter().copied());
        }
        Ok(false)
    }

    /// The selected window's id, read without interning; None before the
    /// windows exist.
    pub(crate) fn selected_window_id_peek(&self) -> Option<u64> {
        self.window(self.selected_window_peek()).ok().map(|w| w.id)
    }

    /// The selected window, read without interning (`window_root_peek`).
    pub(crate) fn selected_window_peek(&self) -> Value {
        self.window_root_peek(SELECTED)
    }

    /// The buffer the minibuffer window shows (every frame shares it).
    pub(crate) fn minibuffer_window_buffer(&self) -> Option<Value> {
        self.window(self.window_root_peek(MINI)).ok().map(|w| w.buffer)
    }

    /// The selected frame's top-level frame's root window, or the selected
    /// frame's minibuffer or selected window, read without interning.
    pub(crate) fn window_root_peek(&self, name: &str) -> Value {
        let frame = if name == ROOT { self.selected_top_frame() } else { self.frame_value_peek() };
        let Ok(f) = self.frame(frame) else { return Value::UNBOUND; };
        match name { ROOT => f.root, SELECTED => f.selected, MINI => f.minibuffer, _ => unreachable!() }
    }

    pub(super) fn set_frame_window_selection(&mut self, frame: Value, window: Value) -> Result<()> {
        self.frame_mut(frame)?.selected = window;
        Ok(())
    }

    /// Whether top-level frame ROOT's minibuffer window is its own, not
    /// one it borrows from another frame.
    pub(super) fn owns_minibuffer(&self, root: Value) -> Result<bool> {
        Ok(self.window(self.frame(root)?.minibuffer)?.frame == root)
    }

    /// The selected frame's minibuffer window.
    pub(super) fn mini_window(&self) -> Value {
        self.window_root_peek(MINI)
    }

    /// The root window of the frame window V is on.
    pub(super) fn root_of(&self, v: Value) -> Result<Value> {
        Ok(self.frame(self.window(v)?.frame)?.root)
    }

    /// Put window V's old point at POSITION in BUFFER, making its marker if
    /// it has none.
    pub(crate) fn set_window_old_point(&mut self, v: Value, position: Value, buffer: Value) -> Result<()> {
        let marker = self.window(v)?.old_point;
        if marker == Value::NIL {
            let marker = self.window_marker(buffer, position)?;
            self.window_mut(v)?.old_point = marker;
            return Ok(());
        }
        self.set_marker_object(marker, position, buffer).map(drop)
    }

    /// How text inserted at a window's point moves its old point:
    /// `window-point-insertion-type` in the window's BUFFER.
    pub(crate) fn window_point_bias(&mut self, buffer: Value) -> Result<romacs_store::Bias> {
        let slot = self.known_slot(Known::WindowPointInsertionType);
        Ok(if self.value_in_buffer(slot, buffer)? == Value::NIL { romacs_store::Bias::Left } else { romacs_store::Bias::Right })
    }

    fn window_marker(&mut self, buffer: Value, position: Value) -> Result<Value> {
        let v = self.allocate_object(Object::Marker(Box::new(annotations::Marker {
            buffer: Value::NIL,
            anchor: None,
            bias: romacs_store::Bias::Left, last_position: 0
        })));
        self.set_marker_object(v, position, buffer)?;
        Ok(v)
    }

    /// A window comes to name BUFFER (`BufferState::window_named`).
    pub(crate) fn note_window_named(&mut self, buffer: Value) {
        if let Ok(state) = self.buffer_state_mut(buffer) { state.window_named = true; }
    }

    /// `note_window_named` for each buffer a window's previous-buffers
    /// alist or next-buffers list names, with Floyd cycle detection.
    pub(crate) fn note_window_history(&mut self, list: Value) {
        let (mut tail, mut slow, mut odd) = (list, list, false);
        while let Ok((element, rest)) = self.cons_pair(tail) {
            self.note_window_named(element);
            if let Ok((car, _)) = self.cons_pair(element) { self.note_window_named(car); }
            tail = rest;
            if odd { slow = self.cons_pair(slow).map_or(Value::NIL, |(_, rest)| rest); }
            odd = !odd;
            if tail == slow { break; }
        }
    }

    /// `note_window_named` for the buffers window parameter KEY's VALUE names.
    pub(crate) fn note_window_parameter(&mut self, key: Value, value: Value) {
        if key != self.intern("quit-restore") && key != self.intern("quit-restore-prev") { return; }
        let mut items = [Value::NIL; 4];
        let mut tail = value;
        for item in &mut items {
            let Ok((element, rest)) = self.cons_pair(tail) else { break };
            (*item, tail) = (element, rest);
        }
        self.note_window_named(items[3]);
        if let Ok((car, _)) = self.cons_pair(items[1]) { self.note_window_named(car); }
    }

    /// Window V shows BUFFER now, named by it.
    pub(crate) fn show_in_window(&mut self, v: Value, buffer: Value) -> Result<()> {
        self.window_mut(v)?.show(buffer);
        self.note_window_named(buffer);
        Ok(())
    }

    pub(super) fn allocate_window(&mut self, buffer: Value) -> Result<Value> {
        let id = self.window_state.next;
        self.window_state.next += 1;
        self.note_window_named(buffer);
        let mut w = Window::new(id, buffer);
        if self.frame_value_peek() != Value::UNBOUND {
            w.frame = self.frame_value_peek();
        }
        w.new_total = Value::integer(0)?;
        w.new_normal = Value::integer(0)?;
        w.normal_lines = self.allocate_object(Object::Float(1.0));
        w.normal_cols = self.allocate_object(Object::Float(1.0));
        if buffer != Value::NIL {
            w.point = self.window_marker(buffer, Value::integer(1)?)?;
            w.start = self.window_marker(buffer, Value::integer(1)?)?;
            w.old_point = self.window_marker(buffer, Value::integer(1)?)?;
            let bias = self.window_point_bias(buffer)?;
            self.set_marker_bias(w.old_point, bias)?;
        }
        Ok(self.allocate_object(Object::Window(Box::new(w))))
    }

    pub(super) fn ensure_windows(&mut self) -> Result<()> {
        if self.window_root_peek(ROOT) != Value::UNBOUND {
            return Ok(());
        }
        let scratch = self.create_named_buffer("*scratch*", false)?;
        let root = self.allocate_window(scratch)?;
        let mini_buffer = self.create_named_buffer(" *Minibuf-0*", false)?;
        let mini = self.allocate_window(mini_buffer)?;
        self.allocate_initial_frame(root, mini)?;
        // The initial frame's window is selected with NORECORD nil, so it starts at 1.
        self.window_state.select_count += 1;
        self.window_mut(root)?.use_time = self.window_state.select_count;
        let geometry = self.top_geometry(self.selected_top_frame())?;
        let (width, height, line) = (geometry.width, geometry.height, self.window_state.line);
        {
            let w = self.window_mut(root)?;
            w.width = width;
            w.height = height - line;
        }
        {
            let w = self.window_mut(mini)?;
            w.mini = true;
            w.width = width;
            w.height = line;
            w.y = height - line;
        }
        Ok(())
    }

    pub(super) fn selected_window_value(&mut self) -> Result<Value> {
        self.ensure_windows()?;
        Ok(self.window_root_peek(SELECTED))
    }

    pub(super) fn decode_window(&mut self, v: Value, live: bool, dead_ok: bool) -> Result<Value> {
        self.ensure_windows()?;
        let v = if v == Value::NIL { self.window_root_peek(SELECTED) } else { v };
        let w = self.window(v)?;
        if (live && !w.live()) || (!dead_ok && w.dead) {
            return Err("live/valid window required".into());
        }
        Ok(v)
    }

    /// `decode_live_frame`: nil is the selected frame.
    fn frame_arg(&mut self, v: Value) -> Result<Value> {
        let frame = self.selected_frame_value()?;
        match self.object_if(v) {
            _ if v == Value::NIL => Ok(frame),
            Some(Object::Frame(f)) if f.live => Ok(v),
            _ => Err("unknown frame".into()),
        }
    }

    /// WINDOW's point: its buffer's when it is selected, or shows another
    /// buffer for a question (`Vm::showing`), else its marker's.
    pub(super) fn window_point_value(&mut self, v: Value) -> Result<Value> {
        let (buffer, point) = { let w = self.window(v)?; (w.buffer, w.point) };
        if v == self.window_root_peek(SELECTED) || self.marker(point)?.buffer != buffer {
            Value::integer(self.buffer_point_position(buffer)?)
        } else {
            self.marker_position_value(point)
        }
    }

    pub(super) fn set_buffer_point_for_window(&mut self, v: Value, pos: Value) -> Result<()> {
        let buffer = self.window(v)?.buffer;
        let marker = self.window(v)?.point;
        self.set_marker_object(marker, pos, buffer)?;
        let pos = self.marker_position_value(marker)?.as_integer()?;
        let at = self.text(buffer)?.byte_of_char(coordinates::CharOffset((pos - 1) as usize))?;
        self.text_mut(buffer)?.set_point(at);
        Ok(())
    }

    /// `Fset_window_start` on live window V: its start marker to POSITION,
    /// its end stale, and unless NOFORCE redisplay held to that start.
    pub(crate) fn set_window_start(&mut self, v: Value, position: Value, noforce: bool) -> Result<Value> {
        self.set_marker_object(self.window(v)?.start, position, self.window(v)?.buffer)?;
        let w = self.window_mut(v)?;
        w.end_valid = false;
        // NOFORCE lets redisplay move the start to keep point visible.
        if !noforce { w.force_start = true; }
        Ok(position)
    }
}

/// The window surface `prims/window.rs` declares as primitives (GNU
/// window.c, frame.c and minibuf.c's `active-minibuffer-window`). Reached only
/// through `Leaf::windows`, so a body never holds `&mut Vm`; nothing here
/// evaluates Lisp or collects, and every Value it returns is already rooted
/// in a window, a slot or a fresh allocation.
pub(crate) struct Windows<'a> {
    pub(super) vm: &'a mut Vm,
}

type Out = std::result::Result<Value, Fault>;

fn internal(e: String) -> Fault {
    Fault::Error(e)
}

impl<'a> Windows<'a> {
    pub(crate) fn new(vm: &'a mut Vm) -> Self {
        Windows { vm }
    }

    fn frame(&mut self) -> Value {
        self.vm.selected_frame_value().expect("initial frame")
    }

    fn is_frame(&mut self, v: Value) -> bool {
        matches!(self.vm.object_if(v), Some(Object::Frame(_)))
    }

    /// GNU `decode_live_frame`: nil is the selected frame, else `CHECK_LIVE_FRAME`.
    fn live_frame(&mut self, v: Value) -> std::result::Result<(), Fault> {
        if v == Value::NIL || matches!(self.vm.object_if(v), Some(Object::Frame(f)) if f.live) {
            Ok(())
        } else {
            Err(Fault::Wrong("frame-live-p", v))
        }
    }

    /// GNU `decode_any_frame`: `CHECK_FRAME`.
    fn any_frame(&mut self, v: Value) -> std::result::Result<(), Fault> {
        if v == Value::NIL || self.is_frame(v) {
            Ok(())
        } else {
            Err(Fault::Wrong("framep", v))
        }
    }

    /// GNU `decode_valid_window` (nil is the selected window).
    fn valid(&mut self, v: Value) -> Out {
        self.vm.ensure_windows().map_err(internal)?;
        let w = if v == Value::NIL { self.vm.window_root_peek(SELECTED) } else { v };
        match self.vm.object_if(w) {
            Some(Object::Window(x)) if !x.dead => Ok(w),
            _ => Err(Fault::Wrong("window-valid-p", v)),
        }
    }

    /// GNU `decode_live_window` (nil is the selected window).
    fn live(&mut self, v: Value) -> Out {
        self.vm.ensure_windows().map_err(internal)?;
        let w = if v == Value::NIL { self.vm.window_root_peek(SELECTED) } else { v };
        match self.vm.object_if(w) {
            Some(Object::Window(x)) if x.live() => Ok(w),
            _ => Err(Fault::Wrong("window-live-p", v)),
        }
    }

    /// `decode_any_window`: nil is the selected window; dead windows count.
    fn any_window(&mut self, window: Value) -> std::result::Result<Value, Fault> {
        self.vm.ensure_windows().map_err(internal)?;
        let window = if window == Value::NIL { self.vm.window_root_peek(SELECTED) } else { window };
        if matches!(self.vm.object_if(window), Some(Object::Window(_))) { Ok(window) } else { Err(Fault::Wrong("windowp", window)) }
    }

    fn get(&self, v: Value) -> std::result::Result<&Window, Fault> {
        self.vm.window(v).map_err(internal)
    }

    fn get_mut(&mut self, v: Value) -> std::result::Result<&mut Window, Fault> {
        self.vm.window_mut(v).map_err(internal)
    }

    fn int(n: i64) -> Out {
        Value::integer(n).map_err(internal)
    }

    pub(crate) fn window_valid_p(&mut self, object: Value) -> Value {
        let valid = object != Value::NIL
            && matches!(self.vm.object_if(object), Some(Object::Window(w)) if !w.dead);
        if valid { Value::TRUE } else { Value::NIL }
    }

    pub(crate) fn window_frame(&mut self, window: Value) -> Out {
        let window = self.valid(window)?;
        Ok(self.get(window)?.frame)
    }

    pub(crate) fn window_minibuffer_p(&mut self, window: Value) -> Out {
        let w = self.valid(window)?;
        Ok(if self.get(w)?.mini { Value::TRUE } else { Value::NIL })
    }

    /// `window-top-child` (HORIZONTAL false) / `window-left-child` (true).
    pub(crate) fn first_child(&mut self, window: Value, horizontal: bool) -> Out {
        let v = self.valid(window)?;
        let w = self.get(v)?;
        Ok(match w.children.first() {
            Some(&c) if w.horizontal == horizontal => c,
            _ => Value::NIL,
        })
    }

    pub(crate) fn window_normal_size(&mut self, window: Value, horizontal: Value) -> Out {
        let v = self.valid(window)?;
        let w = self.get(v)?;
        Ok(if horizontal == Value::NIL { w.normal_lines } else { w.normal_cols })
    }

    pub(crate) fn window_new_total(&mut self, window: Value) -> Out {
        let v = self.valid(window)?;
        Ok(self.get(v)?.new_total)
    }

    pub(crate) fn window_new_normal(&mut self, window: Value) -> Out {
        let v = self.valid(window)?;
        Ok(self.get(v)?.new_normal)
    }

    /// window.c:4667: `CHECK_FIXNUM (size)`; ADD sums with the old value.
    pub(crate) fn set_window_new_total(&mut self, window: Value, size: Value, add: Value) -> Out {
        let w = self.valid(window)?;
        let n = size.integer_value().ok_or_else(|| Fault::Wrong("fixnump", size))?;
        let total = if add == Value::NIL {
            size
        } else {
            let old = self.get(w)?.new_total.integer_value().unwrap_or(0);
            Self::int(old.checked_add(n).ok_or_else(|| Fault::Wrong("fixnump", size))?)?
        };
        self.get_mut(w)?.new_total = total;
        Ok(total)
    }

    pub(crate) fn set_window_new_normal(&mut self, window: Value, size: Value) -> Out {
        let w = self.valid(window)?;
        self.get_mut(w)?.new_normal = size;
        Ok(size)
    }

    /// window.c:5003. VM2 derives a window's total size from its pixel size,
    /// so this validates FRAME and returns t (ledger/divergences VM2-WIN1).
    pub(crate) fn window_resize_apply_total(&mut self, frame: Value) -> Out {
        self.live_frame(frame)?;
        Ok(Value::TRUE)
    }

    pub(crate) fn window_use_time(&mut self, window: Value) -> Out {
        let w = self.live(window)?;
        Self::int(self.get(w)?.use_time as i64)
    }

    /// GNU `CHECK_LIVE_WINDOW`: WINDOW, a live window (nil is none).
    pub(crate) fn check_live_window(&mut self, window: Value) -> Out {
        if window == Value::NIL { return Err(Fault::Wrong("window-live-p", window)); }
        self.live(window)
    }

    /// window.c:783: live WINDOW becomes second most recently used.
    pub(crate) fn window_bump_use_time(&mut self, window: Value) -> Out {
        let w = self.live(window)?;
        let selected = self.vm.window_root_peek(SELECTED);
        let count = self.vm.window_state.select_count;
        if w == selected || self.get(selected)?.use_time != count { return Ok(Value::NIL); }
        self.get_mut(w)?.use_time = count;
        self.vm.window_state.select_count = count + 1;
        self.get_mut(selected)?.use_time = count + 1;
        Self::int(i64::try_from(count).map_err(|e| internal(e.to_string()))?)
    }

    pub(crate) fn window_dedicated_p(&mut self, window: Value) -> Out {
        let w = self.live(window)?;
        Ok(self.get(w)?.dedicated)
    }

    /// `Fwindow_display_table`: the display table of a live WINDOW.
    pub(crate) fn window_display_table(&mut self, window: Value) -> Out {
        let w = self.live(window)?;
        Ok(self.get(w)?.display_table)
    }

    /// `Fset_window_display_table`: TABLE, stored on a live WINDOW.
    pub(crate) fn set_window_display_table(&mut self, window: Value, table: Value) -> Out {
        let w = self.live(window)?;
        self.vm.window_mut(w).map_err(internal)?.display_table = table;
        Ok(table)
    }

    /// `Fset_window_dedicated_p`: FLAG, stored on a live WINDOW.
    pub(crate) fn set_window_dedicated_p(&mut self, window: Value, flag: Value) -> Out {
        let w = self.live(window)?;
        self.vm.window_mut(w).map_err(internal)?.dedicated = flag;
        Ok(flag)
    }

    pub(crate) fn set_cursor_off(&mut self, window: Value, off: bool) -> std::result::Result<(), Fault> {
        let window = self.any_window(window)?;
        self.vm.window_mut(window).map_err(internal)?.cursor_off = off;
        Ok(())
    }

    pub(crate) fn cursor_off(&mut self, window: Value) -> std::result::Result<bool, Fault> {
        let window = self.any_window(window)?;
        Ok(self.get(window)?.cursor_off)
    }

    /// GNU window.c:748.
    pub(crate) fn set_window_combination_limit(&mut self, window: Value, limit: Value) -> Out {
        if window == Value::NIL { return Err(Fault::Wrong("window-valid-p", window)); }
        let window = self.valid(window)?;
        if self.get(window)?.children.is_empty() {
            return Err(Fault::Error("Combination limit is meaningful for internal windows only".into()));
        }
        self.get_mut(window)?.combination_limit = limit;
        Ok(limit)
    }

    pub(crate) fn window_combination_limit(&mut self, window: Value) -> Out {
        if window == Value::NIL { return Err(Fault::Wrong("window-valid-p", window)); }
        let window = self.valid(window)?;
        let w = self.get(window)?;
        if w.children.is_empty() {
            return Err(Fault::Error("Combination limit is meaningful for internal windows only".into()));
        }
        Ok(w.combination_limit)
    }

    pub(crate) fn selected_window(&mut self) -> Out {
        self.vm.selected_window_value().map_err(Fault::Error)
    }

    /// `window-parameter` of WINDOW, a window, for KEY: nil when unset.
    pub(crate) fn parameter(&mut self, window: Value, key: Value) -> Out {
        let window = self.vm.window(window).map_err(Fault::Error)?;
        Ok(window.parameters.iter().find(|(k, _)| *k == key).map_or(Value::NIL, |(_, v)| *v))
    }

    /// Whether live WINDOW's point is at its old point.
    pub(crate) fn old_point_is_point(&mut self, window: Value) -> std::result::Result<bool, Fault> {
        let old = self.window_old_point(window)?;
        let point = self.vm.window_point_value(window).map_err(Fault::Error)?;
        Ok(old == point)
    }

    /// Move live WINDOW's old point to its point.
    pub(crate) fn old_point_to_point(&mut self, window: Value) -> std::result::Result<(), Fault> {
        let window = self.live(window)?;
        let (point, buffer) = (self.vm.window_point_value(window).map_err(Fault::Error)?, self.get(window)?.buffer);
        self.vm.set_window_old_point(window, point, buffer).map_err(Fault::Error)
    }

    /// GNU window.c:1803: WINDOW's point at its last redisplay.
    pub(crate) fn window_old_point(&mut self, window: Value) -> Out {
        let window = self.live(window)?;
        let marker = self.get(window)?.old_point;
        if marker == Value::NIL { return Ok(Value::NIL); }
        self.vm.marker_position_value(marker).map_err(internal)
    }

    /// Window W's start, as a buffer position.
    pub(crate) fn start_position(&mut self, w: Value) -> std::result::Result<i64, Fault> {
        let start = self.get(w)?.start;
        self.vm.marker_position_value(start).map_err(internal)?.as_integer().map_err(internal)
    }

    /// window.c:3852: the window's buffer, its start, and the hook value,
    /// for the T2 body that runs `window-scroll-functions`.
    pub(crate) fn scroll_functions_call(&mut self, window: Value) -> std::result::Result<(Value, Value, Value), Fault> {
        let w = self.live(window)?;
        let (buffer, start) = {
            let x = self.get(w)?;
            (x.buffer, x.start)
        };
        let start = self.vm.marker_position_value(start).map_err(internal)?;
        Ok((w, buffer, start))
    }
}
