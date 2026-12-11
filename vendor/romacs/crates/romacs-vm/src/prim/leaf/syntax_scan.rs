//! syntax.c's scanning primitives over the current buffer: the character
//! view `crate::syntax_scan` reads, the variables a scan obeys, argument
//! checks, and parse states as Lisp lists. The view borrows the VM
//! immutably, so nothing allocates or collects while the engine runs.
use super::*;
use crate::coordinates::{ByteOffset, CharOffset};
use crate::syntax_index::{Context, Decline, Suspension, SyntaxIndex};
use crate::syntax_scan::{self as scan, Halt, ParseState, Pos, Scanner};
use std::collections::BTreeMap;

enum Body<'a> {
    /// The text and, when the scan honours them, a reader of its
    /// `syntax-table` properties.
    Multibyte(&'a crate::text::Text, Option<crate::store_val::StoreKeyReader<'a>>),
    Unibyte(&'a crate::bytes::ByteBuffer, Option<crate::store_val::StoreKeyReader<'a>>),
}

#[cfg(test)]
thread_local! {
    /// The syntax reads of every `View` on this thread.
    static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The characters every `View` on this thread passed without a read.
    static PASSED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The current buffer as `crate::syntax_scan::Text`. Every read is live: a
/// scan stopped for Lisp goes on where it stopped, so it reads no position
/// twice.
struct View<'a> {
    vm: &'a Vm,
    body: Body<'a>,
    table: crate::char_table::TableReader<'a>,
    properties: bool,
    /// The codes of the ASCII characters this scan has read, each `UNREAD`
    /// until then: an entry is a cons a program may alter without writing
    /// the table, so its code is read from it once a scan, during which no
    /// program runs.
    // CELL(Plain)
    ascii: [std::cell::Cell<i32>; 128],
    /// The last non-ASCII character read, as (byte, code): a scan reads
    /// a character and then its syntax at one position, and decoding one
    /// costs more than this check.
    // CELL(Plain)
    last: std::cell::Cell<(usize, u32)>,
    /// The chunk of text the scan is in, as (its first byte, its bytes):
    /// a chunk never splits a character, so each read inside it decodes
    /// in place instead of finding its chunk again.
    // CELL(Plain)
    window: std::cell::Cell<(usize, &'a [u8])>,
    /// Whether a step asks the quit probe (`Text::stop_due`,
    /// `Vm::native_stop_due`), and the steps left before it asks: 1 once a
    /// pass stopped for it.
    stop: bool,
    // CELL(Plain)
    countdown: std::cell::Cell<u32>,
    /// A forward list scan's first run hands over to the summaries at the
    /// countdown's first end (`Listing`): 0 off, 1 armed, 2 handed over.
    // CELL(Plain)
    handover: std::cell::Cell<u8>,
}

/// The UTF-8 width of the character whose first byte is LEAD.
fn utf8_width(lead: u8) -> usize {
    match lead { 0..0x80 => 1, 0xc0..0xe0 => 2, 0xe0..0xf0 => 3, _ => 4 }
}

/// The text of the multibyte buffer at INDEX.
fn buffer_text(vm: &Vm, index: usize) -> &crate::text::Text {
    match &vm.objects[index] {
        data::Object::Buffer(b) => b,
        _ => unreachable!("a multibyte buffer"),
    }
}

/// No `syntax-ppss` answer yet, as on every scan that never stops: one
/// map for all of them.
static UNANSWERED: BTreeMap<i64, i64> = BTreeMap::new();

/// What `View::ascii` holds for a character not read yet: no syntax code,
/// which is a class and flags in the low 24 bits.
const UNREAD: i32 = i32::MIN;

/// SYNTAX_WITH_FLAGS of C in TABLE: the car of its (CODE . MATCH) entry.
fn entry_code(vm: &Vm, table: &crate::char_table::TableReader<'_>, c: u32) -> i32 {
    cons_code(vm, table.get(c).unwrap_or(Value::NIL))
}
fn cons_code(vm: &Vm, entry: Value) -> i32 {
    if !entry.tag_is(3) { return scan::SWHITESPACE; }
    vm.cons_pair(entry).ok().and_then(|(code, _)| code.integer_value()).map_or(0, |code| code as i32)
}

impl<'a> View<'a> {
    /// A step that asks the probe: the countdown starts again.
    #[cold]
    #[inline(never)]
    fn stop_now(&self) -> bool {
        self.countdown.set(super::quit_poll::POLL_STEPS);
        if self.handover.get() == 1 {
            self.handover.set(2);
            return true;
        }
        self.stop && self.vm.native_stop_due()
    }
    #[inline]
    fn new(vm: &'a Vm, index: usize, table: Value, properties: bool, stop: bool) -> Self {
        let body = match &vm.objects[index] {
            data::Object::Buffer(b) => {
                let text: &crate::text::Text = b;
                Body::Multibyte(text, properties.then(|| crate::store_val::StoreKeyReader::new_cached(text.store().props(), &vm.store_pool, crate::properties::Key::SYNTAX_TABLE, text.syntax_unset_cache())))
            }
            data::Object::ByteBuffer(b) => {
                Body::Unibyte(b, properties.then(|| crate::store_val::StoreKeyReader::new(b.store().props(), &vm.store_pool, crate::properties::Key::SYNTAX_TABLE)))
            }
            _ => unreachable!("buffer_index validates"),
        };
        Self {
            vm, body, table: vm.char_table_reader(table), properties,
            // One value throughout, which fills as one block: a closure
            // called for each slot, or a tag stored in each, cost more
            // than a short scan.
            ascii: [const { std::cell::Cell::new(UNREAD) }; 128],
            last: std::cell::Cell::new((usize::MAX, 0)),
            window: std::cell::Cell::new((0, &[])),
            stop,
            countdown: std::cell::Cell::new(if stop { super::quit_poll::POLL_STEPS } else { u32::MAX }),
            handover: std::cell::Cell::new(0),
        }
    }
    /// The bytes from BYTE to the end of its chunk, the window moved
    /// forward onto it when BYTE lies outside; empty at the end.
    #[inline]
    fn ahead(&self, t: &'a crate::text::Text, byte: usize) -> &'a [u8] {
        let (base, bytes) = self.window.get();
        if byte >= base && byte < base + bytes.len() {
            return &bytes[byte - base..];
        }
        let bytes = t.chunk_from(byte);
        self.window.set((byte, bytes));
        bytes
    }
    /// The start of the character before byte END (END > 0, a character
    /// boundary), the window moved back onto its chunk when needed.
    #[inline]
    fn start_before(&self, t: &'a crate::text::Text, end: usize) -> usize {
        let (mut base, mut bytes) = self.window.get();
        if !(end > base && end <= base + bytes.len()) {
            let (chunk, start) = t.chunk_before(end);
            if chunk.is_empty() {
                return t.char_start_before(end);
            }
            (base, bytes) = (start, chunk);
            self.window.set((base, bytes));
        }
        crate::text::char_start_in(bytes, base, end)
    }
    /// The bytes from BYTE to the end of its chunk in a unibyte buffer.
    #[inline]
    fn ahead_unibyte(&self, b: &'a crate::bytes::ByteBuffer, byte: usize) -> &'a [u8] {
        let (base, bytes) = self.window.get();
        if byte >= base && byte < base + bytes.len() {
            return &bytes[byte - base..];
        }
        let bytes = b.chunk_from(byte);
        self.window.set((byte, bytes));
        bytes
    }
    #[inline]
    fn len(&self) -> usize {
        match self.body {
            Body::Multibyte(t, _) => t.len_bytes(),
            Body::Unibyte(b, _) => b.len_bytes(),
        }
    }
    /// SYNTAX_WITH_FLAGS of C, the character at AT: its `syntax-table'
    /// property's when the scan honours them, else the table's.
    #[inline]
    fn syntax_of(&self, c: u32, at: Pos) -> i32 {
        #[cfg(test)]
        READS.with(|n| n.set(n.get() + 1));
        if self.properties
            && let Some(value) = self.property(at.byte) {
            if self.vm.is_syntax_table(value) { return cons_code(self.vm, self.vm.char_table_get(value, c as usize).unwrap_or(Value::NIL)); }
            if value.tag_is(3) { return cons_code(self.vm, value); }
        }
        scan::Text::table_syntax(self, c)
    }
    #[inline]
    fn property(&self, byte: usize) -> Option<Value> {
        match self.body {
            Body::Multibyte(_, ref reader) | Body::Unibyte(_, ref reader) => reader.as_ref()?.get(byte),
        }
    }
}

impl scan::Text for View<'_> {
    fn stop_uncounted(&self) -> bool {
        self.stop && self.vm.native_stop_due()
    }
    #[inline]
    fn stop_due(&self) -> bool {
        let left = self.countdown.get();
        if left > 1 {
            self.countdown.set(left - 1);
            return false;
        }
        self.stop_now()
    }
    #[inline]
    fn char_at(&self, at: Pos) -> u32 {
        match self.body {
            Body::Multibyte(t, _) => {
                let bytes = self.ahead(t, at.byte);
                if let Some(&lead) = bytes.first()
                    && lead < 0x80
                {
                    return u32::from(lead);
                }
                let (byte, code) = self.last.get();
                if byte == at.byte { return code; }
                let code = t.store_text().code_at(at.byte).unwrap_or(0);
                self.last.set((at.byte, code));
                code
            }
            Body::Unibyte(b, _) => self.ahead_unibyte(b, at.byte).first().map_or(0, |&byte| {
                if byte < 128 { u32::from(byte) } else { u32::from(byte) + crate::lstring::BYTE8_OFFSET }
            }),
        }
    }
    #[inline]
    fn inc(&self, at: Pos) -> Pos {
        let width = match self.body {
            // A placeholder's UTF-8 width is its raw byte's internal width.
            Body::Multibyte(..) if at.byte >= self.len() => 1,
            Body::Multibyte(t, _) => match self.ahead(t, at.byte).first() {
                Some(&lead) if lead < 0x80 => 1,
                Some(&lead) => utf8_width(lead),
                None => t.char_width_at(at.byte).max(1),
            },
            Body::Unibyte(..) => 1,
        };
        Pos { char: at.char + 1, byte: at.byte + width }
    }
    #[expect(clippy::inline_always, reason = "the backward scans' step: LLVM stopped inlining it once those loops carried a quit poll, +5 % on forward-comment")]
    #[inline(always)]
    fn dec(&self, at: Pos) -> Pos {
        let mut byte = at.byte.saturating_sub(1).min(self.len());
        if let Body::Multibyte(t, _) = self.body && byte < self.len() {
            byte = self.start_before(t, byte + 1);
        }
        Pos { char: at.char - 1, byte }
    }
    #[inline]
    fn pos(&self, charpos: i64) -> Pos {
        match self.body {
            Body::Multibyte(t, _) => {
                let chars = t.len_chars() as i64;
                let c = charpos.clamp(1, chars + 1);
                let byte = t.byte_of_char(CharOffset(c as usize - 1)).map_or(t.len_bytes(), |b| b.0);
                Pos { char: c, byte }
            }
            Body::Unibyte(b, _) => {
                let c = charpos.clamp(1, b.len_bytes() as i64 + 1);
                Pos { char: c, byte: c as usize - 1 }
            }
        }
    }
    #[inline]
    fn syntax(&self, at: Pos) -> i32 {
        self.read(at).1
    }
    #[inline]
    fn read(&self, at: Pos) -> (u32, i32) {
        let c = self.char_at(at);
        (c, self.syntax_of(c, at))
    }
    #[inline]
    fn table_syntax(&self, c: u32) -> i32 {
        let Some(memo) = self.ascii.get(c as usize) else { return entry_code(self.vm, &self.table, c) };
        let read = memo.get();
        if read != UNREAD {
            return read;
        }
        let code = entry_code(self.vm, &self.table, c);
        memo.set(code);
        code
    }
    #[inline]
    fn pass(&self, at: Pos, limit: i64, plain: impl Fn(u8, i32) -> bool) -> scan::Passed {
        let nothing = scan::Passed { to: at, last: None, before: None };
        let Body::Multibyte(text, ref reader) = self.body else { return nothing };
        // An armed handover counts each character passed as a step, so the
        // summaries take over where a char-by-char scan would have.
        let armed = self.handover.get() == 1;
        let limit = if armed { limit.min(at.char + i64::from(self.countdown.get()) - 1) } else { limit };
        let accepts = |byte: u8| byte < 0x80 && plain(byte, self.table_syntax(u32::from(byte)));
        // Most runs in code are short: one that ends at once reads no more.
        if at.char >= limit || !self.ahead(text, at.byte).first().is_some_and(|&byte| accepts(byte)) {
            return nothing;
        }
        let (mut pos, mut last, mut before) = (at, None, None);
        while pos.char < limit {
            // Only where the table alone gives the syntax.
            let unset_until = reader.as_ref().map_or(usize::MAX, |reader| reader.unset_until(pos.byte));
            let room = (unset_until.saturating_sub(pos.byte)).min(usize::try_from(limit - pos.char).unwrap_or(usize::MAX));
            let piece = self.ahead(text, pos.byte);
            if room == 0 || piece.is_empty() {
                break;
            }
            let bytes = &piece[..piece.len().min(room)];
            let count = bytes.iter().position(|&byte| {
                let plain = accepts(byte);
                if plain { (before, last) = (last, Some(byte)); }
                !plain
            });
            let (count, whole) = (count.unwrap_or(bytes.len()), count.is_none());
            // ASCII: as many characters as bytes.
            pos = Pos { char: pos.char + i64::try_from(count).expect("a run inside the text"), byte: pos.byte + count };
            if !whole {
                break;
            }
            // A run over many chunks stops for the quit probe, which the
            // scan's next step then answers (`stop_due`).
            if self.stop && self.vm.native_stop_due() {
                self.countdown.set(1);
                break;
            }
        }
        if armed {
            let passed = u32::try_from(pos.char - at.char).unwrap_or(u32::MAX);
            self.countdown.set(self.countdown.get().saturating_sub(passed).max(1));
        }
        #[cfg(test)]
        PASSED.with(|n| n.set(n.get() + usize::try_from(pos.char - at.char).unwrap_or(0)));
        let syntax = |byte: Option<u8>| byte.map(|byte| self.table_syntax(u32::from(byte)));
        scan::Passed { to: pos, last: syntax(last), before: syntax(before) }
    }
}

/// A scanning primitive: `crate::prims::syntax_scan` keeps it and its
/// arguments in the continuation registers between reruns.
#[derive(Clone, Copy)]
pub(crate) enum Op { ForwardComment, ScanLists, ScanSexps, ParsePartialSexp, BackwardPrefixChars }
impl Op {
    pub(crate) fn code(self) -> i64 { self as i64 }
    pub(crate) fn of(code: Value) -> Self {
        [Op::ForwardComment, Op::ScanLists, Op::ScanSexps, Op::ParsePartialSexp, Op::BackwardPrefixChars]
            [code.integer_value().expect("saved scan operation") as usize]
    }
}

/// A paren query of `crate::prims::show_paren`: is the paren after a
/// position unescaped, is that character an unescaped paren, or which
/// paren is near point, also just inside it (INSIDE) or at the code's edge
/// of its line (PERIPHERY).
pub(crate) enum NearParen { Unescaped(Value), Categorize(Value), Locate { inside: bool, periphery: bool } }

/// What a scan asks for next.
pub(crate) enum Outcome {
    Done(Value),
    /// Call `internal--syntax-propertize' with the first position, then
    /// require `syntax-propertize--done' past the second.
    /// Both stops carry the scan's memory for its rerun: a vector of the
    /// start's BEGV, ZV and point, then where the scan stopped
    /// (`MEMORY_STATE').
    Propertize(i64, i64, Value),
    Ppss(i64, Value),
}

enum Result_ { Comment(Pos, bool), Lists(Option<i64>), Parse(ParseState), Prefix(Pos) }

/// What a stopped scan goes on from.
enum Kept { Parse(Box<scan::Suspended>), Scan(Box<scan::Scan>) }

type ParseArgs = (i64, i64, i64, bool, i32, ParseState);

/// A scan the text's summaries serve (`crate::syntax_index`), and whether
/// the plain scanner checks it.
struct Served {
    context: Context,
    check: bool,
}

/// A forward list scan's use of the summaries over the runs of one call:
/// SERVED once they serve it. Its runs are the scanner's alone where
/// HANDOVER, until the quit probe's countdown first ends (`View::stop_now`)
/// LEFT steps on, which FIRED records: a scan that ends sooner never
/// consults them. A stop for Lisp before then keeps the steps left, so the
/// rerun goes on counting them (`MEMORY_HANDOVER`). Under
/// `romacs-syntax-summaries-check', MISMATCH says how a run's two scans
/// ended apart.
/// SUSPENSION carries a leaf read across a stop for Lisp: the id of the
/// stop the run resumes from, and the id a new one may take
/// (`MEMORY_SUSPENSION`).
#[derive(Default)]
struct Listing {
    served: Option<Served>,
    handover: bool,
    left: u32,
    fired: bool,
    mismatch: Option<String>,
    suspension: Suspension,
}
impl Listing {
    /// What a stopped scan's memory keeps of it (`MEMORY_HANDOVER`).
    fn memory(&self) -> i64 {
        if self.handover { i64::from(self.left) } else { -1 }
    }
    /// The id a stopped scan's memory keeps of the leaf read it carries
    /// (`MEMORY_SUSPENSION`): -1 for none.
    fn suspension_memory(&self) -> i64 {
        match self.suspension.fresh.filter(|_| self.suspension.stored) {
            Some(id) => i64::try_from(id).unwrap_or(-1),
            None => -1,
        }
    }
}

/// A list scan's run: where it goes on from, if it stopped before, its
/// FROM, COUNT and DEPTH, and its mode.
struct ListCall {
    resume: Option<scan::Scan>,
    args: (i64, i64, i64),
    sexpflag: bool,
}
type ListRun = std::result::Result<Option<i64>, scan::Stopped<Box<scan::Scan>>>;
impl ListCall {
    /// The run of OP with ARGS, going on from KEPT where it stopped.
    fn of(op: Op, args: &[Value], kept: Option<Kept>) -> Self {
        let int = |v: Value| v.integer_value().expect("checked");
        let depth = if let Op::ScanLists = op { int(args[2]) } else { 0 };
        let resume = match kept { Some(Kept::Scan(scan)) => Some(*scan), _ => None };
        Self { resume, args: (int(args[0]), int(args[1]), depth), sexpflag: matches!(op, Op::ScanSexps) }
    }
    /// The run over VIEW: folded over its summaries where LISTING serves
    /// it (`indexed_lists'), else the scanner's alone, which a first run
    /// LISTING arms stops at the quit probe's first countdown to hand over.
    /// A plain scan's start first asks for a pending stop, GNU's maybe_quit
    /// before scan_lists' setup (an indexed one asks on its own entry, and
    /// counts it): every list scan asks, short ones too, so the probe is
    /// `Vm::entry_stop_due`'s few loads before the full one.
    fn run(&self, view: &View<'_>, scanner: &mut Scanner<'_, View<'_>>, listing: &mut Listing) -> ListRun {
        let Listing { served, handover, left, fired, mismatch, suspension } = listing;
        match served {
            Some(served) => indexed_lists(view, scanner, served, self, (mismatch, suspension)),
            None if self.resume.is_none() && view.stop && view.vm.entry_stop_due() => Err(Halt::Poll.into()),
            None => {
                if *handover {
                    view.handover.set(1);
                    view.countdown.set(*left);
                }
                let run = self.plain(scanner);
                *fired = view.handover.replace(0) == 2;
                *left = view.countdown.get();
                run
            }
        }
    }
    /// The run by the scanner alone.
    fn plain(&self, scanner: &mut Scanner<'_, View<'_>>) -> ListRun {
        match self.resume {
            Some(scan) => scanner.lists(scan, self.sexpflag),
            None => scanner.scan_lists(self.args.0, self.args.1, self.args.2, self.sexpflag),
        }
    }
}

/// CALL folded over the summaries of VIEW's text in SERVED's context.
/// Under `romacs-syntax-summaries-check' the scanner runs it too, and
/// where the two end apart MISMATCH says how.
fn indexed_lists(view: &View<'_>, scanner: &mut Scanner<'_, View<'_>>, served: &Served, call: &ListCall,
                 (mismatch, suspension): (&mut Option<String>, &mut Suspension)) -> ListRun {
    let Body::Multibyte(text, _) = &view.body else { unreachable!("served only in a multibyte buffer") };
    let run = text.syntax.borrow_mut().scan_lists_carried(scanner, (text.len_chars(), served.context.clone()), call.resume, call.args,
                                                          call.sexpflag, suspension);
    if served.check {
        let plain = call.plain(scanner);
        let (index, scanner) = (run.as_ref().map_err(|stopped| &stopped.halt), plain.as_ref().map_err(|stopped| &stopped.halt));
        if index != scanner && !matches!(index, Err(Halt::Poll)) && !matches!(scanner, Err(Halt::Poll)) {
            *mismatch = Some(format!("romacs-syntax-summaries-check: list scan {:?}: index {index:?}, scanner {scanner:?}", call.args));
        }
    }
    run
}

fn syntax_count(n: u64) -> Value {
    Value::integer(n as i64).expect("count")
}


/// A scan's memory: the first run's BEGV, ZV and point, coerced FROM and
/// TO, its variables as flags, a forward list scan's steps left before it
/// hands over to the summaries (-1 once it has, `Listing`), its initial
/// parse state (`state_memory`), then where it stopped (`suspended_memory`
/// for a parse, `scan_memory` for another scan); nothing when it stopped
/// before reading. After the handover slot, the id of the leaf read the
/// stop carries for the rerun (`MEMORY_SUSPENSION`).
const MEMORY_STATE: usize = 8;
/// Where a scan's memory keeps the id of the leaf read it carries.
const MEMORY_SUSPENSION: usize = 7;
/// Where a scan's memory keeps its steps left before handing over.
const MEMORY_HANDOVER: usize = 6;

/// The index of ITEM in ALL, as a fixnum.
fn label_code<T: PartialEq>(all: &[T], item: &T) -> Value {
    let index = all.iter().position(|label| label == item).expect("a listed label");
    Value::integer(i64::try_from(index).expect("label index")).expect("fixnum")
}

/// A stopped parse as fixnums: its label, its locals (positions as
/// characters), its levels, its comment scan if it stopped in one, then its
/// parse state (`state_memory`).
fn suspended_memory(suspended: &scan::Suspended) -> Vec<Value> {
    let fixnum = |n: i64| Value::integer(n).expect("fixnum");
    let count = |n: usize| fixnum(i64::try_from(n).expect("count"));
    let l = &suspended.locals;
    let mut values = vec![label_code(&scan::At::ALL, &suspended.at)];
    values.extend([l.from.char, l.prev_from.char, i64::from(l.prev_from_syntax), i64::from(l.prev_prev_from_syntax),
        l.depth, l.mindepth, l.maxdepth, i64::from(l.in_symbol), l.symbol_prev, i64::from(l.spent)].map(fixnum));
    values.push(count(l.levels.len()));
    values.extend(l.levels.iter().flat_map(|level| [fixnum(level.last), fixnum(level.prev)]));
    values.extend(forw_memory(suspended.forw.as_ref()));
    values.extend(state_memory(&suspended.state));
    values
}

/// A stopped comment scan as six fixnums, nil for none.
fn forw_memory(forw: Option<&scan::Forw>) -> Vec<Value> {
    let fixnum = |n: i64| Value::integer(n).expect("fixnum");
    let Some(f) = forw else { return vec![Value::NIL] };
    let mut values = vec![label_code(&scan::ForwAt::ALL, &f.at)];
    values.extend([f.from.char, f.nesting, i64::from(f.syntax), i64::from(f.code), i64::from(f.prev_syntax)].map(fixnum));
    values
}

/// `forw_memory` read back.
fn memory_forw(values: &[Value], pos: impl Fn(i64) -> Pos) -> Option<scan::Forw> {
    if values[0] == Value::NIL { return None; }
    let int = |i: usize| values[i].integer_value().expect("saved comment scan");
    let syntax = |i: usize| i32::try_from(int(i)).expect("saved syntax");
    let at = scan::ForwAt::ALL[usize::try_from(int(0)).expect("saved label")];
    Some(scan::Forw { at, from: pos(int(1)), nesting: int(2), syntax: syntax(3), code: syntax(4), prev_syntax: syntax(5) })
}

/// A stopped `scan-lists`, `scan-sexps` or `forward-comment` as fixnums:
/// its label, its locals (positions as characters), then its comment scan.
fn scan_memory(s: &scan::Scan) -> Vec<Value> {
    let mut values = vec![label_code(&scan::ScanAt::ALL, &s.at)];
    values.extend([s.from.char, s.count, s.depth, s.min_depth, i64::from(s.mathexit), s.last_good, i64::from(s.c),
        i64::from(s.syntax), i64::from(s.code), i64::from(s.comstyle), i64::from(s.comnested), s.mark.char]
        .map(|n| Value::integer(n).expect("fixnum")));
    values.extend(forw_memory(s.forw.as_ref()));
    values
}

/// `scan_memory` read back, POS giving a character's position.
fn memory_scan(values: &[Value], pos: impl Fn(i64) -> Pos) -> scan::Scan {
    let int = |i: usize| values[i].integer_value().expect("saved scan");
    let syntax = |i: usize| i32::try_from(int(i)).expect("saved syntax");
    scan::Scan {
        at: scan::ScanAt::ALL[usize::try_from(int(0)).expect("saved label")],
        from: pos(int(1)), count: int(2), depth: int(3), min_depth: int(4), mathexit: int(5) != 0, last_good: int(6),
        c: u32::try_from(int(7)).expect("saved character"), syntax: syntax(8), code: syntax(9), comstyle: syntax(10),
        comnested: int(11) != 0, mark: pos(int(12)), forw: memory_forw(&values[13..], pos), low: 0, assigned: None,
    }
}

/// `suspended_memory` read back, POS giving a character's position.
fn memory_suspended(values: &[Value], pos: impl Fn(i64) -> Pos) -> scan::Suspended {
    let int = |i: usize| values[i].integer_value().expect("saved parse");
    let syntax = |i: usize| i32::try_from(int(i)).expect("saved syntax");
    let label = |i: usize| usize::try_from(int(i)).expect("saved label");
    let levels = usize::try_from(int(11)).expect("saved levels");
    let locals = scan::Locals {
        from: pos(int(1)), prev_from: pos(int(2)), prev_from_syntax: syntax(3), prev_prev_from_syntax: syntax(4),
        depth: int(5), mindepth: int(6), maxdepth: int(7), in_symbol: int(8) != 0, symbol_prev: int(9), spent: int(10) != 0,
        levels: (0..levels).map(|k| scan::Level { last: int(12 + 2 * k), prev: int(13 + 2 * k) }).collect(),
    };
    let at = 12 + 2 * levels;
    let forw = memory_forw(&values[at..], &pos);
    let state = at + if forw.is_some() { 6 } else { 1 };
    scan::Suspended { at: scan::At::ALL[label(0)], locals, state: memory_state(&values[state..]), forw }
}

/// A parse state as eleven fixnums, its open-paren count, then the list.
fn state_memory(state: &ParseState) -> Vec<Value> {
    let fixnum = |n: i64| Value::integer(n).expect("fixnum");
    let mut values: Vec<Value> = [state.depth, i64::from(state.instring), state.incomment, i64::from(state.comstyle),
        i64::from(state.quoted), state.mindepth, state.thislevelstart, state.prevlevelstart, state.location,
        state.comstr_start, i64::from(state.prev_syntax), state.levelstarts.len() as i64].into_iter().map(fixnum).collect();
    values.extend(state.levelstarts.iter().map(|start| start.map_or(Value::NIL, fixnum)));
    values
}
fn memory_state(values: &[Value]) -> ParseState {
    let int = |i: usize| values[i].integer_value().expect("saved parse state");
    let count = int(11) as usize;
    ParseState {
        depth: int(0), instring: int(1) as i32, incomment: int(2), comstyle: int(3) as i32, quoted: int(4) != 0,
        mindepth: int(5), thislevelstart: int(6), prevlevelstart: int(7), location: int(8), comstr_start: int(9),
        prev_syntax: int(10) as i32,
        levelstarts: values[12..12 + count].iter().map(|v| v.integer_value()).collect(),
        ..ParseState::default()
    }
}

impl Leaf<'_> {
    fn syntax_var(&mut self, name: &str) -> std::result::Result<Value, Fault> {
        let symbol = self.intern(name);
        Ok(self.variable_value(symbol)?.unwrap_or(Value::NIL))
    }
    /// `forward-comment-function', which replaces `forward-comment' when set.
    pub(crate) fn forward_comment_function(&mut self) -> std::result::Result<Value, Fault> {
        let function = self.vm.forward_comment_function().map_err(Fault::Error)?;
        Ok(if function == Value::UNBOUND { Value::NIL } else { function })
    }
    fn fixnum(&self, v: Value) -> std::result::Result<i64, Fault> {
        v.integer_value().ok_or_else(|| Fault::Wrong("fixnump", v))
    }
    /// buffer.c fix_position.
    pub(super) fn fix_position(&self, v: Value) -> std::result::Result<i64, Fault> {
        if let Some(n) = v.integer_value() { return Ok(n); }
        match self.marker_position(v) {
            Some(Some(n)) => return Ok(n),
            Some(None) => return Err(Fault::Error("Marker does not point anywhere".into())),
            None => {}
        }
        match self.bigint_value(v) {
            Some(n) if n.sign() == num_bigint::Sign::Minus => Ok(Value::MIN_FIXNUM),
            Some(_) => Ok(Value::MAX_FIXNUM),
            None => Err(Fault::Wrong("integer-or-marker-p", v)),
        }
    }
    /// Fcar and Fcdr together.
    fn syntax_car_cdr(&self, v: Value) -> std::result::Result<(Value, Value), Fault> {
        if v == Value::NIL { return Ok((Value::NIL, Value::NIL)); }
        self.pair(v).ok_or_else(|| Fault::Wrong("listp", v))
    }
    /// internalize_parse_state.
    fn internalize_parse_state(&self, external: Value) -> std::result::Result<ParseState, Fault> {
        let mut state = ParseState::default();
        if external == Value::NIL { return Ok(state); }
        let mut rest = external;
        let mut next = |leaf: &Self, skip: usize| -> std::result::Result<Value, Fault> {
            for _ in 0..skip { rest = leaf.syntax_car_cdr(rest)?.1; }
            Ok(leaf.syntax_car_cdr(rest)?.0)
        };
        let fixnum = |v: Value| v.integer_value();
        state.depth = fixnum(next(self, 0)?).unwrap_or(0);
        let instring = next(self, 3)?;
        state.instring = if instring == Value::NIL { -1 } else {
            fixnum(instring).filter(|c| (0..=i64::from(crate::lstring::MAX_CHAR)).contains(c))
                .map_or(scan::ST_STRING_STYLE, |c| c as i32)
        };
        let incomment = next(self, 1)?;
        state.incomment = if incomment == Value::NIL { 0 } else { fixnum(incomment).unwrap_or(-1) };
        state.quoted = next(self, 1)? != Value::NIL;
        let comstyle = next(self, 2)?;
        state.comstyle = if comstyle == Value::NIL { 0 } else {
            fixnum(comstyle).filter(|s| (0..=i64::from(scan::ST_COMMENT_STYLE)).contains(s))
                .map_or(scan::ST_COMMENT_STYLE, |s| s as i32)
        };
        state.comstr_start = fixnum(next(self, 1)?).unwrap_or(-1);
        let mut levels = next(self, 1)?;
        while levels != Value::NIL {
            let (start, tail) = self.syntax_car_cdr(levels)?;
            state.levelstarts.push(fixnum(start));
            levels = tail;
        }
        let prev = next(self, 1)?;
        state.prev_syntax = if prev == Value::NIL { scan::SMAX } else { fixnum(prev).map_or(scan::SMAX, |s| s as i32) };
        Ok(state)
    }
    /// Fparse_partial_sexp's value.
    fn externalize_parse_state(&mut self, state: &ParseState) -> Value {
        let int = |n: i64| Value::integer(n).expect("buffer position");
        let opt = |n: i64| if n < 0 { Value::NIL } else { int(n) };
        let mut levels = Value::NIL;
        for start in state.levelstarts.iter().rev() { levels = self.cons(int(start.unwrap_or(-1)), levels); }
        let syntax_table = self.vm.syntax_table_symbol();
        let items = [
            int(state.depth),
            opt(state.prevlevelstart),
            opt(state.thislevelstart),
            match state.instring { -1 => Value::NIL, scan::ST_STRING_STYLE => Value::TRUE, c => int(i64::from(c)) },
            match state.incomment { 0 => Value::NIL, n if n < 0 => Value::TRUE, n => int(n) },
            if state.quoted { Value::TRUE } else { Value::NIL },
            int(state.mindepth),
            match state.comstyle { 0 => Value::NIL, scan::ST_COMMENT_STYLE => syntax_table, s => int(i64::from(s)) },
            if state.incomment != 0 || state.instring >= 0 { int(state.comstr_start) } else { Value::NIL },
            levels,
            if state.prev_syntax == scan::SMAX { Value::NIL } else { int(i64::from(state.prev_syntax)) },
        ];
        items.iter().rev().fold(Value::NIL, |tail, &item| self.cons(item, tail))
    }
    fn scan_error(&mut self, message: &str, a: i64, b: i64) -> Fault {
        let condition = self.intern("scan-error");
        let text = self.string(message);
        let b = self.cons(Value::integer(b).expect("buffer position"), Value::NIL);
        let a = self.cons(Value::integer(a).expect("buffer position"), b);
        Fault::Signal(condition, self.cons(text, a))
    }
    /// The buffer's (BEGV, ZV, point) as engine positions.
    fn syntax_bounds(&self, index: usize) -> std::result::Result<(Pos, Pos, Pos), Fault> {
        let text = self.vm.text_at(index).map_err(Fault::Error)?;
        // The text's own ends are known without a search for them,
        // which would also displace the one position it remembers.
        let at = |byte: ByteOffset| -> std::result::Result<Pos, Fault> {
            let before = if byte.0 == 0 {
                0
            } else if byte.0 == text.len_bytes() {
                text.len_chars()
            } else {
                text.char_of_byte(byte).map_err(Fault::Error)?.0
            };
            Ok(Pos { char: before as i64 + 1, byte: byte.0 })
        };
        let range = text.accessible();
        Ok((at(range.start)?, at(range.end)?, at(text.point())?))
    }
    fn state_at(&self, index: usize) -> &crate::bytes::BufferState {
        match &self.vm.objects[index] {
            data::Object::Buffer(b) => &b.state,
            data::Object::ByteBuffer(b) => &b.state,
            _ => unreachable!("buffer_index validates"),
        }
    }
    fn buffer_state_mut(&mut self, index: usize) -> &mut crate::bytes::BufferState {
        match self.vm.objects.entry_mut(index) {
            data::Object::Buffer(b) => &mut b.state,
            data::Object::ByteBuffer(b) => &mut b.state,
            _ => unreachable!("buffer_index validates"),
        }
    }
    /// The current buffer's CHARS_MODIFF.
    pub(crate) fn syntax_chars_modiff(&mut self) -> std::result::Result<i64, Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        Ok(self.state_at(index).modification.chars_modiff as i64)
    }
    pub(crate) fn syntax_set_point(&mut self, charpos: i64) -> std::result::Result<(), Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let at = self
            .vm
            .text_at(index)
            .and_then(|text| text.byte_of_char(CharOffset(charpos as usize - 1)))
            .map_err(Fault::Error)?;
        self.vm.put_point(index, at)
    }
    /// paren.el's paren near point (`crate::syntax_scan::near_paren`) in the
    /// current buffer, read through the scan's view: t or nil for
    /// `Unescaped', else (DIR . OUTSIDE) or nil.
    pub(crate) fn near_paren(&mut self, query: NearParen) -> super::super::Out {
        use crate::syntax_scan::near_paren::{self as near, Bounds, Line};
        let line = match query {
            NearParen::Locate { periphery: true, .. } => {
                let edge = |leaf: &mut Self, end| leaf.line_field_position(Value::NIL, end)
                    .map(|v| v.integer_value().expect("line position"));
                Some(Line { bol: edge(self, false)?, eol: edge(self, true)? })
            }
            _ => None,
        };
        let (_, options) = self.syntax_options(None)?;
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let (begv, zv, point) = self.syntax_bounds(index)?;
        let table = self.vm.buffer_syntax_table(index);
        self.vm.flatten_table(table);
        let view = View::new(self.vm, index, table, options.propertize_done.is_some(), false);
        let bounds = Bounds { begv, zv };
        let paren = match query {
            NearParen::Unescaped(pos) => {
                let unescaped = near::unescaped(&view, bounds, self.fix_position(pos)?);
                return Ok(if unescaped { Value::TRUE } else { Value::NIL });
            }
            NearParen::Categorize(pos) => near::categorize(&view, bounds, self.fix_position(pos)?),
            NearParen::Locate { inside, .. } => near::locate(&view, bounds, point.char, inside, line),
        };
        let Some((dir, outside)) = paren else { return Ok(Value::NIL) };
        let int = |n: i64| Value::integer(n).expect("buffer position");
        Ok(self.cons(int(dir), int(outside)))
    }

    /// parse_sexp_propertize's check after `internal--syntax-propertize'.
    pub(crate) fn syntax_propertize_check(&mut self, charpos: i64, chars_modiff: i64) -> std::result::Result<(), Fault> {
        if self.syntax_chars_modiff()? != chars_modiff {
            return Err(Fault::Error("internal--syntax-propertize modified the buffer!".into()));
        }
        let done = self.syntax_var("syntax-propertize--done")?.integer_value().unwrap_or(-1);
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let zv = self.syntax_bounds(index)?.1.char;
        if done <= charpos && done < zv {
            return Err(Fault::Error("internal--syntax-propertize did not move syntax-propertize--done".into()));
        }
        Ok(())
    }

    /// Run scanning primitive OP on ARGS. ANSWERS is an alist of the
    /// defun start `syntax-ppss` gave the call the last run stopped for.
    /// MEMORY is nil on a scan's first run, else what its last stop returned.
    pub(crate) fn syntax_scan(&mut self, op: Op, args: &[Value], answers: Value, memory: Value) -> std::result::Result<Outcome, Fault> {
        // A rerun takes the inputs GNU's scan read once from the first run:
        // its start, coerced positions, initial parse state and variables.
        let memory = if memory == Value::NIL { None } else { Some(self.vector_values(memory)?) };
        let int = |v: Value| v.integer_value().expect("saved scan input");
        // Argument checks, in GNU's order.
        let mut parse = None;
        match op {
            Op::ParsePartialSexp if memory.is_some() => {
                let memory = memory.as_ref().expect("rerun");
                let target = if args[2] == Value::NIL { i64::MIN } else { int(args[2]) };
                let syntax_table = self.vm.syntax_table_symbol();
                let commentstop = if args[5] == Value::NIL { 0 } else if args[5] == syntax_table { -1 } else { 1 };
                let state = memory_state(&memory[MEMORY_STATE..]);
                parse = Some((int(memory[3]), int(memory[4]), target, args[3] != Value::NIL, commentstop, state));
            }
            Op::ForwardComment => { self.fixnum(args[0])?; }
            Op::ScanLists => { for &arg in &args[..3] { self.fixnum(arg)?; } }
            Op::ScanSexps => { for &arg in &args[..2] { self.fixnum(arg)?; } }
            Op::ParsePartialSexp => {
                let target = if args[2] == Value::NIL { i64::MIN } else { self.fixnum(args[2])? };
                let (to, from) = (self.fix_position(args[1])?, self.fix_position(args[0])?);
                if to < from { return Err(Fault::Error("End position is smaller than start position".into())); }
                let index = self.vm.buffer_index().map_err(Fault::Error)?;
                let (begv, zv, _) = self.syntax_bounds(index)?;
                if !(begv.char <= from && to <= zv.char) {
                    let buffer = self.vm.buffer_cell();
                    let data = self.cons(args[1], Value::NIL);
                    let data = self.cons(args[0], data);
                    let data = self.cons(buffer, data);
                    return Err(Fault::Signal(self.intern("args-out-of-range"), data));
                }
                let state = self.internalize_parse_state(args[4])?;
                let syntax_table = self.vm.syntax_table_symbol();
                let commentstop = if args[5] == Value::NIL { 0 } else if args[5] == syntax_table { -1 } else { 1 };
                parse = Some((from, to, target, args[3] != Value::NIL, commentstop, state));
            }
            Op::BackwardPrefixChars => {}
        }
        let (flags, options) = self.syntax_options(memory.as_ref().map(|memory| int(memory[5])))?;
        let properties = options.propertize_done.is_some();
        let mut answered = BTreeMap::new();
        let mut tail = answers;
        while let Some((answer, rest)) = self.pair(tail) {
            let (pos, value) = self.pair(answer).expect("saved syntax-ppss answer");
            answered.insert(pos.integer_value().expect("position"), value.integer_value().expect("position"));
            tail = rest;
        }
        let ppss = if answers == Value::NIL { &UNANSWERED } else { &answered };
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let table = self.vm.buffer_syntax_table(index);
        // The scan reads the table through its flat view, kept between calls.
        self.vm.flatten_table(table);
        if memory.is_none()
            && let Some(value) = self.initial_summary(parse.as_ref(), (index, table), options)?
        {
            return Ok(Outcome::Done(value));
        }
        let mut listing = self.listing(op, args, (index, table), options, memory.as_ref().map(|memory| int(memory[MEMORY_HANDOVER])))?;
        listing.suspension = self.suspension(memory.as_ref().map(|memory| int(memory[MEMORY_SUSPENSION])));
        let (begv, zv, point) = self.syntax_bounds(index)?;
        let epoch = self.vm.defun_start_epoch;
        let (cached, modiff) = {
            let state = self.state_at(index);
            (state.defun_start.filter(|&(owner, _)| owner == epoch).map(|(_, cache)| cache), state.modification.modiff)
        };
        // A rerun scans in the first run's bounds, whatever the call did
        // to point or the restriction, and goes on where it stopped.
        let mut kept = None;
        let (begv, zv, point) = match &memory {
            None => (begv, zv, point),
            Some(memory) => {
                // A view only to read positions: a first run, most calls,
                // does without one.
                let view = View::new(self.vm, index, table, properties, false);
                let pos = |c: i64| scan::Text::pos(&view, c);
                {
                    let tail = MEMORY_STATE + 12 + usize::try_from(int(memory[MEMORY_STATE + 11])).expect("saved levels");
                    if tail < memory.len() {
                        kept = Some(if matches!(op, Op::ParsePartialSexp) {
                            Kept::Parse(Box::new(memory_suspended(&memory[tail..], pos)))
                        } else {
                            Kept::Scan(Box::new(memory_scan(&memory[tail..], pos)))
                        });
                    }
                    (pos(int(memory[0])), pos(int(memory[1])), pos(int(memory[2])))
                }
            }
        };
        // A scan stopped for a quit poll (`Halt::Poll`) has changed nothing:
        // the poll quits, or the scan goes on where it stopped (backward,
        // from its start).
        let mut defun_start = cached;
        let result: std::result::Result<Result_, (Halt, Option<Kept>)> = loop {
            let result = {
                let view = View::new(self.vm, index, table, properties, true);
                let pos = |c: i64| scan::Text::pos(&view, c);
                let mut scanner = Scanner { text: &view, begv, zv, options, ppss, defun_start, modiff };
                let scan_stopped = |stopped: scan::Stopped<Box<scan::Scan>>| (stopped.halt, stopped.suspended.map(Kept::Scan));
                let parse_stopped = |stopped: scan::Stopped| (stopped.halt, stopped.suspended.map(Kept::Parse));
                let result = match (op, kept.take()) {
                    (Op::ForwardComment, Some(Kept::Scan(scan))) => scanner.comments(*scan).map(|(at, found)| Result_::Comment(at, found)).map_err(scan_stopped),
                    (Op::ForwardComment, _) => {
                        let count = args[0].integer_value().expect("checked");
                        scanner.forward_comment(point, count).map(|(at, found)| Result_::Comment(at, found)).map_err(scan_stopped)
                    }
                    (Op::ScanLists | Op::ScanSexps, kept) => ListCall::of(op, args, kept).run(&view, &mut scanner, &mut listing)
                        .map(Result_::Lists).map_err(scan_stopped),
                    (Op::ParsePartialSexp, kept) => {
                        let (from, to, target, stopbefore, commentstop, mut state) = parse.clone().expect("checked");
                        if let Some(Kept::Parse(suspended)) = kept {
                            scanner.resume(*suspended, to, target, stopbefore, commentstop).map(Result_::Parse).map_err(parse_stopped)
                        } else {
                            scanner.parse(&mut state, pos(from), to, target, stopbefore, commentstop)
                                .map(|()| Result_::Parse(state)).map_err(parse_stopped)
                        }
                    }
                    (Op::BackwardPrefixChars, _) => scanner.backward_prefix_chars(point).map(Result_::Prefix).map_err(|halt| (halt, None)),
                };
                defun_start = scanner.defun_start;
                result
            };
            match result {
                Err((Halt::Poll, stopped)) => kept = stopped,
                result => break result,
            }
            self.vm.native_poll()?;
            self.take_over(&mut listing, op, args, (index, table), options)?;
        };
        self.settle_listing(&mut listing)?;
        let written = defun_start.filter(|&cache| Some(cache) != cached);
        let memory = |leaf: &mut Self, kept: Option<Kept>| {
            let fixnum = |n: i64| Value::integer(n).expect("fixnum");
            let (from, to, state) = match &parse {
                Some((from, to, _, _, _, state)) => (fixnum(*from), fixnum(*to), state.clone()),
                None => (Value::NIL, Value::NIL, ParseState::default()),
            };
            let mut values: Vec<Value> = vec![fixnum(begv.char), fixnum(zv.char), fixnum(point.char), from, to, fixnum(flags),
                                              fixnum(listing.memory()), fixnum(listing.suspension_memory())];
            values.extend(state_memory(&state));
            match kept {
                Some(Kept::Parse(suspended)) => values.extend(suspended_memory(&suspended)),
                Some(Kept::Scan(scan)) => values.extend(scan_memory(&scan)),
                None => {}
            }
            leaf.vector(&values)
        };
        let result = match result {
            Ok(result) => result,
            Err((Halt::ScanError(message, a, b), _)) => return Err(self.scan_error(message, a, b)),
            Err((Halt::Propertize(arg, charpos), kept)) => return Ok(Outcome::Propertize(arg, charpos, memory(self, kept))),
            Err((Halt::Ppss(pos), kept)) => return Ok(Outcome::Ppss(pos, memory(self, kept))),
            Err((Halt::Poll, _)) => unreachable!("polled above"),
        };
        if let Some(cache) = written {
            self.vm.defun_start_epoch += 1;
            let epoch = self.vm.defun_start_epoch;
            self.buffer_state_mut(index).defun_start = Some((epoch, cache));
        }
        self.finish_syntax_scan(index, result)
    }

    /// What a list scan's run settles once it ends or stops: a leaf read
    /// it stored for the rerun takes its id from the VM's counter, even
    /// where the run then fails, so no later stop is given that id; and a
    /// check's mismatch is the error.
    fn settle_listing(&mut self, listing: &mut Listing) -> std::result::Result<(), Fault> {
        if let Some(id) = listing.suspension.fresh.filter(|_| listing.suspension.stored) {
            self.vm.suspension_ids = id;
        }
        match listing.mismatch.take() {
            Some(mismatch) => Err(Fault::Error(mismatch)),
            None => Ok(()),
        }
    }

    fn finish_syntax_scan(&mut self, index: usize, result: Result_) -> std::result::Result<Outcome, Fault> {
        let set_point = |leaf: &mut Self, at: Pos| leaf.vm.put_point(index, ByteOffset(at.byte));
        Ok(Outcome::Done(match result {
            Result_::Comment(at, found) => {
                set_point(self, at)?;
                if found { Value::TRUE } else { Value::NIL }
            }
            Result_::Lists(at) => at.map_or(Value::NIL, |at| Value::integer(at).expect("buffer position")),
            Result_::Parse(state) => {
                self.syntax_set_point(state.location)?;
                self.externalize_parse_state(&state)
            }
            Result_::Prefix(at) => {
                set_point(self, at)?;
                Value::NIL
            }
        }))
    }

    /// Whether the summaries of the current buffer's text serve a scan
    /// from FROM to TO, PLAIN when its arguments ask for a stop: a long
    /// enough span of a multibyte text whose `syntax-table' properties, if
    /// honoured, are propertized past TO, so that no scan of it would stop
    /// for Lisp. Counts the reason when they do not; when they do, gives
    /// the summaries the property changes since they last served.
    fn served(&mut self, index: usize, table: Value, (from, to): (i64, i64), plain: bool, options: scan::Options)
        -> std::result::Result<Option<Served>, Fault> {
        if !matches!(self.vm.objects[index], data::Object::Buffer(_)) { return Ok(None); }
        let decline = if !SyntaxIndex::pays(to - from) {
            Some(Decline::Short)
        } else if plain {
            Some(Decline::Arguments)
        } else if self.vm.summary_variables().map_err(Fault::Error)?[0] {
            Some(Decline::Inhibited)
        } else if let Some(done) = options.propertize_done.filter(|&done| done <= to)
            && done < self.syntax_bounds(index)?.1.char {
            // update_forward stops for Lisp at `syntax-propertize--done' and
            // past it, short of ZV, and forw_comment updates at TO itself.
            Some(Decline::Properties)
        } else {
            None
        };
        if let Some(decline) = decline {
            buffer_text(self.vm, index).syntax.borrow_mut().stats.declined[decline as usize] += 1;
            return Ok(None);
        }
        let [_, check] = self.vm.summary_variables().map_err(Fault::Error)?;
        Ok(Some(self.served_context((index, table), options, check)))
    }

    /// The context the summaries of the buffer at INDEX serve a scan in,
    /// under TABLE and OPTIONS, the property changes since they last
    /// served taken.
    fn served_context(&mut self, (index, table): (usize, Value), options: scan::Options, check: bool) -> Served {
        // Summaries hold no Values: only taking property changes needs the
        // entry, and so the barrier.
        if buffer_text(self.vm, index).has_syntax_changes() {
            let data::Object::Buffer(buffer) = self.vm.objects.entry_mut(index) else { unreachable!("a multibyte buffer") };
            buffer.sync_syntax_properties();
        }
        let properties = options.propertize_done.is_some();
        // A `syntax-table' property may name any of the VM's tables, whose
        // writes only its count of them sees.
        let writes = self.vm.char_table_versions(table) ^ if properties { self.vm.char_table_writes().rotate_left(32) } else { 0 };
        let context = Context {
            table: self.vm.char_table_serial(table),
            writes,
            escaped_ends: options.comment_end_can_be_escaped,
            properties,
        };
        Served { context, check }
    }

    /// How a scan, OP's with ARGS, uses the summaries of the buffer at
    /// INDEX: a forward list scan once it hands over, its first run
    /// POLL_STEPS steps on, a rerun after a stop for Lisp the steps its
    /// memory kept, SAVED, on (-1: at once, `lists_served`). A first run
    /// whose count no text before ZV can use up, over a span that pays,
    /// reads to ZV or to an error: it is served at once.
    fn listing(&mut self, op: Op, args: &[Value], (index, table): (usize, Value), options: scan::Options, saved: Option<i64>)
        -> std::result::Result<Listing, Fault> {
        let count = match op {
            Op::ScanLists | Op::ScanSexps => args[1].integer_value().filter(|&count| count > 0),
            _ => None,
        };
        let Some(count) = count.filter(|_| matches!(self.vm.objects[index], data::Object::Buffer(_))) else {
            return Ok(Listing::default());
        };
        let left = match saved {
            None if SyntaxIndex::pays(count) && self.unbound_count(args, index)? => None,
            None => Some(super::quit_poll::POLL_STEPS),
            Some(left) => u32::try_from(left).ok(),
        };
        Ok(match left {
            Some(left) => Listing { handover: true, left, ..Listing::default() },
            None => Listing { served: self.lists_served(op, args, index, table, options)?, ..Listing::default() },
        })
    }

    /// Whether a forward list scan with ARGS in the buffer at INDEX has a
    /// count larger than the characters from its start to ZV, which pay.
    fn unbound_count(&mut self, args: &[Value], index: usize) -> std::result::Result<bool, Fault> {
        let (Some(from), Some(count)) = (args[0].integer_value(), args[1].integer_value()) else { return Ok(false) };
        let (begv, zv, _) = self.syntax_bounds(index)?;
        let span = zv.char - from.clamp(begv.char, zv.char);
        Ok(count > span && SyntaxIndex::pays(span))
    }

    /// A run's part in carrying a leaf read across a stop for Lisp: the id
    /// SAVED in its memory, if any (-1 for none), and the next id of the
    /// VM's counter while it stays a fixnum.
    fn suspension(&self, saved: Option<i64>) -> Suspension {
        Suspension {
            resumed: saved.and_then(|id| u64::try_from(id).ok()),
            fresh: self.vm.suspension_ids.checked_add(1).filter(|&id| i64::try_from(id).is_ok_and(|id| Value::integer(id).is_ok())),
            stored: false,
        }
    }

    /// After a run's poll: a first run that handed over is served from
    /// now on, where the summaries serve it.
    fn take_over(&mut self, listing: &mut Listing, op: Op, args: &[Value], (index, table): (usize, Value), options: scan::Options)
        -> std::result::Result<(), Fault> {
        if std::mem::take(&mut listing.fired) {
            listing.handover = false;
            listing.served = self.lists_served(op, args, index, table, options)?;
        }
        Ok(())
    }

    /// Whether the summaries of the buffer at INDEX serve a forward list
    /// scan, OP's with ARGS: one in a multibyte buffer, not inhibited.
    /// Every run of the scan asks, a rerun after a stop for Lisp included,
    /// so that each takes the property changes Lisp made.
    fn lists_served(&mut self, op: Op, args: &[Value], index: usize, table: Value, options: scan::Options)
        -> std::result::Result<Option<Served>, Fault> {
        let forward = matches!(op, Op::ScanLists | Op::ScanSexps) && args[1].integer_value().is_some_and(|count| count > 0);
        if !forward || !matches!(self.vm.objects[index], data::Object::Buffer(_)) { return Ok(None); }
        let [inhibited, check] = self.vm.summary_variables().map_err(Fault::Error)?;
        if inhibited {
            buffer_text(self.vm, index).syntax.borrow_mut().stats.list_declined[Decline::Inhibited as usize] += 1;
            return Ok(None);
        }
        Ok(Some(self.served_context((index, table), options, check)))
    }

    /// The variables a scan obeys, from SAVED (a rerun's flags) or read
    /// now, as flags and as the engine's options.
    fn syntax_options(&mut self, saved: Option<i64>) -> std::result::Result<(i64, scan::Options), Fault> {
        // `crate::regexp::SCAN_VARIABLES': six flags, then `syntax-propertize--done'.
        let [flag_values @ .., done] = self.vm.scan_variables().map_err(Fault::Error)?;
        let set = |value: Value| value != Value::NIL && value != Value::UNBOUND;
        let flags = saved.unwrap_or_else(|| {
            flag_values.iter().enumerate().fold(0, |flags, (bit, &value)| if set(value) { flags | 1 << bit } else { flags })
        });
        let flag = |bit: usize| flags & (1 << bit) != 0;
        let options = scan::Options {
            ignore_comments: flag(1),
            comment_end_can_be_escaped: flag(2),
            multibyte_syntax_as_symbol: flag(3),
            open_paren_in_column_0_is_defun_start: flag(4),
            comment_use_syntax_ppss: flag(5),
            propertize_done: flag(0).then(|| done.integer_value().unwrap_or(-1)),
        };
        Ok((flags, options))
    }

    /// The summaries' parse of SPAN (character positions) of the buffer at
    /// INDEX under TABLE, from STATE into STATE: false, STATE as it was,
    /// where they do not serve it. Under `romacs-syntax-summaries-check' the
    /// scanner parses too, and a difference signals.
    fn summarized(&mut self, index: usize, table: Value, served: &Served, options: scan::Options,
                  (from, to): (i64, i64), state: &mut ParseState) -> std::result::Result<bool, Fault> {
        let (begv, zv, _) = self.syntax_bounds(index)?;
        let view = View::new(self.vm, index, table, options.propertize_done.is_some(), false);
        let Body::Multibyte(text, _) = &view.body else { return Ok(false) };
        let ppss = BTreeMap::new();
        let mut scanner = Scanner { text: &view, begv, zv, options, ppss: &ppss, defun_start: None, modiff: 0 };
        let stopped = |_| Fault::Error("syntax summaries: a served parse stopped for Lisp".into());
        let start = state.clone();
        let summarized = text.syntax.borrow_mut()
            .parse(&mut scanner, text.len_chars(), served.context.clone(), from, to, state).map_err(stopped)?;
        if summarized && served.check {
            let mut plain = start;
            scanner.scan_sexps_forward(&mut plain, scan::Text::pos(&view, from), to, i64::MIN, false, 0).map_err(stopped)?;
            if plain != *state {
                return Err(Fault::Error(format!("romacs-syntax-summaries-check: {from}..{to}: summaries {state:?}, scanner {plain:?}")));
            }
        }
        Ok(summarized)
    }

    fn initial_summary(&mut self, parse: Option<&ParseArgs>,
                       (index, table): (usize, Value), options: scan::Options) -> std::result::Result<Option<Value>, Fault> {
        if let Some((from, to, target, stopbefore, commentstop, state)) = parse {
            let plain = *target != i64::MIN || *stopbefore || *commentstop != 0;
            if let Some(served) = self.served(index, table, (*from, *to), plain, options)? {
                let mut state = state.clone();
                if self.summarized(index, table, &served, options, (*from, *to), &mut state)? {
                    self.syntax_set_point(state.location)?;
                    return Ok(Some(self.externalize_parse_state(&state)));
                }
            }
        }
        Ok(None)
    }

    fn syntax_declines(&mut self, reasons: &[Decline], counts: &[u64]) -> Value {
        let mut declined = Value::NIL;
        for &decline in reasons.iter().rev() {
            let name = self.intern(decline.name());
            let pair = self.cons(name, syntax_count(counts[decline as usize]));
            declined = self.cons(pair, declined);
        }
        declined
    }

    /// An alist of NAMES and their counts.
    fn syntax_alist(&mut self, counts: &[(&str, u64)]) -> Value {
        let mut alist = Value::NIL;
        for &(name, count) in counts.iter().rev() {
            let name = self.intern(name);
            let pair = self.cons(name, syntax_count(count));
            alist = self.cons(pair, alist);
        }
        alist
    }

    /// `romacs-syntax-summaries-stats' of the current buffer.
    pub(crate) fn syntax_summaries_stats(&mut self) -> super::super::Out {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let data::Object::Buffer(_) = &self.vm.objects[index] else { return Ok(Value::NIL) };
        let (stats, leaves, bytes, unsafe_cuts) = {
            let summaries = buffer_text(self.vm, index).syntax.borrow();
            (summaries.stats, summaries.leaves(), summaries.storage_bytes(), summaries.unsafe_cuts())
        };
        let int = syntax_count;
        let declined = self.syntax_declines(&Decline::PARSE, &stats.declined);
        let list_declined = self.syntax_declines(&Decline::LISTS, &stats.list_declined);
        let folds = self.syntax_alist(&[("excursion", stats.folds[0]), ("exact", stats.folds[1])]);
        let [parse, exact, excursion] = stats.evictions;
        let evictions = self.syntax_alist(&[("parse", parse), ("exact", exact), ("excursion", excursion)]);
        let unsafe_cuts = unsafe_cuts.iter().rev().fold(Value::NIL, |tail, cuts| {
            let cuts = cuts.map_or(Value::NIL, syntax_count);
            self.cons(cuts, tail)
        });
        let items = [
            ("served", int(stats.served)), ("declined", declined), ("leaves", int(leaves as u64)),
            ("list-served", int(stats.list_served)), ("list-declined", list_declined),
            ("folds", folds), ("skipped", int(stats.skipped)), ("reused", int(stats.skipped)),
            ("evictions", evictions),
            ("leaf-scans", int(stats.leaf_scans)), ("plain-leaves", int(stats.plain_leaves)),
            ("composed", int(stats.composed)), ("joins", int(stats.joins)), ("context-switches", int(stats.switches)),
            ("context-evictions", int(stats.context_evictions)), ("context-invalidations", int(stats.context_invalidations)),
            ("unsafe-cuts", unsafe_cuts),
            ("log-overflows", int(stats.log_overflows)),
            ("bytes", int(bytes as u64)), ("char-table-writes", int(self.vm.char_table_writes())),
        ];
        let mut plist = Value::NIL;
        for (key, value) in items.into_iter().rev() {
            let key = self.intern(&format!(":{key}"));
            plist = self.cons(value, plist);
            plist = self.cons(key, plist);
        }
        Ok(plist)
    }

    /// The current buffer's syntax table, its flat view made current
    /// (`crate::char_table::flat`) for the readers this call makes of it.
    fn syntax_table_to_read(&mut self) -> std::result::Result<Value, Fault> {
        let table = self.vm.current_syntax_table()?;
        self.vm.flatten_table(table);
        Ok(table)
    }
    /// Fchar_syntax.
    pub fn char_syntax(&mut self, character: Value) -> super::super::Out {
        let table = self.syntax_table_to_read()?;
        self.char_syntax_with(table, character)
    }
    /// Fchar_syntax under `with-syntax-table' TABLE.
    pub fn char_syntax_with(&mut self, table: Value, character: Value) -> super::super::Out {
        let mut c = self.syntax_character(character)?;
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        if matches!(self.vm.objects[index], data::Object::ByteBuffer(_)) && (128..256).contains(&c) {
            c += crate::lstring::BYTE8_OFFSET;
        }
        let code = entry_code(self.vm, &self.vm.char_table_reader(table), c) & 0xff;
        let spec = scan::SYNTAX_CODE_SPEC.get(code as usize).copied().unwrap_or(b' ');
        Ok(Value::integer(i64::from(spec)).expect("character"))
    }
    /// Fmatching_paren.
    pub fn matching_paren(&mut self, character: Value) -> super::super::Out {
        let c = self.syntax_character(character)?;
        let table = self.syntax_table_to_read()?;
        let entry = self.vm.char_table_reader(table).get(c).map_err(Fault::Error)?;
        Ok(match cons_code(self.vm, entry) & 0xff {
            scan::SOPEN | scan::SCLOSE => self.pair(entry).map_or(Value::NIL, |(_, matching)| matching),
            _ => Value::NIL,
        })
    }
    fn syntax_character(&self, v: Value) -> std::result::Result<u32, Fault> {
        v.integer_value().filter(|c| (0..=i64::from(crate::lstring::MAX_CHAR)).contains(c))
            .map(|c| c as u32).ok_or_else(|| Fault::Wrong("characterp", v))
    }
}

