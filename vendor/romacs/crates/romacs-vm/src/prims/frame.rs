//! Frame and INITIAL-terminal primitives; no TTY backend is implied.
use super::*; use crate::frame::ChildGeometry;

defsubr! { name = "framep", gnu = "frame.c:286", effect = Reads,
fn framep(cx, object: Value) { Ok(cx.windows().frame_p(object)) }}
defsubr! { name = "frame-list", gnu = "frame.c:2161", effect = Reads,
fn frame_list(cx) { cx.windows().frame_list() }}
defsubr! { name = "frame-terminal", gnu = "terminal.c:424", effect = Reads,
fn frame_terminal(cx; optional frame: Value) { cx.windows().frame_terminal(frame) }}
defsubr! { name = "terminal-live-p", gnu = "terminal.c:443", effect = Reads,
fn terminal_live_p(cx, object: Value) { Ok(cx.windows().terminal_live_p(object)) }}
// terminal.c:536-585: the parameter alist of a live terminal.
fn assq(cx: &Leaf<'_>, key: Value, mut alist: Value) -> Value {
    while let Some((entry, rest)) = cx.pair(alist) {
        if cx.pair(entry).is_some_and(|(k, _)| k == key) { return entry; }
        alist = rest;
    }
    Value::NIL
}
defsubr! { name = "terminal-parameters", gnu = "terminal.c:553", effect = Reads,
fn terminal_parameters(cx; optional terminal: Value) {
    let (_, params) = cx.windows().terminal_params(terminal)?;
    // Fcopy_alist: fresh spine and fresh (PARM . VALUE) cells.
    let mut entries = Vec::new();
    let mut tail = params;
    while let Some((entry, rest)) = cx.pair(tail) {
        entries.push(match cx.pair(entry) { Some((k, v)) => cx.cons(k, v), None => entry });
        tail = rest;
    }
    Ok(entries.into_iter().rev().fold(Value::NIL, |tail, entry| cx.cons(entry, tail)))
}}
defsubr! { name = "terminal-parameter", gnu = "terminal.c:565", effect = Reads,
fn terminal_parameter(cx, terminal: Value, parameter: Value) {
    if cx.kind(parameter) != crate::prim::leaf::Kind::Symbol { return Err(Fault::Wrong("symbolp", parameter)); }
    let (_, params) = cx.windows().terminal_params(terminal)?;
    let entry = assq(cx, parameter, params);
    Ok(cx.pair(entry).map_or(Value::NIL, |(_, value)| value))
}}
defsubr! { name = "set-terminal-parameter", gnu = "terminal.c:575", effect = Global,
fn set_terminal_parameter(cx, terminal: Value, parameter: Value, value: Value) {
    let (terminal, params) = cx.windows().terminal_params(terminal)?;
    let entry = assq(cx, parameter, params);
    if let Some((_, old)) = cx.pair(entry) {
        cx.setcdr(entry, value)?;
        return Ok(old);
    }
    let entry = cx.cons(parameter, value);
    let params = cx.cons(entry, params);
    cx.windows().set_terminal_params(terminal, params)?;
    Ok(Value::NIL)
}}
// term.c:2284-2311: a terminal is a text terminal only where its host
// attached one (`Vm::set_text_terminal'), its colours that terminal's;
// decode_tty_terminal is NULL for every other.
defsubr! { name = "tty-display-color-p", gnu = "term.c:2284", effect = Reads,
fn tty_display_color_p(cx; optional terminal: Value) {
    cx.windows().terminal_params(terminal)?;
    let colors = cx.vm_mut().text_terminal().map_or(0, |tty| tty.color_cells);
    Ok(if colors > 0 { Value::TRUE } else { Value::NIL })
}}
defsubr! { name = "tty-display-color-cells", gnu = "term.c:2299", effect = Reads,
fn tty_display_color_cells(cx; optional terminal: Value) {
    cx.windows().terminal_params(terminal)?;
    let colors = cx.vm_mut().text_terminal().map_or(0, |tty| tty.color_cells);
    Ok(Value::integer(colors).unwrap())
}}
defsubr! { name = "last-nonminibuffer-frame", gnu = "frame.c:2467", effect = Reads,
fn last_nonminibuffer_frame(cx) { cx.windows().last_nonminibuffer_frame() }}
defsubr! { name = "terminal-list", gnu = "terminal.c:501", effect = Reads,
fn terminal_list(cx) { cx.windows().terminal_list() }}
defsubr! { name = "tty-top-frame", gnu = "term.c:2517", effect = Reads,
fn tty_top_frame(cx; optional terminal: Value) { cx.windows().tty_top_frame(terminal) }}
defsubr! { name = "window-list", gnu = "window.c:3056", effect = Reads,
fn window_list(cx; optional frame: Value, minibuf: Value, window: Value) {
    cx.windows().window_list(frame, minibuf, window)
}}
defsubr! { name = "get-buffer-window", gnu = "window.c:3309", effect = Reads,
fn get_buffer_window(cx; optional buffer: Value, all_frames: Value) {
    cx.windows().get_buffer_window(buffer, all_frames)
}}
defsubr! { name = "window-combination-limit", gnu = "window.c:731", effect = Reads,
fn window_combination_limit(cx, window: Value) { cx.windows().window_combination_limit(window) }}
defsubr! { name = "set-window-combination-limit", gnu = "window.c:748", effect = Global,
fn set_window_combination_limit(cx, window: Value, limit: Value) { cx.windows().set_window_combination_limit(window, limit) }}
defsubr! { name = "window-hscroll", gnu = "window.c:1278", effect = Reads,
fn window_hscroll(cx; optional window: Value) { cx.windows().window_hscroll(window) }}
defsubr! { name = "set-window-hscroll", gnu = "window.c:1313", effect = Global,
fn set_window_hscroll(cx, window: Value, ncol: Value) { cx.windows().set_window_hscroll(window, ncol) }}
defsubr! { name = "scroll-left", gnu = "window.c:7101", effect = Global,
fn scroll_left(cx; optional arg: Value, set_minimum: Value) { scroll_horizontally(cx, arg, set_minimum, true) }}
defsubr! { name = "scroll-right", gnu = "window.c:7127", effect = Global,
fn scroll_right(cx; optional arg: Value, set_minimum: Value) { scroll_horizontally(cx, arg, set_minimum, false) }}
fn scroll_horizontally(cx: &mut Leaf<'_>, arg: Value, set_minimum: Value, left: bool) -> std::result::Result<Value, Fault> {
    let columns = match arg {
        Value::NIL => None,
        _ => { let n = super::callint::prefix_numeric(cx, arg); Some(n.integer_value().ok_or_else(|| Fault::Wrong("fixnump", n))?) }
    };
    cx.windows().scroll_horizontally(columns, set_minimum, left)
}
defsubr! { name = "window-line-height", gnu = "window.c:2048", effect = Reads,
fn window_line_height(cx; optional line: Value, window: Value) { cx.windows().window_line_height(line, window) }}
defsubr! { name = "window-old-point", gnu = "window.c:1803", effect = Reads,
fn window_old_point(cx; optional window: Value) { cx.windows().window_old_point(window) }}
defsubr! { name = "select-frame", gnu = "frame.c:2103", effect = Global,
fn select_frame(cx, frame: Value; optional norecord: Value) { cx.windows().select_frame(frame, norecord) }}
defsubr! { name = "recent-auto-save-p", gnu = "fileio.c:6541", effect = Reads,
fn recent_auto_save_p(cx) {
    let state = cx.buffer_modification(Value::NIL)?;
    Ok(if state.save_modiff < state.autosave_modiff { Value::TRUE } else { Value::NIL })
}}
/// The parameters only the frame's font gives, which realizing the default
/// face computes: what `frame-parameter' computes the font for.
const FONT_PARAMETERS: [&str; 3] = ["font", "font-backend", "window-system"];

