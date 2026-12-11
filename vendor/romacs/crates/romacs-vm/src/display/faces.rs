//! Face tables, face realization from Lisp lface vectors, and attribute
//! conversion to layout `Face` values.
use crate::{Result, Value, Vm, data::{self, Object}, overlay_order::SortItem};
use romacs_face::{
    Attribute, BoundedDatum, FaceDef, LispGraph, LiveView, NodeView,
    Slot as FaceSlot, Value as FaceValue,
};
use romacs_layout_input::{Face, FaceHandle};

/// The faces a snapshot publishes: `default' first, then what has been
/// shown, realised from the lface vectors the first time something asks
/// (`Vm::named'). A handle means one face for the table's life, and a face
/// change drops the table: the work follows what shows, not what exists.
#[derive(romacs_snapshot::Snapshot)]
pub(crate) struct FaceTable {
    // CELL(Plain)
    pub(super) faces: std::cell::RefCell<Vec<Face>>,
    /// Each name asked for: its handle, or None for no such face.
    // CELL(Plain)
    index: std::cell::RefCell<std::collections::HashMap<String, Option<u32>>>,
    /// Each band's face asked for, then each name shown over it: its handle.
    // CELL(Plain)
    over: std::cell::RefCell<std::collections::HashMap<String, std::collections::HashMap<String, Option<u32>>>>,
    /// The faces merged for text, by content: windows share one index
    /// space, since a band's handle outlives the window text it came with.
    // CELL(Plain)
    merged: std::cell::RefCell<std::collections::HashMap<u64, Vec<u32>>>,
    /// The faces of the face reference lists text and overlays show, by
    /// the lists as data (`Vm::known_face`), for a query, which cannot
    /// make a face.
    // CELL(Plain)
    layered: std::cell::RefCell<std::collections::HashMap<String, u32>>,
    /// The definitions and the buffer's `face-remapping-alist' its faces
    /// realize through (xfaces.c lookup_basic_face, get_lface_attributes).
    // CELL(Plain)
    pub(super) view: std::cell::RefCell<LiveView>,
    /// Which table this is: a window's text is laid out again when its
    /// buffer's remapping makes it another.
    pub(crate) id: u64,
    /// The host row height of its default face (the row floor), once asked.
    // CELL(Plain)
    pub(super) floor: std::cell::Cell<Option<(u64, u32)>>,
    /// The distinct faces each window showing it last showed through it,
    /// by window id (`Vm::note_shown`), and their sum: it keeps room for
    /// twice that (`Vm::table_serves`), which falls as their text leaves view.
    // CELL(Plain)
    shown: std::cell::RefCell<(std::collections::HashMap<u64, usize>, usize)>,
}

impl FaceTable {
    pub(crate) fn face(&self, handle: FaceHandle) -> Face {
        self.faces.borrow()[handle.0 as usize].clone()
    }
    pub(crate) fn faces_borrow(&self) -> std::cell::Ref<'_, [Face]> {
        std::cell::Ref::map(self.faces.borrow(), Vec::as_slice)
    }
    pub(crate) fn len(&self) -> usize {
        self.faces.borrow().len()
    }
    /// That WINDOW shows FACES of this table's faces, or None for none.
    pub(super) fn showing(&self, window: u64, faces: Option<usize>) {
        let (by_window, total) = &mut *self.shown.borrow_mut();
        let old = match faces { Some(faces) => by_window.insert(window, faces), None => by_window.remove(&window) };
        *total = *total - old.unwrap_or(0) + faces.unwrap_or(0);
    }
    /// FACE's handle, made once for equal faces.
    pub(super) fn add(&self, face: Face) -> FaceHandle {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (face.foreground, face.background, &face.family, face.pixel_size.to_bits(), face.weight, face.italic, face.width, face.decor).hash(&mut hasher);
        let mut merged = self.merged.borrow_mut();
        let bucket = merged.entry(hasher.finish()).or_default();
        let mut faces = self.faces.borrow_mut();
        if let Some(&known) = bucket.iter().find(|&&i| faces[i as usize] == face) { return FaceHandle(known); }
        faces.push(face);
        bucket.push(faces.len() as u32 - 1);
        FaceHandle(faces.len() as u32 - 1)
    }
}

/// A face table's id as the caches and the display code using the table
/// hold it, counted: `DisplayState` keeps the table while anything holds
/// its id, so a table a face change let go stays the same table for the
/// code still using it (a publication's Lisp, a nested frame). Only the id
/// is shared, never the table, which `DisplayState` alone owns.
#[derive(Clone, Debug, romacs_snapshot::Snapshot)]
pub(crate) struct TableRef {
    pub(super) id: std::sync::Arc<u64>,
}

impl TableRef {
    pub(crate) fn id(&self) -> u64 {
        *self.id
    }
    /// Whether anything but `DisplayState`'s own ref holds the table.
    pub(super) fn held(&self) -> bool {
        std::sync::Arc::strong_count(&self.id) > 1
    }
}

