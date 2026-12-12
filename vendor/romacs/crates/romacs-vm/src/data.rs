//! Strand-owned literal and sequence storage. Tag zero with a nonzero index
//! denotes an object; nil remains zero. Strings use GNU internal encoding,
//! indexed by characters rather than bytes. No global mutator or table.
use super::*;
pub(crate) use crate::bool_vector::BoolVector;
pub(crate) use crate::numbers::bignum_ops::Bignum;
#[cfg(test)]
#[path = "string_cursor_tests.rs"]
mod string_cursor_tests;
#[path = "str_bytes.rs"]
mod str_bytes;
pub(crate) use str_bytes::{INLINE_BYTES, StrBytes};

/// The bytes OBJECT holds beyond its own slot, as GNU charges them to the
/// next collection: a string's text, a vector's or record's slots, a bool
/// vector's bits; and a bignum's digits, which live outside the tables.
/// What the memory profiler charges for OBJECT when it is made: the entry
/// and the storage `heap_stats' counts as live (GNU's malloc_probe sizes).
pub(super) fn profiled_bytes(object: &Object) -> usize {
    size_of::<Object>()
        + match object {
            Object::String(s) | Object::RawString(s) => s.storage_bytes(false),
            Object::Bytes(bytes) => bytes.len(),
            Object::Vector(slots) | Object::Record(slots) => slots.len() * size_of::<Value>(),
            Object::BoolVector(bits) => bits.bytes.len(),
            Object::HashTable(table) => table.storage_bytes(false),
            _ => 0,
        }
}

/// OBJECT's text when it is a string or a byte string.
#[inline]
fn object_text(object: &Object) -> Option<crate::lstring::StrView<'_>> {
    match object {
        Object::String(s) | Object::RawString(s) => Some(s.view()),
        Object::Bytes(bytes) => Some(crate::lstring::StrView { bytes, chars: bytes.len(), multibyte: false }),
        _ => None,
    }
}

pub(super) fn payload_bytes(object: &Object) -> usize {
    match object {
        Object::String(s) | Object::RawString(s) => s.bytes.len(),
        Object::Bytes(bytes) => bytes.len(),
        Object::BoolVector(bits) => bits.bytes.len(),
        Object::Vector(slots) | Object::Record(slots) => slots.len() * std::mem::size_of::<Value>(),
        Object::Bignum(digits) => usize::try_from(digits.bits().div_ceil(8)).unwrap_or(usize::MAX),
        _ => 0,
    }
}

impl super::gc::Consed {
    /// OBJECT was allocated: a float, a string, or anything else as vector cells.
    pub(super) fn count(&mut self, object: &Object) {
        match object {
            Object::Float(_) => self.floats += 1,
            Object::String(s) | Object::RawString(s) => {
                self.strings += 1;
                self.string_chars += s.bytes.len() as u64;
            }
            Object::Bytes(bytes) => {
                self.strings += 1;
                self.string_chars += bytes.len() as u64;
            }
            other => self.vector_cells += (profiled_bytes(other) / size_of::<Value>()) as u64,
        }
    }
}

#[derive(Clone, romacs_snapshot::Snapshot)]
pub(super) enum Object {
    // GC_CLASS(Free)
    SyntaxTable(std::collections::BTreeMap<u32, romacs_regex::SyntaxClass>),
    // GC_CLASS(Free)
    Float(f64),
    // GC_CLASS(Free)
    Bignum(Bignum),
    // GC_CLASS(Barrier)
    Window(Box<window::Window>),
    // GC_CLASS(Barrier)
    Frame(Box<frame::Frame>),
    // GC_CLASS(Barrier)
    Terminal(Box<frame::Terminal>),
    // GC_CLASS(Barrier)
    WindowConfiguration(Box<crate::window::WindowConfiguration>),
    /// At rest in an image: `foreign_resource` refuses a live connection or
    /// statement, whose handles are SQLite's, in its own heap.
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    Sqlite(Box<crate::sqlite::Handle>),
    /// What a dynamic module made: a user pointer, or the native half of a
    /// module function (its closure, traced). At rest in an image:
    /// `foreign_resource` refuses every one, its pointers being this
    /// process's (`module.rs`).
    #[snapshot(at_rest)]
    // GC_CLASS(Barrier)
    Module(Box<crate::module::Native>),
    /// At rest in an image: `foreign_resource` refuses every live treesit
    /// object.
    #[snapshot(at_rest)]
    // GC_CLASS(Barrier)
    Treesit(Box<crate::treesit::Object>),
    // GC_CLASS(Barrier)
    Process(Box<crate::subprocess::Process>),
    // GC_CLASS(Barrier)
    Finalizer(Value), // alloc.c's: its function, nil once called (gc.rs dooms it)
    // GC_CLASS(Barrier)
    SymbolWithPos(Value, Value), // lisp.h's Lisp_Symbol_With_Pos: a bare symbol, a fixnum position
    // GC_CLASS(Barrier)
    String(Box<LispString>),
    // GC_CLASS(Barrier)
    RawString(Box<LispString>),
    // GC_CLASS(Barrier)
    Vector(Vec<Value>),
    // GC_CLASS(Free)
    BoolVector(Box<BoolVector>),
    // GC_CLASS(Barrier)
    Record(Vec<Value>),
    // Their nodes are shared and locked, so a node's store hooks no one entry:
    // their contents are written only through char_table.rs's funnel (`wrote`),
    // which every write method passes and the collector's barrier will hook.
    // Past it only the collector's own visits write (PAST_THE_BARRIER).
    // GC_CLASS(Barrier)
    CharTable(Box<char_table::CharTable>),
    // GC_CLASS(Barrier)
    SubCharTable(char_table::CharTableNodeHandle),
    // Text shared by indirect buffers is traced from the base alone.
    // GC_CLASS(Barrier)
    Buffer(Box<annotations::AnnotatedBuffer>),
    // GC_CLASS(Barrier)
    Marker(Box<annotations::Marker>),
    // GC_CLASS(Barrier)
    Overlay(Box<annotations::Overlay>),
    // GC_CLASS(Free)
    Bytes(Vec<u8>),
    // GC_CLASS(Barrier)
    ByteBuffer(Box<bytes::ByteBuffer>),
    // Stores go through its setters (`Table::hash_mut`, hash.rs alone), weak ones' too.
    // GC_CLASS(Barrier)
    HashTable(Box<hash::HashTable>),
    // GC_CLASS(Barrier)
    Obarray(Box<obarray::Obarray>),
    /// An encoded value graph held whole, never placed in this VM: a seed
    /// `romacs--seed-build` made, which a send forwards as it is
    /// (`frozen/seed.rs`). At rest in an image: `foreign_resource` refuses
    /// it, its sealed memfd being this process's.
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    Backing(crate::frozen::Backing),
    /// Transient chunked piece during `insert-file-contents`, never live at rest.
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    FileChunks(Box<romacs_store::Piece>),
    /// A free table entry (table.rs `sweep`): no Value names it but a
    /// stale one, which finds no object here. Never in an image, whose
    /// tables are dense (gc.rs `collect_compacting`).
    // GC_CLASS(Free)
    Free,
}
const _: [(); 32] = [(); size_of::<Object>()];
impl Object {
    /// Keep the slot in step with the encoding after a character store.
    #[inline]
    fn reclassify_string(&mut self) {
        let utf8 = match self {
            Self::String(s) if !s.is_utf8() => false,
            Self::RawString(s) if s.is_utf8() => true,
            _ => return,
        };
        let (Self::String(s) | Self::RawString(s)) = std::mem::replace(self, Self::Bytes(Vec::new())) else {
            unreachable!("string slot checked above");
        };
        *self = if utf8 { Self::String(s) } else { Self::RawString(s) };
    }

    /// The resource of this process an object holds, which no other
    /// process could use, named; None for data. Every variant is named
    /// here, so a new one is classified before it compiles.
    pub(super) fn foreign_resource(&self) -> Option<&'static str> {
        match self {
            Object::Sqlite(handle) => handle.is_live().then_some("a live sqlite object"),
            Object::Module(_) => Some("a dynamic module's object"),
            Object::Treesit(t) => t.foreign_resource(),
            // Its pipes, pty and child are the subprocess table's, which a
            // VM at rest holds none of; a live process is one of them.
            Object::Process(process) => process.alive.then_some("a live process"),
            // The terminal's device is the terminal host's, which a VM at
            // rest holds none of; the object is its parameters.
            Object::Terminal(_) => None,
            Object::Backing(_) => Some("a frozen backing"),
            Object::SyntaxTable(_) | Object::Float(_) | Object::Bignum(_) | Object::Window(_) | Object::Frame(_)
            | Object::WindowConfiguration(_) | Object::String(_) | Object::RawString(_) | Object::Vector(_)
            | Object::BoolVector(_) | Object::Record(_) | Object::CharTable(_) | Object::SubCharTable(_)
            | Object::Buffer(_) | Object::Marker(_) | Object::Overlay(_) | Object::Bytes(_)
            | Object::FileChunks(_) | Object::ByteBuffer(_) | Object::HashTable(_) | Object::Obarray(_) | Object::Finalizer(_) | Object::SymbolWithPos(..) | Object::Free => None,
        }
    }
}
/// What a copy (`Schema::copy`) makes of an at-rest variant, whose payload
/// is this process's: a sqlite object closed, as its clone is; a
/// tree-sitter query uncompiled, compiled again at its first use; a parser
/// deleted, as `treesit-parser-delete` leaves one, with no runtime parser;
/// any other tree-sitter object, and a frozen backing, a free entry, which
/// Lisp reads only as an invalid object.
impl romacs_snapshot::Disarm for Object {
    fn disarmed(&self, _: &mut romacs_snapshot::Copier) -> Self {
        match self {
            Object::Sqlite(handle) => Object::Sqlite(Box::new((**handle).clone())),
            Object::Treesit(object) => match &**object {
                crate::treesit::Object::Query(query) => Object::Treesit(Box::new(crate::treesit::Object::Query(crate::treesit::Query {
                    language: query.language, source: query.source, compiled: None,
                }))),
                crate::treesit::Object::Parser(parser) => Object::Treesit(Box::new(crate::treesit::Object::Parser(parser.dead()))),
                _ => Object::Free,
            },
            _ => Object::Free,
        }
    }
}