/// Fframe_parameters for a frame without a window system: the stored alist
/// plus the entries GNU computes, each added as store_in_alist would; the
/// font's entries (FONT_PARAMETERS) only when FONT, since realizing the
/// default face applies every pending face edit.
fn frame_alist(cx: &mut Leaf<'_>, frame: Value, font: bool) -> std::result::Result<Vec<(Value, Value)>, Fault> {
    let stored = cx.windows().frame_parameter_entries(frame)?;
    let name_key = cx.intern("name");
    let name = stored.iter().find(|(k, _)| *k == name_key).map_or(Value::NIL, |(_, v)| *v);
    let mut alist: Vec<(Value, Value)> = stored.into_iter().filter(|(k, _)| *k != name_key).collect();
    let mut store = |alist: &mut Vec<(Value, Value)>, key: Value, value: Value| match alist.iter_mut().find(|(k, _)| *k == key) {
        Some(entry) => entry.1 = value,
        None => alist.insert(0, (key, value)),
    };
    // A child frame showing another's faces has that frame's default
    // colours; else tty_color_name of the initial terminal's unspecified
    // default pixels.
    let live = cx.windows().decode_live_frame(frame)?;
    let owner = cx.face_owner(live)?;
    let shown = if owner == live { vec![] } else { cx.windows().frame_parameter_entries(owner)? };
    for (key, unspecified) in [("foreground-color", "unspecified-fg"), ("background-color", "unspecified-bg")] {
        let key = cx.intern(key);
        let colour = |cx: &Leaf<'_>, (k, v): &(Value, Value)| *k == key && matches!(cx.kind(*v), leaf::Kind::String | leaf::Kind::Bytes);
        if !alist.iter().any(|e| colour(cx, e)) {
            let value = match shown.iter().find(|e| colour(cx, e)) { Some(&(_, v)) => v, None => cx.string(unspecified) };
            store(&mut alist, key, value);
        }
    }
    // The frame's font: the initial terminal's "tty", else the display's
    // font for the default face, named as GNU's pgtk names it.
    if font {
        match super::font::frame_font(cx)? {
            Some(name) => {
                let name = cx.string(&name);
                store(&mut alist, cx.intern("font"), name);
                let backend = cx.intern(super::font::BACKEND);
                let backends = cx.cons(backend, Value::NIL);
                store(&mut alist, cx.intern("font-backend"), backends);
                let window_system = cx.windows().window_system(Value::NIL)?;
                store(&mut alist, cx.intern("window-system"), window_system);
            }
            None => { let tty = cx.string("tty"); store(&mut alist, cx.intern("font"), tty); }
        }
    }
    store(&mut alist, name_key, name);
    let (cols, lines) = cx.windows().frame_text_size(frame)?;
    store(&mut alist, cx.intern("height"), Value::integer(lines).unwrap());
    store(&mut alist, cx.intern("width"), Value::integer(cols).unwrap());
    store(&mut alist, cx.intern("modeline"), Value::TRUE);
    if let Some(geometry) = cx.windows().child_geometry(frame)? {
        // A child frame's place in its parent and the parameters GNU
        // computes for it (pgtkfns.c x-create-frame).
        let child = cx.windows().decode_live_frame(frame)?;
        let parent = cx.windows().frame_parent(child)?;
        store(&mut alist, cx.intern("parent-frame"), parent);
        store(&mut alist, cx.intern("left"), Value::integer(i64::from(geometry.left)).unwrap());
        store(&mut alist, cx.intern("top"), Value::integer(i64::from(geometry.top)).unwrap());
        let mini = minibuffer_window(cx, child)?;
        store(&mut alist, cx.intern("minibuffer"), mini);
        let visible = if cx.windows().frame_visible(child)? { Value::TRUE } else { Value::NIL };
        store(&mut alist, cx.intern("visibility"), visible);
        for key in ["child-frame-border-width", "internal-border-width"] {
            let key = cx.intern(key);
            if !alist.iter().any(|(k, v)| *k == key && v.integer_value().is_some()) {
                store(&mut alist, key, Value::integer(i64::from(geometry.border)).unwrap());
            }
        }
        for key in ["no-accept-focus", "unsplittable"] {
            let key = cx.intern(key);
            if !alist.iter().any(|(k, _)| *k == key) { store(&mut alist, key, Value::NIL); }
        }
        store(&mut alist, cx.intern("menu-bar-lines"), Value::integer(0).unwrap());
        store(&mut alist, cx.intern("tab-bar-lines"), Value::integer(0).unwrap());
        store(&mut alist, cx.intern("buffer-list"), Value::NIL);
        store(&mut alist, cx.intern("buried-buffer-list"), Value::NIL);
        return Ok(alist);
    }
    store(&mut alist, cx.intern("unsplittable"), Value::NIL);
    // VM2 keeps no per-frame buffer selection history (VM2-FRAME1).
    store(&mut alist, cx.intern("buffer-list"), Value::NIL);
    store(&mut alist, cx.intern("buried-buffer-list"), Value::NIL);
    // make_initial_frame: one menu-bar line while menu-bar-mode is on.
    let menu = cx.intern("menu-bar-mode");
    let lines = if cx.variable_value(menu)?.is_some_and(|v| v != Value::NIL) { 1 } else { 0 };
    store(&mut alist, cx.intern("menu-bar-lines"), Value::integer(lines).unwrap());
    let ([left, right], tab_bar_lines) = cx.windows().frame_chrome(frame)?;
    store(&mut alist, cx.intern("tab-bar-lines"), Value::integer(i64::from(tab_bar_lines)).unwrap());
    // Fframe_parameters: t for a mini-window of its own, else the window
    // it borrows.
    let mini = minibuffer_window(cx, frame)?;
    let own = cx.windows().window_frame_of(mini)? == cx.windows().decode_live_frame(frame)?;
    store(&mut alist, cx.intern("minibuffer"), if own { Value::TRUE } else { mini });
    let visibility = if cx.windows().frame_visible(frame)? { Value::TRUE }
                     else if cx.windows().frame_iconified(frame)? { cx.intern("icon") } else { Value::NIL };
    store(&mut alist, cx.intern("visibility"), visibility);
    store(&mut alist, cx.intern("no-accept-focus"), Value::NIL);
    // A window-system frame stores every parameter it has a handler for,
    // nil when unset (pgtkfns.c:1599 gui_default_parameter), and reports
    // its fringes' widths (gui_report_frame_params).
    if cx.windows().window_system(frame)? != Value::NIL {
        store(&mut alist, cx.intern("left-fringe"), Value::integer(i64::from(left)).unwrap());
        store(&mut alist, cx.intern("right-fringe"), Value::integer(i64::from(right)).unwrap());
        for key in ["alpha", "alpha-background", "borders-respect-alpha-background"] {
            let key = cx.intern(key);
            if !alist.iter().any(|(k, _)| *k == key) { alist.insert(0, (key, Value::NIL)); }
        }
    }
    Ok(alist)
}