/// More faces than a screen shows in a long while: a table past this, and
/// past twice what a window showed through it, is dropped, so one that
/// outlives many distinct merged faces stays small, and one a screen of
/// more faces than this fills is not made again at each redisplay
/// (`Vm::table_serves').
const FACE_TABLE_LIMIT: usize = 4096;

/// A window's faces: its table's, given with each use, with the window's
/// own `default' where a terminal gives it one.
#[derive(Clone, romacs_snapshot::Snapshot)]
pub(crate) struct WindowFaces {
    pub(super) default: Face,
}

impl WindowFaces {
    pub(super) fn new(table: &FaceTable) -> WindowFaces {
        WindowFaces { default: table.face(FaceHandle(0)) }
    }
    pub(super) fn get(&self, table: &FaceTable, handle: FaceHandle) -> Face {
        if handle.0 == 0 { self.default.clone() } else { table.face(handle) }
    }
    /// The list a snapshot carries.
    pub(super) fn published(&self, table: &FaceTable) -> Vec<Face> {
        let mut faces = table.faces.borrow().clone();
        faces[0] = self.default.clone();
        faces
    }
}

/// A face overlay over a span: its sort item, its bytes and its `face'.
pub(crate) type FaceOverlay = (SortItem, usize, usize, Value);

/// The faces of OVERLAYS covering AT, the highest priority first, and
/// the first byte after AT, at most END, where one starts or ends.
pub(crate) fn overlay_layers(overlays: &[FaceOverlay], end: usize, at: usize) -> (Vec<Value>, usize) {
    let mut next = end.max(at + 1);
    let mut covering = Vec::new();
    for &(item, start, end, face) in overlays {
        if at < start {
            next = next.min(start);
        } else if at < end {
            next = next.min(end);
            covering.push((item, face));
        }
    }
    if covering.len() < 2 { return (covering.into_iter().map(|(_, face)| face).filter(|&face| face != Value::NIL).collect(), next); }
    let layers = crate::overlay_order::sort_overlays(covering, |o| o.0).into_iter().rev()
        .map(|(_, face)| face).filter(|&face| face != Value::NIL).collect();
    (layers, next)
}

pub(super) struct Graph<'a>(pub(super) &'a Vm);

impl LispGraph for Graph<'_> {
    type Node = u64;
    fn view(&self, n: u64) -> NodeView<'_, u64> {
        let v = Value(n);
        if v == Value::NIL {
            return NodeView::Nil;
        }
        if v == Value::TRUE {
            return NodeView::T;
        }
        if let Some(i) = v.integer_value() {
            return NodeView::Int(i);
        }
        if let Some(s) = self.0.source_string_if(v) {
            return NodeView::Str(s);
        }
        if self.0.str_view(v).is_some() {
            return NodeView::Other("not-unicode-string");
        }
        if v.tag() == 7 {
            let i = v.payload() as usize;
            if i > 0
                && !self.0.generated_slots.contains_key(&(i - 1))
                && let Some(s) = self.0.symbol_names.get(i - 1)
            {
                return NodeView::Symbol(s);
            }
        }
        if let Ok((a, b)) = self.0.cons_pair(v) {
            return NodeView::Cons(a.0, b.0);
        }
        if let Some(Object::Float(f)) = self.0.object_if(v) {
            return NodeView::Float(*f);
        }
        NodeView::Other("unsupported face datum")
    }
}

