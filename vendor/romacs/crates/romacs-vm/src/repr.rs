//! Core VM representation types: forms, tagged values, hash state, variable
//! redirects, and cohesive non-root VM state clusters.
use crate::{Vm, brand, forwarded, gc, handle};

pub(crate) type NameMap<K, V> = std::collections::HashMap<K, V, NameState>;
pub(crate) type NameSet<K> = std::collections::HashSet<K, NameState>;

/// foldhash seeded by values the map itself holds: its own random seed and a
/// shared one this process leaked to the heap. A map in a world image
/// (`world::arena`) then hashes alike in every process that maps it, where
/// foldhash's own `RandomState` reads a seed each process draws anew.
/// Its own seed and the shared one are kept beside the state made of them,
/// so a copy (`Schema::copy`) hashes as its source does; the state, made
/// once, is what every hash starts from.
#[derive(Clone)]
pub(crate) struct NameState {
    state: foldhash::fast::SeedableRandomState,
    seed: u64,
    shared: &'static foldhash::SharedSeed,
}
// SAFETY: its own seed is a number, and its shared seed the one `default`
// leaked to the heap, never foldhash's global one in a writable static.
unsafe impl romacs_snapshot::SnapshotSafe for NameState {}
impl romacs_snapshot::Schema for NameState {
    const LEAF: bool = true;
    fn walk(&self, _: &mut romacs_snapshot::Walk<'_>) {}
    fn any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn settle(&mut self, _: &mut romacs_snapshot::Settle) {}
    /// The shared seed leaked again, once for every state that shares it:
    /// a copy holds no reference into its source's heap.
    fn copy(&self, c: &mut romacs_snapshot::Copier) -> Self {
        let address = std::ptr::from_ref(self.shared) as usize;
        let shared = c.leaked(address, |_| Box::leak(Box::new(self.shared.clone())));
        Self { state: foldhash::fast::SeedableRandomState::with_seed(self.seed, shared), seed: self.seed, shared }
    }
}

impl Default for NameState {
    fn default() -> Self {
        use std::hash::BuildHasher;
        static SHARED: std::sync::OnceLock<&'static foldhash::SharedSeed> = std::sync::OnceLock::new();
        let random = || std::collections::hash_map::RandomState::new().hash_one(0u8);
        let shared = *SHARED.get_or_init(|| Box::leak(Box::new(foldhash::SharedSeed::from_u64(random()))));
        let seed = random();
        NameState { state: foldhash::fast::SeedableRandomState::with_seed(seed, shared), seed, shared }
    }
}

impl std::hash::BuildHasher for NameState {
    type Hasher = foldhash::fast::FoldHasher<'static>;
    fn build_hasher(&self) -> Self::Hasher {
        self.state.build_hasher()
    }
}

pub type Result<T> = std::result::Result<T, String>;

/// Opaque compiler identity. Source APIs cannot construct one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, romacs_snapshot::Snapshot)]
pub struct GeneratedName(pub(crate) u64);
impl std::fmt::Display for GeneratedName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Debug, romacs_snapshot::Snapshot)]
pub enum Form {
    Int(i64),
    Float(f64),
    Sym(String),
    /// Compiler-only identity; neither the reader nor JSON transport produces it.
    #[doc(hidden)]
    Generated(GeneratedName),
    List(Vec<Form>),
    String(String),
    Bytes(Vec<u8>),
    Vector(Vec<Form>),
    Dotted(Vec<Form>, Box<Form>),
    /// Compiler-only: a heap object with no source spelling (a closure, a
    /// buffer, ...) carried by a macro expansion or an `eval` datum, exactly
    /// as GNU's evaluator carries it (src/eval.c eval_sub). Produced only by
    /// `Vm::expansion_form`; the object is rooted while the form lives
    /// (`FormObject`), and it must not outlive the compilation that
    /// consumes it, which moves it into a traced `Op::Const`.
    #[doc(hidden)]
    Object(handle::FormObject),
}
// SAFETY: a form's objects are rooted handles (`FormObject`), never raw Values.
unsafe impl crate::brand::Plain for Form {}
impl Form {
    pub fn from_json(v: serde_json::Value) -> Result<Self> {
        match v {
            serde_json::Value::Number(n) => n
                .as_i64()
                .map(Self::Int)
                .or_else(|| n.as_f64().map(Self::Float))
                .ok_or_else(|| "number required".into()),
            serde_json::Value::String(s) => Ok(Self::Sym(s)),
            serde_json::Value::Array(a) => Ok(Self::List(
                a.into_iter().map(Self::from_json).collect::<Result<_>>()?,
            )),
            serde_json::Value::Object(mut o) if o.len() == 1 && o.contains_key("string") => {
                let Some(val) = o.remove("string") else {
                    return Err("string literal required".into());
                };
                Ok(Self::String(
                    val.as_str()
                        .ok_or("string literal required")?
                        .to_owned(),
                ))
            }
            serde_json::Value::Object(mut o) if o.len() == 1 && o.contains_key("vector") => {
                let Some(a) = o.remove("vector") else {
                    return Err("vector literal required".into());
                };
                Ok(Self::Vector(
                    a.as_array()
                        .ok_or("vector literal required")?
                        .iter()
                        .cloned()
                        .map(Self::from_json)
                        .collect::<Result<_>>()?,
                ))
            }
            _ => Err("invalid already-read form transport".into()),
        }
    }
    pub(crate) fn name(&self) -> Result<crate::Name> {
        match self {
            Self::Sym(s) => Ok(crate::Name::Source(s.clone())),
            Self::Generated(id) => Ok(crate::Name::Generated(*id)),
            _ => Err("symbol required".into()),
        }
    }
    pub(crate) fn sym(&self) -> Result<&str> {
        if let Self::Sym(s) = self {
            Ok(s)
        } else {
            Err("symbol required".into())
        }
    }
    pub(crate) fn list(&self) -> Result<&[Form]> {
        if let Self::List(a) = self {
            Ok(a)
        } else if matches!(self, Self::Sym(s) if s == "nil") {
            Ok(&[])
        } else {
            Err("list required".into())
        }
    }
}