/// One opacity as gui_set_alpha_background reads it (frame.c:6098): nil is
/// None, else a float in [0, 1] or a percentage fixnum in [0, 100].
fn opacity(cx: &mut Leaf<'_>, value: Value) -> std::result::Result<Option<f32>, Fault> {
    if value == Value::NIL { return Ok(None); }
    if let Ok(alpha) = cx.float_value(value) {
        if !(0.0..=1.0).contains(&alpha) { return Err(Fault::Range(cx.float(0.0), cx.float(1.0))); }
        return Ok(Some(alpha as f32));
    }
    match value.as_integer() {
        Ok(percent) if (0..=100).contains(&percent) => Ok(Some(percent as f32 / 100.0)),
        Ok(_) => Err(Fault::Range(Value::integer(0).unwrap(), Value::integer(100).unwrap())),
        Err(_) => Err(Fault::Wrong("numberp", value)),
    }
}

/// The opacity `frame-alpha-lower-limit' lets `alpha' reach, as
/// pgtk_set_frame_alpha reads it (pgtkterm.c:4677): above 1 none applies.
fn alpha_lower_limit(cx: &mut Leaf<'_>) -> std::result::Result<f32, Fault> {
    let symbol = cx.intern("frame-alpha-lower-limit");
    let limit = cx.variable_value(symbol)?.unwrap_or(Value::NIL);
    Ok(match (cx.float_value(limit), limit.as_integer()) {
        (Ok(limit), _) => limit as f32,
        (_, Ok(percent)) => percent as f32 / 100.0,
        _ => 1.0,
    })
}

/// The window system's handler for KEY, run after FRAME stores VALUE
/// (frame.c gui_set_frame_parameters_1): `alpha' (gui_set_alpha,
/// frame.c:6047) is an opacity or a cons of the active and inactive ones,
/// nil leaving the window's alone; `alpha-background' (frame.c:6098) the
/// opacity of the backgrounds the frame paints; `left-fringe' and
/// `right-fringe' its fringes; `right-divider-width', `bottom-divider-width'
/// and `internal-border-width' the gaps between and around its windows;
/// `tab-bar-lines' its tab bar; `romacs-pane-header' its panes' headers,
/// `pill' or `strip', else none (VM2-PANE-HEADER), and
/// `romacs-pane-header-header-line' where their header lines go. Other parameters, and every parameter of a
/// frame without a window system, are only stored; but an owner's frames,
/// laid out for its master's display, take their fringes.
fn handle_frame_parameter(cx: &mut Leaf<'_>, frame: Value, key: Value, value: Value) -> std::result::Result<(), Fault> {
    if cx.kind(key) != leaf::Kind::Symbol { return Ok(()); }
    let fringe = [cx.intern("left-fringe"), cx.intern("right-fringe")].iter().position(|&k| k == key);
    let shown = if fringe.is_some() { cx.windows().fringes_shown() } else { cx.windows().window_system(frame)? != Value::NIL };
    if !shown { return Ok(()); }
    if let Some(side) = fringe {
        // gui_set_left_fringe (frame.c:5800): a fixnum's magnitude, else 8.
        let width = value.integer_value().map_or(crate::frame::DEFAULT_FRINGE, |n| n.unsigned_abs().min(i32::MAX as u64) as u32);
        cx.windows().set_frame_fringe(frame, side, width)
    } else if let Some(side) = [cx.intern("right-divider-width"), cx.intern("bottom-divider-width")].iter().position(|&k| k == key) {
        cx.windows().set_frame_divider(frame, side, natnum(value)?)
    } else if key == cx.intern("internal-border-width") {
        cx.windows().set_frame_internal_border(frame, natnum(value)?)
    } else if key == cx.intern("tab-bar-lines") {
        // pgtk_set_tab_bar_lines (pgtkfns.c:444): an integer >= 0, else 0.
        let lines = value.integer_value().filter(|&n| n >= 0).map_or(0, |n| n.min(i64::from(i32::MAX)) as u32);
        cx.windows().set_frame_tab_bar_lines(frame, lines)
    } else if key == cx.intern("romacs-pane-header") || key == cx.intern("romacs-pane-header-header-line") {
        cx.windows().set_frame_pane_header(frame, key, value)
    } else if key == cx.intern("alpha-background") {
        let background = opacity(cx, value)?.unwrap_or(1.0);
        cx.windows().set_frame_background_alpha(frame, background)
    } else if key == cx.intern("alpha") {
        let alpha = alpha_pair(cx, value)?;
        let limit = alpha_lower_limit(cx)?;
        cx.windows().set_frame_alpha(frame, alpha, limit)
    } else if let Some(attribute) = [(cx.intern("foreground-color"), ":foreground"), (cx.intern("background-color"), ":background")]
        .iter().find(|(k, _)| *k == key).map(|&(_, attribute)| attribute)
        && matches!(cx.kind(value), leaf::Kind::String) && !unspecified_colour(cx, value) && !cx.frame_shares_faces(frame)? {
        // update_face_from_frame_parameter (xfaces.c:3887): the frame's
        // default face takes the colour, and a new background its
        // background mode. A child frame showing another's faces has no
        // default face of its own to take it, and its colours paint only
        // it (VM2-CHILD-FRAME). The initial terminal's "unspecified-fg" and
        // "unspecified-bg", which an alist read there carries, name no colour.
        let (default, attribute) = (cx.intern("default"), cx.intern(attribute));
        super::face::set_lisp_face_attribute(cx, default, attribute, value, frame).map(|_| ())
    } else { Ok(()) }
}

/// Whether VALUE is "unspecified-fg" or "unspecified-bg": a terminal's
/// default colour, not a colour (tty-colors.el).
fn unspecified_colour(cx: &Leaf<'_>, value: Value) -> bool {
    cx.string_view(value).is_ok_and(|s| matches!(s.bytes(), b"unspecified-fg" | b"unspecified-bg"))
}

/// check_int_nonnegative (bignum.c:506): an integer, 0 when negative.
fn natnum(value: Value) -> std::result::Result<u32, Fault> {
    let n = value.integer_value().ok_or_else(|| Fault::Wrong("integerp", value))?;
    u32::try_from(n.max(0)).ok().filter(|&n| n <= i32::MAX as u32)
        .ok_or_else(|| Fault::Range(Value::integer(0).unwrap(), Value::integer(i64::from(i32::MAX)).unwrap()))
}

/// `alpha' VALUE as gui_set_alpha reads it: the opacity while active and
/// inactive, from a number or a cons's car and cdr, -1 for nil.
fn alpha_pair(cx: &mut Leaf<'_>, value: Value) -> std::result::Result<[f32; 2], Fault> {
    let (mut rest, mut alpha) = (value, [-1.0; 2]);
    for slot in &mut alpha {
        let item = match cx.pair(rest) { Some((car, cdr)) => { rest = cdr; car } None => rest };
        *slot = opacity(cx, item)?.unwrap_or(-1.0);
    }
    Ok(alpha)
}

