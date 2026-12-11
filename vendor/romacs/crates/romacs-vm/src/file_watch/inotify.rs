//! Host-edge inotify watcher thread behind [`FileWatch`].
//!
//! One background thread (`romacs-file-watch`) polls the dedicated inotify
//! descriptor and owns the 0.1 s rename deadline, routing records through
//! [`Table`] and waking main via an eventfd only when deliveries are ready.
//! `add`, `remove` and `valid` run synchronously on main under the table's
//! lock so `file-notify-add-watch` and `file-notify-valid-p` answer at once.
use super::table::{Delivery, IN_Q_OVERFLOW, Spec, Table, WatchId, push_delivery};
use crate::prim::inotify_records as records;
use std::ffi::CString;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

struct Shared {
    inotify: OwnedFd,
    table: Table,
    deliveries: Vec<Delivery>,
    main_wake_tx: std::fs::File,
}

struct State {
    // CELL(Plain)
    inner: Mutex<Shared>,
    has_deliveries: AtomicBool,
    has_watches: AtomicBool,
    stop: AtomicBool,
}

impl State {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

struct Worker {
    state: Arc<State>,
    main_wake: std::fs::File,
    ctrl_wake: std::fs::File,
    thread: Option<JoinHandle<()>>,
}

/// Native file-watch instance for `filenotify.el` and `autorevert.el`, kept
/// apart from the raw `inotify-*` descriptor on `Vm`.
pub(crate) struct FileWatch {
    next_id: WatchId,
    worker: Option<Worker>,
}

impl Default for FileWatch {
    fn default() -> Self {
        Self { next_id: 1, worker: None }
    }
}

impl FileWatch {
    /// True when no watcher thread or OS descriptor is held (image capture).
    pub(crate) fn is_empty(&self) -> bool {
        self.worker.is_none()
    }

    /// True while at least one watch is active or a delivery waits for main.
    pub(crate) fn is_watching(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| {
            w.state.has_watches.load(Ordering::Acquire)
                || w.state.has_deliveries.load(Ordering::Acquire)
        })
    }