/// Two-bit fixnums and three-bit reference tags; private indices move at collection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) struct Value(pub(crate) u64);

/// A Value no collection frees or moves: nil, t, unbound, a fixnum, a
/// primitive, or a symbol that is not an obarray's (`reclaim_obarray_symbols`
/// frees those and reuses their slots). Plain data, so orchestration may carry
/// one across a collection point (`brand`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Imm(Value);
// SAFETY: `Imm::new` admits only values no collection frees or moves.
unsafe impl brand::Plain for Imm {}
impl Imm {
    pub(crate) fn new(vm: &Vm, value: Value) -> Option<Self> {
        let fixed = match value.tag() {
            1 | 6 => true,
            7 => value.payload() == 0 || !vm.reclaimable(value.payload() as usize - 1),
            _ => value == Value::NIL || value == Value::TRUE,
        };
        fixed.then_some(Imm(value))
    }
    pub(crate) fn get(self) -> Value {
        self.0
    }
}

impl Value {
    pub const NIL: Self = Self(0);
    pub const TRUE: Self = Self(2);
    pub(crate) const UNBOUND: Self = Self(7);
    pub const MAX_FIXNUM: i64 = (1i64 << 61) - 1;
    pub const MIN_FIXNUM: i64 = -(1i64 << 61);
    // Logical tags retain their arena numbers. Physical 101 belongs to fixnums;
    // cells use 010 with a one-based payload, leaving bare 010 for t.
    #[inline(always)]
    pub(crate) fn tag(self) -> u64 {
        if self.0 & 3 == 1 {
            1
        } else if self.0 & 7 == 2 && self != Self::TRUE {
            5
        } else {
            self.0 & 7
        }
    }
    #[inline(always)]
    pub(crate) fn payload(self) -> u64 {
        (self.0 >> 3) - u64::from(self.0 & 7 == 2 && self != Self::TRUE)
    }
    pub fn integer(n: i64) -> Result<Self> {
        Self::fixnum(n).ok_or_else(|| "fixnum overflow (bignums not implemented)".into())
    }
    /// The fixnum N, allocation-free for threaded handlers: a Result's error
    /// String, or an out-of-line call returning through a stack slot, stops
    /// LLVM from tail-dispatching to the next handler, so loops would grow
    /// the native stack.
    #[inline(always)]
    pub fn fixnum(n: i64) -> Option<Self> {
        (Self::MIN_FIXNUM..=Self::MAX_FIXNUM).contains(&n).then_some(Self(((n as u64) << 2) | 1))
    }
    pub(crate) fn integer_value(self) -> Option<i64> {
        (self.tag() == 1).then_some((self.0 as i64) >> 2)
    }
    pub fn as_integer(self) -> Result<i64> {
        self.integer_value()
            .ok_or_else(|| "integer required".into())
    }
    pub(crate) const fn reference(index: usize, tag: u64) -> Self {
        if tag == 5 {
            Self((((index as u64) + 1) << 3) | 2)
        } else {
            Self(((index as u64) << 3) | tag)
        }
    }
    /// The payload of a reference of logical tag TAG. Every caller passes a
    /// constant: a tag that is its own three bits (0, 3, 4, 6, 7) is then one
    /// mask and compare, and only fixnums and cells take `tag`'s decode.
    #[inline(always)]
    pub(crate) fn index_if(self, tag: u64) -> Option<usize> {
        match tag {
            0 | 3 | 4 | 6 | 7 => (self.0 & 7 == tag).then_some((self.0 >> 3) as usize),
            _ => (self.tag() == tag).then_some(self.payload() as usize),
        }
    }
    #[inline(always)]
    pub(crate) fn index(self, tag: u64) -> Result<usize> {
        self.index_if(tag).ok_or_else(|| wrong_tag(tag))
    }
    /// Whether this value has logical tag TAG; every caller passes a
    /// constant. A tag that is its own three bits is one mask and compare,
    /// as in `index_if`. `tag() == TAG` also pays the fixnum test, which
    /// LLVM does not fold away: a cons test is 8 instructions against 3.
    #[inline(always)]
    pub(crate) fn tag_is(self, tag: u64) -> bool {
        match tag {
            0 | 3 | 4 | 6 | 7 => self.0 & 7 == tag,
            1 => self.0 & 3 == 1,
            5 => self.0 & 7 == 2 && self != Self::TRUE,
            _ => self.tag() == tag,
        }
    }
    /// The object table entry this object reference names: its index less
    /// one. Nil shares the tag with index 0 and names no object; taking its
    /// entry is the caller's bug, which a debug build stops at and a release
    /// build signals. Neither wraps to a wrong entry.
    pub(crate) fn object_index(self) -> Result<usize> {
        let index = self.index(0)?;
        debug_assert!(index != 0, "object_index: nil names no object table entry");
        index.checked_sub(1).ok_or_else(|| "nil names no object".into())
    }
    /// As `object_index`, None for nil and every other non-object, where
    /// the caller means "no object" by them.
    pub(crate) fn object_index_if(self) -> Option<usize> {
        self.index_if(0)?.checked_sub(1)
    }
}

