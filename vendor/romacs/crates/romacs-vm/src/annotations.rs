//! Lisp annotation resolution. Raw per-key presence remains a storage concern.
use crate::{coordinates::*, data::Object, properties::{Key, Plist}, store_val::{StorePool, StoreVal, key_from_store, store_key}, *};

/// Where one character's properties are: nowhere (`None`) or a store `PropSet`.
pub(super) struct Place<'a>(Option<(&'a romacs_store::PropSet<StoreVal>, &'a StorePool)>);

impl<'a> Place<'a> {
    fn plain() -> Self { Self(None) }
    fn store(set: Option<&'a romacs_store::PropSet<StoreVal>>, pool: &'a StorePool) -> Self {
        Self(set.map(|s| (s, pool)))
    }
    /// The character's properties, newest first.
    fn pairs(&self) -> Vec<(Key, Value)> {
        self.0.map_or_else(Vec::new, |(set, pool)| {
            set.props().iter().map(|p| (key_from_store(p.key), pool.resolve(&p.value))).collect()
        })
    }
}
impl Plist for Place<'_> {
    fn property(&self, key: Key) -> Option<Value> {
        let (set, pool) = self.0?;
        set.get(store_key(key)).map(|p| pool.resolve(&p.value))
    }
}

const YANK_EXCLUDED: &[&str] = &[
    "category",
    "field",
    "follow-link",
    "fontified",
    "font-lock-face",
    "help-echo",
    "intangible",
    "invisible",
    "keymap",
    "local-map",
    "mouse-face",
    "read-only",
    "yank-handler",
];

fn annotation_definition(name: &str) -> Option<serde_json::Value> {
    Some(match name {
        "kill-region" => serde_json::json!([
            ["beg", "end", "&optional", "region"],
            ["kill-new", ["buffer-substring", "beg", "end"]],
            ["delete-region", "beg", "end"],
            "nil"
        ]),
        "kill-ring-save" => serde_json::json!([
            ["beg", "end", "&optional", "region"],
            ["kill-new", ["buffer-substring", "beg", "end"]]
        ]),
        "yank" => serde_json::json!([
            ["&optional", "arg"],
            ["setq", "this-command", ["quote", "yank"]],
            [
                "insert-for-yank",
                ["current-kill", ["if", "arg", ["1-", "arg"], 0]]
            ]
        ]),
        "insert-for-yank" => serde_json::json!([
            ["string"],
            [
                "while",
                "string",
                [
                    "let",
                    [
                        ["part", ["#:vm2-yank-part", "string"]],
                        ["start", ["point"]]
                    ],
                    ["setq", "yank-undo-function", "t"],
                    [
                        "if",
                        ["aref", "part", 2],
                        ["funcall", ["aref", "part", 2], ["aref", "part", 1]],
                        ["insert", ["aref", "part", 1]]
                    ],
                    ["#:vm2-yank-finish", "start", ["point"], ["aref", "part", 0]],
                    [
                        "setq",
                        "string",
                        [
                            "if",
                            ["aref", "part", 3],
                            ["substring", "string", ["aref", "part", 3]],
                            "nil"
                        ]
                    ]
                ]
            ]
        ]),
        "#:vm2-yank-finish" => serde_json::json!([
            ["start", "end", "handler"],
            [
                "let",
                [[
                    "exclude",
                    ["if", ["car", ["cdr", ["cdr", "handler"]]], "nil", "t"]
                ]],
                [
                    "when",
                    "exclude",
                    [
                        "dolist",
                        ["entry", "yank-handled-properties"],
                        [
                            "let",
                            [["at", "start"]],
                            [
                                "while",
                                ["<", "at", "end"],
                                [
                                    "let",
                                    [[
                                        "run",
                                        ["#:vm2-yank-property-run", "at", "end", ["car", "entry"]]
                                    ]],
                                    [
                                        "funcall",
                                        ["cdr", "entry"],
                                        ["aref", "run", 0],
                                        "at",
                                        ["aref", "run", 1]
                                    ],
                                    ["setq", "at", ["aref", "run", 1]]
                                ]
                            ]
                        ]
                    ]
                ],
                ["#:vm2-yank-finalize", "start", "end", "handler", "exclude"]
            ]
        ]),
        _ => return None,
    })
}

