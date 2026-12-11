//! A parser's reparse on a thread of its own, ahead of the frame that will
//! ask for the tree, and a parser's first parse when a frame shows its
//! buffer before any tree was asked for (a buffer restored unseen, a mode
//! set by Lisp): that parse starts from nothing.
//!
//! A key's frame shows the edit before its parse (`Vm::defer_parse`). The
//! parse then runs here, from a copy of the parser's edited tree over a
//! frozen copy of the text, and the frames meanwhile keep the faces the
//! text has: typing never waits for a parser. The frame the landing wakes
//! takes the tree as the parser's own parse would have left it, so Lisp
//! sees one reparse, with its changed ranges, as GNU's `treesit_ensure_parsed`
//! gives. Anything that asks for the tree sooner waits for the thread, which
//! is no longer than parsing itself.

use super::{Change, Core, EarlySlot, Reader, native, note_early_landed};
use crate::text::{FrozenText, TextBody};
use crate::{Value, Vm, data};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

/// The most edits a tree catches up with after its parse; more, and the
/// parser parses for itself.
///
/// A parse that lands behind the text starts again from its tree for as
/// long as keys come faster than the parser, as an editor that parses off
/// its main thread does: the text typed meanwhile waits for its faces,
/// never a key for a parse. Parsing on the evaluator instead costs the
/// same parse, and blocks every key behind it (a file whose reparse takes
/// a fifth of a second, typed at forty keys a second).
const CHANGES_LIMIT: usize = 256;

/// One reparse on its thread, and the text's changes since it started.
pub(crate) struct Ahead {
    /// The region the tree saw when the parse started (1-based bytes).
    visible: (i64, i64),
    changes: Vec<Change>,
    result: Receipt,
}

/// `Send`, as a `Vm` moving to another thread needs its parsers' reparses to be.
const _: fn() = || { fn send<T: Send>() {} send::<Ahead>(); };

/// What the thread sends: the tree, with how it differs from the parser's
/// previous published tree published on it, when it had one.
type Landed = native::Tree;

/// Where the thread sends one parser's copy of its result.
type Subscriber = mpsc::Sender<Option<Landed>>;

/// One parser's copy of a worker's result: each parser riding the parse
/// has its own, and leaves without touching the others'.
enum Receipt {
    Waiting {
        receiver: mpsc::Receiver<Option<Landed>>,
    },
    Ready(Option<native::Tree>),
}

impl Receipt {
    fn wait(&mut self, timeout: Duration) -> bool {
        let Self::Waiting { receiver } = self else { return true };
        let result = match receiver.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Disconnected) => None,
            Err(mpsc::RecvTimeoutError::Timeout) => return false,
        };
        *self = Self::Ready(result);
        true
    }
}

/// The same twin boundary as a Lisp query, with exactly the same ranges
/// as well as the same text owner and accessible region.
#[derive(Clone, PartialEq, Eq)]
struct View {
    owner: Value,
    language: native::Language,
    ranges: Vec<(u32, u32)>,
    visible: (i64, i64),
}

impl View {
    fn sees_all(&self) -> bool {
        matches!(self.ranges.as_slice(), [(0, end)] if i64::from(*end) >= self.visible.1 - self.visible.0)
    }
}

/// A parse started this round, which a twin can still ride: the thread
/// sends a copy of its result to each subscriber JOIN brings it, and the
/// starter's once the round has ended (it drops JOIN).
struct Started {
    view: View,
    join: mpsc::Sender<Subscriber>,
}

/// What `Ahead::finish` gives: the tree, the region the text's changes left
/// it, and whether there were any.
type Finished = (native::Tree, (i64, i64), bool);

/// What a parser needs of the thread: its language, its included ranges
/// and its old tree, edited up to the text the thread reads; none for a
/// first parse. A landed worker tree can seed the parse, but notifications
/// still compare against the parser's own old tree.
struct Job {
    language: native::Language,
    ranges: Vec<(u32, u32)>,
    old: Option<native::Loose>,
    behind: Option<native::Loose>,
    visible: (i64, i64),
}

