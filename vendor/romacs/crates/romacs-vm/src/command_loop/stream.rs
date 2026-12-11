//! GNU's KBOARD as a movable table of input streams (DESIGN §2.1): what an
//! input stream keeps of the command being read, its keys
//! (`this_command_keys`), where the last single command's keys start
//! (`this_single_command_key_start`) and its raw keys (`raw_keybuf`), its
//! command context (set A's cells, Lisp-visible through `Fwd::Stream`), and
//! the reads in progress on it.
//!
//! The census of §2.1 is Rust privacy: `InputStream`'s fields are private to
//! this file and `Streams::store` is their only writer, so a direct write
//! elsewhere does not compile. The reads in progress (`Reads`) are scratch,
//! not stream state: they live only while a read is suspended, so a world
//! image keeps none (`Vm::reads` is at rest, and `world_quiescent` asks it
//! idle).
use super::keyseq::KeyseqFrame;
use crate::Value;

/// A stream's index in the table, stable while the stream lives.
#[derive(Clone, Copy, PartialEq, Eq, Debug, romacs_snapshot::Snapshot)]
pub(crate) struct StreamId(usize);

impl StreamId {
    /// The stream's number, as Lisp and a host name it.
    pub(crate) fn number(self) -> usize {
        self.0
    }
}

/// The first stream, every mutator's until it selects another.
pub(crate) const MAIN: StreamId = StreamId(0);

/// How many context cells a stream has: set A's variables, each forwarded
/// to its cell as `Fwd::Stream(i)` (`forwarded::C_VARIABLES`' stream
/// entries, in table order; `forwarded_tests` checks the count).
pub(crate) const CELL_COUNT: usize = 11;

/// One input stream's durable state.
#[derive(romacs_snapshot::Snapshot)]
pub(crate) struct InputStream {
    /// The context cells, nil in a new stream as `init_kboard` leaves them.
    cells: [Value; CELL_COUNT],
    keys: Vec<Value>,
    single_key_start: usize,
    raw_keys: Vec<Value>,
}

impl Default for InputStream {
    fn default() -> Self {
        Self { cells: [Value::NIL; CELL_COUNT], keys: Vec::new(), single_key_start: 0, raw_keys: Vec::new() }
    }
}

impl InputStream {
    pub(crate) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        self.cells.iter_mut().chain(&mut self.keys).chain(&mut self.raw_keys).for_each(visit);
    }
}

/// The keys of one in-flight command, kept with that command across lends.
#[derive(Default)]
pub(crate) struct CommandKeys {
    keys: Vec<Value>,
    single_key_start: usize,
    raw_keys: Vec<Value>,
}

impl CommandKeys {
    pub(crate) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        self.keys.iter_mut().chain(&mut self.raw_keys).for_each(visit);
    }
}