impl Vm {
    /// The handle TABLE holds for the face references LAYERS (no nil
    /// among them), as `layered_face' makes it, or None while it holds
    /// none: a lookup that realizes nothing, for a query reading faces
    /// while TABLE's rows are lent to it (`layout_view::ViewFaces`).
    pub(crate) fn known_face(&self, table: &FaceTable, layers: &[Value]) -> Option<FaceHandle> {
        if layers.is_empty() { return Some(FaceHandle(0)); }
        if let [one] = layers && let NodeView::Symbol(name) = Graph(self).view(one.0) {
            return table.index.borrow().get(name).map(|known| FaceHandle(known.unwrap_or(0)));
        }
        match self.layers_key(layers) {
            Some(key) => table.layered.borrow().get(&key).map(|&handle| FaceHandle(handle)),
            None => Some(FaceHandle(0)),
        }
    }
    /// Make in TABLE the face `known_face' lacked for LAYERS.
    pub(crate) fn realize_face(&self, table: &FaceTable, layers: &[Value]) {
        if let [one] = layers && let NodeView::Symbol(name) = Graph(self).view(one.0) {
            self.named(table, name);
        } else if let Some(key) = self.layers_key(layers) {
            let handle = self.layers_face(table, layers);
            table.layered.borrow_mut().insert(key, handle.0);
        }
    }
    /// LAYERS' face references as data, the key `known_face' finds their
    /// face by: None where one is no face reference.
    fn layers_key(&self, layers: &[Value]) -> Option<String> {
        use std::fmt::Write;
        let graph = Graph(self);
        let mut key = String::new();
        for layer in layers {
            let datum = BoundedDatum::from_graph(&graph, layer.0).ok()?;
            let _ = write!(key, "{:?}\u{1}", *datum);
        }
        Some(key)
    }
    /// The face of the face references LAYERS (one, or several, the
    /// first taking precedence), made in TABLE; the default's handle where
    /// they make no face.
    pub(super) fn layers_face(&self, table: &FaceTable, layers: &[Value]) -> FaceHandle {
        let graph = Graph(self);
        let datum = match layers {
            [one] => BoundedDatum::from_graph(&graph, one.0).ok(),
            _ => layers.iter().map(|v| BoundedDatum::from_graph(&graph, v.0).ok().map(|d| (*d).clone())).collect::<Option<Vec<_>>>()
                .and_then(|items| BoundedDatum::new(&romacs_face::Datum::List(items)).ok()),
        };
        datum.and_then(|datum| romacs_face::remap::parse_face_ref(&datum).ok())
            .and_then(|face_ref| face_of_attrs(&self.realized_ref(table, &face_ref), "merged face").ok())
            .map_or(FaceHandle(0), |face| table.add(face))
    }
    /// The row of FACES for a `face' property VALUE: a face symbol's own
    /// row, and for a list of faces or an attribute list a row merged as
    /// GNU's C merges them (xfaces.c merge_face_ref), added once per value
    /// to FACES and MERGED. What the display cannot realize shows as default.
    pub(super) fn face_handle(&self, table: &FaceTable,
                              merged: &mut std::collections::HashMap<u64, FaceHandle>, value: Value) -> FaceHandle {
        let graph = Graph(self);
        match graph.view(value.0) {
            NodeView::Symbol(name) => return self.named(table, name).unwrap_or(FaceHandle(0)),
            NodeView::Cons(..) => {}
            _ => return FaceHandle(0),
        }
        if let Some(&handle) = merged.get(&value.0) { return handle; }
        let handle = self.layers_face(table, &[value]);
        merged.insert(value.0, handle);
        handle
    }
    /// The frame whose faces the display paints: a child frame shows its
    /// top-level frame's (VM2-CHILD-FRAME), and the selected frame's
    /// top-level frame is the one painted.
    fn painted_frame(&self) -> Value {
        self.selected_top_frame()
    }
    /// The lface vector FACE paints from, without touching the tables.
    fn painted_lface(&self, face: Value) -> Option<Value> {
        let tables = self.names.get("#:vm2-frame-face-tables").map(|&slot| self.var(slot))?;
        let local = self.eq_hash_get(tables, self.painted_frame())?;
        self.eq_hash_get(local, face)
    }
    /// The definition the lface vector LFACE of the face NAME holds. A value
    /// the model cannot represent stays in Lisp and is reported, never
    /// signalled.
    fn lface_definition(&self, name: &str, lface: Value) -> FaceDef {
        use crate::prim::FaceKeys;
        let keys: FaceKeys = self.face_keys;
        let mut def = FaceDef::default();
        let Some(data::Object::Vector(slots)) = self.object_if(lface) else { return def };
        for (index, keyword) in romacs_face::registry::LFACE_ATTRIBUTES.iter().enumerate() {
            let Some(&value) = slots.get(index + 1) else { continue };
            if value == keys.unspecified || value == keys.ignore_defface { continue; }
            // faces.el gives a frame without a window system the terminal's
            // own colours; these realize as the base colours.
            if self.str_view(value).is_some_and(|v| matches!(v.bytes(), b"unspecified-fg" | b"unspecified-bg")) { continue; }
            let is_height = *keyword == ":height" && value.integer_value().is_none() && !matches!(self.object_if(value), Some(data::Object::Float(_)));
            let datum = if is_height {
                match self.display_state.face_heights.get(name) {
                    Some(height) => BoundedDatum::parse(&height.to_string()),
                    None => continue,
                }
            } else { BoundedDatum::from_graph(&Graph(self), value.0) };
            let set = datum.map_err(|error| error.to_string())
                .and_then(|datum| def.set(name, keyword, &datum).map_err(|error| error.to_string()));
            if let Err(error) = set { self.display_state.diagnostics.borrow_mut().push(format!("face {name} {keyword}: {error}")); }
        }
        if name == "default" { def.reset_default(); }
        def
    }
    /// Give VIEW the faces NAMES and all they inherit, read from the lface
    /// vectors. What is known already is not read again.
    pub(super) fn define_faces(&self, view: &mut LiveView, names: Vec<std::sync::Arc<str>>) {
        let mut work = names;
        while let Some(name) = work.pop() {
            if view.known(&name) { continue; }
            let symbol = self.names.get(&*name).map(|&slot| Value::reference(slot + 1, 7));
            let alias = symbol.and_then(|s| self.symbol_property(s, self.face_keys.face_alias).ok()).filter(|&v| v != Value::NIL);
            if let Some(alias) = alias.and_then(|a| match Graph(self).view(a.0) { NodeView::Symbol(target) => Some(std::sync::Arc::<str>::from(target)), _ => None }) {
                view.alias(name, alias.clone());
                work.push(alias);
                continue;
            }
            match symbol.and_then(|s| self.painted_lface(s)) {
                Some(lface) => {
                    let def = self.lface_definition(&name, lface);
                    work.extend(def.inherit().unwrap_or(&[]).iter().cloned());
                    view.define(name, Some(def));
                }
                None => {
                    // What a VM without faces.el paints: its two basic faces.
                    let def = match &*name {
                        "default" => { let mut def = FaceDef::default(); def.reset_default(); Some(def) }
                        "mode-line" => {
                            let mut def = FaceDef::default();
                            let colour = BoundedDatum::parse("\"#303030\"").expect("a colour");
                            def.set("mode-line", ":background", &colour).expect("a colour");
                            Some(def)
                        }
                        _ => None,
                    };
                    view.define(name, def);
                }
            }
        }
    }
    /// A table of `default' under REMAP, the face height rounded as a font
    /// rounds it first where ROUNDED: relative heights in a remapping
    /// multiply what the frame shows (font.c POINT_TO_PIXEL, PIXEL_TO_POINT).
    pub(super) fn face_table_for(&self, id: u64, remap: &std::sync::Arc<romacs_face::Remap>, rounded: bool) -> Result<FaceTable> {
        let mut view = LiveView::new(&self.display_state.base);
        let mut names = remap.names();
        names.push("default".into());
        self.define_faces(&mut view, names);
        if rounded {
            view.bind(&romacs_face::Remap::empty()).map_err(|e| e.to_string())?;
            if let FaceSlot::Set(FaceValue::Height(romacs_face::Height::Absolute(height))) = view.realize("default").get(Attribute::Height) {
                let pixels = ((*height as f64 / 10.0) * 96.0 / 72.0 + 0.5).floor();
                let realized = (pixels * 10.0 * 72.0 / 96.0 + 0.5).floor() as i64;
                if realized != *height {
                    let mut def = romacs_face::FaceSource::def(&view, "default").cloned().unwrap_or_default();
                    if let Ok(value) = BoundedDatum::parse(&realized.to_string()) && def.set("default", ":height", &value).is_ok() {
                        view.define("default".into(), Some(def));
                    }
                }
            }
        }
        // A remapping that cannot bind paints as none (VM2-FACE-REMAP).
        if view.bind(remap).is_err() { view.bind(&romacs_face::Remap::empty()).map_err(|e| e.to_string())?; }
        let default = face_of_attrs(&view.realize("default"), "default")?;
        Ok(FaceTable {
            faces: std::cell::RefCell::new(vec![default]),
            index: std::cell::RefCell::new(std::iter::once(("default".to_owned(), Some(0))).collect()),
            over: Default::default(),
            merged: Default::default(),
            layered: Default::default(),
            view: std::cell::RefCell::new(view),
            id,
            floor: Default::default(),
            shown: std::cell::RefCell::default(),
        })
    }
    /// The handle of the face NAME in TABLE, realised the first time
    /// something shows it; None for no such face, and the default row for
    /// one that sets nothing.
    pub(crate) fn named(&self, table: &FaceTable, name: &str) -> Option<FaceHandle> {
        if let Some(known) = table.index.borrow().get(name) { return known.map(FaceHandle); }
        let handle = {
            let mut view = table.view.borrow_mut();
            self.define_faces(&mut view, vec![name.into()]);
            if !view.contains(name) { None }
            else if view.blank(name) { Some(0) }
            else {
                face_of_attrs(&view.realize(name), name).ok().map(|face| {
                    let mut faces = table.faces.borrow_mut();
                    faces.push(face);
                    faces.len() as u32 - 1
                })
            }
        };
        table.index.borrow_mut().insert(name.to_owned(), handle);
        handle.map(FaceHandle)
    }
    /// The handle of the face NAME for text in a band of the face BASE,
    /// which gives what NAME leaves unset; None where BASE shows as it is:
    /// no such face, or one that sets nothing.
    pub(crate) fn band_face(&self, table: &FaceTable, name: &str, base: &str) -> Option<FaceHandle> {
        self.named(table, name).filter(|handle| handle.0 != 0 || name == "default")?;
        if let Some(known) = table.over.borrow().get(base).and_then(|names| names.get(name)) { return known.map(FaceHandle); }
        let face = {
            let mut view = table.view.borrow_mut();
            self.define_faces(&mut view, vec![base.into()]);
            face_of_attrs(&view.realize_over(name, base), name).ok()
        };
        let handle = face.map(|face| table.add(face).0);
        table.over.borrow_mut().entry(base.to_owned()).or_default().insert(name.to_owned(), handle);
        handle.map(FaceHandle)
    }
    /// FACE_REF's face in TABLE, its faces read first.
    pub(super) fn realized_ref(&self, table: &FaceTable, face_ref: &romacs_face::FaceRef) -> romacs_face::Attrs {
        let mut view = table.view.borrow_mut();
        self.define_faces(&mut view, face_ref.names());
        view.realize_ref(face_ref)
    }
    /// The face table TABLE names.
    pub(crate) fn face_table(&self, table: &TableRef) -> &FaceTable {
        self.display_state.table(table)
    }
    /// Whether TABLE takes more faces: it is under its limit or twice what
    /// its windows show (`FaceTable::shown`), or rows kept for the
    /// redisplay under way show in it (`shown_rows').
    fn table_serves(&self, table: &TableRef) -> bool {
        let faces = self.display_state.table(table);
        faces.len() < FACE_TABLE_LIMIT || faces.len() < 2 * faces.shown.borrow().1
            || self.display_state.walks.values().any(|walk| walk.shows_in(table))
    }
    /// Note how many distinct faces of its table WINDOW's whole text SHOWN
    /// shows, and that it shows none of any other table's
    /// (`FaceTable::shown`).
    pub(super) fn note_shown(&self, window: u64, shown: &super::ShownText) {
        let faces: std::collections::HashSet<u32> = shown.text.face_runs.iter().map(|run| run.face.0).collect();
        for (own, table) in &self.display_state.tables {
            table.showing(window, (own.id() == shown.table.id()).then_some(faces.len()));
        }
    }
    /// The faces shown so far, with no remapping.
    pub(crate) fn display_faces(&mut self) -> Result<TableRef> {
        if let Some(table) = &self.display_state.face_table {
            if self.table_serves(table) { return Ok(table.clone()); }
        }
        self.display_state.table_ids += 1;
        let id = self.display_state.table_ids;
        let table = self.face_table_for(id, &romacs_face::Remap::empty(), false)?;
        let table = self.display_state.adopt(table);
        if let Some(full) = self.display_state.face_table.replace(table.clone()) { self.display_state.release(full); }
        Ok(table)
    }
    /// The faces WINDOW shows BUFFER in: the plain table, or with the
    /// buffer's `face-remapping-alist' one realized through it (xfaces.c
    /// lookup_basic_face and get_lface_attributes remap every face, the
    /// default one included), its `:filtered' faces as WINDOW's parameters
    /// select them (filter_face_ref).  Realized once per face revision,
    /// remapping and filter values, not per redisplay.
    pub(crate) fn display_faces_for(&mut self, window: Value, buffer: Value) -> Result<TableRef> {
        let alist = self.buffer_known(buffer, crate::known::Known::FaceRemappingAlist)?;
        if alist == Value::NIL || alist == Value::UNBOUND { return self.plain_faces_for(buffer); }
        // A remapping the faces cannot read paints as none (VM2-FACE-REMAP).
        let Ok(datum) = BoundedDatum::from_graph(&Graph(self), alist.0) else { return self.plain_faces_for(buffer) };
        let Ok(remap) = romacs_face::Remap::from_alist(&datum) else { return self.plain_faces_for(buffer) };
        let parameters = remap.filter_parameters();
        let values: Vec<Option<romacs_face::Datum>> = parameters.iter().map(|name| self.window_parameter_datum(window, name)).collect();
        let revision = self.display_state.face_revision;
        if let Some(at) = self.display_state.remapped.iter().position(|(r, d, v, _)| *r == revision && *d == datum && *v == values) {
            let table = self.display_state.remapped[at].3.clone();
            if self.table_serves(&table) { return Ok(table); }
            let (.., full) = self.display_state.remapped.remove(at);
            self.display_state.release(full);
        }
        // evaluate_face_filter compares with EQ: only a symbol, a fixnum, nil or
        // t can be the window's own value; a string or list never is (another
        // object), however equal.
        let eq = |a: &romacs_face::Datum, b: &romacs_face::Datum| a == b && matches!(a,
            romacs_face::Datum::Nil | romacs_face::Datum::T | romacs_face::Datum::Int(_) | romacs_face::Datum::Symbol(_));
        let remap = if parameters.is_empty() { remap } else {
            remap.for_window(&|name, value| parameters.iter().position(|p| &**p == name).and_then(|i| values[i].as_ref()).is_some_and(|v| eq(v, value)))
        };
        self.display_state.table_ids += 1;
        let table = self.face_table_for(self.display_state.table_ids, &remap, true)?;
        let table = self.display_state.adopt(table);
        self.display_state.remapped.insert(0, (revision, datum, values, table.clone()));
        for (.., old) in self.display_state.remapped.split_off(8.min(self.display_state.remapped.len())) {
            self.display_state.release(old);
        }
        Ok(table)
    }
    /// BUFFER's faces with no remapping: the shared table, or a terminal's
    /// own, since any colour a program prints makes a row there.
    fn plain_faces_for(&mut self, buffer: Value) -> Result<TableRef> {
        let Some(session) = self.buffer_state(buffer).ok().and_then(|state| state.terminal) else {
            return self.display_faces();
        };
        if let Some(table) = self.display_state.terminal_tables.get(&session)
            && self.table_serves(table) {
            return Ok(table.clone());
        }
        self.display_state.table_ids += 1;
        let table = self.face_table_for(self.display_state.table_ids, &romacs_face::Remap::empty(), false)?;
        let table = self.display_state.adopt(table);
        if let Some(full) = self.display_state.terminal_tables.insert(session, table.clone()) { self.display_state.release(full); }
        Ok(table)
    }
    /// SESSION no longer shows in BUFFER, which may be dead.
    pub(crate) fn terminal_ended(&mut self, session: u64, buffer: Value) {
        if let Ok(state) = self.buffer_state_mut(buffer) { state.terminal = None; }
        if let Some(table) = self.display_state.terminal_tables.remove(&session) { self.display_state.release(table); }
    }
    /// The current buffer's default face in WINDOW where its
    /// `face-remapping-alist' remaps faces, else None.
    pub(crate) fn remapped_default_face(&mut self, window: Value) -> Result<Option<Face>> {
        let buffer = self.buffer_cell();
        let alist = self.buffer_known(buffer, crate::known::Known::FaceRemappingAlist)?;
        if alist == Value::NIL || alist == Value::UNBOUND { return Ok(None); }
        let table = self.display_faces_for(window, buffer)?;
        Ok(Some(self.display_state.table(&table).face(FaceHandle(0))))
    }
    /// The faces of WINDOW's buffer, as `display_faces_for'.
    pub(crate) fn window_faces(&mut self, window: Value) -> Result<TableRef> {
        let buffer = self.window(window)?.buffer;
        self.display_faces_for(window, buffer)
    }
    /// The faces of the current buffer in WINDOW, else the selected window.
    pub(super) fn current_faces(&mut self, window: Option<Value>) -> Result<TableRef> {
        let window = match window { Some(window) => window, None => self.selected_window_value()? };
        let buffer = self.buffer_cell();
        self.display_faces_for(window, buffer)
    }
    /// WINDOW's parameter NAME's value, as a face filter compares it.
    fn window_parameter_datum(&self, window: Value, name: &str) -> Option<romacs_face::Datum> {
        let w = self.window(window).ok()?;
        let (_, value) = w.parameters.iter().find(|(key, _)| matches!(Graph(self).view(key.0), NodeView::Symbol(n) if n == name))?;
        BoundedDatum::from_graph(&Graph(self), value.0).ok().map(|d| (*d).clone())
    }
    pub(super) fn snapshot_face(&self, name: &str) -> Result<Face> {
        let fresh;
        let table = match &self.display_state.face_table {
            Some(table) => self.display_state.table(table),
            None => { fresh = self.face_table_for(0, &romacs_face::Remap::empty(), false)?; &fresh }
        };
        self.named(table, name).map(|handle| table.face(handle)).ok_or_else(|| "unknown face".into())
    }
}