/// `Value::index`'s refusal, built only when it is one. Callers that test
/// with `index` meet it on ordinary control flow, so its text is copied from
/// a constant rather than formatted.
#[cold]
#[inline(never)]
fn wrong_tag(tag: u64) -> String {
    const TEXT: [&str; 8] = [
        "wrong value type (expected tag 0)", "wrong value type (expected tag 1)",
        "wrong value type (expected tag 2)", "wrong value type (expected tag 3)",
        "wrong value type (expected tag 4)", "wrong value type (expected tag 5)",
        "wrong value type (expected tag 6)", "wrong value type (expected tag 7)",
    ];
    TEXT.get(tag as usize).map_or_else(|| format!("wrong value type (expected tag {tag})"), |&text| text.into())
}

/// A variable's declaration as one with buffer-local values: written at
/// its first localization (GNU's `SYMBOL_LOCALIZED` and `local_if_set`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) enum Localness {
    /// Never localized: no buffer has a local value of it.
    Never,
    /// `make-local-variable`: a buffer has a local once made there.
    Explicit,
    /// `make-variable-buffer-local`: setting it makes the buffer's local.
    Automatic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) enum VariableRedirect {
    /// A slot value whose assignment still needs the general checks.
    Plain,
    /// A plain variable that may be assigned directly to its slot.
    PlainWritable,
    /// GNU `SYMBOL_LOCALIZED`: buffers may hold local values of it, each in
    /// its own store. Set-only: never cleared once published.
    Localized,
    /// A built-in's native default, with per-buffer values as `Localized`'s,
    /// held as the native storage holds them (`Vm::localized_value`).
    LocalizedForwarded(forwarded::Fwd),
    /// GNU `SYMBOL_VARALIAS` (lisp.h): this variable IS another one. Holds a
    /// stable slot ID, never a moving heap Value, so it needs no tracing.
    Alias(usize),
    /// GNU `SYMBOL_FORWARDED` (lisp.h): a built-in variable whose value lives
    /// in runtime storage (`forwarded.rs`), never in the symbol's value cell.
    Forwarded(forwarded::Fwd),
}