defsubr! { name = "frame-parameters", gnu = "frame.c:4083", effect = Reads,
fn frame_parameters(cx; optional frame: Value) {
    // A fresh alist with fresh conses.
    let entries = frame_alist(cx, frame, true)?;
    Ok(entries.into_iter().rev().fold(Value::NIL, |tail, (k, v)| { let entry = cx.cons(k, v); cx.cons(entry, tail) }))
}}
defsubr! { name = "frame-parameter", gnu = "frame.c:4172", effect = Reads,
fn frame_parameter(cx, frame: Value, parameter: Value) {
    cx.windows().frame_parameter_entries(frame)?;
    if cx.kind(parameter) != leaf::Kind::Symbol { return Err(Fault::Wrong("symbolp", parameter)); }
    let font = cx.symbol_name(parameter).is_ok_and(|name| FONT_PARAMETERS.contains(&name.as_str()));
    Ok(frame_alist(cx, frame, font)?.into_iter().find(|(k, _)| *k == parameter).map_or(Value::NIL, |(_, v)| v))
}}
defsubr! { name = "modify-frame-parameters", gnu = "frame.c:4243", effect = Global,
fn modify_frame_parameters(cx, frame: Value, alist: Value) {
    // list_length validates ALIST, Fcar and Fcdr split each element, then
    // entries are stored in reverse order, each before its handler runs.
    cx.windows().check_live_frame(frame)?;
    let mut elements = Vec::new();
    let mut seen = HashSet::default();
    let mut tail = alist;
    while let Some((element, rest)) = cx.pair(tail) {
        if !seen.insert(tail.0) { return Err(Fault::Circular(alist)); }
        elements.push(element);
        tail = rest;
    }
    if tail != Value::NIL { return Err(Fault::Wrong("listp", alist)); }
    let mut pairs = Vec::with_capacity(elements.len());
    for element in elements {
        pairs.push(match cx.pair(element) {
            Some(pair) => pair,
            None if element == Value::NIL => (Value::NIL, Value::NIL),
            None => return Err(Fault::Wrong("listp", element)),
        });
    }
    for &(key, value) in pairs.iter().rev() {
        cx.windows().store_frame_parameter(frame, key, value)?;
        handle_frame_parameter(cx, frame, key, value)?;
    }
    // A child frame applies its geometry and visibility (frame.c
    // gui_set_frame_parameters); the host frame's are the host window's.
    if cx.windows().is_child_frame(frame)? {
        apply_child_parameters(cx, frame, &pairs)?;
    }
    Ok(Value::NIL)
}}

/// The minibuffer window FRAME uses.
fn minibuffer_window(cx: &mut Leaf<'_>, frame: Value) -> std::result::Result<Value, Fault> {
    cx.windows().frame_minibuffer_window(frame)
}

/// A size parameter (frame.c gui_figure_window_size): an integer in
/// UNITs, `(text-pixels . N)' in pixels, a float a fraction of PARENT.
fn size_param(cx: &Leaf<'_>, value: Value, unit: u32, parent: u32) -> Option<u32> {
    let (head, tail) = cx.pair(value).unzip();
    let text_pixels = head.filter(|&h| cx.symbol_name(h).is_ok_and(|name| name == "text-pixels")).and(tail);
    if let Some(n) = text_pixels.and_then(|n| n.integer_value()) { return u32::try_from(n).ok(); }
    if let Some(n) = value.integer_value() { return u32::try_from(n).ok().map(|n| n * unit); }
    cx.float_value(value).ok().filter(|f| (0.0..=1.0).contains(f)).map(|f| (f * f64::from(parent)) as u32)
}

/// A position parameter (frame.c gui_figure_window_size): pixels from
/// the parent's left (top) edge, a negative integer or `(- N)' from its
/// right (bottom) edge, `(+ N)' from the left even when negative, a float
/// a fraction of the room the parent leaves.
fn position_param(cx: &Leaf<'_>, value: Value, room: i64) -> Option<i32> {
    let from_far = |n: i64| room + n;
    let n = if let Some(n) = value.integer_value() { if n < 0 { from_far(n) } else { n } }
    else if let Some((head, rest)) = cx.pair(value) {
        let n = cx.pair(rest)?.0.integer_value()?;
        match cx.symbol_name(head).ok()?.as_str() { "+" => n, "-" => from_far(-n), _ => return None }
    } else { (cx.float_value(value).ok().filter(|f| (0.0..=1.0).contains(f))? * room as f64) as i64 };
    i32::try_from(n).ok()
}

/// The geometry PAIRS ask for, from GEOMETRY.
fn requested_geometry(cx: &mut Leaf<'_>, parent: Value, mut geometry: ChildGeometry, pairs: &[(Value, Value)]) -> std::result::Result<ChildGeometry, Fault> {
    let lookup = |cx: &mut Leaf<'_>, name: &str| { let key = cx.intern(name); pairs.iter().find(|(k, _)| *k == key).map(|&(_, v)| v) };
    let (column, line) = (char_size(cx, true)?, char_size(cx, false)?);
    let (parent_width, parent_height) = (native(cx, parent, true)?, native(cx, parent, false)?);
    let border = ["child-frame-border-width", "internal-border-width"].iter()
        .find_map(|name| lookup(cx, name).and_then(|v| v.integer_value()).and_then(|n| u32::try_from(n).ok()));
    if let Some(border) = border { geometry.border = border; }
    if let Some(width) = lookup(cx, "width").and_then(|v| size_param(cx, v, column, parent_width)) { geometry.width = width; }
    if let Some(height) = lookup(cx, "height").and_then(|v| size_param(cx, v, line, parent_height)) { geometry.height = height; }
    let outer = |extent: u32| i64::from(extent + 2 * geometry.border);
    if let Some(left) = lookup(cx, "left").and_then(|v| position_param(cx, v, i64::from(parent_width) - outer(geometry.width))) { geometry.left = left; }
    if let Some(top) = lookup(cx, "top").and_then(|v| position_param(cx, v, i64::from(parent_height) - outer(geometry.height))) { geometry.top = top; }
    Ok(geometry)
}

fn char_size(cx: &mut Leaf<'_>, horizontal: bool) -> std::result::Result<u32, Fault> {
    Ok(cx.windows().frame_char_size(Value::NIL, horizontal)?.integer_value().and_then(|n| u32::try_from(n).ok()).unwrap_or(1).max(1))
}
fn native(cx: &mut Leaf<'_>, frame: Value, horizontal: bool) -> std::result::Result<u32, Fault> {
    Ok(cx.windows().frame_native_size(frame, horizontal)?.integer_value().and_then(|n| u32::try_from(n).ok()).unwrap_or(0))
}

/// Apply PAIRS to child FRAME: geometry, then visibility.
fn apply_child_parameters(cx: &mut Leaf<'_>, frame: Value, pairs: &[(Value, Value)]) -> std::result::Result<(), Fault> {
    let parent = cx.windows().frame_parent(frame)?;
    let geometry = cx.windows().child_geometry(frame)?.expect("child frame");
    let next = requested_geometry(cx, parent, geometry, pairs)?;
    if next != geometry { cx.windows().set_child_geometry(frame, next)?; }
    let visibility = cx.intern("visibility");
    if let Some(&(_, value)) = pairs.iter().find(|(k, _)| *k == visibility) {
        // `icon' iconifies, which a child frame shows as hidden.
        let icon = cx.intern("icon");
        cx.windows().set_frame_visible(frame, value != Value::NIL && value != icon)?;
    }
    Ok(())
}

