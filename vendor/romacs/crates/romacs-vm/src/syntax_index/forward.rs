//! Forward list scans folded over the index: the scanner runs one loop,
//! and at each leaf boundary it reaches it folds the largest node there
//! whose summary qualifies (`crate::syntax_summary::lists`):
//! - an excursion, where the scan's depth stays at 1 or more across it;
//! - an exact entry, where the span makes fewer count events than the
//!   scan has left and never goes below its floor. An excursion that fits
//!   the entry's depth is one too, so exact entries compose over both.
//!
//! Otherwise the scanner reads the leaf with its live count, floor and
//! `last_good', and the loop consults the index again at the leaf's end.
//!
//! A leaf's summaries are recorded by the scanner's own read of it, from
//! its start to its end, whole (`record_leaf`): nothing is read to make a
//! summary, and a leaf a scan ends in, or stops in, records nothing. An
//! inner node's are composed only from what its children keep. Only text
//! wholly before the accessible end and, where
//! `syntax-table' properties are honoured, wholly below
//! `syntax-propertize--done' folds: the scanner stops for
//! `internal--syntax-propertize' where GNU's does, and after the call the
//! scan folds again up to the new frontier.
//!
//! The loop asks the quit probe on entry, after every fold, and at every
//! leaf end its read stops at, which stands in for the scanner's own poll
//! there: after the leaf is recorded, and after the stop for Lisp where the
//! frontier is that end. The scanner reading a leaf polls as it always
//! does. Every probe is a commit point: no mutation of the index is under
//! way when one is asked, so what a run recorded before a stop for a poll
//! stays, a derived cache made from the real text, and the scan goes on, if
//! nothing quits, where its last fold or read left it.
use super::*;
use crate::syntax_scan::{Halt, Scan, Stopped};
use crate::syntax_summary::lists::{Flags, Key as ExactKey};

/// A forward list scan's end: its value, or its stop.
type Run = Result<Option<i64>, Stopped<Box<Scan>>>;

/// What one run of the loop did, for the stats: the spans it folded, and
/// whether it reached a leaf the propertize frontier lies inside. With the
/// leaf read the run goes on with across a stop for Lisp (its context slot
/// and its entry scan), the id a read stopped by the frontier inside its
/// leaf may take, and whether one did.
#[derive(Default)]
struct Segment {
    folds: u64,
    frontier: bool,
    carried: Option<(u8, Scan)>,
    fresh: Option<u64>,
    stored: bool,
}

/// A forward list scan's read of a leaf a stop for Lisp cut, kept until the
/// scan's rerun goes on with it (S1C.md, addendum): the stop's id, the
/// context, its slot, the leaf's start and characters, the scan at the
/// leaf's start (its `low' and `assigned' cleared there), the `low' and
/// `assigned' the read had reached, and the offset it had read to.
#[derive(Clone, Debug, romacs_snapshot::Snapshot)]
pub(super) struct Joining {
    id: u64,
    context: Context,
    slot: u8,
    start: usize,
    chars: usize,
    entry: Scan,
    low: i64,
    assigned: Option<i64>,
    pub(super) reached: usize,
}
impl Joining {
    /// Whether a touch of offsets START..END changes what the read read.
    pub(super) fn touched_by(&self, (start, end): (usize, usize)) -> bool {
        start < self.reached && end > self.start
    }
}

/// A run's part in carrying leaf reads across stops for Lisp: the id the
/// stop it resumes from gave its read (none on a first run), the id a new
/// stop's read may take (none once the ids are out of fixnum range), and
/// whether one took it.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Suspension {
    pub resumed: Option<u64>,
    pub fresh: Option<u64>,
    pub stored: bool,
}

/// Leaves a scan makes ready at once from where it is: what it costs the
/// partition stays within a few leaves of what it reads.
const READY: usize = 16;

/// How list entries are looked up and made in one run: its context slot.
#[derive(Clone, Copy)]
struct Look {
    context: u8,
}