const PROP_HAD_INTERVALS: u8 = 1;
const PROP_UNINTERNED_KEY: u8 = 2;

/// A string's text properties on `romacs_store::Runs<PropSet<StoreVal>>`.
/// Invariant on a finished `LispString`: either `runs.is_empty()` (no heap block)
/// or `runs.len() == bytes.len() && !runs.props_is_empty()`.
#[derive(Clone, Default, romacs_snapshot::Snapshot)]
pub(crate) struct StringProperties {
    runs: romacs_store::Runs<romacs_store::PropSet<crate::store_val::StoreVal>>,
    flags: u8,
}

impl StringProperties {
    pub(crate) fn from_runs(runs: romacs_store::Runs<romacs_store::PropSet<crate::store_val::StoreVal>>, uninterned: bool) -> Self {
        if runs.props_is_empty() { return Self::default(); }
        Self { runs, flags: PROP_HAD_INTERVALS | if uninterned { PROP_UNINTERNED_KEY } else { 0 } }
    }
    #[inline] pub(crate) fn is_absent(&self) -> bool { self.runs.is_empty() }
    #[inline] pub(crate) fn is_empty(&self) -> bool { self.runs.props_is_empty() }
    #[inline] pub(crate) fn has_intervals(&self) -> bool { self.flags & PROP_HAD_INTERVALS != 0 || !self.runs.props_is_empty() }
    #[inline] pub(crate) fn has_uninterned_key(&self) -> bool { self.flags & PROP_UNINTERNED_KEY != 0 }
    #[inline] pub(crate) fn runs(&self) -> &romacs_store::Runs<romacs_store::PropSet<crate::store_val::StoreVal>> { &self.runs }
    #[inline] pub(crate) fn has_key(&self, key: crate::properties::Key) -> bool { self.runs.has_prop_key(crate::store_val::store_key(key)) }
    #[inline] pub(crate) fn reset(&mut self) { *self = Self::default(); }
    #[inline] pub(crate) fn storage_bytes(&self) -> usize { if self.runs.is_empty() { 0 } else { self.runs.count() * 64 } }

    fn ensure_len(&mut self, len: usize) {
        let cur = self.runs.len();
        if cur < len {
            self.runs.splice(cur..cur, romacs_store::Runs::new(len - cur, romacs_store::PropSet::default()));
        }
    }
    fn collapse_if_empty(&mut self) {
        if self.runs.props_is_empty() { self.runs = romacs_store::Runs::default(); }
    }
    pub(crate) fn into_for_len(mut self, len: usize) -> Self {
        if self.runs.props_is_empty() { self.runs = romacs_store::Runs::default(); } else { self.ensure_len(len); }
        self
    }
    pub(crate) fn into_runs_of_len(mut self, len: usize) -> (romacs_store::Runs<romacs_store::PropSet<crate::store_val::StoreVal>>, bool) {
        if self.runs.props_is_empty() { return (romacs_store::Runs::new(len, romacs_store::PropSet::default()), false); }
        self.ensure_len(len);
        let uninterned = self.has_uninterned_key();
        (self.runs, uninterned)
    }
    pub(crate) fn put_pairs(&mut self, str_len: usize, range: std::ops::Range<usize>, pairs: &[(romacs_store::Key, crate::store_val::StoreVal, romacs_store::Typed)], uninterned: bool) {
        if range.is_empty() || pairs.is_empty() { return; }
        self.flags |= PROP_HAD_INTERVALS | if uninterned { PROP_UNINTERNED_KEY } else { 0 };
        self.ensure_len(str_len.max(range.end));
        self.runs.put_props(range, pairs);
        self.collapse_if_empty();
    }
    pub(crate) fn put_value(&mut self, str_len: usize, range: std::ops::Range<usize>, key: crate::properties::Key, value: Value, uninterned: bool, pool: &mut crate::store_val::StorePool) {
        if !range.is_empty() {
            let sv = pool.intern(value);
            self.put_pairs(str_len, range, &[(crate::store_val::store_key(key), sv, romacs_store::Typed::None)], uninterned);
        }
    }
    pub(crate) fn remove_keys(&mut self, range: std::ops::Range<usize>, keys: &[romacs_store::Key]) {
        let end = range.end.min(self.runs.len());
        if range.start < end && !keys.is_empty() {
            self.runs.remove_props(range.start..end, keys);
            self.collapse_if_empty();
        }
    }
    pub(crate) fn set_props(&mut self, str_len: usize, range: std::ops::Range<usize>, set: romacs_store::PropSet<crate::store_val::StoreVal>, uninterned: bool) {
        if range.is_empty() { return; }
        if set.is_empty() {
            let end = range.end.min(self.runs.len());
            if range.start < end { self.runs.set_prop_set(range.start..end, set); self.collapse_if_empty(); }
            return;
        }
        self.flags |= PROP_HAD_INTERVALS | if uninterned { PROP_UNINTERNED_KEY } else { 0 };
        self.ensure_len(str_len.max(range.end));
        self.runs.set_prop_set(range, set);
        self.collapse_if_empty();
    }
    pub(crate) fn slice(&self, range: std::ops::Range<usize>) -> Self {
        let end = range.end.min(self.runs.len());
        if range.start >= end { return Self::default(); }
        Self::from_runs(self.runs.slice(range.start..end), self.has_uninterned_key())
    }
    pub(crate) fn resize_character(&mut self, range: std::ops::Range<usize>, width: usize) {
        let end = range.end.min(self.runs.len());
        if range.start >= end { return; }
        let set = self.runs.at(range.start).map(|(s, _)| s.clone()).unwrap_or_default();
        self.runs.splice(range.start..end, romacs_store::Runs::new(width, set));
        self.collapse_if_empty();
    }
    pub(crate) fn append_at(&mut self, at: usize, source: &Self) {
        if !source.is_empty() { self.append_runs_at(at, source.runs.clone(), source.has_uninterned_key()); }
    }
    pub(crate) fn append_runs_at(&mut self, at: usize, runs: romacs_store::Runs<romacs_store::PropSet<crate::store_val::StoreVal>>, uninterned: bool) {
        if runs.props_is_empty() { return; }
        self.flags |= PROP_HAD_INTERVALS | if uninterned { PROP_UNINTERNED_KEY } else { 0 };
        self.ensure_len(at);
        let end = at.min(self.runs.len());
        self.runs.splice(end..end, runs);
    }
}

/// String slots contain valid UTF-8; RawString slots contain all other bytes.
#[derive(Clone, romacs_snapshot::Snapshot)]
// GC_PUBLIC: string accessors
pub(super) struct LispString {
    bytes: StrBytes,
    chars: usize,
    flags: u8,
    pub(crate) properties: StringProperties,
    // CELL(Plain)
    cursors: [std::cell::Cell<(usize, usize)>; 2],
    // CELL(Plain)
    #[cfg(test)]
    pub(super) scanned: std::cell::Cell<usize>,
    // CELL(Plain)
    #[cfg(test)]
    pub(super) flag_scanned: std::cell::Cell<usize>,
}
const MULTIBYTE: u8 = 1;
const ASCII: u8 = 2;
const UTF8: u8 = 4;
/// The heap object of STRING: a `String` when it is UTF-8, else a
/// `RawString` (a multibyte string with raw bytes).
/// Unibyte text as an object: ASCII keeps the string slot, which every
/// reader of text takes; only bytes above 127 are a byte string.
pub(crate) fn unibyte_object(bytes: impl Into<StrBytes>) -> Object {
    let bytes = bytes.into();
    if bytes.is_ascii() { string_object(LispString::from_ascii(bytes, false)) } else { Object::Bytes(bytes.into_vec()) }
}

#[inline]
pub(crate) fn string_object(string: LispString) -> Object {
    boxed_string(Box::new(string))
}

#[inline(always)]
fn boxed_string(string: Box<LispString>) -> Object {
    if string.is_utf8() { Object::String(string) } else { Object::RawString(string) }
}

/// The dead strings' boxes a VM keeps for its next strings (`Vm::string_pool`):
/// about the strings one cycle makes at the default `gc-cons-threshold`, up to
/// about 9 MB of boxes until the next sweep. A cap of 1024 served too few of
/// them to pay for itself.
pub(crate) const STRING_POOL: usize = 65536;

/// Dead strings' boxes, kept to be handed back as they are.
#[expect(clippy::vec_box, reason = "the boxes are what the pool keeps: a new string is written into one")]
pub(crate) type KeptStrings = Vec<Box<LispString>>;