/// A write to a stream: the one door its fields have.
pub(crate) enum Store<'a> {
    /// Context cell I becomes the value.
    Cell(u16, Value),
    /// `add_command_key`: EVENT after the keys.
    PushKey(Value),
    /// The keys become KEYS, the single command's start at START.
    Keys(&'a [Value], usize),
    /// The keys are cut back to their first N.
    TruncateKeys(usize),
    /// The single command's keys start at N.
    SingleStart(usize),
    /// The raw keys of the read that ended.
    RawKeys(&'a [Value]),
    /// Exchange an in-flight command's keys as its turn parks or resumes.
    ExchangeKeys(&'a mut CommandKeys),
}

/// The streams (GNU's `all_kboards`), reached through `Vm::streams` and
/// `Vm::streams_mut` alone, so moving them is a one-place change.
#[derive(romacs_snapshot::Snapshot)]
pub(crate) struct Streams {
    table: Vec<InputStream>,
}

impl Default for Streams {
    fn default() -> Self {
        Self { table: vec![InputStream::default()] }
    }
}

impl Streams {
    fn stream(&self, id: StreamId) -> &InputStream {
        &self.table[id.0]
    }
    /// STREAM's context cell I.
    #[inline]
    pub(crate) fn cell(&self, id: StreamId, i: u16) -> Value {
        self.stream(id).cells[usize::from(i)]
    }
    /// STREAM's keys (`this_command_keys`).
    pub(crate) fn keys(&self, id: StreamId) -> &[Value] {
        &self.stream(id).keys
    }
    /// Where STREAM's single command's keys start, at most its keys' count.
    pub(crate) fn single_key_start(&self, id: StreamId) -> usize {
        let stream = self.stream(id);
        stream.single_key_start.min(stream.keys.len())
    }
    /// STREAM's raw keys (`raw_keybuf`).
    pub(crate) fn raw_keys(&self, id: StreamId) -> &[Value] {
        &self.stream(id).raw_keys
    }
    /// A new stream, its fields empty: its id.
    pub(crate) fn open(&mut self) -> StreamId {
        self.table.push(InputStream::default());
        StreamId(self.table.len() - 1)
    }
    /// The stream numbered N, if there is one.
    pub(crate) fn id(&self, n: usize) -> Option<StreamId> {
        (n < self.table.len()).then_some(StreamId(n))
    }
    /// The one writer of a stream's fields.
    pub(crate) fn store(&mut self, id: StreamId, store: Store<'_>) {
        let stream = &mut self.table[id.0];
        match store {
            Store::Cell(i, value) => stream.cells[usize::from(i)] = value,
            Store::PushKey(event) => stream.keys.push(event),
            Store::Keys(keys, start) => {
                stream.keys = keys.to_vec();
                stream.single_key_start = start;
            }
            Store::TruncateKeys(n) => stream.keys.truncate(n),
            Store::SingleStart(n) => stream.single_key_start = n,
            Store::RawKeys(keys) => stream.raw_keys = keys.to_vec(),
            Store::ExchangeKeys(state) => {
                std::mem::swap(&mut stream.keys, &mut state.keys);
                std::mem::swap(&mut stream.single_key_start, &mut state.single_key_start);
                std::mem::swap(&mut stream.raw_keys, &mut state.raw_keys);
            },
        }
    }
    /// Every Value the streams hold, for the collector to mark and rewrite.
    pub(crate) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        for stream in &mut self.table {
            stream.visit_values(visit);
        }
    }
}

/// One reading activation (a `read_key_sequence`, or a `read-event`'s
/// filtered read): what it keeps between its leaves, its own so a read
/// nested in its Lisp neither overwrites nor drains it (DESIGN §2.4).
pub(crate) struct Act {
    /// The value of its last Lisp call or keymap walk.
    pub(super) result: Value,
    /// A write to a watched variable its last leaf made, which a request
    /// completes before anything else happens (`super::flush`).
    pub(super) write: Option<(usize, Value)>,
    /// Its keymap walk while stopped at a filter (`KeyWalk::values`).
    pub(super) walk: Vec<Value>,
    /// Its key sequence's state, for a `read_key_sequence`.
    pub(super) keyseq: Option<KeyseqFrame>,
}

impl Act {
    /// An activation with nothing done yet, reading a key sequence with KEYSEQ.
    pub(super) fn new(keyseq: Option<KeyseqFrame>) -> Self {
        Self { result: Value::NIL, write: None, walk: Vec::new(), keyseq }
    }
}

/// The reading activations in progress, innermost last, the count of
/// the reader's Lisp calls, and the command loop's symbol slots. Scratch,
/// never in an image.
#[derive(Default)]
pub(crate) struct Reads {
    acts: Vec<Act>,
    /// The reader's Lisp calls so far: a map taken at one count is current
    /// while the count stays (no Lisp ran since).
    pub(super) callouts: u64,
}

impl Reads {
    /// A new activation: its index.
    pub(super) fn push(&mut self, act: Act) -> usize {
        self.acts.push(act);
        self.acts.len() - 1
    }
    /// The activation at AT ends; activations end innermost first.
    pub(super) fn pop(&mut self, at: usize) {
        assert_eq!(self.acts.len(), at + 1, "reads end innermost first");
        self.acts.truncate(at);
    }
    /// The activation at AT.
    pub(super) fn act(&mut self, at: usize) -> &mut Act {
        &mut self.acts[at]
    }
    /// Whether no read is in progress, as a world image requires.
    pub(crate) fn idle(&self) -> bool {
        self.acts.is_empty()
    }
    /// Every Value the live reads hold, for the collector to mark and rewrite.
    pub(crate) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        for act in &mut self.acts {
            visit(&mut act.result);
            if let Some((_, value)) = &mut act.write { visit(value); }
            act.walk.iter_mut().for_each(&mut *visit);
            if let Some(frame) = &mut act.keyseq { frame.visit_values(visit); }
        }
    }
}