impl Ahead {
    /// The parse of JOB over TEXT in SLOT, calling WAKE when it ends, and
    /// where the round's twins join it.
    fn start(slot: EarlySlot, job: Job, text: FrozenText, revision: Option<native::Revision>,
             wake: crate::process_jobs::Wake) -> Option<(Self, mpsc::Sender<Subscriber>)> {
        let (sender, receiver) = mpsc::channel();
        let (join, joins) = mpsc::channel::<Subscriber>();
        let visible = job.visible;
        // HOST(pure): starts a thread of this process, no outside resource (rule 5)
        std::thread::Builder::new().name("treesit-reparse".into()).spawn(move || {
            let text = text;
            let old = job.old.map(native::Loose::tree);
            let behind = job.behind.map(native::Loose::tree);
            let mut parser = native::Parser::new();
            let tree = (parser.set_language(&job.language) && parser.set_included_ranges(&job.ranges)).then(|| {
                let offset = |position: i64| usize::try_from(position - 1).unwrap_or(0);
                let reader = Reader::new(Some(&text), (offset(visible.0), offset(visible.1)));
                parser.parse(behind.as_ref().or(old.as_ref()), &reader).map(|mut new| {
                    // A first parse has no old tree to differ from.
                    if let (Some(old), Some(revision)) = (old.as_ref(), revision) {
                        let changed = new.changed_since(old);
                        let included = new.included_ranges();
                        new.publish_comparison(revision, included, changed);
                    }
                    new
                })
            }).flatten();
            // The copies share subtrees: release them here. The slot
            // outlives the text, and is free before the wake, so the frame it
            // wakes finds it for a parse waiting on one.
            drop(old);
            drop(behind);
            drop(text);
            drop(slot);
            // Each twin the round that started the parse adds gets a copy,
            // sharing the tree's subtrees, revision and comparison; a parser
            // gone since leaves the others theirs. The round ends without
            // waiting on this thread, and the starter's tree follows.
            for subscriber in joins {
                let _ = subscriber.send(tree.as_ref().map(native::Tree::duplicate));
            }
            let _ = sender.send(tree);
            note_early_landed();
            wake();
        }).ok()?;
        Some((Self { visible, changes: Vec::new(), result: Receipt::Waiting { receiver } }, join))
    }
    /// A reparse the evaluator ran before the frame that asks for it
    /// (`Vm::treesit_parse_now`): landed, its tree over the text as it
    /// stands in VISIBLE.
    fn landed(visible: (i64, i64), tree: native::Tree) -> Self {
        Self { visible, changes: Vec::new(), result: Receipt::Ready(Some(tree)) }
    }
    /// Whether the result is in and the text unchanged since the parse
    /// began: its tree is the parser's next as it is.
    pub(crate) fn current(&mut self) -> bool {
        self.ready() && self.changes.is_empty()
    }
    /// Whether the thread has sent its result.
    pub(crate) fn ready(&mut self) -> bool {
        // HOST(pure): waits on a thread of this process, no outside peer (rule 5)
        self.wait(Duration::ZERO)
    }
    /// Whether the thread has sent its result, waiting at most SLICE for it.
    pub(crate) fn wait(&mut self, slice: Duration) -> bool {
        // HOST(pure): waits on a thread of this process, no outside peer (rule 5)
        self.result.wait(slice)
    }
    /// A change of the text since the parse started. False past the limit:
    /// the parse is of no more use.
    pub(crate) fn record(&mut self, change: Change) -> bool {
        self.changes.push(change);
        self.changes.len() <= CHANGES_LIMIT
    }
    /// The worker's landed tree, edited by the text's changes since
    /// the parse started, with the region those left it, whether there were
    /// any (such a tree is an old one, nearer the text than the parser's
    /// own).
    pub(crate) fn finish(self, text: &TextBody) -> Option<Finished> {
        let edited = !self.changes.is_empty();
        let Receipt::Ready(Some(tree)) = self.result else { return None };
        let mut core = Core::new(self.visible, None);
        core.tree = Some(tree);
        for change in &self.changes {
            core.record(Change { linecols: None, ..*change }, text);
        }
        core.tree.take().map(|tree| (tree, core.visible, edited))
    }
}