impl Vm {
    /// `string_object` in a box the sweep kept, when the pool has one; an
    /// empty pool costs the caller a test, the allocator's path unchanged.
    #[inline(always)]
    pub(crate) fn string_object(&mut self, string: LispString) -> Object {
        let boxed = match self.string_pool.pop() {
            Some(mut kept) => {
                // A kept string owns no heap block (`LispString::reusable`):
                // nothing to drop.
                std::mem::forget(std::mem::replace(&mut *kept, string));
                kept
            }
            // Written in place: `Box::new` copied STRING once more first.
            None => Box::write(Box::new_uninit(), string),
        };
        boxed_string(boxed)
    }
    /// `unibyte_object` in a box the sweep kept, when the pool has one.
    pub(crate) fn unibyte_object(&mut self, bytes: impl Into<StrBytes>) -> Object {
        let bytes = bytes.into();
        if bytes.is_ascii() { self.string_object(LispString::from_ascii(bytes, false)) } else { Object::Bytes(bytes.into_vec()) }
    }
    /// What the sweep left in the pool may take: STRINGS, up to its cap.
    pub(crate) fn keep_strings(&mut self, strings: KeptStrings) {
        let room = STRING_POOL.saturating_sub(self.string_pool.len());
        self.string_pool.extend(strings.into_iter().take(room));
    }
    /// The room the pool has for a sweep's dead strings.
    pub(crate) fn string_pool_room(&self) -> usize {
        STRING_POOL.saturating_sub(self.string_pool.len())
    }
    pub(crate) fn string_pool_empty(&self) -> bool {
        self.string_pool.is_empty()
    }
}

/// A string or vector from which substring and match-string copy a range.
pub(super) enum ArraySource<'a> {
    Vector(&'a [Value]),
    String(&'a LispString),
    Plain(crate::lstring::StrView<'a>),
}

impl ArraySource<'_> {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Vector(v) => v.len(),
            Self::String(s) => s.len(),
            Self::Plain(view) => view.len(),
        }
    }

    /// RANGE has been checked against the length in characters.
    #[inline(always)]
    pub(super) fn copy(self, range: std::ops::Range<usize>) -> Copied {
        match self {
            Self::Vector(v) => Copied::Object(Object::Vector(v[range].to_vec())),
            Self::String(s) => Copied::String(s.slice(range)),
            Self::Plain(view) if !view.multibyte => {
                let bytes = StrBytes::from_slice(&view.bytes[range]);
                if bytes.is_ascii() { Copied::String(LispString::from_ascii(bytes, false)) } else { Copied::Object(Object::Bytes(bytes.into_vec())) }
            }
            Self::Plain(view) => Copied::String(literal_range(view.bytes, range)),
        }
    }
}

/// RANGE of a UTF-8 executable-image literal, which has no cursor.
#[inline(never)]
fn literal_range(bytes: &[u8], range: std::ops::Range<usize>) -> LispString {
    let mut offsets = bytes.iter().enumerate()
        .filter(|&(_, byte)| byte & 0xc0 != 0x80)
        .map(|(index, _)| index);
    let start = offsets.nth(range.start).unwrap_or(bytes.len());
    let end = if range.is_empty() { start }
        else { offsets.nth(range.len() - 1).unwrap_or(bytes.len()) };
    LispString::from_multibyte(StrBytes::from_slice(&bytes[start..end]), range.len(), true)
}

/// A range `ArraySource::copy` copied: a string still to box (`Vm::copied`,
/// which may give it a kept box), or the object itself.
pub(super) enum Copied {
    String(LispString),
    Object(Object),
}

impl Vm {
    /// The object COPIED makes.
    #[inline(always)]
    pub(super) fn copied(&mut self, copied: Copied) -> Object {
        match copied {
            Copied::String(string) => self.string_object(string),
            Copied::Object(object) => object,
        }
    }
}

impl LispString {
    pub fn new(s: &str) -> Self {
        let chars=s.chars().count();
        Self {
            bytes: StrBytes::from_slice(s.as_bytes()), chars,
            flags: MULTIBYTE | UTF8 | if s.is_ascii() { ASCII } else { 0 },
            properties: StringProperties::default(),
            cursors:[std::cell::Cell::new((0,0)),std::cell::Cell::new((chars,s.len()))],
            #[cfg(test)]
            scanned: std::cell::Cell::new(0),
            #[cfg(test)]
            flag_scanned: std::cell::Cell::new(0),
        }
    }
    /// ASCII bytes validated by the caller, with their already-known metadata.
    #[inline]
    pub(super) fn from_ascii(bytes: impl Into<StrBytes>, multibyte: bool) -> Self {
        let bytes = bytes.into();
        let chars = bytes.len();
        Self::with_metadata(bytes, chars, ASCII | UTF8 | if multibyte { MULTIBYTE } else { 0 })
    }

    /// Internal multibyte BYTES with a known character count and UTF-8 flag.
    pub(super) fn from_multibyte(bytes: impl Into<StrBytes>, chars: usize, utf8: bool) -> Self {
        let bytes = bytes.into();
        if bytes.len() == chars { return Self::from_ascii(bytes, true); }
        Self::with_metadata(bytes, chars, MULTIBYTE | if utf8 { UTF8 } else { 0 })
    }

    fn slice(&self, range: std::ops::Range<usize>) -> Self {
        use crate::coordinates::CharOffset;
        let chars = range.len();
        let (from, to) = if self.is_ascii() || !self.is_multibyte() {
            (range.start, range.end)
        } else {
            (self.byte_offset(CharOffset(range.start)).expect("checked range"),
             self.byte_offset(CharOffset(range.end)).expect("checked range"))
        };
        let bytes = StrBytes::from_slice(&self.bytes[from..to]);
        let mut result = if self.is_ascii() {
            Self::from_ascii(bytes, self.is_multibyte())
        } else if self.is_multibyte() {
            let utf8 = self.is_utf8() || std::str::from_utf8(&bytes).is_ok();
            Self::from_multibyte(bytes, chars, utf8)
        } else {
            Self::from_bytes(bytes, false)
        };
        if !self.properties.is_empty() {
            result.properties = self.properties.slice(from..to);
        }
        result
    }

    pub fn from_bytes(bytes: impl Into<StrBytes>, multibyte: bool) -> Self {
        let bytes = bytes.into();
        let (chars, flags) = Self::measure_bytes(&bytes, multibyte);
        Self::with_metadata(bytes, chars, flags)
    }

    fn measure_bytes(bytes: &[u8], multibyte: bool) -> (usize, u8) {
        let kind = if multibyte { MULTIBYTE } else { 0 };
        if bytes.is_ascii() { return (bytes.len(), kind | ASCII | UTF8); }
        if !multibyte { return (bytes.len(), kind); }
        if let Ok(text) = std::str::from_utf8(bytes) {
            return (text.chars().count(), kind | UTF8);
        }
        let mut rest = bytes;
        let mut count = 0;
        while !rest.is_empty() {
            let (_, width) = crate::lstring::decode_char(rest).expect("valid internal string encoding");
            rest = &rest[width..];
            count += 1;
        }
        (count, kind)
    }

    #[inline]
    fn with_metadata(bytes: StrBytes, chars: usize, flags: u8) -> Self {
        let byte_len = bytes.len();
        Self {
            bytes,
            chars,
            flags,
            properties: StringProperties::default(),
            cursors: [
                std::cell::Cell::new((0, 0)),
                std::cell::Cell::new((chars, byte_len)),
            ],
            #[cfg(test)]
            scanned: std::cell::Cell::new(0),
            #[cfg(test)]
            flag_scanned: std::cell::Cell::new(0),
        }
    }

