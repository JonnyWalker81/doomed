//! A buffer's op log: the newest ops, in chunks of `CHUNK` slots each
//! written once. Cloning it (a snapshot, a transaction's base) shares
//! every chunk. One log appends to an open chunk others hold: the one
//! holding the chunk's append token (`appends`), which a new chunk's maker
//! gets and which moves, never copies. It writes the next slot, which no
//! clone reads, so its push copies and clones nothing. Any other log (a
//! transaction, a writable clone) writes only an open chunk it alone
//! holds, forking a shared one first, which copies its prefix (O(1) an op,
//! as ops share their payloads). So what a transaction pushes is its own,
//! and its readers' only up to what they read; an abandoned one frees it
//! all, and a commit moves the head's token to it. A full chunk is sealed
//! by moving it, and a trim drops the oldest whole chunk: no kept op is
//! copied, cloned or freed.

#[cfg(test)]
use crate::live::Seen;
use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};

/// Ops a chunk holds.
pub(crate) const CHUNK: usize = 64;

/// `CHUNK` slots, each set once.
pub(crate) struct Chunk<T>(Box<[OnceLock<T>]>);

impl<T> Chunk<T> {
    fn new() -> Self {
        Self((0..CHUNK).map(|_| OnceLock::new()).collect())
    }

    /// The items set, oldest first.
    pub(crate) fn items(&self) -> impl DoubleEndedIterator<Item = &T> {
        self.0.iter().filter_map(OnceLock::get)
    }

    /// The items set in slot FROM and after.
    #[cfg(test)]
    pub(crate) fn items_from(&self, from: usize) -> impl Iterator<Item = &T> {
        self.0[from..].iter().filter_map(OnceLock::get)
    }
}

/// The log: full chunks oldest first, then the open one.
pub(crate) struct OpLog<T> {
    sealed: Arc<VecDeque<Arc<Chunk<T>>>>,
    open: Arc<Chunk<T>>,
    /// One recycled empty chunk kept when an unshared chunk is trimmed, so
    /// steady-state pushes allocate nothing.
    spare: Option<Arc<Chunk<T>>>,
    /// The open chunk's slots this log holds; the log it was cloned from
    /// may have set more.
    open_len: usize,
    /// Whether it holds its open chunk's append token: a new log does, a
    /// clone does not; `own` and `take_appends` give it one.
    appends: bool,
}

impl<T> Clone for OpLog<T> {
    fn clone(&self) -> Self {
        Self {
            sealed: Arc::clone(&self.sealed),
            open: Arc::clone(&self.open),
            spare: None,
            open_len: self.open_len,
            appends: false,
        }
    }
}

impl<T> Default for OpLog<T> {
    fn default() -> Self {
        Self {
            sealed: Arc::default(),
            open: Arc::new(Chunk::new()),
            spare: None,
            open_len: 0,
            appends: true,
        }
    }
}