/// The display's face for realized ATTRS of the face NAME.
/// The box a face's `:box' value draws, as xfaces.c realize_gui_face reads
/// it: N (t is 1), N pixels high above and below and |N| wide at the
/// sides; (VWIDTH . HWIDTH), the sides' and the top and bottom's own; a
/// colour, 1 pixel in it; a plist of `:line-width' (either form), `:color'
/// and `:style' (`released-button', `pressed-button', or `flat-button', a
/// line in the face's BACKGROUND unless `:color' gives one).  Widths are
/// GNU's, limited to 1000.
fn face_box(slot: &FaceSlot, background: [u8; 3]) -> Option<romacs_layout_input::BoxLine> {
    use romacs_face::Datum;
    use romacs_layout_input::BoxLine;
    let named = |name: &str| romacs_display_protocol::x11_color_value(name).map(|(r, g, b)| [r, g, b]);
    let width = |n: i64| n.clamp(-1000, 1000) as i16;
    // A scalar width: |N| at the sides, N above and below.
    let scalar = |n: i64| (width(n).saturating_abs(), width(n));
    let pair = |head: &[Datum], tail: &Datum| match (head, tail) {
        ([Datum::Int(v)], Datum::Int(h)) => Some((width(*v), width(*h))),
        _ => None,
    };
    let line = |(vertical, horizontal): (i16, i16)| BoxLine { vertical, horizontal, color: None, style: 1 };
    let boxed = match slot {
        FaceSlot::Set(FaceValue::Int(n)) if *n != 0 => line(scalar(*n)),
        FaceSlot::Set(FaceValue::Str(name)) => BoxLine { color: named(name), ..line((1, 1)) },
        FaceSlot::Set(FaceValue::Structured(datum)) => match &**datum {
            Datum::Dotted(head, tail) => line(pair(head, tail)?),
            Datum::List(items) => {
                let mut boxed = line((1, 1));
                let mut flat = false;
                for item in items.chunks(2) {
                    match item {
                        [Datum::Symbol(key), Datum::Int(n)] if &**key == ":line-width" => {
                            (boxed.vertical, boxed.horizontal) = scalar(*n);
                        }
                        [Datum::Symbol(key), Datum::Dotted(head, tail)] if &**key == ":line-width" => {
                            if let Some(widths) = pair(head, tail) { (boxed.vertical, boxed.horizontal) = widths; }
                        }
                        [Datum::Symbol(key), Datum::Str(name)] if &**key == ":color" => boxed.color = named(name),
                        [Datum::Symbol(key), Datum::Symbol(style)] if &**key == ":style" => match &**style {
                            "released-button" => boxed.style = 2,
                            "pressed-button" => boxed.style = 3,
                            "flat-button" => flat = true,
                            _ => {}
                        },
                        _ => {}
                    }
                }
                // A flat button is a plain line, in the background unless
                // its colour is given.
                if flat { boxed.style = 1; boxed.color = boxed.color.or(Some(background)); }
                boxed
            }
            _ => line((1, 1)),
        },
        _ => return None,
    };
    (boxed.vertical != 0 || boxed.horizontal != 0).then_some(boxed)
}