// What pgtkfns.c x-create-frame does: with a `parent-frame' Romacs's
// display makes a child frame, painted over its parent (ledger/divergences
// VM2-CHILD-FRAME); without one a top-level frame, in a window of its own
// where the host shows more than one (VM2-WIN-SUBSTRATE).
// Not named `x-create-frame': loadup.el and cus-start.el read that name
// as a window system's whole frame surface. romacs-pgtk.el's
// `frame-creation-function' method calls it for `make-frame'.
defsubr! { name = "romacs--create-frame", gnu = "pgtkfns.c:1197", effect = Global,
fn romacs_create_frame(cx, parms: Value) {
    let mut pairs = Vec::new();
    let mut tail = parms;
    while let Some((entry, rest)) = cx.pair(tail) {
        if let Some(pair) = cx.pair(entry) { pairs.push(pair); }
        tail = rest;
    }
    if tail != Value::NIL { return Err(Fault::Wrong("listp", parms)); }
    let lookup = |cx: &mut Leaf<'_>, name: &str| { let key = cx.intern(name); pairs.iter().find(|(k, _)| *k == key).map(|&(_, v)| v) };
    let parent = lookup(cx, "parent-frame").unwrap_or(Value::NIL);
    // x_create_frame stores every parameter it was given, then the name.
    let mut stored: Vec<(Value, Value)> = Vec::new();
    for &(key, value) in &pairs {
        if key != Value::NIL && !stored.iter().any(|(k, _)| *k == key) { stored.insert(0, (key, value)); }
    }
    let name_key = cx.intern("name");
    if !stored.iter().any(|(k, v)| *k == name_key && matches!(cx.kind(*v), leaf::Kind::String)) {
        let name = cx.string("romacs");
        stored.retain(|(k, _)| *k != name_key);
        stored.insert(0, (name_key, name));
    }
    if parent == Value::NIL { return create_top_frame(cx, &pairs, stored); }
    if cx.windows().frame_live_p(parent) == Value::NIL { return Err(Fault::Wrong("frame-live-p", parent)); }
    let (column, line) = (char_size(cx, true)?, char_size(cx, false)?);
    // GNU's default frame size, 80 columns by 36 lines.
    let start = ChildGeometry { left: 0, top: 0, width: 80 * column, height: 36 * line, border: 0 };
    let geometry = requested_geometry(cx, parent, start, &pairs)?;
    // Its faces are its parent's until something sets one on it alone
    // (`face_own').
    let frame = cx.windows().create_child_frame(parent, geometry, stored)?;
    // gui_default_parameter (pgtkfns.c:1599) on the frame already listed:
    // a refused value leaves it, not yet visible, as x_create_frame does.
    for name in ["alpha", "alpha-background", "left-fringe", "right-fringe"] {
        let key = cx.intern(name);
        if let Some(value) = lookup(cx, name) { handle_frame_parameter(cx, frame, key, value)?; }
    }
    let visibility = lookup(cx, "visibility");
    let icon = cx.intern("icon");
    cx.windows().set_frame_visible(frame, visibility.is_none_or(|v| v != Value::NIL && v != icon))?;
    Ok(frame)
}}

/// x_create_frame without a `parent-frame' (pgtkfns.c:1197): a visible
/// top-level frame on the one display, PAIRS its parameters and STORED
/// what it keeps of them. Its mini-window is its own unless `minibuffer'
/// is nil (the default minibuffer frame's) or a minibuffer window; its
/// faces are copies of the selected frame's; its size is `width' columns
/// by `height' lines of text, GNU's 80 by 36 by default, with its
/// fringes, internal border and tab bar around them.
fn create_top_frame(cx: &mut Leaf<'_>, pairs: &[(Value, Value)], stored: Vec<(Value, Value)>) -> Out {
    if !cx.windows().host_top_level_frames() {
        return Err(Fault::Error("This display shows one top-level frame; a new frame needs a `parent-frame' parameter".into()));
    }
    let lookup = |cx: &mut Leaf<'_>, name: &str| { let key = cx.intern(name); pairs.iter().find(|(k, _)| *k == key).map(|&(_, v)| v) };
    let mini = match lookup(cx, "minibuffer") {
        Some(v) if v == cx.intern("only") => return Err(Fault::Error("Romacs makes no minibuffer-only frame".into())),
        Some(Value::NIL) => Some(cx.windows().default_minibuffer_window()?),
        Some(v) if cx.windows().is_minibuffer_window(v)? => Some(v),
        _ => None,
    };
    let selected = cx.windows().selected_top_frame();
    let frame = cx.windows().create_top_frame(mini, stored)?;
    cx.face_copy(frame, selected)?;
    // gui_default_parameter (pgtkfns.c:1599): each parameter's handler
    // runs on the frame already listed, as `modify-frame-parameters' runs it.
    for &(key, value) in pairs.iter().rev() { handle_frame_parameter(cx, frame, key, value)?; }
    let (column, line) = (char_size(cx, true)?, char_size(cx, false)?);
    let size = |cx: &Leaf<'_>, value: Option<Value>, unit: u32, default: u32| {
        value.and_then(|v| size_param(cx, v, unit, 0)).filter(|&n| n > 0).unwrap_or(default * unit)
    };
    let (width, height) = (lookup(cx, "width"), lookup(cx, "height"));
    let (width, height) = (size(cx, width, column, 80), size(cx, height, line, 36));
    cx.windows().size_top_frame(frame, width, height)?;
    let visibility = lookup(cx, "visibility");
    let icon = cx.intern("icon");
    match visibility {
        Some(Value::NIL) => cx.windows().set_top_frame_visibility(frame, false, false)?,
        Some(v) if v == icon => cx.windows().set_top_frame_visibility(frame, false, true)?,
        _ => {}
    }
    Ok(frame)
}

// The frame reserves no line for a minibuffer window a child frame hosts
// (ledger/divergences VM2-MINI-COMPLETION-LAYER); romacs-complete.el places it.
defsubr! { name = "romacs--host-minibuffer", gnu = "romacs:frame", effect = Global,
fn romacs_host_minibuffer(cx, frame: Value) {
    cx.windows().host_minibuffer(frame)
}}
// The live child frame hosting FRAME's top-level minibuffer, if any.
defsubr! { name = "romacs--minibuffer-host", gnu = "romacs:frame", effect = Reads,
fn romacs_minibuffer_host(cx; optional frame: Value) {
    cx.windows().minibuffer_host(frame)
}}