impl Vm {
    /// Drop every buffer's leaf read kept for a list scan's rerun
    /// (`syntax_index::forward`): one belongs to a live stop for Lisp, and
    /// an image holds none. How many there were.
    pub(crate) fn forget_kept_reads(&self) -> usize {
        self.objects.iter().filter(|object| match object {
            data::Object::Buffer(buffer) => {
                let text: &crate::text::Text = buffer;
                text.syntax.borrow_mut().forget_kept_read()
            }
            _ => false,
        }).count()
    }
}

#[cfg(test)]
mod record_tests;

#[cfg(test)]
mod tests {
    use crate::{Value, Vm};

    #[test]
    fn list_summary_stats_report_service_by_run() {
        if !super::record_tests::own_process("tests::list_summary_stats_report_service_by_run") {
            return;
        }
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let result = vm.eval_source_raw(r#"(with-temp-buffer
          (insert (make-string 20000 ?a))
          (goto-char 7)
          (setq indexed (list (scan-sexps 1 (point-max)) (point)))
          (scan-sexps 1 (point-max))
          (scan-sexps (- (point-max) 5) (point-max))
          (let ((saved (syntax-table)))
            (set-syntax-table (copy-syntax-table saved))
            (scan-sexps 1 (point-max))
            (set-syntax-table saved))
          (setq romacs-inhibit-syntax-summaries t)
          (setq plain (list (scan-sexps 1 (point-max)) (point)))
          (setq romacs-inhibit-syntax-summaries nil)
          (let ((parse-sexp-lookup-properties t)
                (syntax-propertize--done 1))
            (fset 'internal--syntax-propertize
                  (lambda (_) (setq syntax-propertize--done most-positive-fixnum)))
            (scan-sexps 1 (point-max)))
          (goto-char 1)
          (delete-char 1)
          (insert ")")
          (goto-char 7)
          (list indexed plain
                (condition-case err (scan-sexps 1 (point-max)) (scan-error err))
                (point)
                (let* ((stats (romacs-syntax-summaries-stats))
                       (declined (plist-get stats :list-declined)))
                  (list (plist-get stats :served) (plist-get stats :list-served)
                        (cdr (assq 'short declined)) (cdr (assq 'inhibited declined))
                        (cdr (assq 'properties declined)) (cdr (assq 'quit declined))
                        (> (cdr (assq 'exact (plist-get stats :folds))) 0)
                        (plist-get stats :context-switches)))))"#).unwrap();
        // Every scan with a count no text can use up goes to the index from
        // the start, as on beta. The first in each context folds nothing
        // (short): it records the leaves it reads. That is the scan, the one
        // in another table, the one whose first run stopped for Lisp before
        // it read anything, and the one an error ends at once (back in the
        // first table, a third switch). The scan repeated after the first is
        // served, folding exact entries. The one from five characters
        // before the end, too short to pay, ends within its first 1,024
        // steps and consults nothing.
        assert_eq!(vm.display(result).unwrap(),
                   "((nil 7) (nil 7) (scan-error \"Containing expression ends prematurely\" 1 2) 7 (0 1 4 1 0 0 t 3))");
    }

    /// A short scan whose first run stops for `internal--syntax-propertize'
    /// before it reads a character stays short: its rerun goes on with the
    /// steps the first run had left before it would consult the summaries,
    /// so it ends having made no leaf and read none for a summary, as the
    /// same scan does with no properties honoured (Sol's B4 case).
    #[test]
    fn an_early_propertize_stop_keeps_a_short_scan_short() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let shape = |lookup: &str| format!(r#"(with-temp-buffer
          (insert "x " (make-string 100000 ?x))
          (set (make-local-variable 'parse-sexp-lookup-properties) {lookup})
          (set (make-local-variable 'syntax-propertize--done) 1)
          (let ((calls nil))
            (fset 'internal--syntax-propertize
                  (lambda (pos) (push pos calls) (setq syntax-propertize--done (point-max))))
            (list (scan-sexps 1 1) (nreverse calls)
                  (plist-get (romacs-syntax-summaries-stats) :leaves)
                  (plist-get (romacs-syntax-summaries-stats) :leaf-scans))))"#);
        let mut shown = |lookup: &str| {
            let result = vm.eval_source_raw(&shape(lookup)).unwrap();
            vm.display(result).unwrap()
        };
        assert_eq!(shown("nil"), "(2 nil 0 0)");
        assert_eq!(shown("t"), "(2 (2) 0 0)");
    }

    /// A served parse of part of a long text cuts and checks the whole
    /// text at once, as its cost, so that later parses over the rest find
    /// the partition made.
    #[test]
    fn a_served_parse_cuts_the_whole_text() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let result = vm.eval_source_raw(r#"(with-temp-buffer
          (dotimes (i 2500) (insert (format "(defun f%d (a) \"s(\" (list a 'b))\n" i)))
          (parse-partial-sexp 1 20000)
          (list (plist-get (romacs-syntax-summaries-stats) :served)
                (>= (* 1024 (+ 2 (plist-get (romacs-syntax-summaries-stats) :leaves))) (buffer-size))))"#).unwrap();
        assert_eq!(vm.display(result).unwrap(), "(1 t)");
    }

    /// A quit pending when the list scan primitive starts stops it before
    /// its setup, as GNU's maybe_quit does: a cold scan whose setup would
    /// stop for `internal--syntax-propertize' quits instead, calls no Lisp
    /// and cuts no leaf.
    #[test]
    fn a_pending_quit_stops_a_list_scan_before_its_setup() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.eval_source_raw(r#"(progn (set-buffer (get-buffer-create "entry quit"))
          (insert "x " (make-string 100000 ?x))
          (set (make-local-variable 'parse-sexp-lookup-properties) t)
          (set (make-local-variable 'syntax-propertize--done) 1))"#).unwrap();
        let signal = std::sync::Arc::new(crate::QuitSignal::new());
        vm.share_quit_signal(signal.clone());
        vm.enter_busy();
        assert!(signal.interrupt());
        let args = [Value::integer(1).unwrap(), Value::integer(1).unwrap(), Value::NIL, Value::NIL, Value::NIL, Value::NIL];
        let outcome = {
            let mut leaf = super::Leaf { vm: &mut vm };
            leaf.quittable(|leaf| leaf.syntax_scan(super::Op::ScanSexps, &args, Value::NIL, Value::NIL))
        };
        assert!(matches!(outcome, Err(_)), "the scan quits");
        let index = vm.buffer_index().unwrap();
        let leaves = super::buffer_text(&vm, index).syntax.borrow().leaves();
        assert_eq!(leaves, 0, "no leaf is cut");
    }

    /// A `debug-on-event' signal pending when a short list scan starts
    /// stops it before its setup, as a pending C-g does: the entry's cheap
    /// guard sees the signal mailbox too. It raises a real signal, so it
    /// runs again in a child of its own.
    #[test]
    fn a_pending_debug_event_stops_a_list_scan_before_its_setup() {
        const CHILD: &str = "ROMACS_SYNTAX_DEBUG_EVENT_CHILD";
        let own = "prim::leaf::syntax_scan::tests::a_pending_debug_event_stops_a_list_scan_before_its_setup";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", own, "--nocapture"]).env(CHILD, "1").output().unwrap();
            let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            assert!(out.status.success() && text.contains("1 passed"), "{text}");
            return;
        }
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.eval_source_raw(r#"(progn (set-buffer (get-buffer-create "entry event"))
          (insert "x " (make-string 100000 ?x))
          (set (make-local-variable 'parse-sexp-lookup-properties) t)
          (set (make-local-variable 'syntax-propertize--done) 1)
          (setq debug-on-event 'sigusr1))"#).unwrap();
        crate::host::catch_user_signals().unwrap();
        rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::USR1).unwrap();
        let sigusr1 = 1 << crate::host::USER_SIGNAL_NAMES.iter().position(|&name| name == "sigusr1").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !crate::host::user_signal_waiting(sigusr1) {
            assert!(std::time::Instant::now() < deadline, "the signal reached the mailbox");
            std::thread::yield_now();
        }
        vm.enter_busy();
        let args = [Value::integer(1).unwrap(), Value::integer(1).unwrap(), Value::NIL, Value::NIL, Value::NIL, Value::NIL];
        let outcome = {
            let mut leaf = super::Leaf { vm: &mut vm };
            leaf.quittable(|leaf| leaf.syntax_scan(super::Op::ScanSexps, &args, Value::NIL, Value::NIL))
        };
        assert!(matches!(outcome, Err(_)), "the scan stops for the event before its setup's stop for Lisp");
    }

    /// A SIGUSR1 a safepoint saw while `debug-on-event' was nil stays
    /// queued, its arrival flag cleared; once `debug-on-event' names it, a
    /// short list scan's entry stops for it before its setup, as the full
    /// probe would (Sol's r5 case). It raises a real signal, so it runs in
    /// a child of its own.
    #[test]
    fn a_debug_event_queued_across_a_safepoint_stops_a_list_scan_at_entry() {
        const CHILD: &str = "ROMACS_SYNTAX_QUEUED_EVENT_CHILD";
        let own = "prim::leaf::syntax_scan::tests::a_debug_event_queued_across_a_safepoint_stops_a_list_scan_at_entry";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", own, "--nocapture"]).env(CHILD, "1").output().unwrap();
            let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            assert!(out.status.success() && text.contains("1 passed"), "{text}");
            return;
        }
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.eval_source_raw(r#"(progn (set-buffer (get-buffer-create "queued event"))
          (insert "x " (make-string 100000 ?x))
          (set (make-local-variable 'parse-sexp-lookup-properties) t)
          (set (make-local-variable 'syntax-propertize--done) 1)
          (setq debug-on-event nil))"#).unwrap();
        crate::host::catch_user_signals().unwrap();
        rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::USR1).unwrap();
        let sigusr1 = 1 << crate::host::USER_SIGNAL_NAMES.iter().position(|&name| name == "sigusr1").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !crate::host::user_signal_waiting(sigusr1) {
            assert!(std::time::Instant::now() < deadline, "the signal reached the mailbox");
            std::thread::yield_now();
        }
        assert!(!vm.take_debug_event(), "no event is taken while debug-on-event is nil");
        assert!(crate::host::user_signal_waiting(sigusr1), "the signal stays queued");
        vm.eval_source_raw("(setq debug-on-event 'sigusr1)").unwrap();
        vm.enter_busy();
        let args = [Value::integer(1).unwrap(), Value::integer(1).unwrap(), Value::NIL, Value::NIL, Value::NIL, Value::NIL];
        let outcome = {
            let mut leaf = super::Leaf { vm: &mut vm };
            leaf.quittable(|leaf| leaf.syntax_scan(super::Op::ScanSexps, &args, Value::NIL, Value::NIL))
        };
        assert!(matches!(outcome, Err(_)), "the scan stops for the queued event before its setup's stop for Lisp");
    }

    /// A quit pending when a scan whose count no text can use up starts is
    /// the indexed path's to answer, which `listing` sent it to: its entry
    /// probe stops it and counts the quit decline.
    #[test]
    fn a_pending_quit_at_an_unbound_scan_counts_its_decline() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.eval_source_raw(r#"(progn (set-buffer (get-buffer-create "unbound quit")) (insert (make-string 20000 ?a)))"#).unwrap();
        let signal = std::sync::Arc::new(crate::QuitSignal::new());
        vm.share_quit_signal(signal.clone());
        vm.enter_busy();
        assert!(signal.interrupt());
        let args = [Value::integer(1).unwrap(), Value::integer(30000).unwrap(), Value::NIL, Value::NIL, Value::NIL, Value::NIL];
        let outcome = {
            let mut leaf = super::Leaf { vm: &mut vm };
            leaf.quittable(|leaf| leaf.syntax_scan(super::Op::ScanSexps, &args, Value::NIL, Value::NIL))
        };
        assert!(matches!(outcome, Err(_)), "the scan quits");
        let index = vm.buffer_index().unwrap();
        let quits = super::buffer_text(&vm, index).syntax.borrow().stats.list_declined[super::Decline::Quit as usize];
        assert_eq!(quits, 1, "the indexed entry counted the quit");
    }

    /// A quit pending when an indexed list scan starts stops it there,
    /// through the buffer's own view: the probe is asked at once, not at
    /// the end of a countdown, so a warm scan that would fold its whole
    /// text folds and reads nothing (GNU's maybe_quit before scan_lists'
    /// setup).
    #[test]
    fn a_pending_quit_stops_an_indexed_scan_on_entry() {
        if !super::record_tests::own_process("tests::a_pending_quit_stops_an_indexed_scan_on_entry") {
            return;
        }
        use crate::syntax_scan::{self as scan, Halt, Scanner};
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.eval_source_raw("(progn (set-buffer (get-buffer-create \"quit\")) (insert \"(\" (make-string 20000 ?x) \")\")
                              (scan-lists 1 1 0) (scan-lists 1 1 0))").unwrap();
        let signal = std::sync::Arc::new(crate::QuitSignal::new());
        vm.share_quit_signal(signal.clone());
        vm.enter_busy();
        assert!(signal.interrupt());
        vm.mutator.native_quit = true;
        let index = vm.buffer_index().unwrap();
        let table = vm.buffer_syntax_table(index);
        vm.flatten_table(table);
        let view = super::View::new(&vm, index, table, false, true);
        let super::Body::Multibyte(text, _) = &view.body else { panic!("a multibyte buffer") };
        let context = crate::syntax_index::Context { table: vm.char_table_serial(table), writes: vm.char_table_versions(table),
                                                     escaped_ends: false, properties: false };
        let (begv, zv) = (scan::Text::pos(&view, 1), scan::Text::pos(&view, i64::MAX));
        let mut scanner = Scanner { text: &view, begv, zv, options: scan::Options::default(), ppss: &super::UNANSWERED, defun_start: None, modiff: 0 };
        let before = text.syntax.borrow().stats;
        assert!(before.skipped > 18_000, "the second scan folded: {before:?}");
        let run = text.syntax.borrow_mut().scan_lists(&mut scanner, text.len_chars(), context, None, (1, 1, 0), false);
        assert!(matches!(run, Err(scan::Stopped { halt: Halt::Poll, .. })), "the scan stops on entry");
        let after = text.syntax.borrow().stats;
        assert_eq!((after.folds, after.skipped, after.leaf_scans), (before.folds, before.skipped, before.leaf_scans));
    }

    #[test]
    fn a_property_edit_changes_a_warm_unbounded_sexp_scan() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let result = vm.eval_source_raw(r#"(with-temp-buffer
          (set (make-local-variable 'parse-sexp-lookup-properties) t)
          (set (make-local-variable 'syntax-propertize--done) most-positive-fixnum)
          (insert (make-string 20000 ?a))
          (scan-sexps (point-min) (point-max))
          (put-text-property 12000 12001 'syntax-table '(5))
          (condition-case err
              (scan-sexps (point-min) (point-max))
            (scan-error err)))"#).unwrap();
        assert_eq!(vm.display(result).unwrap(),
                   "(scan-error \"Containing expression ends prematurely\" 12000 12001)");
    }

    /// A parse that stops for `internal--syntax-propertize` at every chunk
    /// reads each character once, as GNU's one scan does, however many
    /// stops it makes: a stop resumes the scan rather than restarting it.
    #[test]
    fn a_propertized_parse_reads_each_character_once() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let span: usize = 400_000;
        let source = format!(
            "(with-temp-buffer
               (dotimes (_ {lines}) (insert \"(defun f (a) \\\"doc (\\\" (list a ?\\\\( 'b)) ; c\\n\"))
               (set (make-local-variable 'parse-sexp-lookup-properties) t)
               (fset 'internal--syntax-propertize
                     (lambda (pos) (setq syntax-propertize--done (min (point-max) (+ pos 2000)))))
               (setq syntax-propertize--done 1)
               (parse-partial-sexp (point-min) (point-max))
               (- (point-max) (point-min)))",
            lines = span / 45);
        let before = super::READS.with(std::cell::Cell::get);
        let chars = vm.eval_source_raw(&source).unwrap().integer_value().unwrap();
        let reads = super::READS.with(std::cell::Cell::get) - before;
        assert!(chars > 350_000, "{chars}");
        assert!(reads <= 2 * usize::try_from(chars).unwrap(), "{reads} syntax reads for {chars} characters");
    }

    /// The syntax reads of SOURCE, which evaluates to the characters it scans.
    fn reads_per_character(source: &str) -> (usize, usize) {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let before = super::READS.with(std::cell::Cell::get);
        let chars = vm.eval_source_raw(source).unwrap().integer_value().unwrap();
        (super::READS.with(std::cell::Cell::get) - before, usize::try_from(chars).unwrap())
    }

    /// `scan-sexps` over a list that stops for `internal--syntax-propertize`
    /// at every chunk reads each character a constant number of times,
    /// however many stops it makes: what `electric-pair-mode` asks on every
    /// opener typed, after the edit left the rest of the buffer to propertize.
    #[test]
    fn a_propertized_list_scan_reads_each_character_a_few_times() {
        let source = format!(
            "(with-temp-buffer
               (insert \"(\")
               (dotimes (_ {lines}) (insert \"(defun f (a) \\\"doc (\\\" (list a ?\\\\( 'b)) ; c\\n\"))
               (insert \")\")
               (set (make-local-variable 'parse-sexp-lookup-properties) t)
               (fset 'internal--syntax-propertize
                     (lambda (pos) (setq syntax-propertize--done (min (point-max) (+ pos 2000)))))
               (setq syntax-propertize--done 1)
               (if (eq (scan-sexps (point-min) 1) (point-max)) (- (point-max) (point-min))))",
            lines = 400_000 / 45);
        let (reads, chars) = reads_per_character(&source);
        assert!(chars > 350_000, "{chars}");
        assert!(reads <= 3 * chars, "{reads} syntax reads for {chars} characters");
    }

    /// So too `forward-comment` over many comments.
    #[test]
    fn a_propertized_comment_scan_reads_each_character_a_few_times() {
        let source = format!(
            "(with-temp-buffer
               (let ((st (make-char-table 'syntax-table)))
                 (set-char-table-parent st (standard-syntax-table))
                 (modify-syntax-entry ?\\; \"<\" st) (modify-syntax-entry ?\\n \">\" st) (set-syntax-table st))
               (dotimes (_ {lines}) (insert \"  ;; a comment (with \\\"text\\\" in it)\\n\\n\"))
               (set (make-local-variable 'parse-sexp-lookup-properties) t)
               (fset 'internal--syntax-propertize
                     (lambda (pos) (setq syntax-propertize--done (min (point-max) (+ pos 2000)))))
               (setq syntax-propertize--done 1)
               (goto-char (point-min))
               (forward-comment (buffer-size))
               (if (eobp) (- (point-max) (point-min))))",
            lines = 400_000 / 40);
        let (reads, chars) = reads_per_character(&source);
        assert!(chars > 350_000, "{chars}");
        assert!(reads <= 3 * chars, "{reads} syntax reads for {chars} characters");
    }

    /// And a backward `scan-lists` that stops for `syntax-ppss` at every
    /// comment `back_comment` cannot decode from behind (one line in 200
    /// here): what `electric-pair-mode` asks on every closer typed.
    #[test]
    fn a_backward_list_scan_through_syntax_ppss_reads_each_character_a_few_times() {
        let source = format!(
            "(with-temp-buffer
               (let ((st (make-char-table 'syntax-table)))
                 (set-char-table-parent st (standard-syntax-table))
                 (modify-syntax-entry ?\\; \"<\" st) (modify-syntax-entry ?\\n \">\" st) (set-syntax-table st))
               (insert \"(\\n\")
               (dotimes (i {lines})
                 (insert (if (eq (% i 200) 0) \"(f a \\\"s\\\") ; odd \\\"\\n\" \"(f a \\\"s\\\") ; plain\\n\")))
               (insert \")\")
               (setq parse-sexp-ignore-comments t comment-use-syntax-ppss t stops 0)
               (fset 'syntax-ppss (lambda (pos) (setq stops (1+ stops)) (list 0 nil nil nil t nil 0 nil (- pos 7) nil)))
               (if (and (eq (scan-lists (point-max) -1 0) (point-min)) (> stops 100)) (- (point-max) (point-min))))",
            lines = 400_000 / 18);
        let (reads, chars) = reads_per_character(&source);
        assert!(chars > 350_000, "{chars}");
        assert!(reads <= 12 * chars, "{reads} syntax reads for {chars} characters");
    }

    /// The body of a comment is passed, not read a character at a time:
    /// cc-mode scans the same long comment several times on every key.
    /// So too by `forward-comment`, and up to a `syntax-table` property,
    /// which is read.
    #[test]
    fn a_comment_body_is_passed_without_reads() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let setup = "(progn (set-buffer (get-buffer-create \"comment\")) (erase-buffer)
               (let ((st (make-char-table 'syntax-table)))
                 (set-char-table-parent st (standard-syntax-table))
                 (modify-syntax-entry ?/ \". 14\" st) (modify-syntax-entry ?* \". 23\" st) (set-syntax-table st))
               (insert \"a /* \" (make-string 20000 ?x) \" */ b\")
               (setq syntax-propertize--done most-positive-fixnum))";
        vm.eval_source_raw(setup).unwrap();
        let counted = |vm: &mut Vm, source: &str, expected: &str| {
            let before = (super::READS.with(std::cell::Cell::get), super::PASSED.with(std::cell::Cell::get));
            let value = vm.eval_source_raw(source).unwrap();
            assert_eq!(vm.display(value).unwrap(), expected, "{source}");
            (super::READS.with(std::cell::Cell::get) - before.0, super::PASSED.with(std::cell::Cell::get) - before.1)
        };
        for source in [
            "(nth 4 (parse-partial-sexp 1 (point-max)))",
            "(let ((parse-sexp-lookup-properties t)) (nth 4 (parse-partial-sexp 1 (point-max))))",
            "(let ((s (parse-partial-sexp 1 10))) (parse-partial-sexp 10 (point-max) nil nil s 'syntax-table) (- (point) 20009))",
            "(let ((parse-sexp-lookup-properties t)) (goto-char 3) (forward-comment 1) (- (point) 20009))",
            "(progn (goto-char 3) (forward-comment 1) (- (point) 20009))",
        ] {
            // A parse to a position, not to a stop, may be answered from
            // the text's summaries instead of scanned at all.
            // A summary's scan of each leaf reads a character or so at its
            // ends.
            let scanned = source.starts_with("(let ((s") || source.contains("forward-comment");
            let (reads, passed) = counted(&mut vm, source, if scanned { "0" } else { "nil" });
            let bound = if scanned { 40 } else { 40 + 20_000 / crate::syntax_index::LEAF };
            assert!(reads <= bound && (!scanned || passed >= 19_990), "{source}: {reads} syntax reads, {passed} characters passed");
        }
        // A property in the middle is read; the text around it is passed.
        vm.eval_source_raw("(put-text-property 9000 9001 'syntax-table (string-to-syntax \"w\"))").unwrap();
        let (reads, passed) = counted(&mut vm, "(let ((parse-sexp-lookup-properties t)) (nth 4 (parse-partial-sexp 1 (point-max))))", "nil");
        assert!(reads <= 40 + 20_000 / crate::syntax_index::LEAF, "{reads} syntax reads, {passed} characters passed");
        let (reads, passed) = counted(&mut vm, "(let ((parse-sexp-lookup-properties t)) (goto-char 3) (forward-comment 1) (- (point) 20009))", "0");
        assert!(reads <= 40 && passed >= 19_980, "{reads} syntax reads, {passed} characters passed");
    }
}
