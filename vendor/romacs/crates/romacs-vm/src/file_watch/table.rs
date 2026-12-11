//! Pure routing and state table for the native file watcher: one kernel
//! watch per directory, basename routing, rename pairing with a 0.1 s
//! deadline, GNU's stop rule (preserving watches on backup renames),
//! reference-counted directory teardown, and buffer-event folding.
//!
//! Holds no Lisp values and performs no I/O; unit tests feed it raw
//! [`Record`] slices directly.
use crate::prim::InotifyRecord as Record;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub(crate) const IN_MODIFY: u32 = 0x0000_0002;
pub(crate) const IN_ATTRIB: u32 = 0x0000_0004;
pub(crate) const IN_MOVED_FROM: u32 = 0x0000_0040;
pub(crate) const IN_MOVED_TO: u32 = 0x0000_0080;
pub(crate) const IN_CREATE: u32 = 0x0000_0100;
pub(crate) const IN_DELETE: u32 = 0x0000_0200;
pub(crate) const IN_DELETE_SELF: u32 = 0x0000_0400;
pub(crate) const IN_MOVE_SELF: u32 = 0x0000_0800;
pub(crate) const IN_UNMOUNT: u32 = 0x0000_2000;
pub(crate) const IN_Q_OVERFLOW: u32 = 0x0000_4000;
pub(crate) const IN_IGNORED: u32 = 0x0000_8000;
pub(crate) const IN_DONT_FOLLOW: u32 = 0x0200_0000;
pub(crate) const IN_EXCL_UNLINK: u32 = 0x0400_0000;
pub(crate) const IN_MASK_ADD: u32 = 0x2000_0000;

pub(crate) const BASE_MASK: u32 = IN_DONT_FOLLOW | IN_EXCL_UNLINK;
pub(crate) const CHANGE_MASK: u32 =
    IN_CREATE | IN_DELETE | IN_DELETE_SELF | IN_MODIFY | IN_MOVE_SELF | IN_MOVED_FROM | IN_MOVED_TO;
pub(crate) const ATTRIB_MASK: u32 = IN_ATTRIB;

/// Wait before an unpaired `IN_MOVED_FROM` turns into `deleted`, matching
/// GNU `filenotify.el`'s 0.1 s `file-notify--check-pending-rename` timer.
pub(crate) const RENAME_DEADLINE: Duration = Duration::from_millis(100);

pub(crate) type WatchId = u64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    File { dir: Vec<u8>, name: Vec<u8> },
    Directory(Vec<u8>),
}