// frame.c Fdelete_frame: delete_frame's checks, hooks and deletion.
// Descendants are deleted without running theirs (VM2-CHILD-FRAME).
defsubr! { name = "delete-frame", gnu = "frame.c:3150", effect = Global,
fn delete_frame(cx; optional frame: Value, force: Value) -> Step {
    let target = if frame == Value::NIL { cx.windows().decode_live_frame(Value::NIL)? } else { frame };
    if cx.windows().frame_p(target) == Value::NIL { return Err(Fault::Wrong("framep", target)); }
    if cx.windows().frame_live_p(target) == Value::NIL { return Ok(Step::Done(Value::NIL)); }
    if !cx.windows().is_child_frame(target)? {
        check_top_deletable(cx, target, force)?;
        if cx.windows().minibuffer_borrower(target).is_some() {
            return Err(Fault::Error("Attempt to delete a surrogate minibuffer frame".into()));
        }
    }
    run_frame_hook(cx, "delete-frame-functions", target, delete_after_hook, vec![target, force])
}}
/// frame.c delete_frame: at least one other visible or iconified
/// top-level frame must remain, or with FORCE some other frame.
fn check_top_deletable(cx: &mut Leaf<'_>, frame: Value, force: Value) -> std::result::Result<(), Fault> {
    if cx.windows().other_frames(frame, force != Value::NIL)? { return Ok(()); }
    Err(Fault::Error(if force == Value::NIL { "Attempt to delete the sole visible or iconified frame" }
                     else { "Attempt to delete the only frame" }.into()))
}
fn run_frame_hook(cx: &mut Leaf<'_>, hook: &str, frame: Value, then: fn(&mut Leaf<'_>, Value, &[Value]) -> Next, saved: Vec<Value>) -> Next {
    let run = cx.intern("run-hook-with-args");
    if !cx.fboundp(run) { return then(cx, Value::NIL, &saved); }
    let hook = cx.intern(hook);
    Ok(Step::Call { f: run, args: vec![hook, frame], then, saved })
}
fn delete_after_hook(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let (frame, force) = (saved[0], saved[1]);
    // The hook may have deleted the frame already.
    if cx.windows().frame_live_p(frame) == Value::NIL { return Ok(Step::Done(Value::NIL)); }
    if cx.windows().is_child_frame(frame)? {
        cx.windows().delete_frame(frame, force)?;
        return run_frame_hook(cx, "after-delete-frame-functions", frame, deleted, vec![]);
    }
    check_top_deletable(cx, frame, force)?;
    // Don't let the frame remain selected: with `delete-frame-choose-selected'
    // `mru' the most recently used visible frame takes over, as frame.el's
    // `get-mru-frame' finds it, else another visible one, else any other.
    if cx.windows().selected_top_frame() == frame {
        let choose = cx.intern("delete-frame-choose-selected");
        let mru = cx.intern("mru");
        let mru = cx.variable_value(choose)? == Some(mru);
        let next = cx.windows().successor_frame(frame, mru)?;
        cx.windows().select_frame(next, Value::TRUE)?;
    }
    cx.windows().delete_top_frame(frame)?;
    run_frame_hook(cx, "after-delete-frame-functions", frame, deleted, vec![])
}
fn deleted(_: &mut Leaf<'_>, _: Value, _: &[Value]) -> Next { Ok(Step::Done(Value::NIL)) }

// frame.c Fframe_id: the frame's display identity, unique in the session.
defsubr! { name = "frame-id", gnu = "frame.c:345", effect = Reads,
fn frame_id(cx; optional frame: Value) {
    let frame = cx.windows().decode_live_frame(frame)?;
    Ok(Value::integer(cx.windows().frame_display_id(frame)? as i64).unwrap())
}}
defsubr! { name = "frame-parent", gnu = "frame.c:2180", effect = Reads,
fn frame_parent(cx; optional frame: Value) { cx.windows().frame_parent(frame) }}
defsubr! { name = "frame-ancestor-p", gnu = "frame.c:2242", effect = Reads,
fn frame_ancestor_p(cx, ancestor: Value, descendant: Value) { cx.windows().frame_ancestor_p(ancestor, descendant) }}
defsubr! { name = "redirect-frame-focus", gnu = "frame.c:3702", effect = Global,
fn redirect_frame_focus(cx, frame: Value; optional focus_frame: Value) { cx.windows().redirect_frame_focus(frame, focus_frame) }}
defsubr! { name = "frame-focus", gnu = "frame.c:3746", effect = Reads,
fn frame_focus(cx; optional frame: Value) { cx.windows().frame_focus(frame) }}
// frame.c:7042: the flag only matters to an X window manager's map event.
defsubr! { name = "frame--set-was-invisible", gnu = "frame.c:7042", effect = Global,
fn frame_set_was_invisible(cx, frame: Value, was_invisible: Value) {
    cx.windows().decode_live_frame(frame)?;
    Ok(if was_invisible == Value::NIL { Value::NIL } else { Value::TRUE })
}}

// frame.c Fframe_position: a child frame's outer position in its
// parent; the host frame has none on a Wayland display.
defsubr! { name = "frame-position", gnu = "frame.c:4644", effect = Reads,
fn frame_position(cx; optional frame: Value) {
    let (left, top) = cx.windows().child_geometry(frame)?.map_or((0, 0), |g| (g.left, g.top));
    Ok(cx.cons(Value::integer(i64::from(left)).unwrap(), Value::integer(i64::from(top)).unwrap()))
}}
defsubr! { name = "set-frame-position", gnu = "frame.c:4662", effect = Global,
fn set_frame_position(cx, frame: Value, x: Value, y: Value) {
    let frame = cx.windows().decode_live_frame(frame)?;
    let (x, y) = (x.integer_value().ok_or_else(|| Fault::Wrong("fixnump", x))?, y.integer_value().ok_or_else(|| Fault::Wrong("fixnump", y))?);
    if let Some(mut geometry) = cx.windows().child_geometry(frame)? {
        let parent = cx.windows().frame_parent(frame)?;
        let outer = |extent: u32| i64::from(extent + 2 * geometry.border);
        let (pw, ph) = (native(cx, parent, true)?, native(cx, parent, false)?);
        // A negative X or Y counts from the parent's right or bottom edge.
        let place = |n: i64, room: i64| i32::try_from(if n < 0 { room + n } else { n }).unwrap_or(0);
        geometry.left = place(x, i64::from(pw) - outer(geometry.width));
        geometry.top = place(y, i64::from(ph) - outer(geometry.height));
        cx.windows().set_child_geometry(frame, geometry)?;
    }
    Ok(Value::TRUE)
}}
/// Resize FRAME's text area to WIDTH by HEIGHT columns and lines, or
/// pixels with PIXELWISE; nil keeps that extent.
fn resize_frame(cx: &mut Leaf<'_>, frame: Value, width: Option<Value>, height: Option<Value>, pixelwise: bool) -> std::result::Result<(), Fault> {
    let frame = cx.windows().decode_live_frame(frame)?;
    let size = |cx: &mut Leaf<'_>, v: Value, horizontal: bool| -> std::result::Result<u32, Fault> {
        let n = v.integer_value().ok_or_else(|| Fault::Wrong("fixnump", v))?;
        let unit = if pixelwise { 1 } else { char_size(cx, horizontal)? };
        Ok(u32::try_from(n.max(0)).unwrap_or(0) * unit)
    };
    let width = width.map(|v| size(cx, v, true)).transpose()?;
    let height = height.map(|v| size(cx, v, false)).transpose()?;
    if let Some(mut geometry) = cx.windows().child_geometry(frame)? {
        if let Some(width) = width { geometry.width = width; }
        if let Some(height) = height { geometry.height = height; }
        cx.windows().set_child_geometry(frame, geometry)?;
    }
    Ok(())
}
defsubr! { name = "set-frame-size", gnu = "frame.c:4621", effect = Global,
fn set_frame_size(cx, frame: Value, width: Value, height: Value; optional pixelwise: Value) {
    resize_frame(cx, frame, Some(width), Some(height), pixelwise != Value::NIL)?;
    Ok(Value::NIL)
}}
defsubr! { name = "set-frame-width", gnu = "frame.c:4592", effect = Global,
fn set_frame_width(cx, frame: Value, width: Value; optional _pretend: Value, pixelwise: Value) {
    resize_frame(cx, frame, Some(width), None, pixelwise != Value::NIL)?;
    Ok(Value::NIL)
}}
defsubr! { name = "set-frame-height", gnu = "frame.c:4563", effect = Global,
fn set_frame_height(cx, frame: Value, height: Value; optional _pretend: Value, pixelwise: Value) {
    resize_frame(cx, frame, None, Some(height), pixelwise != Value::NIL)?;
    Ok(Value::NIL)
}}
// frame.c:4447-4490: the text area in pixels and in characters, without
// the fringes, the tab bar and the internal border; the total columns and
// lines are the native size's (Romacs draws no scroll bars).
fn text_extent(cx: &mut Leaf<'_>, frame: Value, horizontal: bool, chars: bool) -> super::Out {
    let (width, height) = cx.windows().frame_text_area(frame)?;
    let pixels = if horizontal { width } else { height };
    let unit = if chars { char_size(cx, horizontal)? } else { 1 };
    Ok(Value::integer(i64::from(pixels / unit)).unwrap())
}
defsubr! { name = "frame-text-width", gnu = "frame.c:4475", effect = Reads,
fn frame_text_width(cx; optional frame: Value) { text_extent(cx, frame, true, false) }}
defsubr! { name = "frame-text-height", gnu = "frame.c:4482", effect = Reads,
fn frame_text_height(cx; optional frame: Value) { text_extent(cx, frame, false, false) }}
defsubr! { name = "frame-text-cols", gnu = "frame.c:4447", effect = Reads,
fn frame_text_cols(cx; optional frame: Value) { text_extent(cx, frame, true, true) }}
defsubr! { name = "frame-text-lines", gnu = "frame.c:4454", effect = Reads,
fn frame_text_lines(cx; optional frame: Value) { text_extent(cx, frame, false, true) }}
defsubr! { name = "frame-total-cols", gnu = "frame.c:4461", effect = Reads,
fn frame_total_cols(cx; optional frame: Value) {
    cx.windows().decode_live_frame(frame)?;
    Ok(Value::integer(i64::from(native(cx, frame, true)? / char_size(cx, true)?)).unwrap())
}}
defsubr! { name = "frame-total-lines", gnu = "frame.c:4468", effect = Reads,
fn frame_total_lines(cx; optional frame: Value) {
    cx.windows().decode_live_frame(frame)?;
    Ok(Value::integer(i64::from(native(cx, frame, false)? / char_size(cx, false)?)).unwrap())
}}
defsubr! { name = "window-system", gnu = "frame.c:415", effect = Reads,
fn window_system(cx; optional frame: Value) { cx.windows().window_system(frame) }}
defsubr! { name = "current-message", gnu = "editfns.c:3288", effect = Reads,
fn current_message(cx) { cx.current_message() }}