    /// Keep the compact Bytes representation for an unpropertized unibyte result.
    pub(super) fn into_concat_object(self, vm: &mut Vm) -> Object {
        if !self.is_multibyte() && !self.is_ascii() && self.properties.is_empty() {
            Object::Bytes(self.bytes.into_vec())
        } else {
            vm.string_object(self)
        }
    }
    /// Whether the sweep may keep this dead string's box for a new string:
    /// its bytes in the box and no properties, so it holds nothing else.
    #[inline]
    pub(crate) fn reusable(&self) -> bool {
        matches!(self.bytes, StrBytes::Inline(..)) && self.properties.is_absent()
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        assert!(self.is_utf8(), "String slot must contain UTF-8");
        // SAFETY: checked just above, and construction and every byte mutation
        // keep is_utf8 true only of valid UTF-8. Kept for this representation:
        // a checked conversion here would scan the whole string on every call
        // of a hot accessor. Holding valid UTF-8 as a `String` would remove
        // it, with the flag.
        unsafe { std::str::from_utf8_unchecked(&self.bytes) }
    }
    #[inline(always)]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    #[inline]
    pub fn is_utf8(&self) -> bool { self.flags & UTF8 != 0 }
    pub(super) fn is_ascii(&self) -> bool { self.flags & ASCII != 0 }
    #[inline]
    pub fn is_multibyte(&self) -> bool {
        self.flags & MULTIBYTE != 0
    }
    #[inline]
    pub fn view(&self) -> crate::lstring::StrView<'_> {
        crate::lstring::StrView {
            bytes: &self.bytes,
            chars: self.chars,
            multibyte: self.is_multibyte(),
        }
    }
    pub fn len(&self) -> usize {
        self.chars
    }
    pub fn get(&self, c: coordinates::CharOffset) -> Option<char> {
        self.char_code(c).and_then(char::from_u32)
    }
    // Keep the byte-indexed path in callers: the full-range decoder otherwise
    // gives ASCII reads its call frame and Option<u32> return ABI overhead.
    #[inline(always)]
    pub fn char_code(&self, c: coordinates::CharOffset) -> Option<u32> {
        if self.flags & (MULTIBYTE | ASCII) != MULTIBYTE {
            return self.bytes.get(c.0).map(|&b| b as u32);
        }
        self.multibyte_char_code(c)
    }
    #[inline(never)]
    fn multibyte_char_code(&self, c: coordinates::CharOffset) -> Option<u32> {
        if c.0 >= self.chars { return None; }
        let (next, byte) = self.cursors[0].get();
        if c.0 == next {
            let (ch, width) = crate::lstring::string_char(&self.bytes[byte..]);
            self.cursors[0].set((next + 1, byte + width));
            return Some(ch);
        }
        self.byte_offset(c)
            .map(|b| crate::lstring::string_char(&self.bytes[b..]).0)
    }
    /// Character C begins at byte B, as a reader that walked the unchanged
    /// string there found: kept as the cursor `byte_offset` starts from, so
    /// the next lookup at C costs nothing.
    pub(crate) fn note_offset(&self, c: coordinates::CharOffset, b: usize) {
        if c.0 <= self.chars && b <= self.bytes.len() {
            self.cursors[0].set((c.0, b));
        }
    }
    pub(super) fn byte_offset(&self, c: coordinates::CharOffset) -> Option<usize> {
        let target = c.0;
        if target > self.chars {
            return None;
        }
        if !self.is_multibyte() || self.is_ascii() {
            return Some(target);
        }
        let a = self.cursors[0].get();
        let z = self.cursors[1].get();
        let slot = usize::from(target.abs_diff(z.0) < target.abs_diff(a.0));
        let (mut character, mut byte) = self.cursors[slot].get();
        let distance = target.abs_diff(character);
        if target < distance {
            character = 0;
            byte = 0;
        }
        if self.chars - target < target.abs_diff(character) {
            character = self.chars;
            byte = self.bytes.len();
        }
        #[cfg(test)]
        self.scanned
            .set(self.scanned.get() + target.abs_diff(character));
        let bytes = &self.bytes;
        while character < target {
            byte += 1;
            while byte < bytes.len() && bytes[byte] & 0xc0 == 0x80 {
                byte += 1;
            }
            character += 1;
        }
        while character > target {
            byte -= 1;
            while bytes[byte] & 0xc0 == 0x80 {
                byte -= 1;
            }
            character -= 1;
        }
        self.cursors[slot].set((target, byte));
        Some(byte)
    }
    pub fn set(&mut self, c: coordinates::CharOffset, ch: char) -> Result<()> {
        self.set_code(c, ch as u32)
    }
    pub fn set_code(&mut self, c: coordinates::CharOffset, code: u32) -> Result<()> {
        if code > crate::lstring::MAX_CHAR {
            return Err("character required".into());
        }
        if c.0 >= self.chars {
            return Err("index out of range".into());
        }
        let b = self.byte_offset(c).expect("character in range");
        let (old_code, old_width) = self.encoded_char(b);
        let mut encoded = [0; 5];
        let replacement = self.encode_code(code, &mut encoded)
            .ok_or("Attempt to store non-byte value into unibyte string")?;
        self.properties.resize_character(b..b + old_width, replacement.len());
        self.bytes.splice(b..b + old_width, replacement);
        self.refresh_encoding_flags(old_code, code);
        self.cursors[0].set((c.0, b));
        self.cursors[1].set((self.chars, self.bytes.len()));
        Ok(())
    }

    /// Replace a character when its byte span and property offsets stay put.
    #[inline]
    fn try_set_code_in_place(&mut self, c: coordinates::CharOffset, code: u32) -> bool {
        if c.0 >= self.chars || !self.properties.is_empty() {
            return false;
        }
        if !self.is_multibyte() || (code < 128 && self.is_ascii()) {
            let Ok(byte) = u8::try_from(code) else { return false };
            let old = std::mem::replace(&mut self.bytes[c.0], byte);
            if old.is_ascii() != byte.is_ascii() {
                self.refresh_encoding_flags(u32::from(old), code);
            }
            return true;
        }
        self.replace_same_width(c, code)
    }

    #[inline(never)]
    fn replace_same_width(&mut self, c: coordinates::CharOffset, code: u32) -> bool {
        let b = self.byte_offset(c).expect("character in range");
        if code < 128 {
            let byte = &mut self.bytes[b];
            if !byte.is_ascii() {
                return false;
            }
            *byte = code as u8;
            return true;
        }
        let (old_code, old_width) = self.encoded_char(b);
        let mut encoded = [0; 5];
        let Some(replacement) = self.encode_code(code, &mut encoded) else { return false };
        if replacement.len() != old_width {
            return false;
        }
        self.bytes[b..b + old_width].copy_from_slice(replacement);
        self.refresh_encoding_flags(old_code, code);
        true
    }

    fn encoded_char(&self, byte: usize) -> (u32, usize) {
        if self.is_multibyte() {
            crate::lstring::string_char(&self.bytes[byte..])
        } else {
            (u32::from(self.bytes[byte]), 1)
        }
    }

    fn encode_code<'a>(&self, code: u32, encoded: &'a mut [u8; 5]) -> Option<&'a [u8]> {
        let width = if self.is_multibyte() {
            crate::lstring::char_string(code, encoded)
        } else {
            encoded[0] = u8::try_from(code).ok()?;
            1
        };
        Some(&encoded[..width])
    }

    fn refresh_encoding_flags(&mut self, old_code: u32, code: u32) {
        // Only crossing a character class can invalidate these cached predicates.
        if code >= 128 {
            self.flags &= !ASCII;
        } else if old_code >= 128 {
            #[cfg(test)]
            self.flag_scanned.set(self.flag_scanned.get() + self.bytes.len());
            if self.bytes.is_ascii() { self.flags |= ASCII; }
        }
        let multibyte = self.is_multibyte();
        let valid_utf8_char = |c| c < 128 || (multibyte && char::from_u32(c).is_some());
        if !valid_utf8_char(code) {
            self.flags &= !UTF8;
        } else if !valid_utf8_char(old_code) {
            #[cfg(test)]
            self.flag_scanned.set(self.flag_scanned.get() + self.bytes.len());
            if std::str::from_utf8(&self.bytes).is_ok() { self.flags |= UTF8; }
        }
    }

    /// Overwrite the text's storage with zeros, spare capacity included:
    /// `clear-string` replaces the object afterwards, and dropping the old
    /// bytes unwiped would leave the text in freed memory.
    pub(crate) fn wipe(&mut self) {
        self.bytes.wipe();
    }
    #[inline]
    pub fn storage_bytes(&self, capacity: bool) -> usize {
        size_of::<Self>()
            + self.properties.storage_bytes()
            + match &self.bytes {
                // Inline bytes are part of the block counted above.
                StrBytes::Inline(..) => 0,
                StrBytes::Heap(bytes) => if capacity { bytes.capacity() } else { bytes.len() },
            }
    }
}

#[inline]
fn string_write_code(value: Value) -> Option<u32> {
    value.integer_value().and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n <= crate::lstring::MAX_CHAR)
}
#[cold]
#[inline(never)]
fn aset_string_slow(slot: &mut Object, at: usize, code: u32) -> bool {
    let (Object::String(s) | Object::RawString(s)) = slot else { return false };
    if !s.try_set_code_in_place(coordinates::CharOffset(at), code) { return false; }
    slot.reclassify_string();
    true
}

/// Leaf fault construction never dispatches, so hot handlers can tail-call it.
#[cold]
#[inline(never)]
pub(super) fn type_error(e: &mut threaded::Engine<'_>, predicate: &str, value: Value) -> Value {
    let pred = e.vm.slot(predicate);
    let condition = e.vm.slot("wrong-type-argument");
    let data = e.vm.list_value(&[Value::reference(pred + 1, 7), value]);
    e.escape = Some(threaded::Escape::Signal(
        Value::reference(condition + 1, 7),
        data,
    ));
    Value::UNBOUND
}

impl Vm {
    /// Store NEW in slot K of the vector or record at entry I: every slot
    /// write's one seam. GC's card and `DIRTY` are `Table::update_element`'s.
    #[inline]
    pub(crate) fn update_element(&mut self, i: usize, k: usize, new: Value) -> std::result::Result<(), crate::table::SlotFault> {
        self.objects.update_element(i, k, new)
    }
    /// The slots RANGE of the vector or record at entry I, to rewrite in
    /// place (a reverse, a fill): `update_element`'s seam for many slots.
    pub(crate) fn update_elements(&mut self, i: usize, range: std::ops::Range<usize>) -> std::result::Result<&mut [Value], crate::table::SlotFault> {
        self.objects.elements_mut(i, range)
    }
    pub(super) fn allocate_record(&mut self, values: Vec<Value>) -> Result<Value> {
        if values.len() > 4095 {
            return Err(format!("Attempt to allocate a record of {} slots; max is 4095", values.len()));
        }
        Ok(self.allocate_object(Object::Record(values)))
    }