impl SyntaxIndex {
    /// `scan_lists_carried` with no leaf read carried across a stop.
    #[cfg(test)]
    pub(crate) fn scan_lists<T: Text>(&mut self, scanner: &mut Scanner<'_, T>, chars: usize, context: Context,
                                      resume: Option<Scan>, args: (i64, i64, i64), sexpflag: bool) -> Run {
        self.scan_lists_carried(scanner, (chars, context), resume, args, sexpflag, &mut Suspension::default())
    }

    /// `scan_lists` from RESUME, where a stop for Lisp or a quit poll left
    /// it, else from FROM0 with COUNT and DEPTH, in a text of CHARS
    /// characters under CONTEXT: forward, folded over the index; backward,
    /// the scanner's. Its value and stops are the scanner's. It carries a
    /// leaf read across a stop for Lisp as SUSPENSION says: the rerun of the stop whose id it resumes goes on
    /// with that stop's read, where nothing has changed what it read, and a
    /// read the frontier stops inside its leaf takes its fresh id.
    pub(crate) fn scan_lists_carried<T: Text>(&mut self, scanner: &mut Scanner<'_, T>, (chars, context): (usize, Context),
                                              resume: Option<Scan>, (from0, count, depth): (i64, i64, i64), sexpflag: bool,
                                              suspension: &mut Suspension) -> Run {
        // GNU's maybe_quit before the scan's setup, and the probe again
        // where a stop left it.
        if scanner.text.stop_uncounted() {
            self.stats.list_declined[Decline::Quit as usize] += 1;
            return Err(Stopped { halt: Halt::Poll, suspended: resume.map(Box::new) });
        }
        let mut scan = match resume {
            Some(scan) => scan,
            None => scanner.start_lists(from0, count, depth)?,
        };
        if scan.count <= 0 {
            return scanner.lists(scan, sexpflag);
        }
        let mut segment = Segment { fresh: suspension.fresh, ..Segment::default() };
        if let Some(id) = suspension.resumed
            && let Some(joining) = self.joining.take().filter(|joining| joining.id == id)
        {
            segment.carried = self.join(scanner, joining, (chars, &context), &mut scan);
            self.stats.joins += u64::from(segment.carried.is_some());
        }
        let run = self.drive(scanner, (chars, context), scan, sexpflag, &mut segment);
        suspension.stored = segment.stored;
        if matches!(run, Err(Stopped { halt: Halt::Poll, .. })) {
            self.stats.list_declined[Decline::Quit as usize] += 1;
        } else if segment.folds > 0 {
            self.stats.list_served += 1;
        } else {
            let decline = if segment.frontier { Decline::Properties } else { Decline::Short };
            self.stats.list_declined[decline as usize] += 1;
        }
        run
    }