    /// One atomic load: whether routed deliveries are waiting for main.
    pub(crate) fn has_deliveries(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|w| w.state.has_deliveries.load(Ordering::Acquire))
    }

    /// Eventfd readable while deliveries wait for main, for keyboard waits.
    pub(crate) fn wake_fd(&self) -> Option<RawFd> {
        self.worker.as_ref().map(|w| w.main_wake.as_raw_fd())
    }

    /// Synchronously register SPEC on main, starting the watcher thread on
    /// the first watch. IDs are allocated monotonically for the VM's lifetime
    /// so stopped descriptors can never alias later watches after a restart.
    pub(crate) fn add(&mut self, spec: Spec) -> io::Result<WatchId> {
        let dir_cstr = CString::new(spec.target.dir())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "file name contains NUL"))?;
        self.ensure_worker()?;
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).unwrap_or(1);
        let result = {
            let Some(worker) = self.worker.as_ref() else {
                return Err(io::Error::other("file-watch worker unavailable"));
            };
            let mut shared = worker.state.lock();
            if let Some(mask) = shared.table.needed_kernel_mask(spec.target.dir(), spec.change, spec.attributes) {
                match crate::host::inotify_add_watch(shared.inotify.as_fd(), &dir_cstr, mask) {
                    Ok(wd) => {
                        let id = shared.table.add(id, wd, mask, spec);
                        worker.state.has_watches.store(true, Ordering::Release);
                        Ok(id)
                    }
                    Err(e) => Err((e, shared.table.is_empty() && shared.deliveries.is_empty())),
                }
            } else {
                let Some(wd) = shared.table.wd_for_dir(spec.target.dir()) else {
                    return Err(io::Error::other("missing cached watch descriptor"));
                };
                let id = shared.table.add(id, wd, 0, spec);
                worker.state.has_watches.store(true, Ordering::Release);
                Ok(id)
            }
        };
        match result {
            Ok(id) => Ok(id),
            Err((e, stop)) => {
                if stop {
                    self.stop_worker();
                }
                Err(e)
            }
        }
    }

    /// Synchronously remove watch ID, cancelling any undelivered ordinary
    /// events queued for ID without reading from inotify on main. Returns an
    /// already-read pending `moved-from` for ID as `deleted` (matching GNU's
    /// `file-notify--pending-rename`), and wakes the reader thread if
    /// registration changes cleared its rename deadline.
    pub(crate) fn remove(&mut self, id: WatchId) -> Option<Delivery> {
        let worker = self.worker.as_ref()?;
        let (pending_deleted, should_stop, wake_reader) = {
            let mut shared = worker.state.lock();
            shared.deliveries.retain(|d| d.id != id);
            let (rm_wd, pending_deleted, deadline_changed) = shared.table.remove(id);
            if let Some(wd) = rm_wd {
                let _ = crate::host::inotify_rm_watch(shared.inotify.as_fd(), wd);
            }
            if shared.deliveries.is_empty() {
                worker.state.has_deliveries.store(false, Ordering::Release);
                drain_eventfd(&worker.main_wake);
            }
            let empty_table = shared.table.is_empty();
            worker.state.has_watches.store(!empty_table, Ordering::Release);
            let stop = empty_table && shared.deliveries.is_empty();
            (pending_deleted, stop, !stop && deadline_changed)
        };
        if wake_reader {
            signal_eventfd(&worker.ctrl_wake);
        }
        if should_stop {
            self.stop_worker();
        }
        pending_deleted
    }

    /// Synchronously answer whether ID is currently watched.
    pub(crate) fn valid(&self, id: WatchId) -> bool {
        self.worker.as_ref().is_some_and(|w| w.state.lock().table.valid(id))
    }

    /// Take all routed deliveries queued by the watcher thread, shutting
    /// the thread down if no watches remain.
    pub(crate) fn take_deliveries(&mut self) -> Vec<Delivery> {
        if !self.has_deliveries() {
            return Vec::new();
        }
        let Some(worker) = self.worker.as_ref() else {
            return Vec::new();
        };
        let (deliveries, should_stop) = {
            let mut shared = worker.state.lock();
            let deliveries = std::mem::take(&mut shared.deliveries);
            worker.state.has_deliveries.store(false, Ordering::Release);
            drain_eventfd(&worker.main_wake);
            let empty_table = shared.table.is_empty();
            worker.state.has_watches.store(!empty_table, Ordering::Release);
            (deliveries, empty_table)
        };
        if should_stop {
            self.stop_worker();
        }
        deliveries
    }

    fn ensure_worker(&mut self) -> io::Result<()> {
        if self.worker.is_some() {
            return Ok(());
        }
        let inotify = crate::host::inotify_init()?;
        let inotify_raw = inotify.as_raw_fd();
        // Each an eventfd and its duplicate (`host::wake_pair`).
        let (main_wake, main_wake_tx) = crate::host::wake_pair()?;
        let (main_wake, main_wake_tx) = (std::fs::File::from(main_wake), std::fs::File::from(main_wake_tx));
        let (ctrl_read, ctrl_wake) = crate::host::wake_pair()?;
        let (ctrl_read, ctrl_wake) = (std::fs::File::from(ctrl_read), std::fs::File::from(ctrl_wake));
        let state = Arc::new(State {
            inner: Mutex::new(Shared {
                inotify,
                table: Table::default(),
                deliveries: Vec::new(),
                main_wake_tx,
            }),
            has_deliveries: AtomicBool::new(false),
            has_watches: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });
        let thread_state = Arc::clone(&state);
        // HOST(pure): starts a thread of this process, no outside resource (rule 5)
        let thread = std::thread::Builder::new().name("romacs-file-watch".into()).stack_size(128 * 1024).spawn(move || watch_loop(&thread_state, inotify_raw, &ctrl_read))?;
        self.worker = Some(Worker { state, main_wake, ctrl_wake, thread: Some(thread) });
        Ok(())
    }

    fn stop_worker(&mut self) {
        let Some(mut worker) = self.worker.take() else { return };
        worker.state.stop.store(true, Ordering::Release);
        signal_eventfd(&worker.ctrl_wake);
        if let Some(thread) = worker.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for FileWatch {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

fn watch_loop(state: &State, inotify_raw: RawFd, ctrl_read: &std::fs::File) {
    let fds = [(inotify_raw, libc::POLLIN), (ctrl_read.as_raw_fd(), libc::POLLIN)];
    loop {
        if state.stop.load(Ordering::Acquire) {
            return;
        }
        let timeout = {
            let shared = state.lock();
            shared
                .table
                .deadline()
                .map(|d| d.saturating_duration_since(crate::host::monotonic()))
        };
        let Ok(revents) = crate::subprocess::poll(&fds, timeout) else {
            return;
        };
        if state.stop.load(Ordering::Acquire) {
            return;
        }
        if revents[1] != 0 {
            drain_eventfd(ctrl_read);
        }
        let mut shared = state.lock();
        drain_locked(&mut shared, state, revents[0] != 0);
    }
}

fn drain_locked(shared: &mut Shared, state: &State, readable: bool) {
    let now = crate::host::monotonic();
    let mut out = Vec::new();
    let mut rm_wds = Vec::new();
    let mut saw_overflow = false;
    if readable && let Ok(bytes) = crate::host::inotify_read(shared.inotify.as_fd()) {
        if bytes.is_empty() {
            shared.table.expire(now, &mut out, &mut rm_wds);
        } else {
            let recs = records(&bytes);
            saw_overflow = recs.iter().any(|r| r.mask & IN_Q_OVERFLOW != 0);
            shared.table.route(&recs, now, &mut out, &mut rm_wds);
        }
    } else {
        shared.table.expire(now, &mut out, &mut rm_wds);
    }
    if saw_overflow {
        revalidate_dirs(shared, &mut out, &mut rm_wds);
    }
    for wd in rm_wds {
        let _ = crate::host::inotify_rm_watch(shared.inotify.as_fd(), wd);
    }
    state.has_watches.store(!shared.table.is_empty(), Ordering::Release);
    if !out.is_empty() {
        for delivery in out {
            let is_dir = shared.table.is_dir_watch(delivery.id);
            push_delivery(&mut shared.deliveries, delivery, is_dir);
        }
        state.has_deliveries.store(true, Ordering::Release);
        signal_eventfd(&shared.main_wake_tx);
    }
}

/// After `IN_Q_OVERFLOW` (which may have dropped `IN_IGNORED` or
/// `IN_MOVE_SELF`), probe every watched directory to confirm its kernel WD
/// still refers to the same directory inode at its registered path.
fn revalidate_dirs(shared: &mut Shared, out: &mut Vec<Delivery>, rm_wds: &mut Vec<i32>) {
    for (wd, dir_bytes, mask) in shared.table.dir_probes() {
        let Ok(dir_cstr) = CString::new(dir_bytes) else {
            shared.table.invalidate_dir(wd, true, out, rm_wds);
            continue;
        };
        match crate::host::inotify_add_watch(shared.inotify.as_fd(), &dir_cstr, mask) {
            Ok(got) if got == wd => {}
            Ok(got) => {
                let _ = crate::host::inotify_rm_watch(shared.inotify.as_fd(), got);
                shared.table.invalidate_dir(wd, true, out, rm_wds);
            }
            Err(_) => {
                shared.table.invalidate_dir(wd, true, out, rm_wds);
            }
        }
    }
}

fn signal_eventfd(fd: &std::fs::File) {
    let _ = (&*fd).write(&1u64.to_ne_bytes());
}

fn drain_eventfd(fd: &std::fs::File) {
    let _ = (&*fd).read(&mut [0u8; 8]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_watch::table::{Action, Client, Target};
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn watch_ids_never_recycle_across_worker_restarts() {
        let dir = std::env::temp_dir().join(format!("romacs-fw-id-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir_bytes = dir.as_os_str().as_bytes().to_vec();
        let spec = || Spec {
            target: Target::Directory(dir_bytes.clone()),
            change: true,
            attributes: false,
            client: Client::Callback,
        };
        let mut fw = FileWatch::default();
        let id1 = fw.add(spec()).unwrap();
        fw.remove(id1);
        assert!(fw.is_empty(), "worker stops when last watch leaves");

        let id2 = fw.add(spec()).unwrap();
        assert!(id2 > id1, "replacement watch must get a fresh VM-lifetime ID");
        // Removing the stale stopped ID must not touch the new watch.
        fw.remove(id1);
        assert!(fw.valid(id2));
        fw.remove(id2);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn overflow_revalidation_invalidates_replaced_directory() {
        let base = std::env::temp_dir().join(format!("romacs-fw-ovf-{}", std::process::id()));
        let watched = base.join("d");
        let moved = base.join("d-moved");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&watched).unwrap();
        let dir_bytes = watched.as_os_str().as_bytes().to_vec();

        let mut fw = FileWatch::default();
        let id = fw
            .add(Spec {
                target: Target::Directory(dir_bytes),
                change: true,
                attributes: false,
                client: Client::Buffer,
            })
            .unwrap();
        // Hold the shared lock while replacing the directory so the reader
        // thread does not consume IN_MOVE_SELF first, simulating a lost
        // IN_MOVE_SELF / IN_IGNORED during IN_Q_OVERFLOW.
        let mut out = Vec::new();
        let mut rm_wds = Vec::new();
        {
            let worker = fw.worker.as_ref().unwrap();
            let mut shared = worker.state.lock();
            std::fs::rename(&watched, &moved).unwrap();
            std::fs::create_dir_all(&watched).unwrap();
            revalidate_dirs(&mut shared, &mut out, &mut rm_wds);
            for wd in &rm_wds {
                let _ = crate::host::inotify_rm_watch(shared.inotify.as_fd(), *wd);
            }
        }
        assert!(!fw.valid(id), "replaced directory watch must be invalidated");
        assert!(out.iter().any(|d| d.id == id && d.action == Action::Stopped));
        let _ = std::fs::remove_dir_all(&base);
    }
}