pub(super) fn decorated(face: &Face) -> bool {
    face.decor != romacs_layout_input::Decor::default()
}

/// The line a face's `:underline' (UNDERLINE), `:overline' or
/// `:strike-through' value draws, as xfaces.c realize_gui_face reads it:
/// t, the face's foreground; a colour, that colour; for an underline a
/// plist of `:color' (a colour, or `foreground-color') and `:style'
/// (`line', `double-line', `wave', `dots', `dashes').  An unknown colour
/// is the foreground, as GNU's is when it cannot be loaded.
fn face_line(slot: &FaceSlot, underline: bool) -> Option<romacs_layout_input::Line> {
    use romacs_layout_input::Line;
    let named = |name: &str| romacs_display_protocol::x11_color_value(name).map(|(r, g, b)| [r, g, b]);
    match slot {
        FaceSlot::Set(FaceValue::Bool(true)) => Some(Line { style: 1, color: None, position: None }),
        FaceSlot::Set(FaceValue::Str(name)) => Some(Line { style: 1, color: named(name), position: None }),
        FaceSlot::Set(FaceValue::Structured(datum)) if underline => {
            let romacs_face::Datum::List(items) = &**datum else { return Some(Line { style: 1, color: None, position: None }) };
            let (mut style, mut color, mut position) = (1, None, None);
            for pair in items.chunks(2) {
                match pair {
                    [romacs_face::Datum::Symbol(key), romacs_face::Datum::Str(name)] if &**key == ":color" => color = named(name),
                    [romacs_face::Datum::Symbol(key), romacs_face::Datum::Symbol(value)] if &**key == ":style" => {
                        style = match &**value { "double-line" => 2, "wave" => 3, "dots" => 4, "dashes" => 5, _ => 1 };
                    }
                    // `:position t' puts it at the descent line, N that many
                    // pixels above it.
                    [romacs_face::Datum::Symbol(key), romacs_face::Datum::T] if &**key == ":position" => position = Some(0),
                    [romacs_face::Datum::Symbol(key), romacs_face::Datum::Int(n)] if &**key == ":position" =>
                        position = Some((*n).clamp(0, i64::from(u16::MAX)) as u16),
                    _ => {}
                }
            }
            Some(Line { style, color, position })
        }
        FaceSlot::Set(FaceValue::Structured(_)) => Some(Line { style: 1, color: None, position: None }),
        _ => None,
    }
}