impl<T: Clone> OpLog<T> {
    /// How many items it holds.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.sealed.len() * CHUNK + self.open_len
    }

    /// The items, newest first.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        let open = self.open.0[..self.open_len]
            .iter()
            .rev()
            .filter_map(OnceLock::get);
        open.chain(self.sealed.iter().rev().flat_map(|c| c.items().rev()))
    }

    /// Add ITEM, the newest. When that seals a chunk and the full chunks
    /// then hold at least KEEP items without it, the oldest chunk leaves
    /// the log and is given back: the log keeps at least KEEP items, and
    /// at most KEEP + `CHUNK` when KEEP is a multiple of `CHUNK`.
    pub(crate) fn push(&mut self, item: T, keep: usize) -> Option<Arc<Chunk<T>>> {
        let mut gone = None;
        if self.open_len == CHUNK {
            let next = self.spare.take().unwrap_or_else(|| Arc::new(Chunk::new()));
            let full = std::mem::replace(&mut self.open, next);
            let sealed = Arc::make_mut(&mut self.sealed);
            sealed.push_back(full);
            if (sealed.len() - 1) * CHUNK >= keep {
                gone = sealed.pop_front();
            }
            self.open_len = 0;
        }
        if !self.appends && Arc::strong_count(&self.open) > 1 {
            self.fork();
        }
        if let Err(item) = self.open.0[self.open_len].set(item) {
            // Only a second appender to this chunk could have set it, and
            // there is none; forking keeps it safe if there were.
            self.fork();
            let _ = self.open.0[self.open_len].set(item);
        }
        self.open_len += 1;
        gone
    }

    /// Clear and keep an unshared trimmed chunk for reuse on the next seal.
    pub(crate) fn recycle(&mut self, mut chunk: Arc<Chunk<T>>) {
        if self.spare.is_none()
            && let Some(c) = Arc::get_mut(&mut chunk)
        {
            for slot in &mut c.0 {
                let _ = slot.take();
            }
            self.spare = Some(chunk);
        }
    }

    /// A fresh open chunk of its own holding this log's prefix of the
    /// shared one.
    fn fork(&mut self) {
        let fresh = Chunk::new();
        for (slot, item) in fresh.0.iter().zip(self.open.items().take(self.open_len)) {
            let _ = slot.set(item.clone());
        }
        self.open = Arc::new(fresh);
    }

    /// Give it an append token of its own: without one, it forks a shared
    /// open chunk first, so the token is for a chunk no other log appends
    /// to (`Store::insert`).
    pub(crate) fn own(&mut self) {
        if !self.appends {
            if Arc::strong_count(&self.open) > 1 {
                self.fork();
            }
            self.appends = true;
        }
    }

    /// Move FROM's token, if it holds one, to this log: the head a commit
    /// replaces (`Store::commit`).
    pub(crate) fn take_appends(&mut self, from: &mut Self) {
        self.appends = std::mem::take(&mut from.appends);
    }

    /// Its chunks, each with how many of its slots it reads.
    #[cfg(test)]
    pub(crate) fn chunks(&self) -> impl Iterator<Item = (&Chunk<T>, usize)> {
        let sealed = self.sealed.iter().map(|c| (&**c, CHUNK));
        sealed.chain(std::iter::once((&*self.open, self.open_len)))
    }

    /// Its open chunk, when it holds that chunk's append token.
    #[cfg(test)]
    pub(crate) fn token(&self) -> Option<*const Chunk<T>> {
        self.appends.then_some(Arc::as_ptr(&self.open))
    }

    /// Calls F on the items whose slot SEEN has not met, newest first:
    /// every set slot of the chunks it holds, those the log it was cloned
    /// from set past its length too, since they live as long.
    #[cfg(test)]
    pub(crate) fn walk_new(&self, seen: &mut Seen, f: &mut impl FnMut(&T)) {
        let open = self.open.0.iter().rev();
        for slot in open.chain(self.sealed.iter().rev().flat_map(|c| c.0.iter().rev())) {
            if let Some(item) = slot.get()
                && seen.first(slot)
            {
                f(item);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(log: &OpLog<u32>) -> Vec<u32> {
        log.iter().copied().collect()
    }

    #[test]
    fn it_keeps_at_least_keep_items_in_whole_chunks() {
        let mut log = OpLog::default();
        let mut gone = Vec::new();
        for i in 0..1_000 {
            if let Some(chunk) = log.push(i, 192) {
                gone.extend(chunk.items().copied());
            }
            assert!(log.len() >= 192.min(i as usize + 1) && log.len() <= 192 + CHUNK);
            assert_eq!(log.len() + gone.len(), i as usize + 1);
        }
        let cut = u32::try_from(gone.len()).unwrap_or(u32::MAX);
        assert_eq!(gone, (0..cut).collect::<Vec<_>>());
        let newest: Vec<u32> = (cut..1_000).rev().collect();
        assert_eq!(items(&log), newest);
    }

    #[test]
    fn a_clone_forks_before_it_writes_and_the_log_it_came_from_writes_in_place() {
        let mut head = OpLog::default();
        for i in 0..70 {
            let _ = head.push(i, 1_000);
        }
        let snap = head.clone();
        let mut txn = head.clone();
        let _ = txn.push(100, 1_000);
        assert!(
            snap.open.0[6].get().is_none(),
            "the clone wrote a shared slot"
        );
        let _ = head.push(200, 1_000);
        assert!(Arc::ptr_eq(&snap.sealed, &head.sealed));
        assert!(
            Arc::ptr_eq(&snap.open, &head.open),
            "the head wrote in place"
        );
        assert!(!Arc::ptr_eq(&snap.open, &txn.open), "the clone forked");
        assert_eq!(items(&txn)[..2], [100, 69]);
        assert_eq!(items(&head)[..2], [200, 69]);
        assert_eq!(items(&snap)[0], 69);
        assert_eq!((snap.len(), txn.len(), head.len()), (70, 71, 71));
        let own = Arc::as_ptr(&txn.open);
        let _ = txn.push(101, 1_000);
        assert_eq!(Arc::as_ptr(&txn.open), own, "alone, it writes in place");
        let reader = txn.clone();
        let _ = txn.push(102, 1_000);
        assert!(
            reader.open.0[8].get().is_none(),
            "it wrote its reader's slot"
        );
        assert_eq!((items(&reader)[0], items(&txn)[0]), (101, 102));
        let mut full = head.clone();
        for i in 0..57 {
            let _ = full.push(300 + i, 1_000);
        }
        let mut sealing = full.clone();
        let _ = sealing.push(400, 1_000);
        assert!(
            Arc::ptr_eq(sealing.sealed.back().expect("sealed"), &full.open),
            "a seal copies nothing"
        );
    }
}