impl Vm {
    #[inline(always)]
    fn set_annotation_list(&mut self, slot: usize, entries: &[Value]) {
        let list = self.list_value(entries);
        self.set_var(slot, list);
    }
    // Initialize allocation-bearing defaults only when first interned. VMs that
    // never use annotations need not retain an otherwise unused Lisp graph.
    pub(super) fn initialize_annotation_slot(&mut self, name: &str, slot: usize) {
        if name == "text-property-default-nonsticky" {
            let mut entries = vec![];
            for key in ["composition", "syntax-table", "display"] {
                let key = Value::reference(self.slot(key) + 1, 7);
                let value = self.alloc_cons(key, Value::TRUE);
                entries.push(value);
            }
            self.set_annotation_list(slot, &entries);
        } else if name == "yank-excluded-properties" {
            let entries: Vec<_> = YANK_EXCLUDED
                .iter()
                .map(|key| Value::reference(self.slot(key) + 1, 7))
                .collect();
            self.set_annotation_list(slot, &entries);
        }
        if name == "yank-handled-properties" {
            let mut entries = vec![];
            for (key, function) in [
                ("font-lock-face", "yank-handle-font-lock-face-property"),
                ("category", "yank-handle-category-property"),
            ] {
                let key = Value::reference(self.slot(key) + 1, 7);
                let function = Value::reference(self.slot(function) + 1, 7);
                let entry = self.alloc_cons(key, function);
                entries.push(entry);
            }
            self.set_annotation_list(slot, &entries);
        }
        if let Some(definition) = annotation_definition(name) {
            let form = Form::from_json(definition).expect("valid built-in annotation definition");
            let items = form.list().expect("annotation definition list");
            // These definitions belong to the VM, not the user's macro world.
            // In particular, interning from the reader must never execute a
            // user macro (and thereby collect its partially constructed datum).
            let inhibited = std::mem::replace(&mut self.macros_inhibited, true);
            let compiled = self.function(
                items[0].list().unwrap(),
                &crate::node::form_nodes(&items[1..]),
                &NameMap::default(),
                &crate::LocalSpecials::default(),
            );
            self.macros_inhibited = inhibited;
            let (function, _) = compiled.expect("valid built-in annotation function");
            let value = self.alloc_closure(Closure {
                function,
                captures: vec![],
                metadata: vec![], document: Value::NIL,
            });
            self.define_function(slot, value, false)
                .expect("built-in annotation function publication");
        }
    }
    fn annotation_set_variable(&mut self, name: &str, value: Value) {
        let slot = self.slot(name);
        self.set_var(slot, value);
    }
    /// insert-for-yank-1's `(setq this-command COMMAND)`: an input-stream
    /// cell, so through the variable's forward, not its symbol slot.
    fn annotation_set_command(&mut self, command: Value) -> Result<()> {
        let slot = self.slot("this-command");
        self.assign_variable(slot, command)
    }
    fn annotation_yank_primitive(&mut self, p: Primitive, start: usize, n: usize) -> Result<Value> {
        use Primitive::*;
        match p {
            KillNew => {
                if !(1..=2).contains(&n) {
                    return Err("wrong primitive arity".into());
                }
                let string = self.mutator.stack[start];
                self.str_view(string).ok_or("string required")?;
                let old = self.annotation_variable("kill-ring");
                let values = self.list_values(old)?;
                let ring = if n == 2 && self.mutator.stack[start + 1] != Value::NIL && old != Value::NIL {
                    let at = self.writable_cons(old)?;
                    self.conses.set_car(at, string);
                    old
                } else {
                    let max =
                        usize::try_from(self.annotation_variable("kill-ring-max").as_integer()?)
                            .map_err(|_| "positive kill-ring-max required")?;
                    if max == 0 {
                        return Err("positive kill-ring-max required".into());
                    }
                    let ring = self.alloc_cons(string, old);
                    if values.len() >= max {
                        let mut tail = ring;
                        for _ in 1..max {
                            tail = self.cons_pair(tail)?.1;
                        }
                        let at = self.writable_cons(tail)?;
                        self.conses.set_cdr(at, Value::NIL);
                    }
                    ring
                };
                self.annotation_set_variable("kill-ring", ring);
                self.annotation_set_variable("kill-ring-yank-pointer", ring);
                Ok(Value::NIL)
            }
            CurrentKill => {
                if !(1..=2).contains(&n) {
                    return Err("wrong primitive arity".into());
                }
                let ring = self.annotation_variable("kill-ring");
                let values = self.list_values(ring)?;
                if values.is_empty() {
                    return Err("kill ring is empty".into());
                }
                let mut tail = ring;
                let pointer = self.annotation_variable("kill-ring-yank-pointer");
                let mut offset = 0;
                for i in 0..values.len() {
                    if tail == pointer {
                        offset = i;
                        break;
                    }
                    tail = self.cons_pair(tail)?.1;
                }
                let at = (offset as i64 + self.mutator.stack[start].as_integer()?)
                    .rem_euclid(values.len() as i64) as usize;
                if n == 1 || self.mutator.stack[start + 1] == Value::NIL {
                    let mut tail = ring;
                    for _ in 0..at {
                        tail = self.cons_pair(tail)?.1;
                    }
                    self.annotation_set_variable("kill-ring-yank-pointer", tail);
                }
                Ok(values[at])
            }
            YankPart => {
                if n != 1 {
                    return Err("wrong primitive arity".into());
                }
                let source = self.mutator.stack[start];
                let text = self.str_view(source).ok_or("string required")?.to_owned();
                let properties = match self.object_if(source) {
                    Some(Object::String(s) | Object::RawString(s)) => s.properties.clone(),
                    _ => data::StringProperties::default(),
                };
                let key = Value::reference(self.slot("yank-handler") + 1, 7);
                let mut at = 0;
                let handler = self.annotation_resolve(&self.annotation_raw(source, 0)?, key)?;
                while at < text.bytes().len() {
                    at = properties.runs().next_change(at, text.bytes().len());
                    if at < text.bytes().len() {
                        let c = data::LispString::from_bytes(
                            text.bytes()[..at].to_vec(),
                            text.is_multibyte(),
                        )
                        .len();
                        if self.annotation_resolve(&self.annotation_raw(source, c)?, key)?
                            != handler
                        {
                            break;
                        }
                    }
                }
                let fields = self.list_values(handler)?;
                let function = fields.first().copied().unwrap_or(Value::NIL);
                let string = if at == text.bytes().len() {
                    source
                } else {
                    let mut segment = data::LispString::from_bytes(
                        text.bytes()[..at].to_vec(),
                        text.is_multibyte(),
                    );
                    segment.properties = properties.slice(0..at);
                    let object = if segment.is_utf8() {
                        Object::String(Box::new(segment))
                    } else {
                        Object::RawString(Box::new(segment))
                    };
                    self.allocate_object(object)
                };
                let param = fields
                    .get(1)
                    .copied()
                    .filter(|v| *v != Value::NIL)
                    .unwrap_or(string);
                let next = if at < text.bytes().len() {
                    Value::integer(
                        data::LispString::from_bytes(
                            text.bytes()[..at].to_vec(),
                            text.is_multibyte(),
                        )
                        .len() as i64,
                    )?
                } else {
                    Value::NIL
                };
                Ok(self.allocate_object(Object::Vector(vec![handler, param, function, next])))
            }
            YankPropertyRun => {
                if n != 3 {
                    return Err("wrong primitive arity".into());
                }
                let index = self.buffer_index()?;
                let object = self.buffer_cell();
                let a = usize::try_from(self.mutator.stack[start].as_integer()?)
                    .map_err(|_| "index out of range")?;
                let end = usize::try_from(self.mutator.stack[start + 1].as_integer()?)
                    .map_err(|_| "index out of range")?;
                let key = self.mutator.stack[start + 2];
                let value = self.annotation_resolve(&self.annotation_raw(object, a)?, key)?;
                let Object::Buffer(t) = &self.objects[index] else {
                    return Err("text buffer required".into());
                };
                let mut at =
                    t.byte_of_char(CharOffset(a.checked_sub(1).ok_or("index out of range")?))?;
                let limit =
                    t.byte_of_char(CharOffset(end.checked_sub(1).ok_or("index out of range")?))?;
                if at > limit || limit > t.accessible().end {
                    return Err("index out of range".into());
                }
                while at < limit {
                    at = ByteOffset(t.store().props().next_change(at.0, limit.0));
                    if at < limit
                        && self.annotation_resolve(
                            &self.annotation_raw(object, t.char_of_byte(at)?.0 + 1)?,
                            key,
                        )? != value
                    {
                        break;
                    }
                }
                let end = Value::integer((t.char_of_byte(at)?.0 + 1) as i64)?;
                Ok(self.allocate_object(Object::Vector(vec![value, end])))
            }
            YankFontLockFace | YankCategory => {
                if n != 3 {
                    return Err("wrong primitive arity".into());
                }
                let value = self.mutator.stack[start];
                if value == Value::NIL
                    || p == YankFontLockFace
                        && self.annotation_variable("font-lock-defaults") != Value::NIL
                {
                    return Ok(Value::NIL);
                }
                let category = if p == YankCategory {
                    let plist = self.list_values(self.annotation_symbol_plist(value)?)?;
                    if !plist.len().is_multiple_of(2) {
                        return Err("property list required".into());
                    }
                    plist
                        .chunks_exact(2)
                        .map(|pair| Ok((Key::of(pair[0]).ok_or("symbol required")?, pair[1])))
                        .collect::<Result<Vec<_>>>()?
                } else {
                    vec![]
                };
                let category_uninterned = category.iter().any(|&(k, _)| self.is_uninterned_key(k));
                let category_sv: Vec<(Key, StoreVal)> = category
                    .into_iter()
                    .map(|(k, v)| (k, self.intern_store_val(v)))
                    .collect();
                let face_sv = (p == YankFontLockFace).then(|| self.intern_store_val(value));
                let index = self.buffer_index()?;
                let Object::Buffer(t) = self.objects.entry_mut(index) else {
                    return Err("text buffer required".into());
                };
                let offset = |v: Value| -> Result<CharOffset> {
                    Ok(CharOffset(
                        usize::try_from(v.as_integer()?)
                            .ok()
                            .and_then(|v| v.checked_sub(1))
                            .ok_or("index out of range")?,
                    ))
                };
                let a = t.byte_of_char(offset(self.mutator.stack[start + 1])?)?;
                let b = t.byte_of_char(offset(self.mutator.stack[start + 2])?)?;
                let range = a.min(b)..a.max(b);
                if range.start < t.accessible().start || range.end > t.accessible().end {
                    return Err("index out of range".into());
                }
                if let Some(sv) = face_sv {
                    if t.prop_put(range.start.0..range.end.0, &[(store_key(Key::FACE), sv, romacs_store::Typed::None)], false) {
                        t.state.record_change(false);
                    }
                } else if t.prop_merge_defaults(range.start.0..range.end.0, &category_sv, category_uninterned) {
                    t.state.record_change(false);
                }
                Ok(Value::NIL)
            }
            YankFinalize => {
                if n != 4 {
                    return Err("wrong primitive arity".into());
                }
                let fields = self.list_values(self.mutator.stack[start + 2])?;
                let noexclude = self.mutator.stack[start + 3] == Value::NIL;
                let excluded = if noexclude {
                    Some(vec![])
                } else if let Some(i) = self.names.get("yank-excluded-properties") {
                    let value = self.var(*i);
                    if value == Value::TRUE {
                        None
                    } else {
                        Some(
                            self.list_values(value)?
                                .into_iter()
                                .map(|v| Key::of(v).ok_or_else(|| "symbol required".to_owned()))
                                .collect::<Result<Vec<_>>>()?,
                        )
                    }
                } else {
                    Some(YANK_EXCLUDED.iter().filter_map(|name| self.property_key(name)).collect())
                };
                let true_sv = self.intern_store_val(Value::TRUE);
                let index = self.buffer_index()?;
                let Object::Buffer(t) = self.objects.entry_mut(index) else {
                    return Err("text buffer required".into());
                };
                let offset = |v: Value| -> Result<CharOffset> {
                    Ok(CharOffset(
                        usize::try_from(v.as_integer()?)
                            .ok()
                            .and_then(|v| v.checked_sub(1))
                            .ok_or("index out of range")?,
                    ))
                };
                let a = t.byte_of_char(offset(self.mutator.stack[start])?)?;
                let b = t.byte_of_char(offset(self.mutator.stack[start + 1])?)?;
                let range = a.min(b)..a.max(b);
                if !noexclude {
                    let changed = match excluded {
                        Some(keys) => {
                            let sk: Vec<_> = keys.into_iter().map(store_key).collect();
                            t.prop_remove(range.start.0..range.end.0, &sk)
                        }
                        None => t.prop_set(range.start.0..range.end.0, romacs_store::PropSet::default(), false),
                    };
                    if changed {
                        t.state.record_change(false);
                    }
                }
                if b > a {
                    let last = t.byte_of_char(CharOffset(t.char_of_byte(b)?.0 - 1))?;
                    if t.store().props_ref_at(last.0).is_some_and(|(s, _)| !s.is_empty())
                        && t.prop_put(last.0..b.0, &[(store_key(Key::REAR_NONSTICKY), true_sv, romacs_store::Typed::None)], false)
                    {
                        t.state.record_change(false);
                    }
                }
                if self.annotation_variable("yank-undo-function") == Value::TRUE {
                    self.annotation_set_variable(
                        "yank-undo-function",
                        fields.get(3).copied().unwrap_or(Value::NIL),
                    );
                }
                if let Some(command) = fields.get(4).filter(|v| **v != Value::NIL) {
                    self.annotation_set_command(*command)?;
                }
                Ok(Value::NIL)
            }
            _ => unreachable!(),
        }
    }
    fn annotation_member(&self, key: Key, value: Value) -> Result<bool> {
        if value == Value::NIL {
            return Ok(false);
        }
        if value.tag() != 3 {
            return Ok(true);
        }
        Ok(self.list_values(value)?.contains(&key.symbol()))
    }
    fn annotation_nonsticky(&self, key: Key) -> Result<Option<bool>> {
        let Some(slot) = self.names.get("text-property-default-nonsticky") else {
            return Ok(["composition", "syntax-table", "display"]
                .iter()
                .any(|name| self.property_key(name) == Some(key))
                .then_some(true));
        };
        for entry in self.list_values(self.var(*slot))? {
            let (symbol, flag) = self.cons_pair(entry)?;
            if symbol == key.symbol() {
                return Ok(Some(flag != Value::NIL));
            }
        }
        Ok(None)
    }
    pub(super) fn annotation_inherited(
        &mut self,
        left: Vec<(Key, Value)>,
        right: Vec<(Key, Value)>,
        same_run: bool,
    ) -> Result<Vec<(Key, Value)>> {
        let front_key = Key::FRONT_STICKY.symbol();
        let rear_key = Key::REAR_NONSTICKY.symbol();
        let lf = self.annotation_resolve(&left, front_key)?;
        let lr = self.annotation_resolve(&left, rear_key)?;
        let rf = self.annotation_resolve(&right, front_key)?;
        let rr = self.annotation_resolve(&right, rear_key)?;
        // Interior insertion can retain an unchanged sticky run plist.
        if same_run && left == right && !(lr != Value::NIL && lr.tag() != 3) {
            let mut all = true;
            if lf == Value::NIL || lf.tag() == 3 {
                for &(key, _) in &left {
                    if !self.annotation_member(key, lf)?
                        && (self.annotation_member(key, lr)?
                            || self.annotation_nonsticky(key)?.is_some())
                    {
                        all = false;
                        break;
                    }
                }
            }
            if all {
                return Ok(left);
            }
        }
        let mut out = vec![];
        let mut front = vec![];
        let mut rear = vec![];
        let keys: Vec<_> = right
            .iter()
            .chain(
                left.iter()
                    .filter(|(k, _)| !right.iter().any(|(r, _)| r == k)),
            )
            .map(|(k, _)| *k)
            .collect();
        for key in keys {
            if key == Key::FRONT_STICKY || key == Key::REAR_NONSTICKY {
                continue;
            }
            let l = left.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
            let r = right.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
            let default = self.annotation_nonsticky(key)?;
            let mut use_left =
                l.is_some() && !self.annotation_member(key, lr)? && default != Some(true);
            let mut use_right = self.annotation_member(key, rf)? || default == Some(false);
            // Stickiness can name an absent right key; only a present value
            // competes with the left, whose explicit nil must otherwise survive.
            if use_left && use_right && r.is_some() {
                if l == Some(Value::NIL) {
                    use_left = false;
                } else if r == Some(Value::NIL) {
                    use_right = false;
                }
            }
            let (value, f, rn) = if use_left {
                (l.unwrap(), lf, lr)
            } else if use_right && r.is_some() {
                (r.unwrap(), rf, rr)
            } else {
                if use_right {
                    front.push(key.symbol());
                    if self.annotation_member(key, rr)? {
                        rear.push(key.symbol());
                    }
                }
                continue;
            };
            if self.annotation_member(key, f)? {
                front.push(key.symbol());
            }
            if self.annotation_member(key, rn)? {
                rear.push(key.symbol());
            }
            out.push((key, value));
        }
        if !rear.is_empty() {
            let value = self.list_value(&rear);
            out.insert(0, (Key::REAR_NONSTICKY, value));
        }
        let category_front = if let Some((_, cat)) = out.iter().find(|(k, _)| *k == Key::CATEGORY) {
            self.annotation_plist(self.annotation_symbol_plist(*cat)?, front_key)?
                == Some(Value::TRUE)
        } else {
            false
        };
        if !front.is_empty() && !category_front {
            let value = self.list_value(&front);
            out.insert(0, (Key::FRONT_STICKY, value));
        }
        Ok(out)
    }
    /// insert-and-inherit's storage: the arguments at point, inheriting the
    /// sticky properties around it, before the markers there with BEFORE.
    pub(crate) fn annotation_insert_inherit(&mut self, start: usize, n: usize, before: bool) -> Result<Value> {
        let index = self.buffer_index()?;
        let (at, left, right, same_run) = {
            let store_pairs = |store: &crate::text::StoreBuf, pos: usize| -> Vec<(Key, Value)> {
                store.props_ref_at(pos).map_or_else(Vec::new, |(s, _)| {
                    s.props().iter().map(|p| (key_from_store(p.key), self.store_pool.resolve(&p.value))).collect()
                })
            };
            let (store, at, len) = match &self.objects[index] {
                Object::Buffer(t) => (t.store(), t.point.0, t.len_bytes()),
                Object::ByteBuffer(b) => (b.store(), b.point.0, b.len_bytes()),
                _ => return Err("text buffer required".into()),
            };
            // The neighbours are the whole text's, a narrowing's edges included.
            let same_run = at > 0 && at < len && store.props_ref_at(at - 1).map(|(s, _)| s) == store.props_ref_at(at).map(|(s, _)| s);
            let left = if at > 0 { store_pairs(store, at - 1) } else { vec![] };
            let right = if at < len { store_pairs(store, at) } else { vec![] };
            (at, left, right, same_run)
        };
        // No property on either side: nothing to inherit.
        let inherited = if left.is_empty() && right.is_empty() {
            vec![]
        } else {
            self.annotation_inherited(left, right, same_run)?
        };
        let uninterned = inherited.iter().any(|&(k, _)| self.is_uninterned_key(k));
        let inherited_sv: Vec<(Key, StoreVal)> = inherited.into_iter().map(|(k, v)| (k, self.intern_store_val(v))).collect();
        self.buffer_primitive(if before { Primitive::InsertBeforeMarkers } else { Primitive::Insert }, start, n)?;
        if !inherited_sv.is_empty() {
            match self.objects.entry_mut(index) {
                Object::Buffer(t) => {
                    let end = t.point.0;
                    t.prop_inherit(at..end, &inherited_sv, uninterned);
                }
                Object::ByteBuffer(b) => {
                    let end = b.point.0;
                    b.prop_inherit(at..end, &inherited_sv, uninterned);
                }
                _ => unreachable!(),
            }
        }
        Ok(Value::NIL)
    }
    /// The value of the plain variable NAME in the current buffer: its
    /// buffer-local binding there, else its default; nil when void.
    pub(super) fn annotation_variable(&self, name: &str) -> Value {
        self.names.get(name).map_or(Value::NIL, |&slot| self.annotation_slot_value(slot))
    }
    /// `annotation_variable` of the variable at SLOT.
    fn annotation_slot_value(&self, slot: usize) -> Value {
        // Nil current is the `*scratch*' not yet made, which has no locals.
        let local = self.buffer_cell().object_index_if()
            .and_then(|index| self.per_buffer(index))
            .and_then(|b| b.locals().get(Value::reference(slot + 1, 7)));
        let value = local.unwrap_or(self.var(slot));
        if value == Value::UNBOUND { Value::NIL } else { value }
    }
    pub(super) fn annotation_plist(&self, mut plist: Value, key: Value) -> Result<Option<Value>> {
        for _ in 0..=self.list_limit() {
            if plist == Value::NIL {
                return Ok(None);
            }
            let (k, tail) = self.cons_pair(plist)?;
            if tail == Value::NIL {
                return Ok(None);
            }
            let (v, tail) = self.cons_pair(tail)?;
            if k == key {
                return Ok(Some(v));
            }
            plist = tail;
        }
        Err("circular list".into())
    }
    /// The slot holding SYMBOL's own data (a positioned one's under the flag); nil and t's
    /// live in the slots named "nil" and "t", as their function cells do (prim.rs).
    /// `None` means nil/t before anything was stored there, i.e. an empty plist.
    pub(super) fn plist_owner(&self, symbol: Value) -> Result<Option<usize>> {
        let symbol = self.sympos_bare(symbol);
        if symbol == Value::NIL || symbol == Value::TRUE {
            let name = if symbol == Value::NIL { "nil" } else { "t" };
            return Ok(self.names.get(name).copied());
        }
        if symbol.tag() != 7 || symbol == Value::UNBOUND {
            return Err("symbol required".into());
        }
        let slot = symbol.index(7)?.checked_sub(1).ok_or("symbol required")?;
        if slot >= self.slots.len() {
            return Err("symbol required".into());
        }
        Ok(Some(slot))
    }
    pub(super) fn plist_owner_mut(&mut self, symbol: Value) -> Result<usize> {
        if symbol == Value::NIL || symbol == Value::TRUE {
            return Ok(self.slot(if symbol == Value::NIL { "nil" } else { "t" }));
        }
        Ok(self.plist_owner(symbol)?.expect("non-nil symbols own a slot"))
    }
    /// GNU `Fsymbol_plist` (data.c:818) after CHECK_SYMBOL: the plist owned by
    /// the symbol OBJECT. Two symbols sharing a name never share it.
    pub(super) fn symbol_plist(&self, symbol: Value) -> Result<Value> {
        Ok(self.plist_owner(symbol)?.map_or(Value::NIL, |slot| self.slots[slot].plist))
    }
    /// GNU `Fsetplist` (data.c:1029) after CHECK_SYMBOL: install NEWPLIST
    /// unchecked, exactly as given.
    pub(super) fn set_symbol_plist(&mut self, symbol: Value, plist: Value) -> Result<Value> {
        if self.tracking.is_some() {
            self.tracked_property(symbol, None, crate::world::Access::Write, None);
        }
        let slot = self.plist_owner_mut(symbol)?;
        self.command_set.plist_written(slot);
        self.slots[slot].plist = plist;
        self.slots[slot].condition_pending = false;
        Ok(plist)
    }
    fn annotation_symbol_plist(&self, symbol: Value) -> Result<Value> {
        self.symbol_plist(symbol)
    }
    /// GNU `plist_get` (fns.c:2632): `eq` keys, FOR_EACH_TAIL_SAFE, so a
    /// malformed or circular plist answers nil instead of signalling.
    pub(super) fn plist_lookup(&self, plist: Value, key: Value) -> Value {
        let mut walk = TailWalk::new(plist);
        let mut tail = plist;
        // A tail that is no cons ends the walk; testing the tag first spares
        // the error `cons_pair' would format for it.
        while tail.index_if(3).is_some() && let Ok((k, rest)) = self.cons_pair(tail) {
            let Some((v, next)) = rest.index_if(3).and_then(|_| self.cons_pair(rest).ok()) else { break };
            if self.lisp_eq(k, key) {
                return v;
            }
            tail = next;
            if walk.cycle(tail) {
                break;
            }
        }
        Value::NIL
    }
    /// `get` of a property from the symbol's own plist (GNU `Fget`,
    /// fns.c:2653; `overriding-plist-environment` is not consulted, see
    /// ledger/divergences VM2-PLIST1).
    pub(super) fn symbol_property(&self, symbol: Value, key: Value) -> Result<Value> {
        Ok(self.plist_lookup(self.symbol_plist(symbol)?, key))
    }
    /// `put` for VM-internal callers, faults flattened to text.
    pub(super) fn put_symbol_property(&mut self, symbol: Value, key: Value, value: Value) -> Result<Value> {
        self.put_symbol_property_checked(symbol, key, value).map_err(|fault| match fault {
            PlistFault::Symbol(_) => "symbol required".to_owned(),
            PlistFault::Plistp(_) => "plistp".to_owned(),
            PlistFault::Circular(_) => "circular list".to_owned(),
        })
    }
    /// GNU `Fput` (fns.c:2734) over `plist_put` (fns.c:2703): replace an
    /// existing value in place, else append (KEY VALUE) at the END. A tail
    /// that is not a proper plist signals `plistp` with the whole plist; a
    /// cycle signals `circular-list` with the tail FOR_EACH_TAIL stopped at.
    pub(super) fn put_symbol_property_checked(
        &mut self,
        symbol: Value,
        key: Value,
        value: Value,
    ) -> std::result::Result<Value, PlistFault> {
        if self.tracking.is_some() {
            self.tracked_property(symbol, Some(key), crate::world::Access::Write, Some(value));
        }
        let owner = self.plist_owner_mut(symbol).map_err(|_| PlistFault::Symbol(symbol))?;
        self.command_set.plist_written(owner);
        loop {
            let plist = self.slots[owner].plist;
            let mut walk = TailWalk::new(plist);
            let mut prev = None;
            let mut tail = plist;
            let mut immutable = false;
            while let Some((k, rest)) = self.cons_pair_if(tail) {
                let Some((_, next)) = self.cons_pair_if(rest) else { break };
                if self.lisp_eq(k, key) {
                    if Self::image_value(rest) {
                        immutable = true;
                        break;
                    }
                    self.conses.set_car(rest.index(3).expect("private cons"), value);
                    self.slots.mark_written_since_restore(owner);
                    return Ok(value);
                }
                prev = Some(rest);
                tail = next;
                if walk.cycle(tail) {
                    return Err(PlistFault::Circular(tail));
                }
            }
            if !immutable {
                if tail != Value::NIL {
                    return Err(PlistFault::Plistp(plist));
                }
                if !prev.is_some_and(Self::image_value) {
                    // No collection can run inside a primitive (pacing is
                    // checked only at strand wait points), and nothing read
                    // before this allocation is used after it except `prev`,
                    // a cons index the allocation does not move.
                    let cell = self.list_value(&[key, value]);
                    match prev {
                        None => self.slots[owner].plist = cell,
                        Some(prev) => {
                            self.conses.set_cdr(prev.index(3).expect("private cons"), cell);
                            self.slots.mark_written_since_restore(owner);
                        }
                    }
                    return Ok(value);
                }
            }
            // A mapped code image's plist is immutable: give the symbol a
            // private copy of the proper prefix, then repeat on the copy,
            // which has no image cells left to mutate.
            let copy = self.copy_plist_prefix(plist);
            self.slots[owner].plist = copy;
        }
    }
    /// Fresh conses for every cell of PLIST up to its first non-cons tail,
    /// which is kept. Bounded by the heap size, so a cycle cannot hang it.
    fn copy_plist_prefix(&mut self, plist: Value) -> Value {
        let mut cars = Vec::new();
        let mut tail = plist;
        for _ in 0..=self.list_limit() {
            let Ok((car, cdr)) = self.cons_pair(tail) else { break };
            cars.push(car);
            tail = cdr;
        }
        let mut out = tail;
        for car in cars.into_iter().rev() {
            let cell = self.alloc_cons(car, out);
            out = cell;
        }
        out
    }
    /// Fobject_intervals' layout: the text of OBJECT, a string or buffer,
    /// as 0-based character runs of eq property values over all of it, as
    /// the printer shows them, each with its properties, most recently set
    /// first; None without an interval tree (text that never had
    /// properties).
    pub(crate) fn object_intervals(&self, object: Value) -> Result<Option<Vec<(usize, usize, Vec<(Key, Value)>)>>> {
        fn runs_intervals(
            runs: &romacs_store::Runs<romacs_store::PropSet<StoreVal>>,
            pool: &StorePool,
            had: bool,
            len: usize,
            char_of: impl Fn(usize) -> Result<usize>,
        ) -> Result<Option<Vec<(usize, usize, Vec<(Key, Value)>)>>> {
            if !(had || !runs.props_is_empty()) || len == 0 {
                return Ok(None);
            }
            if runs.is_empty() {
                return Ok(Some(vec![(char_of(0)?, char_of(len)?, Vec::new())]));
            }
            runs.iter(0..len)
                .map(|(r, set)| {
                    let pairs = set.props().iter().map(|p| (key_from_store(p.key), pool.resolve(&p.value))).collect();
                    Ok((char_of(r.start)?, char_of(r.end)?, pairs))
                })
                .collect::<Result<Vec<_>>>()
                .map(Some)
        }
        match self.object(object)? {
            Object::String(s) | Object::RawString(s) => {
                let offsets: Vec<usize> = (0..=s.len()).map(|i| s.byte_offset(CharOffset(i)).unwrap()).collect();
                runs_intervals(s.properties.runs(), &self.store_pool, s.properties.has_intervals(), s.bytes().len(), |b| Ok(offsets.partition_point(|&o| o < b)))
            }
            Object::Bytes(_) => Ok(None),
            Object::Buffer(t) => runs_intervals(t.store().props(), &self.store_pool, t.had_intervals, t.len_bytes(), |b| Ok(t.char_of_byte(ByteOffset(b))?.0)),
            Object::ByteBuffer(t) => runs_intervals(t.store().props(), &self.store_pool, t.had_intervals, t.len_bytes(), Ok),
            _ => Err("buffer-or-string-p".into()),
        }
    }
    /// The symbol a text property's key names.
    pub(crate) fn property_key_symbol(&mut self, key: &str) -> Value {
        match key {
            "nil" => Value::NIL,
            "t" => Value::TRUE,
            _ => Value::reference(self.slot(key) + 1, 7),
        }
    }
    /// The properties of OBJECT's character AT (a buffer position, or a
    /// string index), validated as `Fget_text_property` validates it.
    pub(super) fn annotation_place(&self, object: Value, at: usize) -> Result<Place<'_>> {
        Self::annotation_place_in(self.object(object)?, &self.store_pool, at)
    }
    /// `annotation_place` in TEXT, the object itself.
    fn annotation_place_in<'a>(text: &'a Object, pool: &'a StorePool, at: usize) -> Result<Place<'a>> {
        Ok(match text {
            Object::String(s) | Object::RawString(s) => {
                let b = s.byte_offset(CharOffset(at)).ok_or("index out of range")?;
                Place::store(s.properties.runs().at(b).map(|(set, _)| set), pool)
            }
            Object::Bytes(bytes) => {
                if at > bytes.len() {
                    return Err("index out of range".into());
                }
                Place::plain()
            }
            Object::Buffer(t) => {
                let c = at.checked_sub(1).ok_or("index out of range")?;
                let b = t.byte_of_char(CharOffset(c))?;
                let r = t.accessible();
                if b < r.start || b > r.end {
                    return Err("index out of range".into());
                }
                Place::store(t.store().props_ref_at(b.0).map(|(s, _)| s), pool)
            }
            Object::ByteBuffer(t) => {
                let b = ByteOffset(at.checked_sub(1).ok_or("index out of range")?);
                if b < t.restriction.start || b > t.restriction.end {
                    return Err("index out of range".into());
                }
                Place::store(t.store().props_ref_at(b.0).map(|(s, _)| s), pool)
            }
            _ => return Err("buffer or string required".into()),
        })
    }
    /// `annotation_place` of the character at byte AT of TEXT, a multibyte
    /// buffer's, read in its runs with no position converted.
    pub(super) fn annotation_place_at_byte<'a>(text: &'a AnnotatedBuffer, pool: &'a StorePool, at: ByteOffset) -> Result<Place<'a>> {
        let r = text.accessible();
        if at < r.start || at > r.end {
            return Err("index out of range".into());
        }
        Ok(Place::store(text.store().props_ref_at(at.0).map(|(s, _)| s), pool))
    }
    pub(super) fn annotation_raw(&self, object: Value, at: usize) -> Result<Vec<(Key, Value)>> {
        Ok(self.annotation_place(object, at)?.pairs())
    }
    /// KEY among RAW, one character's own properties, else from its
    /// `category`.  An object that is no symbol is the key of no property.
    fn annotation_base(&self, raw: &(impl Plist + ?Sized), key: Value) -> Result<Option<Value>> {
        #[cfg(test)]
        self.test_stats.variable_read_probes.set(self.test_stats.variable_read_probes.get() + 1);
        if let Some(v) = Key::of(key).and_then(|key| raw.property(key)) {
            return Ok(Some(v));
        }
        if let Some(category) = raw.property(Key::CATEGORY) {
            let plist = self.annotation_symbol_plist(category)?;
            // GNU category nil, unlike directly stored nil, does not mask aliases/defaults.
            return Ok(self
                .annotation_plist(plist, key)?
                .filter(|v| *v != Value::NIL));
        }
        Ok(None)
    }
    /// KEY's aliases in ALIST, `char-property-alias-alist`: the rest of its
    /// `assq` entry, found without copying anything of the others.
    pub(super) fn annotation_alias_tail(&self, alist: Value, key: Value) -> Result<Value> {
        let mut tail = alist;
        for _ in 0..=self.list_limit() {
            if tail == Value::NIL {
                return Ok(Value::NIL);
            }
            let (entry, rest) = self.cons_pair(tail)?;
            let (alias_key, aliases) = self.cons_pair(entry)?;
            if alias_key == key {
                return Ok(aliases);
            }
            tail = rest;
        }
        Err("circular list".into())
    }
    fn annotation_aliases(&self, key: Value) -> Result<Vec<Value>> {
        self.list_values(self.annotation_alias_tail(self.textget_variables().0, key)?)
    }
    /// LIST's length, refused as `list_values` refuses a list that is
    /// improper or circular.
    pub(super) fn annotation_list_length(&self, list: Value) -> Result<usize> {
        let (mut tail, mut length, limit) = (list, 0, self.list_limit());
        while tail != Value::NIL {
            tail = self.cons_pair(tail)?.1;
            length += 1;
            if length > limit {
                return Err("circular list".into());
            }
        }
        Ok(length)
    }
    /// The keys of KEY's aliases, which decide
    /// [`Self::annotation_resolve`] of KEY where neither KEY nor `category`
    /// gives it.
    pub(super) fn annotation_alias_keys(&self, key: Value) -> Result<Vec<Key>> {
        Ok(self.annotation_aliases(key)?.into_iter().filter_map(Key::of).collect())
    }
    pub(super) fn annotation_resolve(&self, raw: &(impl Plist + ?Sized), key: Value) -> Result<Value> {
        if let Some(v) = self.annotation_base(raw, key)? {
            return Ok(v);
        }
        let (alist, defaults) = self.textget_variables();
        // Most buffers have neither variable: skip their walks, each of
        // which would first size the heap for its circularity bound.
        if alist == Value::NIL && defaults == Value::NIL {
            return Ok(Value::NIL);
        }
        let mut aliases = self.annotation_alias_tail(alist, key)?;
        // The aliases are read from their list, checked whole first: a
        // read copies none of them.
        for _ in 0..self.annotation_list_length(aliases)? {
            let (alias, rest) = self.cons_pair(aliases)?;
            if let Some(v) = self.annotation_base(raw, alias)?.filter(|v| *v != Value::NIL) {
                return Ok(v);
            }
            aliases = rest;
        }
        Ok(self.annotation_plist(defaults, key)?.unwrap_or(Value::NIL))
    }
    /// `char-property-alias-alist' and `default-text-properties' in the
    /// current buffer, read by their slots: no name is looked up.
    pub(crate) fn textget_variables(&self) -> (Value, Value) {
        let aliases = self.known_captured(crate::known::Known::CharPropertyAliasAlist);
        let defaults = self.known_captured(crate::known::Known::DefaultTextProperties);
        (self.annotation_slot_value(aliases), self.annotation_slot_value(defaults))
    }
    pub(super) fn text_annotation_primitive(
        &mut self,
        p: Primitive,
        start: usize,
        n: usize,
    ) -> Result<Value> {
        use Primitive::*;
        if matches!(
            p,
            KillNew
                | CurrentKill
                | YankPart
                | YankFinalize
                | YankPropertyRun
                | YankFontLockFace
                | YankCategory
        ) {
            return self.annotation_yank_primitive(p, start, n);
        }
        if p == InsertInherit {
            return self.annotation_insert_inherit(start, n, false);
        }
        if p == BufferSubstring {
            if n != 2 {
                return Err("wrong primitive arity".into());
            }
            let a = self.scalar_position(self.mutator.stack[start])?;
            let b = self.scalar_position(self.mutator.stack[start + 1])?;
            let index = self.buffer_index()?;
            let text = self.text_at(index)?;
            let at = |v: i64| {
                let c = usize::try_from(v)
                    .ok()
                    .and_then(|v| v.checked_sub(1))
                    .ok_or("index out of range")?;
                text.byte_of_char(CharOffset(c))
            };
            let (a, b) = (at(a)?, at(b)?);
            let range = a.min(b)..a.max(b);
            let accessible = text.accessible();
            if range.start < accessible.start || range.end > accessible.end {
                return Err("index out of range".into());
            }
            let object = self.text_substring_object(index, range, true)?;
            return Ok(self.allocate_object(object));
        }
        if matches!(p, Get | Put) {
            if n != if p == Get { 2 } else { 3 } {
                return Err("wrong primitive arity".into());
            }
            let symbol = self.mutator.stack[start];
            let key = self.mutator.stack[start + 1];
            if p == Get {
                return self.symbol_property(symbol, key);
            }
            let value = self.mutator.stack[start + 2];
            return self.put_symbol_property(symbol, key, value);
        }
        let raw_query = p == RawPropertiesAt;
        if !(if raw_query {
            (1..=2).contains(&n)
        } else {
            (2..=3).contains(&n)
        }) {
            return Err("wrong primitive arity".into());
        }
        let object = if n == if raw_query { 2 } else { 3 } {
            self.mutator.stack[start + n - 1]
        } else {
            Value::NIL
        };
        // The current buffer is looked up once, by `buffer_index`.
        let current = if object == Value::NIL { Some(self.buffer_index()?) } else { None };
        // validate_interval_range: CHECK_FIXNUM_COERCE_MARKER.
        let at =
            usize::try_from(self.scalar_position(self.mutator.stack[start])?).map_err(|_| "index out of range")?;
        let place = match current {
            Some(index) => Self::annotation_place_in(&self.objects[index], &self.store_pool, at)?,
            None => self.annotation_place(object, at)?,
        };
        if raw_query {
            let mut values = vec![];
            for (key, value) in place.pairs() {
                values.extend([key.symbol(), value]);
            }
            Ok(self.list_value(&values))
        } else {
            self.annotation_resolve(&place, self.mutator.stack[start + 1])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn run(vm: &mut Vm, v: serde_json::Value) -> Value {
        let f = vm.compile(&Form::from_json(v).unwrap()).unwrap();
        vm.execute_raw(f).unwrap()
    }
    /// With no buffer current (nil, index 0) a property lookup reads the
    /// variable's default: there are no buffer-local values to read.
    #[test]
    fn a_property_variable_reads_its_default_when_no_buffer_is_current() {
        let mut vm = Vm::new();
        run(&mut vm, serde_json::json!(["set-default", ["quote", "char-property-alias-alist"], ["quote", [["p", "q"]]]]));
        let current = vm.replace_buffer_cell(Value::NIL);
        let read = vm.annotation_variable("char-property-alias-alist");
        vm.set_buffer_cell(current);
        assert_eq!(vm.display(read).unwrap(), "((p q))");
    }
    #[test]
    fn category_alias_default_order_and_explicit_nil_match_gnu() {
        let mut vm = Vm::new();
        let value = run(
            &mut vm,
            serde_json::json!(["let", [["default-text-properties",["quote",["p",99]]],["char-property-alias-alist",["quote",[["p","q","r"],["q","r"]]]]],
          ["put",["quote","cat"],["quote","p"],11],
          ["let",[["s",{"string":"abcd"}]],
            ["put-text-property",0,1,["quote","category"],["quote","cat"],"s"],
            ["put-text-property",1,2,["quote","q"],22,"s"],
            ["put-text-property",1,2,["quote","r"],33,"s"],
            ["put-text-property",2,3,["quote","p"],"nil","s"],
            ["vector",["get-text-property",0,["quote","p"],"s"],["get-char-property",1,["quote","p"],"s"],["get-text-property",2,["quote","p"],"s"],["get-text-property",3,["quote","p"],"s"],["get-text-property",4,["quote","p"],"s"]]]]),
        );
        assert_eq!(vm.display(value).unwrap(), "[11 22 nil 99 99]");
        let value = run(
            &mut vm,
            serde_json::json!(["let", [["char-property-alias-alist",["quote",[["p","q","r"]]]],["s",{"string":"x"}]], ["put-text-property",0,1,["quote","q"],"nil","s"],["put-text-property",0,1,["quote","r"],33,"s"],["get-text-property",0,["quote","p"],"s"]]),
        );
        assert_eq!(value, Value::integer(33).unwrap());
    }
    #[test]
    fn inserted_strings_graft_properties_including_nil_and_unicode() {
        let mut vm = Vm::new();
        let value = run(
            &mut vm,
            serde_json::json!(["let", [["s", {"string":"λ🙂"}]],
            ["put-text-property",0,1,["quote","p"],17,"s"],
            ["put-text-property",1,2,["quote","p"],"nil","s"],
            ["with-temp-buffer",["insert","s"],
              ["vector",["get-text-property",1,["quote","p"]],["text-properties-at",2],["buffer-size"]]]]),
        );
        assert_eq!(vm.display(value).unwrap(), "[17 (p nil) 2]");
    }
    #[test]
    fn category_plist_values_are_compacted_roots_and_keep_identity() {
        let mut vm = Vm::new();
        vm.set_gc_moving(true);
        vm.allocate_object(Object::Bytes(vec![0]));
        let before = run(
            &mut vm,
            serde_json::json!(["put", ["quote", "cat"], ["quote", "p"], ["vector", 42]]),
        );
        vm.collect(&mut []);
        let after = run(
            &mut vm,
            serde_json::json!(["get", ["quote", "cat"], ["quote", "p"]]),
        );
        assert_ne!(before, after, "must move heap indices");
        assert_eq!(vm.display(after).unwrap(), "[42]");
    }
}

use crate::{
    coordinates::ByteOffset,
    text::Text,
};
use std::ops::{Deref, DerefMut, Range};
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT_OVERLAY_OWNER: AtomicU32 = AtomicU32::new(1);

/// Allocate a non-zero per-buffer overlay owner ID for `store.overlays`.
pub(crate) fn next_overlay_owner() -> u32 {
    loop {
        let id = NEXT_OVERLAY_OWNER.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

#[repr(C)]
#[derive(Clone, romacs_snapshot::Snapshot)]
// GC_PUBLIC: buffer accessors
pub(crate) struct AnnotatedBuffer {
    pub(crate) text: Text,
    /// Stable per-buffer owner ID in `text.store().overlays()`. Distinct
    /// across a base buffer and its indirect buffers, and stable across GC
    /// compaction and `buffer-swap-text`.
    pub(crate) overlay_owner: u32,
    /// Live overlay Lisp values owned by this buffer, keyed by store `OverlayId`.
    pub(crate) overlay_values: crate::HashMap<romacs_store::overlays::OverlayId, Value>,
    pub local_keymap: Value,
    pub(crate) case_tables: [Value; 4],
    /// GNU's per-buffer variable slots (`struct buffer`, forwarded.rs).
    pub per_buffer: crate::forwarded::PerBuffer,
    /// The base buffer of an indirect buffer, else nil (`base_buffer`).
    pub(crate) base: Value,
    /// A base buffer's live indirect buffers (GNU counts them in
    /// `indirections` and finds them in the buffer list).
    pub(crate) indirect: Vec<Value>,
    /// Overlays inserted into this buffer's tree so far (Overlay::inserted).
    pub overlay_insertions: u64,
    /// What names the state of this buffer's overlays to the windows
    /// showing it: the display's overlay count at their last change
    /// (`Vm::overlay_changed`), 0 while none has shown anything. A value is
    /// given once, so it is another's neither after `buffer-swap-text` nor
    /// in the store `set-buffer-multibyte` makes.
    pub overlay_revision: u64,
}
impl From<Text> for AnnotatedBuffer {
    fn from(text: Text) -> Self {
        Self {
            text,
            overlay_owner: next_overlay_owner(),
            overlay_values: Default::default(),
            local_keymap: Value::NIL,
            case_tables: [Value::NIL; 4],
            per_buffer: Default::default(),
            base: Value::NIL,
            indirect: Vec::new(),
            overlay_insertions: 0,
            overlay_revision: 0,
        }
    }
}
impl Deref for AnnotatedBuffer {
    type Target = Text;
    #[inline]
    fn deref(&self) -> &Text {
        &self.text
    }
}
impl AnnotatedBuffer {
    #[inline]
    pub(crate) fn step_chars_mut(&mut self, from: ByteOffset, n: i64) -> Option<ByteOffset> {
        self.text.step_chars_mut(from, n)
    }
}
impl DerefMut for AnnotatedBuffer {
    #[inline]
    fn deref_mut(&mut self) -> &mut Text {
        &mut self.text
    }
}
impl AnnotatedBuffer {
    /// Fkill_buffer's remains: the text and all that is on it dropped
    /// (`Text::clear`), the state killed, PER_BUFFER the locals it keeps.
    /// A killed indirect buffer still names its base, as GNU's keeps
    /// `base_buffer`, and leaves the text and markers it shared to it.
    pub(crate) fn kill(&mut self, per_buffer: crate::forwarded::PerBuffer) {
        self.text.clear();
        // HOST(pure): the buffer's own state, not a process
        self.text.state.kill();
        self.overlay_values.clear();
        self.overlay_values.shrink_to_fit();
        self.local_keymap = Value::NIL;
        self.case_tables = [Value::NIL; 4];
        self.per_buffer = per_buffer;
        self.indirect = Vec::new();
        self.overlay_insertions = 0;
        self.overlay_revision = 0;
    }
    /// A new buffer sharing this one's text, markers and modification
    /// counts (Fmake_indirect_buffer), at its point and narrowing; all else
    /// is a new buffer's.
    pub(crate) fn share_text(&self) -> Self {
        Self::from(self.text.share())
    }
    pub fn replace(&mut self, range: Range<ByteOffset>, bytes: &[u8]) -> Result<()> {
        self.replace_with_bias(range, bytes, false)
    }
    /// Replace RANGE with BYTES, returning overlays left zero-sized by any deletion.
    pub(crate) fn replace_emptied(
        &mut self,
        range: Range<ByteOffset>,
        bytes: &[u8],
    ) -> Result<Vec<romacs_store::overlays::OverlayId>> {
        self.replace_with_bias_emptied(range, bytes, false)
    }
    /// `Text::rewrite_unanchored' with the store's markers and overlays:
    /// those at its start stay and those after it follow the new text.
    pub(crate) fn rewrite_character(&mut self, range: Range<ByteOffset>, replacement: &[u8]) -> Result<()> {
        self.text.rewrite_unanchored(range, replacement)
    }
    pub fn replace_with_bias(
        &mut self,
        range: Range<ByteOffset>,
        bytes: &[u8],
        before: bool,
    ) -> Result<()> {
        self.text.replace_with_bias(range, bytes, before)
    }
    /// Replace RANGE with BYTES and explicit bias, returning overlays left zero-sized by any deletion.
    pub(crate) fn replace_with_bias_emptied(
        &mut self,
        range: Range<ByteOffset>,
        bytes: &[u8],
        before: bool,
    ) -> Result<Vec<romacs_store::overlays::OverlayId>> {
        self.text.replace_with_bias_emptied(range, bytes, before)
    }
    /// Replace RANGE with a pre-built multibyte store PIECE.
    pub(crate) fn replace_piece_with_bias(
        &mut self,
        range: Range<ByteOffset>,
        piece: romacs_store::Piece,
        before: bool,
    ) -> Result<()> {
        self.text.replace_piece_with_bias(range, piece, before)
    }
    /// The quiet insertion of S at point (`threaded::quiet_insert`): an
    /// append at the end, else the general kernel's replacement of the
    /// empty range at point, markers following by their insertion types.
    /// False only for a dead buffer or a failed replacement: the protocol's
    /// twins have run by then, and must not run again.
    pub fn quiet_insert_utf8(&mut self, s: &str, before: bool) -> bool {
        #[cfg(test)]
        if self.state.live && self.text.point.0 != self.text.len_bytes() {
            QUIET_INTERIOR.with(|n| n.set(n.get() + 1));
        }
        self.insert_utf8_at_point(s, before)
    }
    /// `quiet_insert_utf8`'s storage, for the general call's plain text
    /// (`Vm::insert_plain`), which the quiet path's count leaves out.
    /// BEFORE moves every marker at point past the text, as
    /// `insert-before-markers' does.
    pub fn insert_utf8_at_point(&mut self, s: &str, before: bool) -> bool {
        if !self.state.live { return false; }
        // An append too long for the tail's fast path takes the kernel's.
        if self.text.point.0 == self.text.len_bytes() && self.append_utf8_biased(s, before) {
            return true;
        }
        let at = self.text.point;
        self.replace_with_bias(at..at, s.as_bytes(), before).is_ok()
    }
    pub fn append_utf8(&mut self, s: &str) -> bool {
        self.append_utf8_biased(s, false)
    }
    fn append_utf8_biased(&mut self, s: &str, before: bool) -> bool {
        self.state.live && self.text.append_utf8_with_bias(s, before)
    }
    /// Every Value the buffer holds (properties live in `StorePool`; uninterned keys are visited via `text`).
    pub(crate) fn visit_values(&mut self, f: &mut impl FnMut(&mut Value)) {
        self.visit_values_but(None, f);
    }
    /// A live buffer's undo list is weak, unless it is its base's and so not in
    /// its slot; a dead buffer's is held like the rest of it (`mark_buffer`).
    pub(crate) fn owns_undo_list(&self) -> bool {
        self.state.live && self.base == Value::NIL
    }
    /// `visit_values`, passing over per-buffer slot SKIP (`Vm::undo_round`).
    pub(crate) fn visit_values_but(&mut self, skip: Option<u16>, f: &mut impl FnMut(&mut Value)) {
        f(&mut self.local_keymap);
        for root in &mut self.case_tables { f(root); }
        self.per_buffer.visit_values_but(skip, f);
        self.text.visit_view_values(f);
        // An indirect buffer holds its base alive; the shared text is the base's to visit once.
        f(&mut self.base);
        for buffer in &mut self.indirect { f(buffer); }
        if self.base == Value::NIL { self.text.visit_values(f); }
        for v in self.overlay_values.values_mut() {
            f(v);
        }
    }
    pub fn storage_bytes(&self, capacity: bool) -> usize {
        // The shared text is charged to its base buffer alone.
        let shared = if self.base != Value::NIL { 0 } else {
            self.text.storage_bytes(capacity)
        };
        shared
            + self.text.state.storage_bytes(capacity)
            + self.per_buffer.locals_storage_bytes(capacity)
            + self.indirect.capacity() * size_of::<Value>()
            + (if capacity {
                self.overlay_values.capacity()
            } else {
                self.overlay_values.len()
            }) * (size_of::<(romacs_store::overlays::OverlayId, Value)>() + 1)
    }
}
#[derive(Clone, romacs_snapshot::Snapshot)]
// GC_PUBLIC: marker accessors
pub(crate) struct Marker {
    pub buffer: Value,
    pub anchor: Option<romacs_store::AnchorId>,
    pub bias: romacs_store::Bias,
    /// GNU's charpos where a marker left its buffer: what
    /// `marker-last-position' answers; 0 for one never placed.
    pub last_position: i64,
}
#[derive(Clone, romacs_snapshot::Snapshot)]
// GC_PUBLIC: overlay accessors
pub(crate) struct Overlay {
    pub buffer: Value,
    pub id: Option<romacs_store::overlays::OverlayId>,
    pub front: romacs_store::Bias,
    pub rear: romacs_store::Bias,
    pub properties: Vec<(Value, Value)>,
    /// When it last entered its buffer's overlay tree, by that buffer's
    /// count: GNU's itree puts a node before those with an equal start.
    pub inserted: u64,
}
const _: () = assert!(std::mem::offset_of!(AnnotatedBuffer, text) == 0);
impl Marker {
    pub fn visit_values(&mut self, f: &mut impl FnMut(&mut Value)) {
        f(&mut self.buffer);
    }
}
impl Overlay {
    pub fn visit_values(&mut self, f: &mut impl FnMut(&mut Value)) {
        f(&mut self.buffer);
        for (k, v) in &mut self.properties {
            f(k);
            f(v);
        }
    }
}

/// Why a Lisp `put` failed, in GNU's condition vocabulary.
#[derive(Debug)]
pub(super) enum PlistFault {
    /// `(wrong-type-argument symbolp OBJ)`.
    Symbol(Value),
    /// `(wrong-type-argument plistp PLIST)`, fns.c:2726.
    Plistp(Value),
    /// `(circular-list TAIL)`, FOR_EACH_TAIL.
    Circular(Value),
}

/// GNU's FOR_EACH_TAIL cycle detector (lisp.h:5871-5904), step for step: the
/// tortoise starts at the head and only jumps to TAIL at iteration counts that
/// are powers of two and multiples of FOR_EACH_TAIL_THRESHOLD. Values are
/// compared, never retained across an allocation.
pub(super) struct TailWalk {
    tortoise: Value,
    l: usize,
}
impl TailWalk {
    const THRESHOLD: usize = 4096;
    pub(super) fn new(head: Value) -> Self {
        Self { tortoise: head, l: 0 }
    }
    /// After TAIL has advanced one pair: true when it is back at the tortoise.
    pub(super) fn cycle(&mut self, tail: Value) -> bool {
        if tail == self.tortoise {
            return true;
        }
        self.l += 1;
        if self.l & (Self::THRESHOLD - 1) == 0 && self.l.is_power_of_two() {
            self.tortoise = tail;
        }
        false
    }
}

#[cfg(test)]
thread_local! {
    /// The insertions inside a buffer that took the quiet path.
    pub(crate) static QUIET_INTERIOR: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