    /// The loop: fold at each leaf boundary, else read to the next one.
    /// The tree is prepared for CONTEXT, and the leaves made ready, as the
    /// scan reaches them.
    fn drive<T: Text>(&mut self, scanner: &mut Scanner<'_, T>, (chars, context): (usize, Context),
                      mut scan: Scan, sexpflag: bool, segment: &mut Segment) -> Run {
        let zv = scanner.zv.char;
        let flags = (sexpflag, scanner.options.ignore_comments, scanner.options.multibyte_syntax_as_symbol);
        let (before_zv, limit) = fold_limit(scanner);
        let mut slot = None;
        loop {
            let at = offset(scan.reached().char);
            // No tree yet is one raw leaf: `prepare' makes it.
            let (leaf_start, leaf_chars, raw) = if self.root.is_some() { self.leaf_at(at) } else { (at, chars.saturating_sub(at), true) };
            let next = leaf_start + leaf_chars;
            // The leaf is recorded where it is read whole from its start.
            let mut recordable = None;
            if position(leaf_start) < zv && (raw || (leaf_start == at && at < limit)) {
                let Some(context) = slot else {
                    slot = Some(self.prepare(chars, context.clone()));
                    continue;
                };
                // Cut, or checked for CONTEXT, where the scan is and a few
                // leaves on: look again.
                if (raw || self.pending(context, at).is_some_and(|pending| pending.start <= at))
                    && self.ready(scanner, context, (at, at + READY * self.leaf))
                {
                    continue;
                }
                let to = self.fold_end(context, at, limit);
                recordable = (!raw && self.leaf_ready(context, leaf_start)).then_some(context);
                if !raw && at < to {
                    let (reached, polled) = self.fold_from(scanner, context, &mut scan, (at, to), flags, segment);
                    // As the scanner's update where the last span ended: the
                    // frontier first, then the poll.
                    if reached > at && let Err(halt) = scanner.update_forward(scan.reached().char) {
                        return Err(Stopped { halt, suspended: Some(Box::new(scan)) });
                    }
                    if polled {
                        return Err(Stopped { halt: Halt::Poll, suspended: Some(Box::new(scan)) });
                    }
                    if reached > at {
                        continue;
                    }
                }
            }
            if leaf_start == at && limit < before_zv && next > limit {
                segment.frontier = true;
            }
            if position(next) >= zv {
                return scanner.lists(scan, sexpflag);
            }
            let entry = leaf_entry(&mut scan, recordable, segment);
            scan = match self.read_leaf(scanner, scan, (leaf_start, next), (entry, &context), (flags, sexpflag), segment) {
                Ok(scan) => scan,
                Err(run) => return run,
            };
        }
    }

    /// Read SCAN, in a scan with SEXPFLAG, to the end NEXT of the leaf at
    /// offset START, stopping there as for propertization, and record the
    /// leaf from ENTRY (a context slot and the scan at the leaf's start),
    /// where there is one, if the read crossed it whole. The scan at the
    /// leaf's end, or the run's end or stop. At the leaf's end: the real
    /// frontier first, then the record, then the quit probe that stop stood
    /// in for. A read the real frontier stops inside the leaf is kept for
    /// the rerun under SEGMENT's fresh id (`keep_read`).
    fn read_leaf<T: Text>(&mut self, scanner: &mut Scanner<'_, T>, scan: Scan, (start, next): (usize, usize),
                          (entry, context): (Option<(u8, Scan)>, &Context), (flags, sexpflag): (Flags, bool),
                          segment: &mut Segment) -> Result<Scan, Run> {
        let done = scanner.options.propertize_done;
        scanner.options.propertize_done = Some(done.map_or(position(next), |done| done.min(position(next))));
        let run = scanner.lists(scan, sexpflag);
        scanner.options.propertize_done = done;
        let Err(Stopped { halt: Halt::Propertize(_, charpos), suspended: Some(suspended) }) = run else { return Err(run) };
        let whole = charpos == position(next) && suspended.reached().char == position(next);
        if let Some((slot, entry)) = entry && whole {
            self.record_leaf(slot, start, (&entry, &suspended), flags);
        }
        if let Err(halt) = scanner.update_forward(charpos) {
            if let Some((slot, entry)) = entry && !whole && scanner.begv.char <= position(start) {
                self.keep_read(segment, (slot, context), (start, next), (entry, &suspended));
            }
            return Err(Err(Stopped { halt, suspended: Some(suspended) }));
        }
        if scanner.text.stop_uncounted() {
            return Err(Err(Stopped { halt: Halt::Poll, suspended: Some(suspended) }));
        }
        Ok(*suspended)
    }

    /// Keep the read of the leaf START..NEXT, from ENTRY to the stop for
    /// Lisp at SUSPENDED, for the rerun, under SEGMENT's fresh id: any
    /// read kept before goes.
    fn keep_read(&mut self, segment: &mut Segment, (slot, context): (u8, &Context), (start, next): (usize, usize),
                 (entry, suspended): (Scan, &Scan)) {
        let Some(id) = segment.fresh else { return };
        self.joining = Some(Joining {
            id, context: context.clone(), slot, start, chars: next - start, entry,
            low: suspended.low, assigned: suspended.assigned, reached: offset(suspended.reached().char),
        });
        segment.stored = true;
    }