    /// Parse a signed integer without narrowing through a machine integer.
    /// Small results retain the existing immediate fixnum representation.
    pub(crate) fn integer_from_radix(&mut self, digits: &str, radix: u32) -> Result<Value> {
        if !(2..=36).contains(&radix) {
            return Err("invalid integer radix".into());
        }
        let magnitude = digits.strip_prefix(['+', '-']).unwrap_or(digits);
        if magnitude.is_empty()
            || !magnitude.chars().all(|c| c.is_ascii() && c.to_digit(radix).is_some())
        {
            return Err("invalid integer digits".into());
        }
        let integer = num_bigint::BigInt::parse_bytes(digits.as_bytes(), radix)
            .ok_or("invalid integer digits")?;
        if let Ok(n) = i64::try_from(&integer) {
            if let Ok(value) = Value::integer(n) {
                return Ok(value);
            }
        }
        Ok(self.allocate_bignum(Bignum::from_bigint(integer)))
    }

    /// Whether string VALUE's flag says its bytes are UTF-8 (no scan);
    /// false when no flag is at hand.
    pub(crate) fn string_flagged_utf8(&self, value: Value) -> bool {
        value.index_if(0).is_some_and(|index| matches!(self.objects.get(index.wrapping_sub(1)),
            Some(Object::String(s) | Object::RawString(s)) if s.is_utf8()))
    }
    #[inline]
    pub(crate) fn str_view(&self, value: Value) -> Option<crate::lstring::StrView<'_>> {
        let index = value.index_if(0)?;
        match self.objects.get(index.wrapping_sub(1)) {
            Some(object) => object_text(object),
            None => self.str_view_past_table(value),
        }
    }
    /// `str_view` of a value past the private table: a frozen string.
    #[cold]
    #[inline(never)]
    fn str_view_past_table(&self, value: Value) -> Option<crate::lstring::StrView<'_>> {
        object_text(self.object_if(value)?)
    }
    #[inline]
    pub(super) fn array_source(&self, value: Value) -> Option<ArraySource<'_>> {
        match self.object_if(value) {
            Some(Object::Vector(v)) => Some(ArraySource::Vector(v)),
            Some(Object::String(s) | Object::RawString(s)) => Some(ArraySource::String(s)),
            Some(object @ Object::Bytes(_)) => object_text(object).map(ArraySource::Plain),
            _ => None,
        }
    }
    /// VALUE's text from character FROM on: a string's through its own
    /// character/byte cursor (`LispString::byte_offset`, GNU's
    /// `string_char_to_byte`), so reads at increasing FROM cost the
    /// characters stepped, not FROM; a unibyte or ASCII text's directly.
    /// Empty past the end; None for no string.
    /// The string VALUE's character CHARACTER begins at byte BYTE: kept for
    /// its next offset lookup (`LispString::note_offset`).
    pub(crate) fn note_string_offset(&self, value: Value, character: usize, byte: usize) {
        if let Some(Object::String(s) | Object::RawString(s)) = self.object_if(value) {
            s.note_offset(coordinates::CharOffset(character), byte);
        }
    }
    pub(crate) fn str_view_from(&self, value: Value, from: usize) -> Option<crate::lstring::StrView<'_>> {
        let view = self.str_view(value)?;
        if from >= view.chars {
            return Some(crate::lstring::StrView { bytes: &[], chars: 0, multibyte: view.multibyte });
        }
        let byte = match self.object_if(value) {
            Some(Object::String(s) | Object::RawString(s)) => s.byte_offset(coordinates::CharOffset(from))?,
            _ if !view.multibyte || view.chars == view.bytes.len() => from,
            _ => view.bytes.iter().enumerate().filter(|&(_, &b)| b & 0xC0 != 0x80).nth(from).map_or(view.bytes.len(), |(at, _)| at),
        };
        Some(crate::lstring::StrView { bytes: &view.bytes[byte..], chars: view.chars - from, multibyte: view.multibyte })
    }
    pub(crate) fn make_lisp_string(&mut self, bytes: impl Into<StrBytes>, multibyte: bool) -> Value {
        let bytes = bytes.into();
        if !multibyte {
            let object = self.unibyte_object(bytes);
            return self.allocate_object(object);
        }
        let object = self.string_object(LispString::from_bytes(bytes, multibyte));
        self.allocate_object(object)
    }
    /// Multibyte string whose byte layout, character count and UTF-8 flag the
    /// caller already established (`LispString::from_multibyte`).
    pub(crate) fn make_multibyte_lisp_string(&mut self, bytes: impl Into<StrBytes>, chars: usize, utf8: bool) -> Value {
        let object = self.string_object(LispString::from_multibyte(bytes, chars, utf8));
        self.allocate_object(object)
    }
    /// Charge BYTES of payload to the next collection (`collection_budget`).
    pub(super) fn charge_payload(&mut self, bytes: usize) {
        self.gc.payload_bytes = self.gc.payload_bytes.saturating_add(bytes);
    }
    /// A new object: the lowest free entry of an open card of the table,
    /// else a new one (`table/open.rs'). Every object enters here.
    pub(super) fn allocate_object(&mut self, object: Object) -> Value {
        if let Object::String(s) | Object::RawString(s) = &object {
            let length = s.bytes.len();
            let profiled = size_of::<Object>() + s.storage_bytes(false);
            self.charge_payload(length);
            self.allocation.allocated += profiled as u64;
            self.allocation.consed.strings += 1;
            self.allocation.consed.string_chars += length as u64;
            return Value::reference(self.objects.alloc_object(object) + 1, 0);
        }
        let (payload, profiled) = (payload_bytes(&object), profiled_bytes(&object));
        self.charge_payload(payload);
        self.allocation.allocated += profiled as u64;
        self.allocation.consed.count(&object);
        let index = self.objects.alloc_object(object);
        if let Some(referrers) = &mut self.referrers { referrers.list(index, &self.objects[index]); }
        Value::reference(index + 1, 0)
    }
    /// Store VALUE at index AT of private ARRAY when `aset' needs an in-place write.
    #[inline(never)]
    pub(super) fn aset_kernel(&mut self, array: Value, at: Value, value: Value) -> bool {
        let Some(at) = at.integer_value().and_then(|n| usize::try_from(n).ok()) else { return false };
        let Some(i) = self.private_object_quiet(array) else { return false };
        match self.objects.entry_mut(i) {
            Object::Vector(items) | Object::Record(items) => {
                let Some(slot) = items.get_mut(at) else { return false };
                *slot = value; true
            }
            Object::Bytes(bytes) => {
                let Some(octet) = value.integer_value().and_then(|c| u8::try_from(c).ok()) else { return false };
                let Some(byte) = bytes.get_mut(at) else { return false };
                *byte = octet; self.display_state.string_written(Some(i)); true
            }
            slot @ (Object::String(_) | Object::RawString(_)) => {
                let Some(code) = string_write_code(value) else { return false };
                let (Object::String(s) | Object::RawString(s)) = slot else { unreachable!() };
                let ok = if at < s.chars && s.properties.is_absent() && ((!s.is_multibyte() && code < 256) || (code < 128 && s.is_ascii())) {
                    let octet = code as u8;
                    let old = std::mem::replace(&mut s.bytes[at], octet);
                    if (old ^ octet) >= 128 { s.refresh_encoding_flags(u32::from(old), code); slot.reclassify_string(); }
                    true
                } else { aset_string_slow(slot, at, code) };
                if ok { self.display_state.string_written(Some(i)); }
                ok
            }
            Object::CharTable(_) => self.aset_char_table(i, at, value),
            _ => false,
        }
    }
    #[inline(never)]
    fn aset_char_table(&mut self, i: usize, at: usize, value: Value) -> bool {
        let slot = self.literal_table_slot(value);
        self.char_table_at_mut(i).is_some_and(|table| table.set_range_slot(at, at, slot).is_ok())
    }
    /// The index of the private object ARRAY names, with no refusal left pending.
    fn private_object_quiet(&self, array: Value) -> Option<usize> {
        let index = array.index_if(0)?;
        if index & crate::frozen::IMAGE != 0 { return None; }
        index.checked_sub(1).filter(|&i| i < self.objects.len())
    }
    /// A new cons (CAR . CDR), as `allocate_object' makes an object.
    #[inline]
    pub(super) fn alloc_cons(&mut self, car: Value, cdr: Value) -> Value {
        self.allocation.allocated += size_of::<(Value, Value)>() as u64;
        self.allocation.consed.conses += 1;
        Value::reference(self.conses.alloc((car, cdr)), 3)
    }
    /// As `alloc_cons`, out of line, for the `cons` handler: inlined it
    /// would grow the handler eightfold.
    #[inline(never)]
    pub(super) fn alloc_cons_unflagged(&mut self, car: Value, cdr: Value) -> Value {
        self.allocation.allocated += size_of::<(Value, Value)>() as u64;
        self.allocation.consed.conses += 1;
        Value::reference(self.conses.alloc((car, cdr)), 3)
    }
    /// A new cell holding VALUE: its index (a cell Value is tag 5).
    #[inline]
    pub(super) fn alloc_cell(&mut self, value: Value) -> usize {
        self.allocation.allocated += size_of::<Value>() as u64;
        self.cells.alloc(value)
    }
    /// As `alloc_cell`, for the `cell` handler.
    #[inline]
    pub(super) fn alloc_cell_unflagged(&mut self, value: Value) -> usize {
        self.allocation.allocated += size_of::<Value>() as u64;
        self.cells.alloc(value)
    }
    /// A new closure.
    #[inline]
    pub(super) fn alloc_closure(&mut self, closure: Closure) -> Value {
        self.allocation.allocated += (size_of::<Closure>() + (closure.captures.len() + closure.metadata.len()) * size_of::<Value>()) as u64;
        self.allocation.consed.vector_cells += (size_of::<Closure>() / size_of::<Value>() + closure.captures.len() + closure.metadata.len()) as u64;
        Value::reference(self.closures.alloc(closure), 4)
    }
    /// The object V names, private or frozen (`frozen.rs`).
    #[inline]
    pub(super) fn object(&self, value: Value) -> Result<&Object> {
        self.object_if(value).ok_or_else(|| self.object_refusal(value))
    }
    /// Why `object` names no object for VALUE.
    #[cold]
    #[inline(never)]
    fn object_refusal(&self, value: Value) -> String {
        match value.index(0) {
            Err(text) => text,
            Ok(index) if index & crate::frozen::IMAGE != 0 => "invalid frozen object reference".into(),
            Ok(0) => "sequence required".into(),
            Ok(_) => "invalid object reference".into(),
        }
    }
    // Non-diagnostic type discrimination, total over private and frozen
    // objects; executable-image strings are not objects. The private table's
    // bounds check is the only test on the way to a private object: `nil'
    // (index 0) and a frozen or image index (bit 60) both fall past it.
    #[inline]
    pub(super) fn object_if(&self, value: Value) -> Option<&Object> {
        let index = value.index_if(0)?;
        match self.objects.get(index.wrapping_sub(1)) {
            Some(Object::Free) => None,
            Some(object) => Some(object),
            None => self.object_past_table(index),
        }
    }
    /// `object_if` of an index past the private table: a frozen region's
    /// object, else none.
    #[cold]
    #[inline(never)]
    fn object_past_table(&self, index: usize) -> Option<&Object> {
        if index & crate::frozen::IMAGE != 0 { self.frozen_object(index) } else { None }
    }
    /// The private object V names, for writing: a frozen or image value
    /// refuses with GNU's read-only error, left pending (`refuse_read_only`).
    pub(super) fn object_mut(&mut self, value: Value) -> Result<&mut Object> {
        let i = self.writable_object(value)?;
        Ok(self.objects.entry_mut(i))
    }
    /// As `object_mut`, the object's index, for a store that names its slot.
    pub(super) fn writable_object(&mut self, value: Value) -> Result<usize> {
        let index = value.index(0)?;
        if index & crate::frozen::IMAGE != 0 {
            return Err(self.refuse_read_only(value));
        }
        let i = index.checked_sub(1).ok_or("sequence required")?;
        match self.objects.get(i) {
            Some(Object::Free) | None => Err("invalid object reference".into()),
            Some(_) => Ok(i),
        }
    }
    /// The index of the private cons V names, for writing; frozen and image
    /// conses refuse as `object_mut` does.
    pub(super) fn writable_cons(&mut self, value: Value) -> Result<usize> {
        let index = value.index(3)?;
        if index & crate::frozen::IMAGE != 0 {
            return Err(self.refuse_read_only(value));
        }
        if index >= self.conses.len() {
            return Err("invalid cons reference".into());
        }
        Ok(index)
    }
    /// V's car and cdr when it is a cons of this VM's own table, read in
    /// place: the case a list walk meets, kept small enough to inline
    /// into it. None for anything else, which `cons_pair` reads.
    /// An image or frozen index (bit 60) is past the table, as is any stale one.
    #[inline]
    pub(crate) fn private_cons(&self, v: Value) -> Option<(Value, Value)> {
        v.index_if(3).and_then(|index| self.conses.get(index)).copied()
    }
    #[inline(always)]
    pub(crate) fn cons_pair(&self, v: Value) -> Result<(Value, Value)> {
        match self.private_cons(v) {
            Some(pair) => Ok(pair),
            None => self.cons_pair_past_table(v),
        }
    }
    /// `cons_pair`, where anything but a cons is no error: a walk to a
    /// list's end builds no refusal (a `Result`'s error is a String).
    #[inline(always)]
    pub(crate) fn cons_pair_if(&self, v: Value) -> Option<(Value, Value)> {
        if !v.tag_is(3) { return None; }
        self.cons_pair(v).ok()
    }
    /// `cons_pair` of anything but a private cons: a frozen cons,
    /// or the refusal.
    #[cold]
    #[inline(never)]
    fn cons_pair_past_table(&self, v: Value) -> Result<(Value, Value)> {
        let index = v.index(3)?;
        if index & crate::frozen::IMAGE != 0 {
            self.frozen_cons(index)
        } else {
            self.conses
                .get(index)
                .copied()
                .ok_or_else(|| "invalid private cons".into())
        }
    }
    /// V is not a private heap object: a reference into a frozen region
    /// (`frozen.rs`). Such a value is never traced, moved or written.
    #[inline(always)]
    pub(super) fn image_value(v: Value) -> bool {
        matches!(v.tag(), 0 | 3) && v.payload() as usize & crate::frozen::IMAGE != 0
    }
    #[inline(always)]
    pub(super) fn list_limit(&self) -> usize {
        self.conses.len() + self.region_conses()
    }
    pub(super) fn literal(&mut self, f: &Form) -> Result<Value> {
        match f {
            Form::Generated(id) => Ok(self.generated_symbol(*id)),
            // The identical object, as GNU's `quote' returns it.
            Form::Object(object) => object.value(self),
            Form::Int(n) => Value::integer(*n),
            Form::Float(n) => Ok(self.allocate_object(Object::Float(*n))),
            Form::Sym(s) if s == "nil" => Ok(Value::NIL),
            Form::Sym(s) if s == "t" => Ok(Value::TRUE),
            Form::Sym(s) => {
                let slot = self.slot(s);
                Ok(Value::reference(slot + 1, 7))
            }
            // Unibyte text; ASCII keeps its string slot, as the reader's.
            Form::Bytes(bytes) if bytes.is_ascii() => {
                Ok(self.allocate_object(Object::String(Box::new(LispString::from_bytes(bytes.clone(), false)))))
            }
            Form::Bytes(bytes) => Ok(self.byte_string(bytes)),
            Form::String(s) => {
                Ok(self.allocate_object(Object::String(Box::new(LispString::new(s)))))
            }
            Form::Vector(a) => {
                let values = a.iter().map(|f| self.literal(f)).collect::<Result<_>>()?;
                Ok(self.allocate_object(Object::Vector(values)))
            }
            Form::Dotted(a, tail) => {
                let mut tail = self.literal(tail)?;
                for item in a.iter().rev() {
                    let value = self.literal(item)?;
                    tail = self.alloc_cons(value, tail);
                }
                Ok(tail)
            }
            Form::List(a) => {
                let values = a
                    .iter()
                    .map(|f| self.literal(f))
                    .collect::<Result<Vec<_>>>()?;
                Ok(self.list_value(&values))
            }
        }
    }
    pub(super) fn list_value(&mut self, values: &[Value]) -> Value {
        let mut tail = Value::NIL;
        for &value in values.iter().rev() {
            tail = self.alloc_cons(value, tail);
        }
        tail
    }
    pub(super) fn list_values(&self, mut value: Value) -> Result<Vec<Value>> {
        let mut values = Vec::new();
        while value != Value::NIL {
            let pair = self.cons_pair(value)?;
            values.push(pair.0);
            value = pair.1;
            if values.len() > self.list_limit() {
                return Err("circular list".into());
            }
        }
        Ok(values)
    }
    /// `list_values` for a primitive's own walk (`copy-sequence`, `append`,
    /// `apply`'s spread): polled every `KERNEL_CHUNK` elements
    /// (`Vm::kernel_poll`, SCOPED from its engine target), nothing yet made
    /// from the elements.
    pub(super) fn list_values_polled<const SCOPED: bool>(&mut self, value: Value) -> Result<Vec<Value>> {
        let mut values = Vec::new();
        self.push_list_values::<SCOPED>(value, &mut values)?;
        Ok(values)
    }
    /// As `list_values_polled`, onto the end of VALUES.
    pub(super) fn push_list_values<const SCOPED: bool>(&mut self, mut value: Value, values: &mut Vec<Value>) -> Result<()> {
        // One compare a step, for the circularity bound and the poll both.
        let limit = self.list_limit();
        let mut taken = 0;
        let mut check = crate::quit::KERNEL_CHUNK.min(limit + 1);
        while value != Value::NIL {
            let (car, cdr) = self.cons_pair(value)?;
            values.push(car);
            value = cdr;
            taken += 1;
            if taken >= check {
                if taken > limit { return Err("circular list".into()); }
                self.kernel_poll::<SCOPED>()?;
                check = (check + crate::quit::KERNEL_CHUNK).min(limit + 1);
            }
        }
        Ok(())
    }
    #[inline(never)]
    /// `apply`'s spread, written at AT, the caller's end: (FUNCTION, AT,
    /// COUNT), or Err(NEED) when the file needs NEED slots to hold it with
    /// the slack every window keeps.
    pub(super) fn prepare_apply(
        &mut self,
        start: usize,
        argc: usize,
        at: usize,
    ) -> Result<std::result::Result<(Value, usize, usize), usize>> {
        if argc < 1 {
            return Err("wrong primitive arity".into());
        }
        // GNU eval.c Fapply: FUNCTION, ARGS..., then the spread list; with a
        // single argument the list's first element is the function.
        // The spread is apply's own walk: polled in the scope it grants at
        // its first chunk, its escape raised by `t2_prepare_apply`.
        // Written in place, no Vec: the arguments lie below AT, in the
        // caller's frame, so nothing written overlaps them.
        let mut list = self.mutator.stack[start + argc - 1];
        let target = if argc > 1 {
            self.mutator.stack[start]
        } else if list == Value::NIL {
            return Ok(Ok((Value::NIL, at, 0)));
        } else {
            let (car, cdr) = self.cons_pair(list)?;
            list = cdr;
            car
        };
        let fixed = argc.saturating_sub(2);
        let room = self.mutator.stack.len().saturating_sub(at + crate::threaded::WINDOW);
        if fixed <= room {
            self.mutator.stack.copy_within(start + 1..start + 1 + fixed, at);
        }
        // A spread that fails (a quit in its poll, a list ending in a
        // non-list) or does not fit leaves NIL where it wrote: the slots lie
        // above the run's extent, which only a spread that succeeds raises
        // (`stack_used`), and a run may end at any failure.
        let count = match self.spread_list(list, at + fixed, room.saturating_sub(fixed)) {
            Ok(spread) => fixed + spread,
            Err(error) => {
                self.mutator.stack[at..at + fixed.min(room)].fill(Value::NIL);
                return Err(error);
            }
        };
        if count > room {
            // Written again once the file has grown; until then, NIL.
            self.mutator.stack[at..at + room].fill(Value::NIL);
            return Ok(Err(at + count + crate::threaded::WINDOW));
        }
        Ok(Ok((target, at, count)))
    }
    /// LIST's elements written from register AT while ROOM lasts, and
    /// counted past it: their count. Polled as `list_values_polled`. On a
    /// failure, NIL again where it wrote.
    fn spread_list(&mut self, list: Value, at: usize, room: usize) -> Result<usize> {
        let mut count = 0;
        let spread = self.spread_values(list, at, room, &mut count);
        if spread.is_err() {
            self.mutator.stack[at..at + count.min(room)].fill(Value::NIL);
        }
        spread.map(|()| count)
    }
    /// `spread_list`'s walk, COUNT the elements reached.
    fn spread_values(&mut self, mut list: Value, at: usize, room: usize, count: &mut usize) -> Result<()> {
        let limit = self.list_limit();
        let mut check = crate::quit::KERNEL_CHUNK.min(limit + 1);
        while list != Value::NIL {
            let (car, cdr) = self.cons_pair(list)?;
            if *count < room {
                self.mutator.stack[at + *count] = car;
            }
            *count += 1;
            list = cdr;
            if *count >= check {
                if *count > limit { return Err("circular list".into()); }
                self.kernel_poll::<true>()?;
                check = (check + crate::quit::KERNEL_CHUNK).min(limit + 1);
            }
        }
        Ok(())
    }
    #[inline(never)]
    pub(super) fn primitive_condition(
        &mut self,
        p: Primitive,
        start: usize,
        argc: usize,
        error: &str,
    ) -> Option<(Value, Value)> {
        let x = if argc > 0 {
            self.mutator.stack[start]
        } else {
            Value::NIL
        };
        let y = if argc > 1 {
            self.mutator.stack[start + 1]
        } else {
            Value::NIL
        };
        if error == "buffer mutation refused: read-only" {
            let condition = self.intern("buffer-read-only");
            let data = self.list_value(&[self.buffer_cell()]);
            return Some((condition, data));
        }
        // A native poll's escape, for a caller that takes only a condition
        // (the engine takes any escape first, `primitive_value`).
        if error == crate::quit::ESCAPED
            && let Some(crate::threaded::Escape::Signal(condition, data)) = self.mutator.propagated_escape {
            self.mutator.propagated_escape = None;
            return Some((condition, data));
        }
        if matches!(p, Primitive::Format | Primitive::Message) && error == "floating-point overflow" {
            return Some((self.intern("overflow-error"), Value::NIL));
        }
        if p == Primitive::Featurep && error == "featurep subfeature fault" {
            let fault = self.feature_subfeature_matches(x, y).err()?;
            return Some(self.fault(fault));
        }
        // get_keymap (keymap.c): (wrong-type-argument keymapp OBJECT).
        if matches!(p, Primitive::LookupKey | Primitive::UseLocalMap) && error == "keymap required" {
            let condition = self.intern("wrong-type-argument");
            let keymapp = self.intern("keymapp");
            let data = self.list_value(&[keymapp, x]);
            return Some((condition, data));
        }
        // CHECK_CHARACTER_CDR (keymap.c:1158): the range's end is the datum.
        if p == Primitive::DefineKey && error == "character range end must be a character" {
            let Some(Object::Vector(events)) = self.object_if(y) else { return None };
            let end = events.iter().find_map(|&event| self.cons_pair(event).ok().filter(|(from, _)| from.integer_value().is_some()))?.1;
            let condition = self.intern("wrong-type-argument");
            let characterp = self.intern("characterp");
            let data = self.list_value(&[characterp, end]);
            return Some((condition, data));
        }
        // The bulk-verified core primitives re-derive GNU's exact data.
        if let Some((condition, values)) = self.core_condition(p, start, argc, error) {
            let slot = self.slot(condition);
            let data = self.list_value(&values);
            return Some((Value::reference(slot + 1, 7), data));
        }
        // A forwarded (built-in) variable's store fault: GNU's condition,
        // with the value being stored as its datum.
        if matches!(
            p,
            Primitive::Set
                | Primitive::Makunbound
                | Primitive::MakeLocalVariable
                | Primitive::MakeVariableBufferLocal
                | Primitive::DefvarSetDefault
        ) && let Some(condition) = self.forwarded_condition(error, y)
        {
            return Some(condition);
        }
        // Bootstrap Fset uses the Leaf cell writer. Preserve its complete GNU
        // condition data instead of the dispatcher's lossy text fallback.
        let (condition, values) = if error == "Marker does not point anywhere" || error == "Stack overflow in equal" {
            let message = self.make_lisp_string(error.as_bytes().to_vec(), true);
            ("error", vec![message])
        } else if error == "arithmetic error" {
            ("arith-error", vec![])
        } else if p == Primitive::Member && error == "circular list" {
            let tails::TailEnd::Circular(tail) = self.gnu_tails(y) else { return None };
            ("circular-list", vec![tail])
        } else if matches!(p, Primitive::Provide | Primitive::Featurep)
            && error == "wrong primitive arity"
        {
            ("wrong-number-of-arguments", vec![prim::legacy_value(p)?, Value::integer(argc as i64).ok()?])
        } else if p == Primitive::Provide && error == "provide subfeatures list required" {
            let predicate = self.intern("listp");
            ("wrong-type-argument", vec![predicate, y])
        } else if error.starts_with("not-unicode-string") {
            ("not-unicode-string", vec![x])
        } else if (p == Primitive::Fset && error == "fset cyclic function indirection")
            || (p == Primitive::Defalias && error == "defalias cyclic function indirection")
        {
            ("cyclic-function-indirection", vec![x])
        } else if p == Primitive::Fset && error == "fset setting constant" {
            ("setting-constant", vec![x])
        } else if p == Primitive::Fset && error == "fset symbol required" {
            let predicate = self.intern("symbolp");
            ("wrong-type-argument", vec![predicate, x])
        } else if p == Primitive::SymbolValue && error == "unbound variable" {
            ("void-variable", vec![x])
        } else if error == "setting constant"
            && matches!(
                p,
                Primitive::Set | Primitive::Makunbound | Primitive::MakeLocalVariable
            )
        {
            ("setting-constant", vec![x])
        } else if matches!(
            p,
            Primitive::Consp | Primitive::CarSafe | Primitive::Symbolp
        ) && error == "wrong primitive arity"
        {
            let target = prim::legacy_value(p)?;
            (
                "wrong-number-of-arguments",
                vec![target, Value::integer(argc as i64).ok()?],
            )
        } else if p == Primitive::Aset && error == "character required" {
            let predicate = self.intern("characterp");
            (
                "wrong-type-argument",
                vec![predicate, self.mutator.stack[start + 2]],
            )
        } else if (error == "Attempt to store non-byte value into unibyte string" || error.starts_with("Cannot convert character at index")) {
            let message = self.make_lisp_string(error.as_bytes().to_vec(), true);
            ("error", vec![message])
        } else if error.contains("index out of range") && matches!(p, Primitive::GetProperty | Primitive::RawPropertiesAt) {
            // validate_interval_range: the position as both ends.
            ("args-out-of-range", vec![x, x])
        } else if error.contains("index out of range") && p == Primitive::GetCharProperty {
            // get_char_property_and_overlay signals with the position alone.
            ("args-out-of-range", vec![x])
        } else if error.contains("index out of range") {
            ("args-out-of-range", vec![x, y])
        } else if error.contains("required") || error.contains("value type") {
            let (predicate, value) = self.required_argument(p, start, argc, x, y, error);
            let slot = self.slot(predicate);
            (
                "wrong-type-argument",
                vec![Value::reference(slot + 1, 7), value],
            )
        } else {
            return None;
        };
        let slot = self.slot(condition);
        let data = self.list_value(&values);
        Some((Value::reference(slot + 1, 7), data))
    }
    /// The predicate and offending argument for a primitive's type error.
    fn required_argument(&self, p: Primitive, start: usize, argc: usize, x: Value, y: Value, error: &str) -> (&'static str, Value) {
        use Primitive::*;
        match p {
            Load => ("stringp", x),
            Require | Provide | Featurep => ("symbolp", x),
            Car | Cdr => ("listp", x),
            Memq | Assq | Member => ("listp", y),
            Nth if self.bigint_value(x).is_none() => ("integerp", x),
            Nth => ("listp", self.nth_list_error_argument(x, y)),
            Setcar | Setcdr => ("consp", x),
            Length | Nreverse | CopySequence => ("sequencep", x),
            Aref | Aset if self.object_if(x).is_none() => ("arrayp", x),
            Aref | Aset if error == "character index required" => ("characterp", y),
            Aref | Aset => ("fixnump", y),
            OverlaysAt | NextOverlayChange => ("integer-or-marker-p", x),
            OverlaysIn => ("integer-or-marker-p", if self.scalar_position(x).is_ok() { y } else { x }),
            Add | Sub | Mul | Div | Abs | Less | Equal | Inc | Dec | Min | Max => {
                let value = self.mutator.stack[start..start + argc]
                    .iter()
                    .copied()
                    .find(|v| {
                        self.coerce_number(*v, p != Abs).is_err()
                    })
                    .unwrap_or(x);
                (
                    if p == Abs {
                        "numberp"
                    } else {
                        "number-or-marker-p"
                    },
                    value,
                )
            }
            _ => ("listp", x),
        }
    }
    /// On an nthcdr error, blame the original list; when the final car
    /// fails, blame the atom reached. Only the error path repeats the walk.
    fn nth_list_error_argument(&self, index: Value, list: Value) -> Value {
        let count = index.integer_value().map_or(usize::MAX, |n| n.max(0) as usize);
        let mut tail = list;
        for _ in 0..count {
            let Ok((_, next)) = self.cons_pair(tail) else { return list };
            tail = next;
        }
        tail
    }
    /// `copy-sequence` of the list X: a new list, the caller's only once it
    /// returns. Past a chunk, polled per chunk of the walk and of the build
    /// (`Vm::kernel_poll`, SCOPED from its engine target).
    pub(super) fn copy_list<const SCOPED: bool>(&mut self, x: Value) -> Result<Value> {
        let values = self.list_values_polled::<SCOPED>(x)?;
        if values.len() <= crate::quit::KERNEL_CHUNK {
            return Ok(self.list_value(&values));
        }
        let mut copy = Value::NIL;
        for (i, chunk) in values.rchunks(crate::quit::KERNEL_CHUNK).enumerate() {
            if i > 0 { self.kernel_poll::<SCOPED>()?; }
            for &value in chunk.iter().rev() { copy = self.alloc_cons(value, copy); }
        }
        Ok(copy)
    }
    // SMELL(long-function): an arm for each Object variant, each kind one decision a reader checks in place.
    pub(super) fn data_primitive(&mut self, p: Primitive, start: usize, n: usize) -> Result<Value> {
        use Primitive::*;
        let arity = match p {
            Vector => n,
            Aset => 3,
            CopySequence => 1,
            _ => 2,
        };
        if n != arity {
            return Err("wrong primitive arity".into());
        }
        if p == Vector {
            return Ok(self.allocate_object(Object::Vector(self.mutator.stack[start..start + n].to_vec())));
        }
        let x = self.mutator.stack[start];
        let y = if n > 1 {
            self.mutator.stack[start + 1]
        } else {
            Value::NIL
        };
        match p {
            Aref | Aset => {
                let index = y.as_integer()?;
                if p == Aset && x.tag() == 4 { return Err("array required".into()); }
                // data.c Faref, Faset: a char-table's index is a character.
                if matches!(self.object_if(x), Some(Object::CharTable(_))) && !(0..=crate::lstring::MAX_CHAR as i64).contains(&index) {
                    return Err("character index required".into());
                }
                let index = usize::try_from(index).map_err(|_| "index out of range")?;
                if p == Aref && x.tag() == 4 {
                    return self.closure_slot(x, index);
                }
                if p == Aref {
                    return match self.object(x)? {
                        Object::String(s) | Object::RawString(s) => Value::integer(
                            s.char_code(coordinates::CharOffset(index))
                                .ok_or("index out of range")? as i64,
                        ),
                        Object::BoolVector(v) => v.get(index).map(|b| if b { Value::TRUE } else { Value::NIL }).ok_or_else(|| "index out of range".into()),
                        Object::CharTable(_) => self.char_table_get(x, index),
                        Object::Vector(v) | Object::Record(v) => v
                            .get(index)
                            .copied()
                            .ok_or_else(|| "index out of range".into()),
                        Object::Bytes(v) => {
                            Value::integer(*v.get(index).ok_or("index out of range")? as i64)
                        }
                        Object::SubCharTable(_)
                        | Object::Float(_)
                        | Object::Bignum(_)
                        | Object::Buffer(_)
                        | Object::ByteBuffer(_)
                        | Object::Marker(_)
                        | Object::Overlay(_)
                        | Object::Window(_)
                        | Object::Obarray(_)
                        | Object::Free
                            | Object::Frame(_)
                            | Object::Terminal(_)
                            | Object::WindowConfiguration(_)
                            | Object::Sqlite(_)
                            | Object::Module(_)
                            | Object::Treesit(_)
                            | Object::Finalizer(_) | Object::SymbolWithPos(..)
                            | Object::Backing(_)
                            | Object::FileChunks(_)
                            | Object::Process(_)
                        | Object::HashTable(_)
                        | Object::SyntaxTable(_) => Err("array required".into()),
                    };
                }
                self.object(x)?;
                let value = self.mutator.stack[start + 2];
                let table_slot = self.literal_table_slot(value);
                let object = self.writable_object(x)?;
                match self.update_element(object, index, value) {
                    Ok(()) => return Ok(value),
                    Err(crate::table::SlotFault::OutOfRange) => return Err("index out of range".into()),
                    Err(crate::table::SlotFault::NotSlots) => {}
                }
                let slot = self.objects.entry_mut(object);
                match slot {
                    Object::String(s) | Object::RawString(s) => {
                        if index >= s.len() { return Err("index out of range".into()); }
                        let code = string_write_code(value).ok_or("character required")?;
                        s.set_code(coordinates::CharOffset(index), code)?;
                        self.display_state.string_written(Some(object));
                    }
                    Object::BoolVector(v) => {
                        if index >= v.len { return Err("index out of range".into()); }
                        v.set(index, value != Value::NIL);
                    }
                    Object::CharTable(t) => {
                        // `char_table_at_mut`'s count, the entry already in hand.
                        self.char_table_writes += 1;
                        t.set_range_slot(index, index, table_slot)?;
                    }
                    Object::Vector(_) | Object::Record(_) => unreachable!("stored above"),
                    Object::Bytes(v) => {
                        if index >= v.len() { return Err("index out of range".into()); }
                        let code = string_write_code(value).ok_or("character required")?;
                        let octet = u8::try_from(code)
                            .map_err(|_| "Attempt to store non-byte value into unibyte string")?;
                        *v.get_mut(index).ok_or("index out of range")? = octet;
                        self.display_state.string_written(Some(object));
                    }
                    Object::SubCharTable(_)
                    | Object::Float(_)
                    | Object::Bignum(_)
                    | Object::Buffer(_)
                    | Object::ByteBuffer(_)
                    | Object::Marker(_)
                    | Object::Overlay(_)
                    | Object::Window(_)
                        | Object::Obarray(_)
                        | Object::Free
                        | Object::Frame(_)
                        | Object::Terminal(_)
                        | Object::WindowConfiguration(_)
                            | Object::Sqlite(_)
                            | Object::Module(_)
                            | Object::Treesit(_)
                            | Object::Finalizer(_) | Object::SymbolWithPos(..)
                            | Object::Backing(_)
                            | Object::FileChunks(_)
                            | Object::Process(_)
                        | Object::HashTable(_)
                    | Object::SyntaxTable(_) => {
                        return Err("array required".into());
                    }
                }
                slot.reclassify_string();
                Ok(value)
            }
            CopySequence => {
                if x == Value::NIL {
                    return Ok(x);
                }
                if x.tag() == 3 {
                    return self.copy_list::<false>(x);
                }
                if let Object::String(s) | Object::RawString(s) = self.object(x)? {
                    let object = self.string_object((**s).clone());
                    return Ok(self.allocate_object(object));
                }
                if matches!(
                    self.object(x)?,
                    Object::SubCharTable(_)
                        | Object::Float(_)
                        | Object::Bignum(_)
                        | Object::Buffer(_)
                        | Object::ByteBuffer(_)
                        | Object::Marker(_)
                        | Object::Overlay(_)
                        | Object::Window(_)
                        | Object::Obarray(_)
                        | Object::Free
                            | Object::Frame(_)
                            | Object::Terminal(_)
                            | Object::WindowConfiguration(_)
                            | Object::Sqlite(_)
                            | Object::Module(_)
                            | Object::Treesit(_)
                            | Object::Finalizer(_) | Object::SymbolWithPos(..)
                            | Object::Backing(_)
                            | Object::FileChunks(_)
                            | Object::Process(_)
                        | Object::HashTable(_)
                        | Object::SyntaxTable(_)
                ) {
                    return Err("sequence required".into());
                }
                Ok(self.allocate_object(self.object(x)?.clone()))
            }
            _ => unreachable!("data primitive dispatch"),
        }
    }
}
