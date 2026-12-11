//! Mirror shape: romacs-store is authoritative, an optional `text::Buffer`
//! replica shadows it. Every text change goes through one funnel
//! (`Site::replace`, `Site::overwrite`), the analogue of the VM's
//! `TextBody::apply_store_{replace,rewrite,overwrite}`.

use romacs_store_pub::{AnchorId, Bias, Buffer, Insert, Op, Piece, Place};
use std::ops::Range;
use std::sync::Arc;
use text::{BufferId, Operation, ReplicaId};

/// The byte that stands for `\r` inside a replica. `text::Buffer::edit`
/// rewrites `\r\n` and `\r` to `\n` in every local edit
/// (text.rs `apply_edit_internal`, `LineEnding::normalize_arc`), so `\r`
/// never enters a replica; a shared buffer may not hold this byte itself.
pub const CR_STAND_IN: u8 = 0x1F;

/// Who caused a text change: the replica hears only local ones.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    Local,
    Remote,
}

/// Why a local edit was refused in a shared buffer.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    NotUtf8,
    HoldsStandIn,
}

/// Deliberate faults, to show the checks go red.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Plant {
    None,
    /// Pass `\r` into the replica unmapped.
    NoMap,
    /// Report remote changes back to the replica as local ones.
    Echo,
    /// The network loses one operation.
    Drop,
    /// Apply every remote change as delete + insert, never as overwrite.
    NoOverwrite,
}

/// Store bytes as a replica sees them. Offsets are unchanged: the mapping
/// is one byte for one byte.
pub fn to_replica(bytes: &[u8], plant: Plant) -> Result<String, Refused> {
    if bytes.contains(&CR_STAND_IN) {
        return Err(Refused::HoldsStandIn);
    }
    let mut v = bytes.to_vec();
    if plant != Plant::NoMap {
        for b in &mut v {
            if *b == b'\r' {
                *b = CR_STAND_IN;
            }
        }
    }
    String::from_utf8(v).map_err(|_| Refused::NotUtf8)
}

/// Replica text as store bytes.
pub fn to_store(s: &str) -> Vec<u8> {
    s.bytes()
        .map(|b| if b == CR_STAND_IN { b'\r' } else { b })
        .collect()
}

/// A replica of one shared buffer, and the operations it owes the wire.
pub struct Replica {
    pub buf: text::Buffer,
    pub outbox: Vec<Operation>,
    plant: Plant,
}

impl Replica {
    /// Attach to a store holding BYTES. Every site builds from the same
    /// base text; the base insertion belongs to `ReplicaId::LOCAL`, so
    /// site ids start at `ReplicaId::FIRST_COLLAB_ID`.
    pub fn attach(id: u16, bytes: &[u8], plant: Plant) -> Result<Self, Refused> {
        let base = to_replica(bytes, plant)?;
        let buf = text::Buffer::new(ReplicaId::new(id), BufferId::new(1).unwrap(), base);
        Ok(Self { buf, outbox: Vec::new(), plant })
    }

    /// The seam's gate: may a local edit insert BYTES?
    pub fn admit(&self, bytes: &[u8]) -> Result<(), Refused> {
        to_replica(bytes, self.plant).map(drop)
    }

    /// The seam's observer: the store replaced OLD with NEW.
    pub fn changed(&mut self, old: Range<usize>, new: &[u8]) {
        if old.is_empty() && new.is_empty() {
            return;
        }
        let s = to_replica(new, self.plant).expect("admitted");
        let op = self.buf.edit([(old, s)]);
        self.outbox.push(op);
    }

    /// Take remote OPS; the store changes they cause, in order, as
    /// (store position, old length, new bytes). Each position already
    /// counts the changes before it.
    pub fn receive(&mut self, ops: Vec<Operation>) -> Vec<(usize, usize, Vec<u8>)> {
        let before = self.buf.version().clone();
        self.buf.apply_ops(ops);
        let edits: Vec<text::Edit<usize>> = self.buf.edits_since::<usize>(&before).collect();
        edits
            .into_iter()
            .map(|e| {
                let new: String = self.buf.text_for_range(e.new.clone()).collect();
                (e.new.start, e.old.len(), to_store(&new))
            })
            .collect()
    }
}

/// One editor: the authoritative store, and maybe a replica.
pub struct Site {
    pub store: Buffer<()>,
    pub replica: Option<Replica>,
    pub plant: Plant,
    /// Pull mode: no hook on the edit path; the replica catches up from the
    /// store's op log (`Buffer::since`) before it sends or receives.
    pub pull: bool,
    /// The store version the replica has seen (pull mode).
    pub seen: u64,
    /// Pulls that found the log trimmed and resynced by diff.
    pub resyncs: usize,
}

fn empty_props() -> Arc<[(usize, romacs_store_pub::PropSet<()>)]> {
    Arc::from([])
}

impl Site {
    pub fn new(bytes: &[u8]) -> Self {
        let piece = Piece::internal(bytes).expect("internal bytes");
        Self { store: Buffer::new(&piece, true), replica: None, plant: Plant::None, pull: false, seen: 0, resyncs: 0 }
    }

    pub fn share(&mut self, id: u16, plant: Plant) -> Result<(), Refused> {
        self.plant = plant;
        self.replica = Some(Replica::attach(id, &self.bytes(), plant)?);
        self.seen = self.store.version();
        Ok(())
    }