// Return non-nil if the host can establish that echo sync has nothing to show.
defsubr! { name = "romacs--echo-current-p", gnu = "romacs:echo", effect = Reads,
fn romacs_echo_current_p(cx) {
    Ok(if cx.echo_current() { Value::TRUE } else { Value::NIL })
}}
defsubr! { name = "internal-handle-focus-in", gnu = "keyboard.c:7891", effect = Reads,
fn internal_handle_focus_in(cx, event: Value) {
    // The focus moving to a frame neither the last event's nor selected
    // queues the `switch-frame' read_char reads next.
    let focus_in = cx.intern("focus-in");
    let frame = cx.pair(event).filter(|&(head, _)| head == focus_in).and_then(|(_, rest)| cx.pair(rest)).map(|(frame, _)| frame);
    let Some(frame) = frame.filter(|&frame| cx.windows().frame_p(frame) != Value::NIL) else {
        return Err(Fault::Error("Invalid focus-in event".into()));
    };
    cx.windows().handle_focus_in(frame);
    Ok(Value::NIL)
}}
// keyboard.c read_char's `unread_switch_frame', taken (lisp/vm/keyboard.el).
defsubr! { name = "romacs--take-unread-switch-frame", gnu = "keyboard.c:2683", effect = Global,
fn romacs_take_unread_switch_frame(cx) {
    Ok(cx.windows().take_unread_switch_frame())
}}
// Whether read_char's `unread_switch_frame' holds an event.
defsubr! { name = "romacs--unread-switch-frame-p", gnu = "keyboard.c:2683", effect = Reads,
fn romacs_unread_switch_frame_p(cx) {
    Ok(if cx.windows().unread_switch_frame_pending() { Value::TRUE } else { Value::NIL })
}}
// read_key_sequence's `delayed_switch_frame', left for read_char.
defsubr! { name = "romacs--set-unread-switch-frame", gnu = "keyboard.c:11874", effect = Global,
fn romacs_set_unread_switch_frame(cx, event: Value) {
    cx.windows().set_unread_switch_frame(event);
    Ok(event)
}}
defsubr! { name = "internal-show-cursor", gnu = "dispnew.c:7428", effect = Global,
fn internal_show_cursor(cx, window: Value, show: Value) {
    cx.windows().set_cursor_off(window, show == Value::NIL)?;
    Ok(Value::NIL)
}}
defsubr! { name = "internal-show-cursor-p", gnu = "dispnew.c:7444", effect = Reads,
fn internal_show_cursor_p(cx; optional window: Value) {
    Ok(if cx.windows().cursor_off(window)? { Value::NIL } else { Value::TRUE })
}}

// GNU's internal state when VARIABLE is nil (dispnew.c frame_and_buffer_state).
const FRAME_BUFFER_STATE: &str = "#:vm2-frame-and-buffer-state";

/// The entries dispnew.c records: each frame and its name, then each listed
/// buffer (its name not starting with a space) with its read-only and
/// modified flags; and the count of all live buffers.
fn frame_buffer_entries(cx: &mut Leaf<'_>) -> std::result::Result<(Vec<Value>, usize), Fault> {
    let mut entries = Vec::new();
    let name_key = cx.intern("name");
    let mut frames = cx.windows().frame_list()?;
    while let Some((frame, rest)) = cx.pair(frames) {
        let name = cx.windows().frame_parameter_entries(frame)?.into_iter().find(|(k, _)| *k == name_key).map_or(Value::NIL, |(_, v)| v);
        entries.extend([frame, name]);
        frames = rest;
    }
    let read_only = cx.intern("buffer-read-only");
    let (mut buffers, mut count) = (cx.lifecycle_list(), 0);
    while let Some((buffer, rest)) = cx.pair(buffers) {
        count += 1;
        if !cx.buffer_state(buffer).unwrap().name.as_deref().is_some_and(|name| name.starts_with(' ')) {
            let flag = cx.buffer_local_read(read_only, buffer)?;
            let state = cx.buffer_modification(buffer)?;
            let modified = if state.save_modiff >= state.modiff { Value::NIL }
                else if state.autosave_modiff == state.modiff { cx.intern("autosaved") } else { Value::TRUE };
            entries.extend([buffer, flag, modified]);
        }
        buffers = rest;
    }
    Ok((entries, count))
}