impl Target {
    pub(crate) fn dir(&self) -> &[u8] {
        match self {
            Self::File { dir, .. } | Self::Directory(dir) => dir,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Client {
    Callback,
    Buffer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Spec {
    pub target: Target,
    pub change: bool,
    pub attributes: bool,
    pub client: Client,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Created,
    Changed,
    AttributeChanged,
    Deleted,
    Renamed,
    Stopped,
    /// `IN_Q_OVERFLOW` for a [`Client::Buffer`] watch: main runs a native
    /// stale check on the buffer instead of dropping the event.
    Overflow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Delivery {
    pub id: WatchId,
    pub action: Action,
    pub file: Vec<u8>,
    pub file1: Option<Vec<u8>>,
    pub client: Client,
}

#[derive(Debug)]
struct Watch {
    id: WatchId,
    wd: i32,
    dir: Arc<[u8]>,
    name: Option<Vec<u8>>,
    change: bool,
    attributes: bool,
    client: Client,
}

impl Watch {
    fn full_path(&self) -> Vec<u8> {
        match &self.name {
            Some(name) => join_path(&self.dir, name),
            None => self.dir.to_vec(),
        }
    }

    fn is_dir_watch(&self) -> bool {
        self.name.is_none()
    }
}

#[derive(Debug)]
struct DirEntry {
    kernel_mask: u32,
    paths: Vec<Vec<u8>>,
    by_name: HashMap<Vec<u8>, Vec<WatchId>>,
    dir_watches: Vec<WatchId>,
    refcount: usize,
}

impl DirEntry {
    fn new(path: Vec<u8>, kernel_mask: u32) -> Self {
        Self {
            kernel_mask,
            paths: vec![path],
            by_name: HashMap::new(),
            dir_watches: Vec::new(),
            refcount: 0,
        }
    }

    fn matches(&self, name: &[u8], out: &mut Vec<WatchId>) {
        out.clear();
        out.extend_from_slice(&self.dir_watches);
        if !name.is_empty()
            && let Some(ids) = self.by_name.get(name)
        {
            out.extend_from_slice(ids);
        }
    }

    fn all_watches(&self) -> Vec<WatchId> {
        let mut ids = self.dir_watches.clone();
        for list in self.by_name.values() {
            ids.extend_from_slice(list);
        }
        ids
    }
}

#[derive(Debug)]
struct PendingRename {
    wd: i32,
    dir: Arc<[u8]>,
    name: Vec<u8>,
    cookie: u32,
    watches: Vec<WatchId>,
    deadline: std::time::Instant,
}

#[derive(Debug, Default)]
pub(crate) struct Table {
    watches: HashMap<WatchId, Watch>,
    dirs: HashMap<i32, DirEntry>,
    wd_by_dir: HashMap<Vec<u8>, i32>,
    pending_rename: Option<PendingRename>,
}

impl Table {
    pub(crate) fn is_empty(&self) -> bool {
        self.watches.is_empty()
    }

    pub(crate) fn valid(&self, id: WatchId) -> bool {
        self.watches.contains_key(&id)
    }

    pub(crate) fn is_dir_watch(&self, id: WatchId) -> bool {
        self.watches.get(&id).is_some_and(Watch::is_dir_watch)
    }

    /// Mask needed from `inotify_add_watch`, or `None` when DIR already has
    /// a kernel watch covering CHANGE and ATTRIBUTES.
    pub(crate) fn needed_kernel_mask(&self, dir: &[u8], change: bool, attributes: bool) -> Option<u32> {
        let want = request_mask(change, attributes);
        if let Some(&wd) = self.wd_by_dir.get(dir)
            && let Some(entry) = self.dirs.get(&wd)
            && (entry.kernel_mask & want) == want
        {
            return None;
        }
        Some(want | IN_MASK_ADD)
    }

    pub(crate) fn wd_for_dir(&self, dir: &[u8]) -> Option<i32> {
        self.wd_by_dir.get(dir).copied()
    }

    /// Register SPEC under caller-allocated ID and kernel descriptor WD
    /// (after `inotify_add_watch` succeeded with `added_mask`, or reusing an
    /// existing WD).
    pub(crate) fn add(&mut self, id: WatchId, wd: i32, added_mask: u32, spec: Spec) -> WatchId {
        let (dir_vec, name) = match spec.target {
            Target::File { dir, name } => (dir, Some(name)),
            Target::Directory(dir) => (dir, None),
        };
        let entry = self
            .dirs
            .entry(wd)
            .or_insert_with(|| DirEntry::new(dir_vec.clone(), added_mask));
        entry.kernel_mask |= added_mask;
        if !entry.paths.iter().any(|p| p == &dir_vec) {
            entry.paths.push(dir_vec.clone());
        }
        entry.refcount += 1;
        match &name {
            Some(base) => entry.by_name.entry(base.clone()).or_default().push(id),
            None => entry.dir_watches.push(id),
        }
        self.wd_by_dir.insert(dir_vec.clone(), wd);
        let dir: Arc<[u8]> = Arc::from(dir_vec);
        self.watches.insert(
            id,
            Watch {
                id,
                wd,
                dir,
                name,
                change: spec.change,
                attributes: spec.attributes,
                client: spec.client,
            },
        );
        id
    }

    /// Remove watch ID, returning `(rm_wd, pending_deleted, deadline_changed)`:
    /// the kernel WD to remove when that directory's last watch left, an
    /// already-read pending `moved-from` for ID converted to `deleted` (matching
    /// GNU `file-notify--pending-rename`), and whether the rename deadline was
    /// cleared.
    pub(crate) fn remove(&mut self, id: WatchId) -> (Option<i32>, Option<Delivery>, bool) {
        let mut pending_deleted = None;
        let mut deadline_changed = false;
        if let Some(pending) = &mut self.pending_rename
            && let Some(pos) = pending.watches.iter().position(|&w| w == id)
        {
            pending.watches.swap_remove(pos);
            if let Some(watch) = self.watches.get(&id) {
                pending_deleted = Some(Delivery {
                    id,
                    action: Action::Deleted,
                    file: join_path(&watch.dir, &pending.name),
                    file1: None,
                    client: watch.client,
                });
            }
            if pending.watches.is_empty() {
                self.pending_rename = None;
                deadline_changed = true;
            }
        }
        let rm_wd = self.unlink_watch(id);
        (rm_wd, pending_deleted, deadline_changed)
    }

    /// Snapshot of `(wd, path, kernel_mask)` for every active directory watch,
    /// used to revalidate kernel subscriptions after `IN_Q_OVERFLOW`.
    pub(crate) fn dir_probes(&self) -> Vec<(i32, Vec<u8>, u32)> {
        self.dirs
            .iter()
            .filter_map(|(&wd, entry)| {
                entry.paths.first().map(|p| (wd, p.clone(), entry.kernel_mask))
            })
            .collect()
    }

    /// Stop all watches on directory WD after overflow revalidation finds it
    /// gone or replaced, dropping any queued `Overflow` for those watches.
    pub(crate) fn invalidate_dir(
        &mut self,
        wd: i32,
        need_rm_wd: bool,
        out: &mut Vec<Delivery>,
        rm_wds: &mut Vec<i32>,
    ) {
        let stopped: Vec<WatchId> = self.dirs.get(&wd).map(DirEntry::all_watches).unwrap_or_default();
        out.retain(|d| !(d.action == Action::Overflow && stopped.contains(&d.id)));
        self.route_stopped_dir(wd, need_rm_wd, out, rm_wds);
    }

    /// Next expiry time of a pending rename that still has interested watches.
    pub(crate) fn deadline(&self) -> Option<std::time::Instant> {
        self.pending_rename
            .as_ref()
            .filter(|p| !p.watches.is_empty())
            .map(|p| p.deadline)
    }

    /// Flush an expired pending rename as `deleted` (and `stopped` when it
    /// was the watched file itself).
    pub(crate) fn expire(&mut self, now: std::time::Instant, out: &mut Vec<Delivery>, rm_wds: &mut Vec<i32>) {
        if self.pending_rename.as_ref().is_some_and(|p| now >= p.deadline) {
            self.flush_pending_rename(out, rm_wds);
        }
    }

    /// Route kernel RECORDS at NOW into OUT, collecting any kernel WDs whose
    /// last watch stopped (other than via `IN_IGNORED`) into `rm_wds`.
    pub(crate) fn route(
        &mut self,
        records: &[Record],
        now: std::time::Instant,
        out: &mut Vec<Delivery>,
        rm_wds: &mut Vec<i32>,
    ) {
        let mut scratch = Vec::new();
        for record in records {
            if record.mask & IN_Q_OVERFLOW != 0 {
                self.route_overflow(out);
            }
            if !self.dirs.contains_key(&record.wd) {
                continue;
            }
            self.route_record(record, now, &mut scratch, out, rm_wds);
        }
        self.expire(now, out, rm_wds);
    }

    fn route_overflow(&self, out: &mut Vec<Delivery>) {
        for watch in self.watches.values() {
            if watch.client != Client::Buffer {
                continue;
            }
            if out.iter().any(|d| d.id == watch.id && d.action == Action::Overflow) {
                continue;
            }
            out.push(Delivery {
                id: watch.id,
                action: Action::Overflow,
                file: watch.full_path(),
                file1: None,
                client: Client::Buffer,
            });
        }
    }

    fn route_record(
        &mut self,
        record: &Record,
        now: std::time::Instant,
        scratch: &mut Vec<WatchId>,
        out: &mut Vec<Delivery>,
        rm_wds: &mut Vec<i32>,
    ) {
        let mask = record.mask;
        if mask & IN_CREATE != 0 {
            self.route_simple(record, Action::Created, true, false, scratch, out, rm_wds);
        }
        if mask & IN_MODIFY != 0 {
            self.route_simple(record, Action::Changed, true, false, scratch, out, rm_wds);
        }
        if mask & IN_ATTRIB != 0 {
            self.route_simple(record, Action::AttributeChanged, false, true, scratch, out, rm_wds);
        }
        if mask & IN_DELETE != 0 {
            self.route_simple(record, Action::Deleted, true, false, scratch, out, rm_wds);
        }
        if mask & (IN_DELETE_SELF | IN_MOVE_SELF) != 0 {
            self.route_dir_gone(record.wd, mask & IN_IGNORED == 0, out, rm_wds);
        }
        if mask & IN_MOVED_FROM != 0 {
            self.route_moved_from(record, now, scratch, out, rm_wds);
        }
        if mask & IN_MOVED_TO != 0 {
            self.route_moved_to(record, scratch, out, rm_wds);
        }
        if mask & (IN_UNMOUNT | IN_IGNORED) != 0 {
            self.route_stopped_dir(record.wd, mask & IN_IGNORED == 0, out, rm_wds);
        }
    }

    #[expect(clippy::too_many_arguments, reason = "internal routing helper sharing scratch and output buffers")]
    fn route_simple(
        &mut self,
        record: &Record,
        action: Action,
        need_change: bool,
        need_attrib: bool,
        scratch: &mut Vec<WatchId>,
        out: &mut Vec<Delivery>,
        rm_wds: &mut Vec<i32>,
    ) {
        let Some(entry) = self.dirs.get(&record.wd) else { return };
        entry.matches(&record.name, scratch);
        scratch.retain(|id| {
            self.watches.get(id).is_some_and(|w| {
                (need_change && w.change) || (need_attrib && w.attributes)
            })
        });
        if scratch.is_empty() {
            return;
        }
        self.flush_pending_rename(out, rm_wds);
        let ids = std::mem::take(scratch);
        for id in &ids {
            let Some(watch) = self.watches.get(id) else { continue };
            let file = join_path(&watch.dir, &record.name);
            let client = watch.client;
            let is_dir = watch.is_dir_watch();
            let should_stop = action == Action::Deleted && file == watch.full_path();
            push_delivery(out, Delivery { id: *id, action, file: file.clone(), file1: None, client }, is_dir);
            if should_stop {
                self.stop_watch(*id, file, client, out, rm_wds);
            }
        }
        *scratch = ids;
    }

    fn route_moved_from(
        &mut self,
        record: &Record,
        now: std::time::Instant,
        scratch: &mut Vec<WatchId>,
        out: &mut Vec<Delivery>,
        rm_wds: &mut Vec<i32>,
    ) {
        self.flush_pending_rename(out, rm_wds);
        let Some(entry) = self.dirs.get(&record.wd) else { return };
        entry.matches(&record.name, scratch);
        let watches: Vec<WatchId> = scratch
            .iter()
            .copied()
            .filter(|id| self.watches.get(id).is_some_and(|w| w.change))
            .collect();
        let dir = watches
            .first()
            .and_then(|id| self.watches.get(id))
            .map(|w| Arc::clone(&w.dir))
            .or_else(|| entry.paths.first().map(|p| Arc::from(p.as_slice())))
            .unwrap_or_else(|| Arc::from(&b""[..]));
        self.pending_rename = Some(PendingRename {
            wd: record.wd,
            dir,
            name: record.name.clone(),
            cookie: record.cookie,
            watches,
            deadline: now + RENAME_DEADLINE,
        });
    }

    fn route_moved_to(
        &mut self,
        record: &Record,
        scratch: &mut Vec<WatchId>,
        out: &mut Vec<Delivery>,
        rm_wds: &mut Vec<i32>,
    ) {
        let paired = self
            .pending_rename
            .as_ref()
            .is_some_and(|p| p.cookie == record.cookie);
        if !paired {
            self.route_simple(record, Action::Created, true, false, scratch, out, rm_wds);
            return;
        }
        let Some(mut pending) = self.pending_rename.take() else { return };
        let target_ids = self.matching_change_watches(record.wd, &record.name, scratch);
        let to_dir = self.dir_bytes_for(record.wd, &target_ids, &pending.dir);
        let mut all_ids = std::mem::take(&mut pending.watches);
        for id in target_ids {
            if !all_ids.contains(&id) {
                all_ids.push(id);
            }
        }
        self.deliver_paired_rename(&all_ids, &pending, record, &to_dir, out, rm_wds);
    }

    fn matching_change_watches(&self, wd: i32, name: &[u8], scratch: &mut Vec<WatchId>) -> Vec<WatchId> {
        let Some(entry) = self.dirs.get(&wd) else { return Vec::new() };
        entry.matches(name, scratch);
        scratch
            .iter()
            .copied()
            .filter(|id| self.watches.get(id).is_some_and(|w| w.change))
            .collect()
    }

    fn dir_bytes_for(&self, wd: i32, ids: &[WatchId], fallback: &Arc<[u8]>) -> Arc<[u8]> {
        ids.first()
            .and_then(|id| self.watches.get(id))
            .map(|w| Arc::clone(&w.dir))
            .or_else(|| self.dirs.get(&wd).and_then(|e| e.paths.first()).map(|p| Arc::from(p.as_slice())))
            .unwrap_or_else(|| Arc::clone(fallback))
    }

    fn deliver_paired_rename(
        &mut self,
        ids: &[WatchId],
        pending: &PendingRename,
        record: &Record,
        to_dir: &Arc<[u8]>,
        out: &mut Vec<Delivery>,
        rm_wds: &mut Vec<i32>,
    ) {
        for &id in ids {
            let Some(watch) = self.watches.get(&id) else { continue };
            let from_dir = if watch.wd == pending.wd { &watch.dir } else { &pending.dir };
            let dest_dir = if watch.wd == record.wd { &watch.dir } else { to_dir };
            let from_path = join_path(from_dir, &pending.name);
            let to_path = join_path(dest_dir, &record.name);
            let client = watch.client;
            let is_dir = watch.is_dir_watch();
            let should_stop = from_path == watch.full_path() && !is_backup_name(&to_path);
            push_delivery(
                out,
                Delivery { id, action: Action::Renamed, file: from_path.clone(), file1: Some(to_path), client },
                is_dir,
            );
            if should_stop {
                self.stop_watch(id, from_path, client, out, rm_wds);
            }
        }
    }

    /// Stop every watch under WD when the watched directory itself is deleted
    /// or moved (`IN_DELETE_SELF` / `IN_MOVE_SELF`): directory watches with
    /// `change` receive `Deleted` before `Stopped`, and every file watch under
    /// that directory receives `Stopped` so auto-revert rebinds or polls.
    fn route_dir_gone(&mut self, wd: i32, need_rm_wd: bool, out: &mut Vec<Delivery>, rm_wds: &mut Vec<i32>) {
        if self.pending_rename.as_ref().is_some_and(|p| p.wd == wd) {
            self.flush_pending_rename(out, rm_wds);
        }
        let Some(entry) = self.dirs.remove(&wd) else { return };
        for path in &entry.paths {
            if self.wd_by_dir.get(path) == Some(&wd) {
                self.wd_by_dir.remove(path);
            }
        }
        for id in entry.all_watches() {
            if let Some(watch) = self.watches.remove(&id) {
                let file = watch.full_path();
                if watch.is_dir_watch() && watch.change {
                    out.push(Delivery {
                        id,
                        action: Action::Deleted,
                        file: file.clone(),
                        file1: None,
                        client: watch.client,
                    });
                }
                out.push(Delivery {
                    id,
                    action: Action::Stopped,
                    file,
                    file1: None,
                    client: watch.client,
                });
            }
        }
        if need_rm_wd {
            rm_wds.push(wd);
        }
    }

    fn route_stopped_dir(&mut self, wd: i32, need_rm_wd: bool, out: &mut Vec<Delivery>, rm_wds: &mut Vec<i32>) {
        if self.pending_rename.as_ref().is_some_and(|p| p.wd == wd) {
            self.flush_pending_rename(out, rm_wds);
        }
        let Some(entry) = self.dirs.remove(&wd) else { return };
        for path in &entry.paths {
            if self.wd_by_dir.get(path) == Some(&wd) {
                self.wd_by_dir.remove(path);
            }
        }
        for id in entry.all_watches() {
            if let Some(watch) = self.watches.remove(&id) {
                out.push(Delivery {
                    id,
                    action: Action::Stopped,
                    file: watch.full_path(),
                    file1: None,
                    client: watch.client,
                });
            }
        }
        if need_rm_wd {
            rm_wds.push(wd);
        }
    }

    fn flush_pending_rename(&mut self, out: &mut Vec<Delivery>, rm_wds: &mut Vec<i32>) {
        let Some(pending) = self.pending_rename.take() else { return };
        for id in pending.watches {
            let Some(watch) = self.watches.get(&id) else { continue };
            let file = join_path(&watch.dir, &pending.name);
            let client = watch.client;
            let is_dir = watch.is_dir_watch();
            let should_stop = file == watch.full_path();
            push_delivery(
                out,
                Delivery { id, action: Action::Deleted, file: file.clone(), file1: None, client },
                is_dir,
            );
            if should_stop {
                self.stop_watch(id, file, client, out, rm_wds);
            }
        }
    }

    fn stop_watch(&mut self, id: WatchId, file: Vec<u8>, client: Client, out: &mut Vec<Delivery>, rm_wds: &mut Vec<i32>) {
        if let Some(wd) = self.unlink_watch(id) {
            rm_wds.push(wd);
        }
        out.push(Delivery { id, action: Action::Stopped, file, file1: None, client });
    }

    fn unlink_watch(&mut self, id: WatchId) -> Option<i32> {
        let watch = self.watches.remove(&id)?;
        let entry = self.dirs.get_mut(&watch.wd)?;
        match &watch.name {
            Some(base) => {
                if let Some(list) = entry.by_name.get_mut(base) {
                    list.retain(|&w| w != id);
                    if list.is_empty() {
                        entry.by_name.remove(base);
                    }
                }
            }
            None => entry.dir_watches.retain(|&w| w != id),
        }
        entry.refcount = entry.refcount.saturating_sub(1);
        if entry.refcount == 0 {
            let removed = self.dirs.remove(&watch.wd)?;
            for path in &removed.paths {
                if self.wd_by_dir.get(path) == Some(&watch.wd) {
                    self.wd_by_dir.remove(path);
                }
            }
            Some(watch.wd)
        } else {
            None
        }
    }
}

pub(crate) fn request_mask(change: bool, attributes: bool) -> u32 {
    BASE_MASK | if change { CHANGE_MASK } else { 0 } | if attributes { ATTRIB_MASK } else { 0 }
}

/// Append DELIVERY to OUT, folding redundant non-terminal notifications for
/// [`Client::Buffer`] watches within a single batch.
pub(crate) fn push_delivery(out: &mut Vec<Delivery>, delivery: Delivery, is_dir_watch: bool) {
    if delivery.client == Client::Buffer && can_fold(out, &delivery, is_dir_watch) {
        return;
    }
    out.push(delivery);
}

fn can_fold(out: &[Delivery], delivery: &Delivery, is_dir_watch: bool) -> bool {
    let Some(last) = out.iter().rev().find(|d| d.id == delivery.id) else {
        return false;
    };
    match delivery.action {
        Action::Overflow => last.action == Action::Overflow,
        Action::Changed | Action::AttributeChanged | Action::Created if !is_dir_watch => {
            matches!(last.action, Action::Created | Action::Changed | Action::AttributeChanged)
        }
        Action::Changed | Action::AttributeChanged => last.action == delivery.action,
        _ => false,
    }
}

fn join_path(dir: &[u8], name: &[u8]) -> Vec<u8> {
    if name.is_empty() {
        return dir.to_vec();
    }
    let mut path = Vec::with_capacity(dir.len() + 1 + name.len());
    path.extend_from_slice(dir);
    if !dir.ends_with(b"/") {
        path.push(b'/');
    }
    path.extend_from_slice(name);
    path
}

/// GNU `backup-file-name-p`: default matches names ending in `~`.
fn is_backup_name(path: &[u8]) -> bool {
    path.ends_with(b"~")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn rec(wd: i32, mask: u32, cookie: u32, name: &[u8]) -> Record {
        Record { wd, mask, cookie, name: name.to_vec() }
    }

    fn file_spec(dir: &[u8], name: &[u8], change: bool, attributes: bool, client: Client) -> Spec {
        Spec { target: Target::File { dir: dir.to_vec(), name: name.to_vec() }, change, attributes, client }
    }

    fn dir_spec(dir: &[u8], change: bool, attributes: bool, client: Client) -> Spec {
        Spec { target: Target::Directory(dir.to_vec()), change, attributes, client }
    }

    #[test]
    fn routes_by_name_and_ignores_unwatched_siblings() {
        let mut table = Table::default();
        let w1 = table.add(1, 10, request_mask(true, true), file_spec(b"/d", b"a.txt", true, true, Client::Buffer));
        let w2 = table.add(2, 10, request_mask(true, true), file_spec(b"/d", b"b.txt", true, true, Client::Buffer));
        assert!(table.needed_kernel_mask(b"/d", true, true).is_none());

        let t0 = Instant::now();
        let (mut out, mut rm) = (Vec::new(), Vec::new());
        table.route(&[rec(10, IN_CREATE, 0, b"sib.log"), rec(10, IN_MODIFY, 0, b"sib.log")], t0, &mut out, &mut rm);
        assert!(out.is_empty());
        assert!(rm.is_empty());

        table.route(&[rec(10, IN_MODIFY, 0, b"a.txt")], t0, &mut out, &mut rm);
        assert_eq!(out, vec![Delivery {
            id: w1, action: Action::Changed, file: b"/d/a.txt".to_vec(), file1: None, client: Client::Buffer,
        }]);
        assert!(table.valid(w1) && table.valid(w2));
    }

    #[test]
    fn save_by_temp_file_and_rename_delivers_one_event_to_target() {
        let mut table = Table::default();
        let target = table.add(1, 1, request_mask(true, true), file_spec(b"/d", b"f0.txt", true, true, Client::Buffer));
        for i in 1..50u64 {
            let name = format!("f{i}.txt");
            table.add(i + 1, 1, request_mask(true, true), file_spec(b"/d", name.as_bytes(), true, true, Client::Buffer));
        }

        let t0 = Instant::now();
        let (mut out, mut rm) = (Vec::new(), Vec::new());
        table.route(&[
            rec(1, IN_CREATE, 0, b"f0.txt.tmp"),
            rec(1, IN_MODIFY, 0, b"f0.txt.tmp"),
            rec(1, IN_MOVED_FROM, 77, b"f0.txt.tmp"),
            rec(1, IN_MOVED_TO, 77, b"f0.txt"),
        ], t0, &mut out, &mut rm);

        assert_eq!(out, vec![Delivery {
            id: target,
            action: Action::Renamed,
            file: b"/d/f0.txt.tmp".to_vec(),
            file1: Some(b"/d/f0.txt".to_vec()),
            client: Client::Buffer,
        }]);
        assert!(rm.is_empty());
        assert!(table.valid(target));
        assert!(table.deadline().is_none());
    }

    #[test]
    fn rename_pairs_across_watched_dirs_and_unpaired_sides() {
        let mut table = Table::default();
        let d1 = table.add(1, 1, request_mask(true, false), dir_spec(b"/d1", true, false, Client::Callback));
        let d2 = table.add(2, 2, request_mask(true, false), dir_spec(b"/d2", true, false, Client::Callback));

        let t0 = Instant::now();
        let (mut out, mut rm) = (Vec::new(), Vec::new());
        // Cross-directory paired rename delivers to both watches once.
        table.route(&[rec(1, IN_MOVED_FROM, 5, b"x"), rec(2, IN_MOVED_TO, 5, b"y")], t0, &mut out, &mut rm);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], Delivery {
            id: d1, action: Action::Renamed, file: b"/d1/x".to_vec(), file1: Some(b"/d2/y".to_vec()), client: Client::Callback,
        });
        assert_eq!(out[1], Delivery {
            id: d2, action: Action::Renamed, file: b"/d1/x".to_vec(), file1: Some(b"/d2/y".to_vec()), client: Client::Callback,
        });

        // Unpaired moved-to becomes created.
        out.clear();
        table.route(&[rec(2, IN_MOVED_TO, 6, b"z")], t0, &mut out, &mut rm);
        assert_eq!(out, vec![Delivery {
            id: d2, action: Action::Created, file: b"/d2/z".to_vec(), file1: None, client: Client::Callback,
        }]);

        // Unpaired moved-from expires after RENAME_DEADLINE as deleted.
        out.clear();
        table.route(&[rec(1, IN_MOVED_FROM, 7, b"gone")], t0, &mut out, &mut rm);
        assert!(out.is_empty());
        assert_eq!(table.deadline(), Some(t0 + RENAME_DEADLINE));
        table.expire(t0 + RENAME_DEADLINE, &mut out, &mut rm);
        assert_eq!(out, vec![Delivery {
            id: d1, action: Action::Deleted, file: b"/d1/gone".to_vec(), file1: None, client: Client::Callback,
        }]);
        assert!(table.deadline().is_none());
    }

    #[test]
    fn stop_rule_keeps_backup_rename_and_stops_normal_rename_or_delete() {
        let mut table = Table::default();
        let w = table.add(1, 1, request_mask(true, false), file_spec(b"/d", b"a", true, false, Client::Callback));
        let t0 = Instant::now();
        let (mut out, mut rm) = (Vec::new(), Vec::new());

        // Rename to backup keeps watch alive.
        table.route(&[rec(1, IN_MOVED_FROM, 1, b"a"), rec(1, IN_MOVED_TO, 1, b"a~")], t0, &mut out, &mut rm);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].action, Action::Renamed);
        assert!(table.valid(w));
        assert!(rm.is_empty());

        // Rename to non-backup stops watch and removes directory wd.
        out.clear();
        table.route(&[rec(1, IN_MOVED_FROM, 2, b"a"), rec(1, IN_MOVED_TO, 2, b"b")], t0, &mut out, &mut rm);
        assert_eq!(out.iter().map(|d| d.action).collect::<Vec<_>>(), vec![Action::Renamed, Action::Stopped]);
        assert!(!table.valid(w));
        assert_eq!(rm, vec![1]);
    }

    #[test]
    fn dir_move_self_stops_file_and_dir_watches() {
        let mut table = Table::default();
        let wf = table.add(1, 10, request_mask(true, true), file_spec(b"/d", b"a.txt", true, true, Client::Buffer));
        let wd = table.add(2, 10, request_mask(true, false), dir_spec(b"/d", true, false, Client::Callback));
        let t0 = Instant::now();
        let (mut out, mut rm) = (Vec::new(), Vec::new());

        table.route(&[rec(10, IN_MOVE_SELF, 0, b"")], t0, &mut out, &mut rm);
        assert!(!table.valid(wf));
        assert!(!table.valid(wd));
        assert!(table.is_empty());
        assert_eq!(rm, vec![10]);
        assert!(out.iter().any(|d| d.id == wf && d.action == Action::Stopped && d.file == b"/d/a.txt"));
        assert_eq!(
            out.iter().filter(|d| d.id == wd).map(|d| d.action).collect::<Vec<_>>(),
            vec![Action::Deleted, Action::Stopped]
        );
    }

    #[test]
    fn attribute_only_watch_ignores_delete_and_in_ignored_stops_all() {
        let mut table = Table::default();
        let w_attr = table.add(1, 1, request_mask(false, true), file_spec(b"/d", b"a", false, true, Client::Callback));
        let t0 = Instant::now();
        let (mut out, mut rm) = (Vec::new(), Vec::new());

        table.route(&[rec(1, IN_ATTRIB, 0, b"a"), rec(1, IN_DELETE, 0, b"a")], t0, &mut out, &mut rm);
        assert_eq!(out.iter().map(|d| d.action).collect::<Vec<_>>(), vec![Action::AttributeChanged]);
        assert!(table.valid(w_attr));

        // IN_IGNORED stops all remaining watches without asking to rm_watch.
        out.clear();
        table.route(&[rec(1, IN_IGNORED, 0, b"")], t0, &mut out, &mut rm);
        assert_eq!(out.iter().map(|d| d.action).collect::<Vec<_>>(), vec![Action::Stopped]);
        assert!(!table.valid(w_attr));
        assert!(rm.is_empty());
    }

    #[test]
    fn overflow_emits_rescan_after_earlier_events_and_invalidate_dir_stops_dead() {
        let mut table = Table::default();
        let wf = table.add(1, 1, request_mask(true, true), file_spec(b"/d", b"a", true, true, Client::Buffer));
        let wd = table.add(2, 1, request_mask(true, false), dir_spec(b"/d", true, false, Client::Buffer));
        let wc = table.add(3, 1, request_mask(true, true), file_spec(b"/d", b"a", true, true, Client::Callback));
        let t0 = Instant::now();
        let (mut out, mut rm) = (Vec::new(), Vec::new());

        // Earlier event in the same batch must not suppress Overflow for wf or wd.
        table.route(&[rec(1, IN_MODIFY, 0, b"a"), rec(-1, IN_Q_OVERFLOW, 0, b"")], t0, &mut out, &mut rm);
        assert!(out.iter().any(|d| d.id == wf && d.action == Action::Overflow));
        assert!(out.iter().any(|d| d.id == wd && d.action == Action::Overflow));
        assert!(!out.iter().any(|d| d.id == wc && d.action == Action::Overflow));

        // Folding across queues must keep Overflow even after an earlier Changed.
        let mut queued = vec![Delivery {
            id: wd, action: Action::Changed, file: b"/d/a".to_vec(), file1: None, client: Client::Buffer,
        }];
        push_delivery(
            &mut queued,
            Delivery { id: wd, action: Action::Overflow, file: b"/d".to_vec(), file1: None, client: Client::Buffer },
            true,
        );
        assert_eq!(queued.len(), 2);
        assert_eq!(queued[1].action, Action::Overflow);

        // Invalidating a dead dir after overflow drops its Overflow and emits Stopped for all watches.
        table.invalidate_dir(1, true, &mut out, &mut rm);
        assert!(!table.valid(wf) && !table.valid(wd) && !table.valid(wc));
        assert!(!out.iter().any(|d| d.action == Action::Overflow));
        assert_eq!(out.iter().filter(|d| d.action == Action::Stopped).count(), 3);
        assert_eq!(rm, vec![1]);
    }

    #[test]
    fn remove_cancels_pending_rename_and_refcounts_directory() {
        let mut table = Table::default();
        let w1 = table.add(1, 1, request_mask(true, false), dir_spec(b"/d", true, false, Client::Callback));
        let w2 = table.add(2, 1, request_mask(true, false), file_spec(b"/d", b"x", true, false, Client::Callback));
        let t0 = Instant::now();
        let (mut out, mut rm) = (Vec::new(), Vec::new());

        table.route(&[rec(1, IN_MOVED_FROM, 9, b"y")], t0, &mut out, &mut rm);
        assert!(out.is_empty());
        assert!(table.deadline().is_some());

        let (rm1, pending1, deadline_changed1) = table.remove(w1);
        assert_eq!(rm1, None);
        assert!(deadline_changed1);
        assert!(table.deadline().is_none());
        let pending1 = pending1.expect("pending moved-from flushed as deleted");
        assert_eq!(pending1.action, Action::Deleted);
        assert_eq!(pending1.file, b"/d/y");

        let (rm2, pending2, deadline_changed2) = table.remove(w2);
        assert_eq!(rm2, Some(1));
        assert!(pending2.is_none());
        assert!(!deadline_changed2);
        assert!(table.is_empty());
    }
}
