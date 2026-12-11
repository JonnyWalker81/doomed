//! The store: each buffer's head, the core's direct edits, and Lisp turns'
//! transactions. A transaction commits only when nothing landed since its
//! base; otherwise it is a conflict, and the caller serializes by the
//! buffer's lock (merging concurrent edits is parked).

use crate::anchors::AnchorId;
use crate::buffer::{Buffer, Error, Place};
use crate::ops::Op;
use crate::props::Value;
use rustc_hash::FxHashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// A text's identity in the store. It names the text, never a buffer:
/// indirect buffers share one, and `buffer-swap-text` swaps two buffers'
/// `TextId`s and places, O(1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TextId(pub u64);

/// Why a commit did not apply. Nothing changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitError {
    /// The store holds no such buffer.
    NoText(TextId),
    /// The head moved on from the transaction's base, or is not the one
    /// it began from: removed and put back, or another store's.
    Conflict { base: u64, head: u64 },
}

/// The buffers.
pub struct Store<V> {
    heads: FxHashMap<TextId, Head<V>>,
    origins: u32,
}

/// A head and its incarnation: unique to the `insert` that put it there,
/// across stores, and kept by its commits, which pass its append token on.
/// A transaction commits only into the incarnation it began from, so the
/// token never goes to a chunk another buffer appends to.
struct Head<V> {
    buffer: Buffer<V>,
    incarnation: u64,
}

/// A new incarnation.
fn incarnation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl<V> Default for Store<V> {
    fn default() -> Self {
        Self {
            heads: FxHashMap::default(),
            origins: 0,
        }
    }
}

/// A Lisp turn's edits to one buffer: its reads see the snapshot it began
/// from plus its own edits; its ops commit together. What it pushes is its
/// own until then, and a reader of it holds only what it read (`oplog`),
/// so dropping it frees all of that.
pub struct Txn<V> {
    id: TextId,
    incarnation: u64,
    base: u64,
    origin: u32,
    serial: u32,
    working: Buffer<V>,
    place: Place,
    ops: Vec<Op<V>>,
}

impl<V: Value> Txn<V> {
    /// What the transaction sees.
    #[must_use]
    pub fn buffer(&self) -> &Buffer<V> {
        &self.working
    }

    /// The version it began from.
    #[must_use]
    pub fn base(&self) -> u64 {
        self.base
    }

    /// The place of the buffer it edits through, as its edits left it.
    #[must_use]
    pub fn place(&self) -> Place {
        self.place
    }

    /// Its ops so far.
    #[must_use]
    pub fn ops(&self) -> &[Op<V>] {
        &self.ops
    }

    /// A new marker or overlay id, unique to this transaction.
    pub fn new_id(&mut self) -> AnchorId {
        self.serial += 1;
        AnchorId {
            origin: self.origin,
            serial: self.serial,
        }
    }

    /// Apply OP to what the transaction sees, and keep it for the commit.
    ///
    /// # Errors
    /// As [`Buffer::apply`].
    pub fn apply(&mut self, mut op: Op<V>) -> Result<(), Error> {
        self.working.lower_op(&mut op);
        let _ = self.working.apply(op.clone(), &mut self.place)?;
        self.ops.push(op);
        Ok(())
    }
}

impl<V: Value> Store<V> {
    /// Hold BUFFER under ID. A clone gets an open chunk of its own and
    /// appends to it, as a head does, so it never writes into a chunk
    /// another buffer appends to.
    pub fn insert(&mut self, id: TextId, mut buffer: Buffer<V>) {
        buffer.log.own();
        let incarnation = incarnation();
        self.heads.insert(
            id,
            Head {
                buffer,
                incarnation,
            },
        );
    }

    /// Drop ID's buffer and give back its head.
    pub fn remove(&mut self, id: TextId) -> Option<Buffer<V>> {
        self.heads.remove(&id).map(|h| h.buffer)
    }

    /// ID's head.
    #[must_use]
    pub fn head(&self, id: TextId) -> Option<&Buffer<V>> {
        self.heads.get(&id).map(|h| &h.buffer)
    }

    /// A snapshot of ID's head: a clone, O(1), which copies no value.
    #[must_use]
    pub fn snapshot(&self, id: TextId) -> Option<Arc<Buffer<V>>> {
        Some(Arc::new(self.head(id)?.clone()))
    }

    /// Apply the core's OP to ID's head, and give the new version.
    ///
    /// # Errors
    /// As [`Buffer::apply`]; `Unknown` for a missing buffer is not raised:
    /// a missing buffer answers None.
    pub fn apply(
        &mut self,
        id: TextId,
        op: Op<V>,
        place: &mut Place,
    ) -> Option<Result<u64, Error>> {
        let head = &mut self.heads.get_mut(&id)?.buffer;
        Some(head.apply(op, place).map(|_| head.version()))
    }

    /// Begin a transaction on ID, editing through PLACE.
    pub fn begin(&mut self, id: TextId, place: Place) -> Option<Txn<V>> {
        let head = self.heads.get(&id)?;
        let working = head.buffer.clone();
        self.origins += 1;
        Some(Txn {
            id,
            incarnation: head.incarnation,
            base: working.version(),
            origin: self.origins,
            serial: 0,
            working,
            place,
            ops: Vec::new(),
        })
    }

    /// Commit TXN and give the head's new version: its edits become the
    /// head when the head is still its base, and the head's append token
    /// moves to it.
    ///
    /// # Errors
    /// `NoText`, or `Conflict` when something landed since the base or the
    /// head is another incarnation; nothing changes then.
    pub fn commit(&mut self, txn: Txn<V>) -> Result<u64, CommitError> {
        let Head {
            buffer: head,
            incarnation,
        } = self
            .heads
            .get_mut(&txn.id)
            .ok_or(CommitError::NoText(txn.id))?;
        if *incarnation != txn.incarnation || head.version() != txn.base {
            return Err(CommitError::Conflict {
                base: txn.base,
                head: head.version(),
            });
        }
        let mut working = txn.working;
        working.log.take_appends(&mut head.log);
        *head = working;
        Ok(head.version())
    }
}