/// THEME with its `default' face's height the point size of the font it
/// opens, as GNU's frame keeps it (xfaces.c set_lface_from_font: a height of
/// 140 opens 19 pixels at 96 dpi, which is 143): the height a remapping's
/// relative `:height' scales (text-scale-mode, face-remap-add-relative).
pub(super) fn face_of_attrs(attrs: &romacs_face::Attrs, name: &str) -> Result<Face> {
    let string = |a| match attrs.get(a) {
        FaceSlot::Set(FaceValue::Str(s)) => Ok(s.to_string()),
        _ => Err("face string required".to_owned()),
    };
    let color = |a| -> Result<[u8; 3]> {
        let s = string(a)?;
        let (red, green, blue) = romacs_display_protocol::x11_color_value(&s)
            .ok_or_else(|| format!("invalid face colour {s:?} for {name}"))?;
        Ok([red, green, blue])
    };
    let size = match attrs.get(Attribute::Height) {
        FaceSlot::Set(FaceValue::Height(romacs_face::Height::Absolute(h))) => {
            *h as f32 * 96.0 / 720.0
        }
        _ => return Err("absolute face height required".into()),
    };
    let symbol = |a| match attrs.get(a) { FaceSlot::Set(FaceValue::Symbol(s)) => Some(s.to_string()), _ => None };
    // xfaces.c realize_gui_face: inverse video swaps the realised colours.
    let inverse = matches!(attrs.get(Attribute::InverseVideo), FaceSlot::Set(FaceValue::Bool(true)));
    let (foreground, background) = (color(Attribute::Foreground)?, color(Attribute::Background)?);
    let (foreground, background) = if inverse { (background, foreground) } else { (foreground, background) };
    let decor = romacs_layout_input::Decor {
        underline: face_line(attrs.get(Attribute::Underline), true),
        overline: face_line(attrs.get(Attribute::Overline), false),
        strike: face_line(attrs.get(Attribute::StrikeThrough), false),
        boxed: face_box(attrs.get(Attribute::Box), background),
    };
    Ok(Face {
        decor,
        foreground,
        background,
        family: string(Attribute::Family)?,
        pixel_size: size,
        weight: symbol(Attribute::Weight).map_or(400, |w| romacs_face::attr::css_weight(&w)),
        italic: symbol(Attribute::Slant).is_some_and(|s| matches!(s.as_str(), "italic" | "i" | "ot" | "oblique" | "o")),
        width: symbol(Attribute::Width).map_or(5, |w| romacs_face::attr::width_class(&w)),
    })
}