/// The reparses of a text's parsers, as a frame finds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// None runs and none has a tree to hand over.
    None,
    /// One is still parsing: the frame shows the text as it stands.
    Running,
    /// Every one landed: the frame's parsers take the trees.
    Landed,
}

impl Vm {
    /// The parsers of BUFFER's text and their shared states.
    fn treesit_cores(&mut self, buffer: Value) -> crate::Result<Vec<(Value, Rc<std::cell::RefCell<Core>>)>> {
        Ok(self.treesit_text_of(buffer)?.map_or_else(Vec::new, |text| text.treesit.parsers.clone()))
    }
    /// Whether a reparse of BUFFER's text is still on its thread, or a
    /// first parse waits for one. A buffer that shares its text
    /// (`treesit_shared`) defers no first parse: only reparses of trees count.
    pub(crate) fn treesit_ahead_running(&mut self, buffer: Value) -> crate::Result<bool> {
        let shared = self.treesit_shared(buffer)?;
        let Some(text) = self.treesit_text_of(buffer)? else { return Ok(false) };
        Ok(text.treesit.parsers.iter().any(|(_, core)| {
            let mut c = core.borrow_mut();
            if !c.can_parse_ahead(shared) {
                return false;
            }
            (c.tree.is_none() && c.waiting_slot) || c.ahead.as_mut().is_some_and(|ahead| !ahead.ready())
        }))
    }
    /// Whether BUFFER shares its text with an indirect relative: it has a
    /// base buffer, or a live buffer has it as its base. Such a buffer takes
    /// no first parse on a thread, and none defers its frames: its first
    /// parse runs when asked, on the evaluator, as before first parses
    /// moved to threads (romacs#392 brings deferral back for it).
    pub(crate) fn treesit_shared(&mut self, buffer: Value) -> crate::Result<bool> {
        Ok(match self.object(buffer)? {
            data::Object::Buffer(b) => b.base != Value::NIL || !b.indirect.is_empty(),
            _ => false,
        })
    }
    /// Whether an early parse may hold the first frame.
    pub(crate) fn treesit_early_pending(&mut self, buffer: Value) -> crate::Result<bool> {
        if self.treesit_shared(buffer)? {
            return Ok(false);
        }
        Ok(self.treesit_text_of(buffer)?
            .and_then(|text| text.treesit.early.as_mut())
            .is_some_and(super::Early::pending))
    }
    /// Whether a parser of BUFFER's text has a tree.
    pub(crate) fn treesit_has_tree(&mut self, buffer: Value) -> crate::Result<bool> {
        Ok(self.treesit_cores(buffer)?.iter().any(|(_, core)| core.borrow().tree.is_some()))
    }
    /// Whether BUFFER's text has no tree yet and a parser's first one is on
    /// a thread, or waits for one: the frame shows the text without it
    /// meanwhile. A text with a tree keeps the faces it has while a parser
    /// added since parses.
    pub(crate) fn treesit_first_running(&mut self, buffer: Value) -> crate::Result<bool> {
        if self.treesit_shared(buffer)? || self.treesit_has_tree(buffer)? {
            return Ok(false);
        }
        Ok(self.treesit_cores(buffer)?.iter().any(|(_, core)| {
            let mut c = core.borrow_mut();
            c.waiting_slot || c.ahead.as_mut().is_some_and(|ahead| !ahead.ready())
        }))
    }
    /// Bring the reparses of BUFFER's text up to the frame about to be
    /// built: with START, one begins for each parser an edit left to
    /// reparse and that has none; one that landed behind the text begins
    /// again from its tree. Reparsing twins started in the same round can
    /// take the same worker result. A parser of BUFFER that has no tree, in a text
    /// whose visit started no early parse, begins its first parse unless a
    /// twin has a tree it copies when asked (`ts_twin_tree`): the frame shows
    /// the text, not the parse, and nothing parses before a frame shows its
    /// buffer. An edit starts no first parse.
    pub(crate) fn treesit_run_ahead(&mut self, buffer: Value, start: bool) -> crate::Result<State> {
        let Some(wake) = self.process_jobs.wake() else { return Ok(State::None) };
        let no_early = self.treesit_text_of(buffer)?.is_some_and(|text| text.treesit.early.is_none());
        let cores = self.treesit_cores(buffer)?;
        let shared = self.treesit_shared(buffer)?;
        let mut state = State::None;
        let mut started = (cores.len() > 1).then(Vec::new);
        for (parser, core) in cores.iter().cloned() {
            // A shared text's treeless parser parses when asked: no thread
            // starts its first parse, it waits for none, and a first parse
            // already on one (started before the text was shared) defers
            // nothing.
            if !core.borrow().can_parse_ahead(shared) {
                core.borrow_mut().waiting_slot = false;
                continue;
            }
            let treeless = core.borrow().tree.is_none() && core.borrow().ahead.is_none();
            // A treeless parser whose twin has a tree copies it, or parses
            // after it, when asked: no thread parses for it, and none waits
            // for a slot. A parser
            // of another buffer sharing the text (an indirect one) waits for
            // a frame of its own.
            let (owned, ready) = if treeless { self.treesit_first_state(buffer, parser, &cores)? } else { (false, false) };
            let first = no_early && treeless && owned && !ready;
            if treeless && (ready || !no_early) {
                core.borrow_mut().waiting_slot = false;
            }
            let landed = core.borrow_mut().ahead.as_mut().map(Ahead::ready);
            match landed {
                Some(false) => {
                    state = State::Running;
                    continue;
                }
                Some(true) if core.borrow().ahead.as_ref().is_some_and(|ahead| !ahead.changes.is_empty()) => (),
                Some(true) => {
                    if state == State::None { state = State::Landed; }
                    continue;
                }
                None if (start && !treeless) || first => (),
                None => continue,
            };
            if self.treesit_start_ahead(buffer, parser, &core, wake.clone(), started.as_mut())? {
                state = State::Running;
            } else if core.borrow().waiting_slot {
                state = State::Running;
            } else if core.borrow().ahead.is_some() && state == State::None {
                state = State::Landed;
            }
        }
        Ok(state)
    }
    /// BUFFER's own live parsers, each with its native parser and whether
    /// it is within its notifiers: not those of another buffer sharing the
    /// text (an indirect one, shown or not, live or killed).
    fn treesit_own_parsers(&mut self, buffer: Value) -> crate::Result<Vec<(Rc<RefCell<native::Parser>>, Rc<RefCell<Core>>, bool)>> {
        let mut own = Vec::new();
        for (parser, core) in self.treesit_cores(buffer)? {
            if let data::Object::Treesit(object) = self.object(parser)?
                && let super::Object::Parser(p) = &**object
                && p.buffer == buffer && !p.deleted {
                own.push((p.native.clone(), core, p.within_reparse));
            }
        }
        Ok(own)
    }
    /// Whether a parser of BUFFER's own is still to reparse, its reparse
    /// landed or not: `treesit--pre-redisplay' would take it, with the
    /// ranges it changed.
    pub(crate) fn treesit_reparse_pending(&mut self, buffer: Value) -> crate::Result<bool> {
        let shared = self.treesit_shared(buffer)?;
        Ok(self.treesit_own_parsers(buffer)?.iter().any(|(_, core, _)| {
            let c = core.borrow();
            c.need_reparse && c.can_parse_ahead(shared)
        }))
    }
    /// Parse BUFFER's text for its small edit here, before the frame that
    /// shows it, if its own parsers' reparses fit in BUDGET of the parser's
    /// progress checks (`native::Parser::parse_within`): each tree waits as
    /// a landed reparse for its parser to take when asked (`ts_reparse`),
    /// so the frame shows the edit with its final faces. A parser whose
    /// reparse landed for the text as it stands (an embedded one nothing
    /// asked) needs none. False past the budget, or for a parser that
    /// reparses only on a thread or when asked (`treesit_parse_base`): the
    /// frame then shows the edit before its parse (`Vm::defer_parse`).
    /// Twins share one parse.
    pub(crate) fn treesit_parse_now(&mut self, buffer: Value, mut budget: u32) -> crate::Result<bool> {
        let mut parsed: Vec<(View, native::Tree)> = Vec::new();
        for (native, core, within) in self.treesit_own_parsers(buffer)? {
            if !core.borrow().need_reparse || core.borrow_mut().ahead.as_mut().is_some_and(Ahead::current) {
                continue;
            }
            let Some(old) = self.treesit_parse_base(buffer, &core, within, budget)? else { return Ok(false) };
            let Some(language) = native.borrow().language() else { return Ok(false) };
            let view = View { owner: buffer, language, ranges: native.borrow().included_ranges(), visible: core.borrow().visible };
            let tree = match parsed.iter().find(|(seen, _)| *seen == view) {
                Some((_, tree)) => tree.duplicate(),
                None => {
                    let Some(text) = self.treesit_text_of(buffer)? else { return Ok(false) };
                    let offset = |position: i64| usize::try_from(position - 1).unwrap_or(0);
                    let reader = Reader::new(Some(text.body()), (offset(view.visible.0), offset(view.visible.1)));
                    let Ok(Some(tree)) = native.borrow_mut().parse_within(Some(&old), &reader, &mut budget) else { return Ok(false) };
                    parsed.push((view.clone(), tree.duplicate()));
                    tree
                }
            };
            core.borrow_mut().ahead = Some(Ahead::landed(view.visible, tree));
        }
        Ok(true)
    }
    /// The tree CORE's reparse in `treesit_parse_now' starts from: a
    /// landed reparse that fell behind the text, edited up to it, else the
    /// parser's own tree. None for a parser that reparses only on a thread
    /// or when asked: one with no tree, one that tracks lines and columns,
    /// one WITHIN its notifiers, one whose reparse is still on a thread,
    /// and one whose last reparse took more than BUDGET, as an edit of a
    /// large file full of errors does.
    fn treesit_parse_base(&mut self, buffer: Value, core: &Rc<RefCell<Core>>, within: bool, budget: u32) -> crate::Result<Option<native::Tree>> {
        {
            let mut c = core.borrow_mut();
            let costly = c.tree.as_ref().is_none_or(|tree| tree.reparse_checks() > budget);
            if within || costly || c.linecols.is_some() || c.ahead.as_mut().is_some_and(|ahead| !ahead.ready()) {
                return Ok(None);
            }
        }
        let behind = core.borrow_mut().ahead.take();
        let visible = core.borrow().visible;
        let Some(text) = self.treesit_text_of(buffer)? else { return Ok(None) };
        let behind = behind.and_then(|ahead| ahead.finish(text.body()))
            .filter(|(_, region, _)| *region == visible).map(|(tree, _, _)| tree);
        Ok(behind.or_else(|| core.borrow().tree.as_ref().map(native::Tree::duplicate)))
    }
    /// BUFFER's accessible region now, as a parser's view: 1-based bytes.
    fn treesit_view(&mut self, buffer: Value) -> crate::Result<Option<(i64, i64)>> {
        let byte = |offset: usize| i64::try_from(offset).unwrap_or(i64::MAX).saturating_add(1);
        Ok(match self.object(buffer)? {
            data::Object::Buffer(b) => { let r = b.accessible(); Some((byte(r.start.0), byte(r.end.0))) }
            _ => None,
        })
    }
    /// For a treeless PARSER of BUFFER's text: whether PARSER is BUFFER's own,
    /// and whether a twin among CORES has a tree, by `ts_twin_tree`'s match
    /// against the region PARSER's query parses, its buffer's accessible
    /// region now. PARSER's query copies a fresh one, or parses as it always
    /// has after an edit left it behind: neither is worth a thread before
    /// that query.
    fn treesit_first_state(&mut self, buffer: Value, parser: Value,
                           cores: &[(Value, Rc<std::cell::RefCell<Core>>)]) -> crate::Result<(bool, bool)> {
        let (native, own, linecols) = match self.object(parser)? {
            data::Object::Treesit(object) => match &**object {
                super::Object::Parser(p) => (p.native.clone(), p.buffer, p.core.borrow().linecols.is_some()),
                _ => return Ok((false, false)),
            },
            _ => return Ok((false, false)),
        };
        let Some(visible) = self.treesit_view(own)? else { return Ok((false, false)) };
        let owned = own == buffer;
        let length = u32::try_from(visible.1 - visible.0).unwrap_or(u32::MAX);
        let language = { let n = native.borrow(); n.sees_all(length).then(|| n.language()).flatten() };
        let Some(language) = language else { return Ok((owned, false)) };
        for (other, other_core) in cores {
            let twin = *other != parser && {
                let c = other_core.borrow();
                c.tree.is_some() && c.visible == visible && c.linecols.is_some() == linecols
            };
            if !twin {
                continue;
            }
            if let data::Object::Treesit(object) = self.object(*other)? {
                if let super::Object::Parser(o) = &**object {
                    let n = o.native.borrow();
                    if !o.deleted && o.buffer == own && n.language().as_ref() == Some(&language) && n.sees_all(length) {
                        return Ok((owned, true));
                    }
                }
            }
        }
        Ok((owned, false))
    }
    /// Start PARSER's reparse on a thread, from the tree of a reparse that
    /// landed behind the text if CORE holds one, else from its own, else
    /// from nothing. False when it has nothing to reparse, tracks lines and
    /// columns (an edit replayed on the thread's tree has no points), or no
    /// thread is free.
    fn treesit_start_ahead(&mut self, buffer: Value, parser: Value, core: &Rc<RefCell<Core>>,
                           wake: crate::process_jobs::Wake, started: Option<&mut Vec<Started>>) -> crate::Result<bool> {
        let (language, ranges, own) = match self.object(parser)? {
            data::Object::Treesit(object) => match &**object {
                super::Object::Parser(p) if !p.deleted && !p.within_reparse => {
                    let native = p.native.borrow();
                    let Some(language) = native.language() else { return Ok(false) };
                    (language, native.included_ranges(), p.buffer)
                }
                _ => return Ok(false),
            },
            _ => return Ok(false),
        };
        // A parser without a tree follows no edit: its view is its buffer's
        // accessible region now (treesit_sync_visible_region).
        let Some(region) = self.treesit_view(own)? else { return Ok(false) };
        let Some(text) = self.treesit_text_of(buffer)? else { return Ok(false) };
        let behind = core.borrow_mut().ahead.take();
        let mut c = core.borrow_mut();
        if !c.need_reparse || c.linecols.is_some() {
            return Ok(false);
        }
        if c.tree.is_none() {
            c.visible = region;
        }
        let view = View { owner: own, language, ranges, visible: c.visible };
        Ok(Self::treesit_launch_ahead(&mut c, view, text, behind, wake, started))
    }

