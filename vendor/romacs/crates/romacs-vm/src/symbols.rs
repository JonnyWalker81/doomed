//! Symbol slot allocation, initial obarray membership, function cell
//! definition, and special-variable declaration.
use crate::{GeneratedName, Result, Slot, SpecialKind, Value, Vm, data, known, names, obarray, prim, slots};
pub(crate) mod with_pos;

impl Vm {
    /// Publish a semantic function-cell write atomically with both invalidators.
    /// Slot stamps retain precise source-macro dependencies; the world epoch
    /// guards speculative dispatch, including intervening writes to other slots.
    pub(crate) fn define_function(&mut self, slot: usize, value: Value, is_macro: bool) -> Result<()> {
        if self.tracking.is_some() {
            self.tracked_function(slot);
        }
        let world = self
            .world_version
            .checked_add(1)
            .ok_or("world version overflow")?;
        let version = self.slots[slot]
            .version
            .checked_add(1)
            .ok_or("function version overflow")?;
        let old = std::mem::replace(&mut self.slots[slot].function, value);
        self.charge_definition(old, value);
        let previous = std::mem::replace(&mut self.slots[slot].version, version);
        self.slots[slot].is_macro = is_macro;
        self.world_version = world;
        self.command_set.changed(slot);
        if self.macro_record.named(slot) {
            self.log_macro_write(slot, previous);
        }
        Ok(())
    }

    /// Record whether `names' maps SLOT's name to SLOT.
    pub(crate) fn set_initial_obarray(&mut self, slot: usize, interned: bool) {
        self.slots.set_home(slot, if interned { slots::Home::Initial } else { slots::Home::Kept });
        // A void symbol's interning changes no command.
        if self.slots.get(slot).is_some_and(|s| !matches!(s.function, Value::NIL | Value::UNBOUND)) {
            self.command_set.changed(slot);
        }
    }

    /// Whether SLOT's symbol is interned in the initial obarray: whether
    /// SLOT's own name names it (`names`), found without hashing the name.
    pub(crate) fn in_initial_obarray(&self, slot: usize) -> bool {
        self.slots.get(slot).is_some_and(|s| s.home == slots::Home::Initial)
    }

    /// Whether SLOT's symbol is one the collector reclaims once unreached:
    /// of an obarray of its own, or uninterned.
    #[inline(always)]
    pub(crate) fn reclaimable(&self, slot: usize) -> bool {
        self.slots.get(slot).is_some_and(|s| s.home.reclaimable())
    }

    pub(crate) fn slot(&mut self, name: &str) -> usize {
        match self.names.get(name) {
            Some(&i) => i,
            None => self.new_slot(name, names::text_key(name)),
        }
    }

    /// The slot of a new symbol interned in the initial obarray, named NAME
    /// (key text) whose key (names.rs) is KEY: no name names it yet.
    pub(crate) fn new_slot(&mut self, name: &str, key: Box<[u8]>) -> usize {
        let i = self.slots.len();
        self.names.insert_key(key, i);
        self.symbol_names.push(name.to_owned());
        self.slots.push(Slot::with_home(slots::Home::Initial));
        let was_unmade = self.unmade_specials.remove(name);
        if was_unmade { self.slots.set_special(i, true); }
        self.initialize_variable_redirect(name, i);
        self.initialize_annotation_slot(name, i);
        self.initialize_case_table_slot(name, i);
        self.initialize_face_slot(name, i);
        self.initialize_environment_slot(name);
        self.initialize_c_special(name, i);
        if name == "charset-list" { self.ensure_charsets(); }
        prim::initialize_coding_slot(self, name);
        if was_unmade && name == "features" {
            // fns.c:6827: `features' starts as `(emacs)', materialized on
            // first intern so `Vm::new' leaves the heap empty.
            let emacs = self.intern("emacs");
            let list = self.alloc_cons(emacs, Value::NIL);
            self.set_var(i, list);
            // fns.c:6826 `Fmake_var_non_special': a `let' of `features' in
            // lexical code is lexical (treesit's font-lock validator binds
            // one around `display-warning', which `require's).
            self.declare_special_slot(i, false);
        }
        // The first `obarray' is the variable, its slot kept as GNU's
        // `Vobarray' is its symbol's; one interned after it was uninterned
        // is a plain symbol, as in GNU.
        if name == "obarray" && self.known_slots[known::Known::Obarray as usize] == usize::MAX {
            self.known_slots[known::Known::Obarray as usize] = i;
            let cell_value = self.allocate_object(data::Object::Obarray(Box::new(obarray::Obarray::new(3, true))));
            self.set_var(i, cell_value);
            self.slots.set_special(i, true);
        }
        i
    }

    pub(crate) fn generated_symbol(&mut self, id: GeneratedName) -> Value {
        let slot = if let Some(&slot) = self.generated_symbols.get(&id) {
            slot
        } else {
            let slot = self.slots.len();
            self.symbol_names.push(format!("#:vm2-temp-{id}"));
            self.slots.push(Slot::new());
            self.generated_symbols.insert(id, slot);
            self.generated_slots.insert(slot, id);
            slot
        };
        Value::reference(slot + 1, 7)
    }

    /// How the compiler treats NAME, for cache validity: the two kinds of
    /// special compile differently (a global special binds lambda parameters
    /// dynamically, a file-local one only `let`, VM2-VD1), so a cache key must
    /// tell them apart.
    pub(crate) fn special_kind(&self, name: &str) -> SpecialKind {
        if self.special_name(name) {
            SpecialKind::Global
        } else if self.mutator.file_specials.contains(name) {
            SpecialKind::FileLocal
        } else {
            SpecialKind::Lexical
        }
    }

    /// Declare before compilation; only these names get dynamic let bindings.
    pub(crate) fn declare_special_raw(&mut self, name: &str, value: Value) {
        let i = self.slot(name);
        self.declare_special_slot(i, true);
        self.set_var(i, value);
    }
}
