//! Native Linux `inotify` watcher pushing both `WatchEvent` and
//! `CacheInvalidate` events to the client.
use std::collections::HashMap;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use crossbeam_channel::Sender;
use romacs_remote_proto::msg::{Event, Frame, RpcError, WatchEventKind};
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, Reader, WatchFlags};

struct WatchEntry {
    id: u64,
    wd: i32,
    path: PathBuf,
    is_cache_watch: bool,
}

pub struct Watcher {
    fd: Arc<OwnedFd>,
    next_id: AtomicU64,
    stop: Arc<AtomicBool>,
    entries: Arc<Mutex<HashMap<u64, WatchEntry>>>,
    by_wd: Arc<Mutex<HashMap<i32, Vec<u64>>>>,
    cache_dirs: Arc<Mutex<HashMap<PathBuf, u64>>>,
}

impl Watcher {
    pub fn start(tx: Sender<Frame>) -> Result<Self, RpcError> {
        let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)
            .map_err(|e| RpcError::from_io(&std::io::Error::from(e)))?;
        let fd = Arc::new(fd);
        let stop = Arc::new(AtomicBool::new(false));
        let entries = Arc::new(Mutex::new(HashMap::new()));
        let by_wd = Arc::new(Mutex::new(HashMap::new()));
        let cache_dirs = Arc::new(Mutex::new(HashMap::new()));

        let t_fd = Arc::clone(&fd);
        let t_stop = Arc::clone(&stop);
        let t_entries = Arc::clone(&entries);
        let t_by_wd = Arc::clone(&by_wd);
        let _ = thread::Builder::new()
            .name("romacs-remote-watch".into())
            .spawn(move || watch_loop(&t_fd, &t_stop, &t_entries, &t_by_wd, &tx));