    /// Share only within this round: their target text is the same without
    /// needing to tie either parser's lifecycle to the other.
    fn treesit_launch_ahead(
        core: &mut Core, view: View, text: &TextBody, behind: Option<Ahead>,
        wake: crate::process_jobs::Wake, started: Option<&mut Vec<Started>>,
    ) -> bool {
        let started = started.filter(|_| core.tree.is_some() && view.sees_all());
        if let Some(first) = started.as_ref().and_then(|jobs| jobs.iter().find(|job| job.view == view)) {
            let (sender, receiver) = mpsc::channel();
            // A thread gone (it panicked) takes no subscriber: parse alone.
            if first.join.send(sender).is_ok() {
                let result = Receipt::Waiting { receiver };
                core.ahead = Some(Ahead { visible: view.visible, changes: Vec::new(), result });
                core.waiting_slot = false;
                return true;
            }
        }

        let behind = behind.and_then(|ahead| ahead.finish(text))
            .filter(|(_, region, _)| *region == view.visible).map(|(tree, _, _)| tree.loose());
        let (old, revision) = core.tree.as_ref()
            .map_or((None, None), |tree| (Some(tree.share()), Some(tree.revision())));
        let Some(slot) = EarlySlot::take() else {
            core.waiting_slot = core.tree.is_none();
            return false;
        };
        let sharing = started.filter(|started| started.len() < super::EARLY_LIMIT)
            .map(|started| (started, view.clone()));
        let job = Job { language: view.language, ranges: view.ranges, old, behind, visible: view.visible };
        let ahead = Ahead::start(slot, job, text.frozen(), revision, wake);
        core.waiting_slot = false;
        let Some((ahead, join)) = ahead else {
            core.ahead = None;
            return false;
        };
        core.ahead = Some(ahead);
        if let Some((started, view)) = sharing {
            started.push(Started { view, join });
        }
        true
    }
}