    /// Pull mode: replay the store's text ops since `seen` into the
    /// replica; when the log no longer reaches back, one diff edit.
    pub fn pull_local(&mut self) {
        let Some(rep) = &mut self.replica else { return };
        match self.store.since(self.seen) {
            Some(ops) => {
                for op in ops {
                    match op {
                        Op::Insert(ins) => rep.changed(ins.at..ins.at, &ins.piece.to_internal()),
                        Op::Delete { range, .. } => rep.changed(range.clone(), b""),
                        Op::Overwrite { range, piece } => rep.changed(range.clone(), &piece.to_internal()),
                        Op::SetMultibyte(_) => panic!("a shared buffer changed representation"),
                        _ => {}
                    }
                }
            }
            None => {
                self.resyncs += 1;
                let old = to_store(&rep.buf.text());
                let t = self.store.text();
                let new = t.bytes(0..t.len_bytes());
                let pre = old.iter().zip(new.iter()).take_while(|(a, b)| a == b).count();
                let max_suf = old.len().min(new.len()) - pre;
                let suf = old.iter().rev().zip(new.iter().rev()).take(max_suf).take_while(|(a, b)| a == b).count();
                // Widen to character boundaries of the store text.
                let mut start = pre;
                while !t.is_boundary(start) {
                    start -= 1;
                }
                let mut new_end = new.len() - suf;
                while !t.is_boundary(new_end) {
                    new_end += 1;
                }
                let old_end = old.len() - (new.len() - new_end);
                rep.changed(start..old_end, &new[start..new_end]);
            }
        }
        self.seen = self.store.version();
    }

    pub fn bytes(&self) -> Vec<u8> {
        let t = self.store.text();
        t.bytes(0..t.len_bytes()).into_owned()
    }

    /// The funnel for every change that is not an overwrite: replace R with
    /// BYTES (the VM's `apply_store_replace`: delete, then insert).
    pub fn replace(&mut self, r: Range<usize>, bytes: &[u8], before_markers: bool, origin: Origin) -> Result<(), Refused> {
        let hooked = !self.pull && (origin == Origin::Local || self.plant == Plant::Echo);
        if hooked && let Some(rep) = &self.replica {
            rep.admit(bytes)?;
        }
        let mut place = Place::whole(self.store.text().len_bytes());
        if !r.is_empty() {
            self.store.apply(Op::Delete { range: r.clone(), keep: false }, &mut place).expect("delete");
        }
        if !bytes.is_empty() {
            let piece = Piece::internal(bytes).expect("internal");
            let ins = Insert { at: r.start, piece, props: empty_props(), before_markers, moves_point: false };
            self.store.apply(Op::Insert(ins), &mut place).expect("insert");
        }
        if hooked && let Some(rep) = &mut self.replica {
            rep.changed(r, bytes);
        }
        Ok(())
    }

    /// The funnel for an in-place overwrite (same byte length; markers stay).
    pub fn overwrite(&mut self, r: Range<usize>, bytes: &[u8], origin: Origin) -> Result<(), Refused> {
        let hooked = !self.pull && (origin == Origin::Local || self.plant == Plant::Echo);
        if hooked && let Some(rep) = &self.replica {
            rep.admit(bytes)?;
        }
        let mut place = Place::whole(self.store.text().len_bytes());
        let piece = Piece::internal(bytes).expect("internal");
        self.store.apply(Op::Overwrite { range: r.clone(), piece }, &mut place).expect("overwrite");
        if hooked && let Some(rep) = &mut self.replica {
            rep.changed(r, bytes);
        }
        Ok(())
    }

    /// Remote operations: the replica merges them, and the store takes
    /// their effect through the same funnel, marked remote. A same-length
    /// change is applied as an overwrite, so markers inside it stay as they
    /// did at the site that overwrote.
    pub fn receive(&mut self, ops: Vec<Operation>) -> Vec<(usize, usize, Vec<u8>)> {
        if self.pull {
            self.pull_local();
        }
        let Some(rep) = &mut self.replica else { return Vec::new() };
        let changes = rep.receive(ops);
        for (at, old_len, new) in changes.clone() {
            let r = at..at + old_len;
            if old_len == new.len() && old_len > 0 && self.plant != Plant::NoOverwrite {
                self.overwrite(r, &new, Origin::Remote).expect("remote overwrite");
            } else {
                self.replace(r, &new, false, Origin::Remote).expect("remote replace");
            }
        }
        if self.pull {
            self.seen = self.store.version();
        }
        changes
    }

    pub fn take_outbox(&mut self) -> Vec<Operation> {
        if self.pull {
            self.pull_local();
        }
        self.replica.as_mut().map(|r| std::mem::take(&mut r.outbox)).unwrap_or_default()
    }

    /// Whether the store equals its replica under the mapping.
    pub fn mirrors(&self) -> bool {
        match &self.replica {
            Some(r) => to_store(&r.buf.text()) == self.bytes(),
            None => true,
        }
    }

    pub fn place_marker(&mut self, id: u32, at: usize, bias: Bias) {
        self.store.set_marker(AnchorId { origin: 7, serial: id }, Some((at, bias))).expect("marker");
    }

    pub fn marker(&self, id: u32) -> Option<usize> {
        self.store.markers().resolve(AnchorId { origin: 7, serial: id })
    }

    pub fn is_boundary(&self, b: usize) -> bool {
        self.store.text().is_boundary(b)
    }

    pub fn len(&self) -> usize {
        self.store.text().len_bytes()
    }
}