#[cfg(test)]
mod table_tests {
    use super::{FACE_TABLE_LIMIT, Face, FaceHandle, TableRef, Vm};

    /// Distinct faces added to TABLE until it holds N.
    fn fill(vm: &Vm, table: &TableRef, n: usize) {
        let faces = vm.face_table(table);
        let default = faces.face(FaceHandle(0));
        for i in faces.len()..n {
            let [_, a, b, c] = u32::try_from(i).unwrap_or(u32::MAX).to_be_bytes();
            faces.add(Face { foreground: [a, b, c], ..default.clone() });
        }
    }

    /// A screen of more faces than the limit realizes them once, not at
    /// each redisplay: the table it filled serves on while a window shows
    /// them, until it holds twice what shows; once that text leaves view,
    /// the table goes.
    #[test]
    fn a_full_table_serves_while_a_window_shows_its_faces() {
        let mut vm = Vm::new();
        vm.set_gc_stress(0);
        let dense = FACE_TABLE_LIMIT + 1;
        let table = vm.display_faces().unwrap();
        fill(&vm, &table, dense);
        vm.face_table(&table).showing(1, Some(dense));
        assert_eq!(vm.display_faces().unwrap().id(), table.id(), "a screen's worth past the limit stays");
        fill(&vm, &table, 2 * dense);
        let next = vm.display_faces().unwrap();
        assert_ne!(next.id(), table.id(), "twice a screen's worth goes");
        fill(&vm, &next, dense);
        vm.face_table(&next).showing(1, Some(dense));
        assert_eq!(vm.display_faces().unwrap().id(), next.id(), "the dense text still shows");
        vm.face_table(&next).showing(1, Some(2));
        assert_ne!(vm.display_faces().unwrap().id(), next.id(), "a plain text in its place lets it go");
    }