    /// The read JOINING kept, for the rerun that goes on from SCAN in a text
    /// of CHARS characters under CONTEXT: its slot and the scan at its
    /// leaf's start, SCAN given the `low' and `assigned' it had reached.
    /// None where the context, its slot or its write count changed, or the
    /// leaf's cut moved or is not now checked safe for it.
    fn join<T: Text>(&mut self, scanner: &Scanner<'_, T>, joining: Joining, (chars, context): (usize, &Context),
                     scan: &mut Scan) -> Option<(u8, Scan)> {
        let slot = self.prepare(chars, context.clone());
        let end = joining.start + joining.chars;
        let at = offset(scan.reached().char);
        if joining.context != *context || joining.slot != slot || !(joining.start < at && at < end) {
            return None;
        }
        self.ready(scanner, slot, (joining.start, end));
        if self.leaf_at(joining.start) != (joining.start, joining.chars, false) || !self.leaf_ready(slot, joining.start) {
            return None;
        }
        (scan.low, scan.assigned) = (joining.low, joining.assigned);
        Some((slot, joining.entry))
    }

    /// Whether the leaf at offset START is cut, its end checked and safe
    /// for context slot SLOT.
    fn leaf_ready(&self, slot: u8, start: usize) -> bool {
        let Some(root) = &self.root else { return false };
        let leaf = leaf_ref(root, start);
        !leaf.raw && (leaf.unchecked | leaf.unsafe_ends) & (1 << slot) == 0
    }

    /// Record in the leaf at offset START, for context slot CONTEXT, the
    /// summaries of the read of it from ENTRY to EXIT under FLAGS, unless
    /// its end is unsafe for CONTEXT: its exact entry, and its excursion
    /// where it is one and the leaf keeps none for that mode.
    fn record_leaf(&mut self, context: u8, start: usize, (entry, exit): (&Scan, &Scan), flags: Flags) {
        let Some((key, exact, excursion)) = list_summary::recorded(entry, exit, flags) else { return };
        let Self { root: Some(root), stats, .. } = self else { return };
        let leaf = leaf_mut(root, start);
        if leaf.raw || (leaf.unchecked | leaf.unsafe_ends) & (1 << context) != 0 {
            return;
        }
        let look = Look { context };
        stats.leaf_scans += 1;
        // The excursion last, so it is first: composing reads it at every
        // leaf, an exact entry only where no excursion fits.
        Self::remember(stats, leaf, Entry::Exact(context, key, Some(exact)));
        if let Some(excursion) = excursion
            && Self::kept_excursion(look, leaf, key.mode()).is_none()
        {
            Self::remember(stats, leaf, Entry::Excursion(context, key.mode(), Some(excursion)));
        }
    }

    /// The leaf holding offset AT: its start, characters, and whether it
    /// is raw.
    fn leaf_at(&self, at: usize) -> (usize, usize, bool) {
        let Some(mut node) = self.root.as_ref() else { return (at, 0, false) };
        let mut start = 0;
        while !node.is_leaf() {
            let last = node.children.len() - 1;
            let mut i = 0;
            while i < last && at >= start + node.children[i].chars {
                start += node.children[i].chars;
                i += 1;
            }
            node = &node.children[i];
        }
        (start, node.chars, node.raw)
    }

    /// Where a fold from offset AT stops for CONTEXT: the start of the
    /// leaf LIMIT is in, or of the first leaf after AT not ready for it.
    fn fold_end(&self, context: u8, at: usize, limit: usize) -> usize {
        let to = self.leaf_at(limit).0;
        self.pending(context, at).map_or(to, |pending| to.min(pending.start))
    }