/// What a `let` of a variable bound, GNU's `SPECPDL_LET` kinds (eval.c
/// `specbind`): its one value, the default of a variable that has no
/// local in the buffer where the `let` ran, or that buffer's local.
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) enum Let {
    /// `SPECPDL_LET`: a variable with no per-buffer values.
    Plain,
    /// `SPECPDL_LET_DEFAULT`: the default of a localized variable.
    Default,
    /// `SPECPDL_LET_LOCAL`: the owner buffer's local.
    Local,
}

/// A symbol's declaration as the compiler sees it (`Vm::special_kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, romacs_snapshot::Snapshot)]
pub(crate) enum SpecialKind {
    Lexical = 0,
    FileLocal = 1,
    Global = 2,
}

/// One recent_keys entry: an input character or event symbol, or the
/// command it ran, which `recent-keys' shows as (nil . COMMAND).
#[derive(Clone, romacs_snapshot::Snapshot)]
pub(crate) enum RecentKey { Char(i64), Event(String), Command(String) }

/// lossage_limit's default.
pub(crate) const RECENT_KEYS: usize = 300;

/// timefns.c's local time zone after set-time-zone-rule: the process's
/// TZ (the start), the system wall clock (nil or `wall'), GNU's utc_tz
/// (t or 0), or a rule string.
#[derive(Clone, romacs_snapshot::Snapshot)]
pub(crate) enum LocalZone { Process, Wall, Utc, Rule(String) }

/// `Vm::call_flags` bit: profiler, debug-on-next-call, or debug-on-exit is active.
pub(crate) const CALL_PROFILER: u8 = 1 << 0;
/// `Vm::call_flags` bit: startup call observation is active (`Backtrace::observe`).
pub(crate) const CALL_OBSERVING: u8 = 1 << 1;