    /// A face change lets the cached tables go: one nothing holds goes at once;
    /// one display code still holds stays the same table until it lets go, then
    /// goes when the next table is made (lanes/s2-send S8d).
    #[test]
    fn a_face_table_lives_while_held_and_no_longer() {
        let mut vm = Vm::new();
        vm.set_gc_stress(0);
        let unheld = vm.display_faces().unwrap().id();
        vm.display_state.faces_changed();
        assert!(!vm.display_state.tables.iter().any(|(own, _)| own.id() == unheld), "a table nothing holds goes with the cache");
        let held = vm.display_faces().unwrap();
        let handle = vm.named(vm.face_table(&held), "default").unwrap();
        vm.display_state.faces_changed();
        assert_eq!(vm.face_table(&held).face(handle), vm.face_table(&held).face(FaceHandle(0)), "the held table stays itself");
        let id = held.id();
        drop(held);
        let next = vm.display_faces().unwrap();
        assert_ne!(next.id(), id);
        assert!(!vm.display_state.tables.iter().any(|(own, _)| own.id() == id), "let go, it goes when the next table is made");
        // However often faces change between frames, only what is held stays.
        drop(next);
        for _ in 0..100 {
            let _table = vm.display_faces().unwrap();
            vm.display_state.faces_changed();
        }
        assert_eq!((vm.display_state.tables.len(), vm.display_state.retired.len()), (1, 1), "only the last, held as faces changed");
        let _next = vm.display_faces().unwrap();
        assert_eq!((vm.display_state.tables.len(), vm.display_state.retired.len()), (1, 0), "the next table reaps it");
    }
}