    /// Fold from offset AT, a leaf boundary, towards TO, another: the
    /// offset reached, and whether the quit probe asked to stop after a
    /// fold, which ends the folding there. A fold onto the propertize
    /// frontier ends it too, the probe not asked: the stop for Lisp comes
    /// first, as at the scanner's update.
    fn fold_from<T: Text>(&mut self, scanner: &mut Scanner<'_, T>, context: u8, scan: &mut Scan, range: (usize, usize),
                          flags: Flags, segment: &mut Segment) -> (usize, bool) {
        let Self { root: Some(root), stats, .. } = self else { unreachable!("prepared") };
        let look = Look { context };
        let (mut polled, mut ended) = (false, false);
        let reached = Self::fold(root, 0, range, &mut |node, start| {
            if ended {
                return false;
            }
            let folded = Self::fold_node(stats, look, &mut *scanner, (node, start), scan, flags);
            if folded {
                segment.folds += 1;
                ended = scanner.update_forward(scan.reached().char).is_err() || {
                    polled = scanner.text.stop_uncounted();
                    polled
                };
            }
            folded
        });
        (reached, polled)
    }

    /// Carry SCAN across NODE, at offset START, on its excursion or its
    /// exact summary, where one qualifies: whether it did.
    fn fold_node<T: Text>(stats: &mut Stats, look: Look, scanner: &mut Scanner<'_, T>, (node, start): (&mut Node, usize),
                          scan: &mut Scan, flags: Flags) -> bool {
        let Some(mode) = Mode::of(scan, flags) else { return false };
        let key = ExactKey::of(scan, mode);
        let chars = node.chars;
        let (from, end) = (scan.reached(), scanner.text.pos(position(start + chars)));
        if scan.depth >= 1
            && let Some(Some(span)) = Self::excursion(stats, look, &mut *node, mode)
            && span.fits(scan.depth)
        {
            span.apply(scan, end);
            stats.folds[0] += 1;
        } else if let Some(Some(span)) = Self::exact(stats, look, (&mut *node, start), key)
            && span.fits(scan.count)
        {
            span.apply(scan, from, end);
            stats.folds[1] += 1;
        } else {
            return false;
        }
        stats.skipped += u64::try_from(chars).unwrap_or(u64::MAX);
        true
    }

    fn remember(stats: &mut Stats, node: &mut Node, entry: Entry) {
        if let Some(kind) = node.remember(entry) {
            stats.evictions[kind] += 1;
        }
    }

    /// NODE's excursion in MODE: a kept one, or an inner node's composed
    /// from what its children keep. Some(None) where the span has none;
    /// None where it is not known without reading a leaf.
    fn excursion(stats: &mut Stats, look: Look, node: &mut Node, mode: Mode) -> Option<Option<Excursion>> {
        let kept = node.spans.iter().position(|entry| {
            matches!(entry, Entry::Excursion(owner, kept, _) if *owner == look.context && *kept == mode)
        });
        if let Some(at) = kept {
            let at = node.hit(at);
            let Entry::Excursion(.., span) = &node.spans[at] else { unreachable!("an excursion") };
            return Some(*span);
        }
        if node.is_leaf() {
            return (node.unsafe_ends & (1 << look.context) != 0 && !node.raw).then_some(None);
        }
        let (mut entry, mut whole) = (mode, None::<Excursion>);
        for child in &mut node.children {
            let Some(next) = Self::excursion(stats, look, child, entry)? else { return Some(None) };
            whole = Some(whole.map_or(next, |so_far| {
                stats.composed += 1;
                so_far.then(next)
            }));
            entry = next.exit();
        }
        Self::remember(stats, node, Entry::Excursion(look.context, mode, whole));
        let Entry::Excursion(.., span) = &node.spans[0] else { unreachable!("remembered") };
        Some(*span)
    }