defsubr! { name = "frame-or-buffer-changed-p", gnu = "dispnew.c:7048", effect = Global,
fn frame_or_buffer_changed_p(cx; optional variable: Value) {
    let lambda = cx.intern("lambda");
    let mut state = if variable == Value::NIL {
        match cx.hidden_value(FRAME_BUFFER_STATE) {
            Value::NIL => { let fresh = cx.vector(&[lambda; 20]); cx.set_hidden_value(FRAME_BUFFER_STATE, fresh); fresh }
            state => state,
        }
    } else {
        if cx.kind(variable) != leaf::Kind::Symbol { return Err(Fault::Wrong("symbolp", variable)); }
        cx.variable_value(variable)?.ok_or_else(|| Fault::Signal(cx.intern("void-variable"), cx.cons(variable, Value::NIL)))?
    };
    let (entries, buffers) = frame_buffer_entries(cx)?;
    let old = if cx.kind(state) == leaf::Kind::Vector { Some(cx.vector_values(state)?) } else { None };
    // Unchanged: every entry matches by eq and a lambda follows them.
    if let Some(old) = &old
        && old.len() > entries.len() && old.iter().zip(&entries).all(|(a, b)| a == b) && old[entries.len()] == lambda {
        return Ok(Value::NIL);
    }
    let frame_count = { let mut n = 0; let mut f = cx.windows().frame_list()?; while let Some((_, r)) = cx.pair(f) { n += 1; f = r; } n };
    let needed = 1 + 2 * frame_count + 3 * buffers;
    let size = old.as_ref().map_or(0, Vec::len);
    if old.is_none() || needed > size || needed + 20 < size / 2 {
        state = cx.vector(&vec![lambda; needed + 20]);
        if variable == Value::NIL { cx.set_hidden_value(FRAME_BUFFER_STATE, state); }
        else { cx.variable_set(variable, state)?; }
    }
    for (i, &entry) in entries.iter().enumerate() {
        cx.vector_set(state, Value::integer(i as i64).unwrap(), entry)?;
    }
    for i in entries.len()..cx.vector_len(state)? {
        cx.vector_set(state, Value::integer(i as i64).unwrap(), lambda)?;
    }
    Ok(Value::TRUE)
}}

defsubr! { name = "frame-initial-p", gnu = "terminal.c:482", effect = Reads,
fn frame_initial_p(cx; optional frame: Value) { cx.windows().frame_initial_p(frame) }}

// frame.c:3772 Fframe_after_make_frame: FRAME may run its window change
// functions from now on; Romacs runs none for a frame (VM2-CHILD-FRAME).
defsubr! { name = "frame-after-make-frame", gnu = "frame.c:3772", effect = Global,
fn frame_after_make_frame(cx, frame: Value, made: Value) {
    cx.windows().decode_live_frame(frame)?;
    Ok(made)
}}

// xdisp.c:15013: the lines, or with PIXELWISE the pixels, of FRAME's tab
// bar; a child frame shows none.
defsubr! { name = "tab-bar-height", gnu = "xdisp.c:15013", effect = Reads,
fn tab_bar_height(cx; optional frame: Value, pixelwise: Value) {
    let frame = cx.windows().decode_live_frame(frame)?;
    let lines = if cx.windows().is_child_frame(frame)? { 0 } else { i64::from(cx.windows().tab_bar_lines(frame)) };
    let unit = if pixelwise != Value::NIL { i64::from(char_size(cx, false)?) } else { 1 };
    Ok(Value::integer(lines * unit).unwrap())
}}

// frame.c:4517: FRAME_TOTAL_FRINGE_WIDTH, none on a frame without a
// window system.
defsubr! { name = "frame-fringe-width", gnu = "frame.c:4517", effect = Reads,
fn frame_fringe_width(cx; optional frame: Value) {
    let ([left, right], _) = cx.windows().frame_chrome(frame)?;
    let shown = cx.windows().window_system(frame)? != Value::NIL;
    Ok(Value::integer(if shown { i64::from(left + right) } else { 0 }).unwrap())
}}

// The frame's FRAME_SCROLL_BAR_AREA_WIDTH and _HEIGHT. Romacs draws no
// scroll bars (frame.rs:675), so every live frame's are none.
defsubr! { name = "frame-scroll-bar-width", gnu = "frame.c:frame-scroll-bar-width", effect = Reads,
fn frame_scroll_bar_width(cx; optional frame: Value) {
    cx.windows().decode_live_frame(frame)?;
    Ok(Value::integer(0).unwrap())
}}
defsubr! { name = "frame-scroll-bar-height", gnu = "frame.c:frame-scroll-bar-height", effect = Reads,
fn frame_scroll_bar_height(cx; optional frame: Value) {
    cx.windows().decode_live_frame(frame)?;
    Ok(Value::integer(0).unwrap())
}}

defsubr! { name = "terminal-name", gnu = "terminal.c:517", effect = Reads,
fn terminal_name(cx; optional terminal: Value) {
    let (name, _) = cx.windows().terminal_name(terminal)?;
    Ok(cx.string(&name))
}}
// term.c:2452-2625: decode_tty_terminal is NULL for every VM2 terminal
// but the text terminal a host attached, which is the controlling tty
// and has a type; none suspends or resumes.
defsubr! { name = "controlling-tty-p", gnu = "term.c:2465", effect = Reads,
fn controlling_tty_p(cx; optional terminal: Value) {
    cx.windows().terminal_params(terminal)?;
    Ok(if cx.vm_mut().text_terminal().is_some() { Value::TRUE } else { Value::NIL })
}}
defsubr! { name = "tty-type", gnu = "term.c:2452", effect = Reads,
fn tty_type(cx; optional terminal: Value) {
    cx.windows().terminal_params(terminal)?;
    Ok(match cx.vm_mut().text_terminal() { Some(tty) => cx.string(&tty.tty_type), None => Value::NIL })
}}
defsubr! { name = "suspend-tty", gnu = "term.c:2534", effect = Global,
fn suspend_tty(cx; optional tty: Value) {
    cx.windows().terminal_params(tty)?;
    Err(Fault::Error("Attempt to suspend a non-text terminal device".into()))
}}
defsubr! { name = "resume-tty", gnu = "term.c:2603", effect = Global,
fn resume_tty(cx; optional tty: Value) {
    cx.windows().terminal_params(tty)?;
    Err(Fault::Error("Attempt to resume a non-text terminal device".into()))
}}
// dispnew.c:6807: the initial terminal writes STRING's bytes to stdout;
// a window-system terminal is not a termcap device.
defsubr! { name = "send-string-to-terminal", gnu = "dispnew.c:6807", effect = Global,
fn send_string_to_terminal(cx, string: Value; optional terminal: Value) {
    let (_, initial) = cx.windows().terminal_name(terminal)?;
    let bytes = cx.string_view(string)?.bytes().to_vec();
    if !initial { return Err(Fault::Error("Device 0 is not a termcap terminal device".into())); }
    use std::io::Write;
    // HOST(escape): terminal output: stdout is a send
    let mut out = std::io::stdout().lock();
    // HOST(escape): terminal output: stdout is a send
    out.write_all(&bytes).and_then(|()| out.flush()).map_err(|e| Fault::Error(e.to_string()))?;
    Ok(Value::NIL)
}}