        Ok(Self { fd, next_id: AtomicU64::new(1), stop, entries, by_wd, cache_dirs })
    }

    pub fn add_watch(&self, path: &Path, watch_attributes: bool) -> Result<u64, RpcError> {
        let mut flags = WatchFlags::CREATE
            | WatchFlags::DELETE
            | WatchFlags::DELETE_SELF
            | WatchFlags::MODIFY
            | WatchFlags::CLOSE_WRITE
            | WatchFlags::MOVED_FROM
            | WatchFlags::MOVED_TO
            | WatchFlags::MOVE_SELF;
        if watch_attributes {
            flags |= WatchFlags::ATTRIB;
        }
        let wd = inotify::add_watch(self.fd.as_fd(), path, flags)
            .map_err(|e| RpcError::from_io(&std::io::Error::from(e)))?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let entry = WatchEntry { id, wd, path: path.to_path_buf(), is_cache_watch: false };
        self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(id, entry);
        self.by_wd
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(wd)
            .or_default()
            .push(id);
        Ok(id)
    }

    /// Ensure `dir` is watched for push cache invalidation (idempotent).
    pub fn watch_dir_for_cache(&self, dir: &Path) -> bool {
        {
            let dirs = self.cache_dirs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if dirs.contains_key(dir) {
                return true;
            }
            if dirs.len() >= 256 {
                return false;
            }
        }
        let flags = WatchFlags::CREATE
            | WatchFlags::DELETE
            | WatchFlags::DELETE_SELF
            | WatchFlags::MODIFY
            | WatchFlags::CLOSE_WRITE
            | WatchFlags::MOVED_FROM
            | WatchFlags::MOVED_TO
            | WatchFlags::ATTRIB;
        let Ok(wd) = inotify::add_watch(self.fd.as_fd(), dir, flags) else {
            return false;
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let entry = WatchEntry { id, wd, path: dir.to_path_buf(), is_cache_watch: true };
        self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(id, entry);
        self.by_wd
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(wd)
            .or_default()
            .push(id);
        self.cache_dirs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(dir.to_path_buf(), id);
        true
    }

    pub fn remove_watch(&self, watch_id: u64) -> Result<(), RpcError> {
        let entry = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&watch_id);
        let Some(entry) = entry else { return Ok(()) };
        let remove_wd = {
            let mut map = self.by_wd.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(ids) = map.get_mut(&entry.wd) {
                ids.retain(|&id| id != watch_id);
                if ids.is_empty() {
                    map.remove(&entry.wd);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if remove_wd {
            let _ = inotify::remove_watch(self.fd.as_fd(), entry.wd);
        }
        Ok(())
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn watch_loop(
    fd: &OwnedFd,
    stop: &AtomicBool,
    entries: &Mutex<HashMap<u64, WatchEntry>>,
    by_wd: &Mutex<HashMap<i32, Vec<u64>>>,
    tx: &Sender<Frame>,
) {
    let mut raw = [const { MaybeUninit::<u8>::uninit() }; 4096];
    while !stop.load(Ordering::Relaxed) {
        let mut pfds = [rustix::event::PollFd::new(fd, rustix::event::PollFlags::IN)];
        let timeout = rustix::event::Timespec { tv_sec: 0, tv_nsec: 100_000_000 };
        match rustix::event::poll(&mut pfds, Some(&timeout)) {
            Ok(0) => continue,
            Ok(_) => {}
            Err(_) => break,
        }
        let mut reader = Reader::new(fd.as_fd(), &mut raw);
        let mut invalidations = Vec::new();
        while let Ok(ev) = reader.next() {
            let wd = ev.wd();
            let flags = ev.events();
            let name = ev.file_name().map(|c| c.to_string_lossy().into_owned());
            dispatch_inotify_event(wd, flags, name.as_deref(), entries, by_wd, tx, &mut invalidations);
        }
        if !invalidations.is_empty() && tx.send(Frame::Event(Event::CacheInvalidate { paths: invalidations })).is_err() {
            break;
        }
    }
}

fn map_kind(flags: ReadFlags) -> Option<WatchEventKind> {
    if flags.contains(ReadFlags::CREATE) || flags.contains(ReadFlags::MOVED_TO) {
        Some(WatchEventKind::Created)
    } else if flags.contains(ReadFlags::DELETE) || flags.contains(ReadFlags::DELETE_SELF) || flags.contains(ReadFlags::MOVED_FROM) {
        Some(WatchEventKind::Deleted)
    } else if flags.contains(ReadFlags::MODIFY) || flags.contains(ReadFlags::CLOSE_WRITE) {
        Some(WatchEventKind::Changed)
    } else if flags.contains(ReadFlags::ATTRIB) {
        Some(WatchEventKind::AttributeChanged)
    } else if flags.contains(ReadFlags::IGNORED) {
        Some(WatchEventKind::Stopped)
    } else {
        None
    }
}

fn dispatch_inotify_event(
    wd: i32,
    flags: ReadFlags,
    name: Option<&str>,
    entries: &Mutex<HashMap<u64, WatchEntry>>,
    by_wd: &Mutex<HashMap<i32, Vec<u64>>>,
    tx: &Sender<Frame>,
    invalidations: &mut Vec<String>,
) {
    let ids = {
        let map = by_wd.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        map.get(&wd).cloned().unwrap_or_default()
    };
    let Some(kind) = map_kind(flags) else { return };
    let guard = entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    for id in ids {
        let Some(entry) = guard.get(&id) else { continue };
        let full = match name {
            Some(n) if !n.is_empty() => entry.path.join(n).to_string_lossy().into_owned(),
            _ => entry.path.to_string_lossy().into_owned(),
        };
        if entry.is_cache_watch {
            invalidations.push(entry.path.to_string_lossy().into_owned());
            invalidations.push(full);
        } else {
            let _ = tx.send(Frame::Event(Event::WatchEvent {
                watch_id: entry.id,
                path: full,
                kind,
                renamed_to: None,
            }));
        }
    }
}