/// GC accounting, timing, log, pacing, and stress state (`gc.rs`).
#[derive(romacs_snapshot::Snapshot)]
pub(crate) struct GcAccounting {
    pub(crate) stats: gc::HeapStats,
    /// Where the last collection's time went (`romacs--gc-phases').
    pub(crate) times: gc::GcTimes,
    /// The collections since the usage log last read them.
    pub(crate) collection_log: gc::CollectionLog,
    pub(crate) retained: usize,
    /// Payload bytes (string text, vector slots) allocated since the last
    /// collection, which GNU charges to `consing_until_gc' with the objects
    /// themselves (alloc.c make_uninit_multibyte_string, allocate_vectorlike).
    pub(crate) payload_bytes: usize,
    /// The payload (`data::payload_bytes`) the last full's mark traced:
    /// with `retained', the live heap the proportional rule paces by, so
    /// a big kept vector or string spaces out the collections that trace it.
    pub(crate) marked_payload: usize,
    /// Compiled code units (IR ops, lowered instructions) the last
    /// collection traced: with `retained', what a collection traverses.
    pub(crate) code: usize,
    /// An embedder's pacing floor (`set_collection_floor'), which replaces
    /// the Lisp pacing variables while set.
    pub(crate) floor: Option<usize>,
    /// The payload the last collection kept, as allocation charges it
    /// (`data::payload_bytes`), measured only for a job's budget
    /// (`Vm::job_live`).
    pub(crate) retained_payload: usize,
    /// Test mode: a moving collection at every Nth Lisp entry (`gc.rs`).
    pub(crate) stress: gc::Stress,
}

impl GcAccounting {
    pub(crate) fn new() -> Self {
        Self {
            stats: gc::HeapStats::default(),
            times: gc::GcTimes::default(),
            collection_log: gc::CollectionLog::default(),
            retained: 0,
            payload_bytes: 0,
            marked_payload: 0,
            code: 0,
            floor: None,
            retained_payload: 0,
            stress: gc::Stress::from_env(),
        }
    }
}

/// Tree-sitter deferred/plain redisplay tracking (`display.rs`).
#[derive(Default, romacs_snapshot::Snapshot)]
pub(crate) struct TreesitRedisplay {
    /// The windows redisplay left plain for a first parse (`land_treesit').
    pub(crate) plain: Vec<u64>,
    /// The frame being built shows a small edit before its parse
    /// (`defer_parse'): the windows it leaves as they are.
    pub(crate) deferred: Option<Vec<u64>>,
    /// A parse that frame defers runs on a thread, whose landing wakes the
    /// next (`land_treesit').
    pub(crate) running: bool,
}

/// Test-only hit counters and toggles folded into one `Vm` field.
#[cfg(test)]
#[derive(Default, romacs_snapshot::Snapshot)]
pub(crate) struct TestStats {
    // CELL(Plain)
    pub(crate) variable_read_probes: std::cell::Cell<usize>,
    pub(crate) speculative_hits: usize,
    pub(crate) inline_hits: usize,
    /// Calls a direct site made of a general closure it remembered (`GENERAL_ENTRY`).
    pub(crate) general_hits: usize,
    /// Calls a site made of a generated primitive it remembered (`GENERATED_ENTRY`).
    pub(crate) generated_hits: usize,
    /// Member calls a continuation made of the closure it remembered (`KEntry`).
    pub(crate) k_entry_hits: usize,
    /// Calls that found their symbol's resolution remembered (`SymbolEntry`).
    pub(crate) symbol_entry_hits: usize,
    /// Applies a direct site made without the generic path.
    pub(crate) apply_hits: usize,
    pub(crate) disable_inline: bool,
    pub(crate) speculative_misses: usize,
    /// Times `buffer_index` resolved the current buffer afresh.
    pub(crate) buffer_resolutions: usize,
}

#[cfg(test)]
mod object_index_tests {
    use super::*;
    /// An object reference's entry is its index less one; nil names none.
    #[test]
    fn an_object_reference_names_its_entry_and_nil_none() {
        assert_eq!(Value::reference(5, 0).object_index(), Ok(4));
        assert_eq!(Value::reference(5, 0).object_index_if(), Some(4));
        assert_eq!(Value::NIL.object_index_if(), None);
    }
    /// Taking nil's entry is the caller's bug: a debug build stops there.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "nil names no object table entry")]
    fn a_debug_build_stops_at_nils_entry() {
        let _ = Value::NIL.object_index();
    }
    /// A release build signals it, and never wraps to an entry.
    #[cfg(not(debug_assertions))]
    #[test]
    fn a_release_build_signals_for_nils_entry() {
        assert!(Value::NIL.object_index().is_err());
    }
}