    /// NODE's exact summary at KEY: a kept one, its excursion in KEY's
    /// mode where that fits KEY's depth, or an inner node's composed from
    /// its children's. Some(None) where the span has none; None where it is
    /// not known without reading a leaf.
    fn exact(stats: &mut Stats, look: Look, (node, start): (&mut Node, usize), key: ExactKey) -> Option<Option<Exact>> {
        let kept = node.spans.iter().position(|entry| {
            matches!(entry, Entry::Exact(owner, kept, _) if *owner == look.context && *kept == key)
        });
        if let Some(at) = kept {
            let at = node.hit(at);
            let Entry::Exact(.., span) = &node.spans[at] else { unreachable!("an exact entry") };
            return Some(*span);
        }
        if let Some(Some(excursion)) = Self::kept_excursion(look, node, key.mode())
            && let Some(span) = excursion.at(key)
        {
            return Some(Some(span));
        }
        if node.is_leaf() {
            return (node.unsafe_ends & (1 << look.context) != 0 && !node.raw).then_some(None);
        }
        let (mut at, mut entry, mut whole) = (start, key, None::<Exact>);
        for child in &mut node.children {
            let chars = child.chars;
            let Some(next) = Self::exact(stats, look, (child, at), entry)? else { return Some(None) };
            whole = match whole {
                None => Some(next),
                Some(so_far) => {
                    stats.composed += 1;
                    u32::try_from(at - start).ok().and_then(|offset| so_far.then(next, offset))
                }
            };
            if whole.is_none() {
                return Some(None);
            }
            entry = next.exit();
            at += chars;
        }
        Self::remember(stats, node, Entry::Exact(look.context, key, whole));
        Some(whole)
    }

    /// NODE's kept excursion in MODE, looked at without moving it.
    fn kept_excursion(look: Look, node: &Node, mode: Mode) -> Option<Option<Excursion>> {
        node.spans.iter().find_map(|entry| match entry {
            Entry::Excursion(owner, kept, span) if *owner == look.context && *kept == mode => Some(*span),
            _ => None,
        })
    }
}

/// The leaf holding offset AT under NODE.
fn leaf_ref(mut node: &Node, mut at: usize) -> &Node {
    while !node.is_leaf() {
        let last = node.children.len() - 1;
        let mut i = 0;
        while i < last && at >= node.children[i].chars {
            at -= node.children[i].chars;
            i += 1;
        }
        node = &node.children[i];
    }
    node
}

/// The leaf holding offset AT under NODE.
fn leaf_mut(mut node: &mut Node, mut at: usize) -> &mut Node {
    while !node.is_leaf() {
        let last = node.children.len() - 1;
        let mut i = 0;
        while i < last && at >= node.children[i].chars {
            at -= node.children[i].chars;
            i += 1;
        }
        node = &mut node.children[i];
    }
    node
}

/// The last offset a forward scan of SCANNER can fold: before ZV and below
/// the propertize frontier (a folded leaf ends there). With the one before
/// ZV.
fn fold_limit<T: Text>(scanner: &Scanner<'_, T>) -> (usize, usize) {
    let before_zv = offset(scanner.zv.char).saturating_sub(1);
    let limit = scanner.options.propertize_done.map_or(before_zv, |done| before_zv.min(usize::try_from(done - 1).unwrap_or(0)));
    (before_zv, limit)
}

/// The leaf entry a read from SCAN records from: SCAN itself, its `low'
/// and `assigned' cleared, where it stands at the start of a leaf it may
/// record for context slot RECORDABLE; else the entry SEGMENT carries
/// across a stop for Lisp, if any.
fn leaf_entry(scan: &mut Scan, recordable: Option<u8>, segment: &mut Segment) -> Option<(u8, Scan)> {
    match recordable {
        Some(context) => {
            (scan.low, scan.assigned) = (scan.depth, None);
            Some((context, *scan))
        }
        None => segment.carried.take(),
    }
}
