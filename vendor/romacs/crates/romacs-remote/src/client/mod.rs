//! Client-side remote connection manager, cached filesystem facade, async
//! remote process pipe bridge, and file-watch event queue.
pub mod cache;
pub mod conn;
pub mod ops;
pub mod pty_bridge;
pub mod tailscale;
pub mod transport;

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use romacs_remote_proto::msg::{
    CAP_INOTIFY, ErrorCode, Event, ExecResult, FileAttr, FsInfo, GrepMatch, OpenProbeResult,
    Request, Response, RpcError, SysProcInfo, WatchEventKind,
};
use romacs_remote_proto::path::RemotePath;

use self::cache::{CachedDir, CachedFile};
use self::conn::RemoteConn;

const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct ConnectionSummary {
    pub key: String,
    pub transport: String,
    pub backend: String,
    pub user: String,
    pub home: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub alive: bool,
    pub rtt_us: u64,
    pub rpcs_sent: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
}

#[derive(Debug, Clone)]
pub struct QueuedWatchEvent {
    pub conn_key: String,
    pub watch_id: u64,
    pub path: String,
    pub kind: WatchEventKind,
    pub renamed_to: Option<String>,
}

/// Local pipe ends bridging a remote multiplexed process directly into
/// `romacs-vm`'s normal `subprocess.rs` channel table or `romacs-term` helper.
pub struct RemoteProcBridge {
    pub conn_key: String,
    pub proc_id: u64,
    pub remote_pid: u32,
    pub tty_name: Option<String>,
    pub stdout_read: OwnedFd,
    pub stdin_write: OwnedFd,
    pub stderr_read: Option<OwnedFd>,
}

struct ProcPipeSink {
    stdout_tx: Option<File>,
    stderr_tx: Option<File>,
    exit_status: Option<(Option<i32>, Option<i32>)>,
}

type ProcTable = Arc<Mutex<HashMap<(String, u64), ProcPipeSink>>>;
type WatchQueue = Arc<Mutex<VecDeque<QueuedWatchEvent>>>;

pub struct RemoteManager {
    conns: Mutex<HashMap<String, Arc<RemoteConn>>>,
    procs: ProcTable,
    watches: WatchQueue,
    cache_ttl: Duration,
}

impl Default for RemoteManager {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_TTL)
    }
}

impl RemoteManager {
    pub fn new(cache_ttl: Duration) -> Self {
        Self {
            conns: Mutex::new(HashMap::new()),
            procs: Arc::new(Mutex::new(HashMap::new())),
            watches: Arc::new(Mutex::new(VecDeque::new())),
            cache_ttl,
        }
    }

    pub fn is_connected(&self, remote: &RemotePath) -> bool {
        let key = remote.connection_key();
        self.conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .is_some_and(|c| c.is_alive())
    }

    pub fn get_or_connect(&self, remote: &RemotePath) -> Result<Arc<RemoteConn>, RpcError> {
        let key = remote.connection_key();
        {
            let guard = self.conns.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(conn) = guard.get(&key)
                && conn.is_alive()
            {
                return Ok(Arc::clone(conn));
            }
        }
        let procs = Arc::clone(&self.procs);
        let watches = Arc::clone(&self.watches);
        let key_for_sink = key.clone();
        let sink = Arc::new(move |ev: Event| {
            handle_remote_event(&key_for_sink, ev, &procs, &watches);
        });
        let conn = transport::connect_remote(remote, self.cache_ttl, sink)?;
        self.conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, Arc::clone(&conn));
        Ok(conn)
    }

    pub fn remote_home(&self, remote: &RemotePath) -> Result<String, RpcError> {
        Ok(self.get_or_connect(remote)?.hello.home.clone())
    }

    pub fn disconnect(&self, key: &str) -> bool {
        let removed = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key);
        if let Some(conn) = removed {
            conn.close();
            true
        } else {
            false
        }
    }

    pub fn disconnect_all(&self) -> usize {
        let drained: Vec<_> = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .collect();
        let n = drained.len();
        for (_, conn) in drained {
            conn.close();
        }
        n
    }

    pub fn summaries(&self) -> Vec<ConnectionSummary> {
        let guard = self.conns.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out: Vec<_> = guard
            .values()
            .map(|c| {
                let (hits, misses) = c.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).counters();
                ConnectionSummary {
                    key: c.key.clone(),
                    transport: c.transport_kind.clone(),
                    backend: c.hello.backend.clone(),
                    user: c.hello.user.clone(),
                    home: c.hello.home.clone(),
                    hostname: c.hello.hostname.clone(),
                    os: c.hello.os.clone(),
                    arch: c.hello.arch.clone(),
                    alive: c.is_alive(),
                    rtt_us: c.last_rtt_us.load(Ordering::Relaxed),
                    rpcs_sent: c.rpcs_sent.load(Ordering::Relaxed),
                    cache_hits: hits,
                    cache_misses: misses,
                }
            })
            .collect();
        out.sort_by(|a, b| a.key.cmp(&b.key));
        out
    }

    pub fn invalidate(&self, remote: &RemotePath) {
        let key = remote.connection_key();
        if let Some(conn) = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
        {
            conn.cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .invalidate_path(&remote.localname);
        }
    }

    pub fn stat(&self, remote: &RemotePath, follow: bool) -> Result<Option<FileAttr>, RpcError> {
        let conn = self.get_or_connect(remote)?;
        if let Some(cached) = conn
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_stat(&remote.localname, follow)
        {
            return Ok(cached);
        }
        match conn.call(Request::Stat { path: remote.localname.clone(), follow_links: follow })? {
            Response::Stat(attr) => {
                let mut c = conn.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if conn.hello.capabilities & CAP_INOTIFY != 0 {
                    c.mark_parent_watched(&remote.localname);
                }
                c.put_stat(&remote.localname, follow, attr.clone());
                Ok(attr)
            }
            other => Err(RpcError::new(ErrorCode::Io, format!("unexpected stat reply: {other:?}"))),
        }
    }

    pub fn access(&self, remote: &RemotePath, mode: u8) -> Result<bool, RpcError> {
        let conn = self.get_or_connect(remote)?;
        match conn.call(Request::Access { path: remote.localname.clone(), mode })? {
            Response::Bool(ok) => Ok(ok),
            other => Err(RpcError::new(ErrorCode::Io, format!("unexpected access reply: {other:?}"))),
        }
    }

    pub fn truename(&self, remote: &RemotePath) -> Result<String, RpcError> {
        let conn = self.get_or_connect(remote)?;
        if let Some(cached) = conn
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_truename(&remote.localname)
        {
            return Ok(cached);
        }
        match conn.call(Request::Truename { path: remote.localname.clone() })? {
            Response::Text(t) => {
                conn.cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .put_truename(&remote.localname, t.clone());
                Ok(t)
            }
            other => Err(RpcError::new(ErrorCode::Io, format!("unexpected truename reply: {other:?}"))),
        }
    }

    pub fn open_probe(&self, remote: &RemotePath, find_vc: bool) -> Result<OpenProbeResult, RpcError> {
        let conn = self.get_or_connect(remote)?;
        if let Some(cached) = conn
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_probe(&remote.localname)
        {
            return Ok(cached);
        }
        match conn.call(Request::OpenProbe { path: remote.localname.clone(), find_vc })? {
            Response::OpenProbe(res) => {
                let mut c = conn.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if conn.hello.capabilities & CAP_INOTIFY != 0 {
                    c.mark_parent_watched(&remote.localname);
                }
                c.put_probe(&remote.localname, res.clone());
                Ok(res)
            }
            other => Err(RpcError::new(ErrorCode::Io, format!("unexpected probe reply: {other:?}"))),
        }
    }

    pub fn read_dir(&self, remote: &RemotePath, with_attrs: bool) -> Result<CachedDir, RpcError> {
        let conn = self.get_or_connect(remote)?;
        if let Some(cached) = conn
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_dir(&remote.localname)
            && (!with_attrs || cached.entries.iter().all(|e| e.attr.is_some()))
        {
            return Ok(cached);
        }
        match conn.call(Request::ReadDir { path: remote.localname.clone(), with_attrs, watch: true })? {
            Response::DirListing { entries, uid_names, gid_names, watched } => {
                let listing = CachedDir { entries, uid_names, gid_names, watched };
                conn.cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .put_dir(&remote.localname, listing.clone());
                Ok(listing)
            }
            other => Err(RpcError::new(ErrorCode::Io, format!("unexpected dir reply: {other:?}"))),
        }
    }

    pub fn read_file(
        &self,
        remote: &RemotePath,
        offset: u64,
        max_bytes: Option<u64>,
    ) -> Result<(Vec<u8>, u64, i64, u32), RpcError> {
        let conn = self.get_or_connect(remote)?;
        let full_read = offset == 0 && max_bytes.is_none();
        let has_inotify = conn.hello.capabilities & CAP_INOTIFY != 0;
        let stale = if full_read {
            let guard = conn.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(f) = guard.get_file_fresh(&remote.localname) {
                return Ok((f.data, f.total_size, f.mtime_sec, f.mtime_nsec));
            }
            guard.get_file_stale(&remote.localname)
        } else {
            None
        };
        let if_hash = stale.as_ref().map(|f| f.sha256.clone());
        match conn.call(Request::ReadFile {
            path: remote.localname.clone(),
            offset,
            max_bytes,
            if_hash_differs: if_hash,
        })? {
            Response::FileData { data, total_size, mtime_sec, mtime_nsec, sha256, unchanged } => {
                let bytes = if unchanged {
                    stale.map_or(data, |f| f.data)
                } else {
                    data
                };
                if full_read {
                    let cached = CachedFile { data: bytes.clone(), total_size, mtime_sec, mtime_nsec, sha256 };
                    conn.cache
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .put_file(&remote.localname, cached, has_inotify);
                }
                Ok((bytes, total_size, mtime_sec, mtime_nsec))
            }
            other => Err(RpcError::new(ErrorCode::Io, format!("unexpected read reply: {other:?}"))),
        }
    }

    pub fn write_file(
        &self,
        remote: &RemotePath,
        data: Vec<u8>,
        offset: Option<u64>,
        append: bool,
        atomic: bool,
        mode: Option<u32>,
    ) -> Result<(u64, Option<FileAttr>), RpcError> {
        let conn = self.get_or_connect(remote)?;
        let resp = conn.call(Request::WriteFile {
            path: remote.localname.clone(),
            data,
            offset,
            append,
            atomic,
            mode,
        })?;
        conn.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .invalidate_path(&remote.localname);
        match resp {
            Response::WriteOk { written, attr } => {
                if let Some(ref a) = attr {
                    conn.cache
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .put_stat(&remote.localname, false, Some(a.clone()));
                }
                Ok((written, attr))
            }
            other => Err(RpcError::new(ErrorCode::Io, format!("unexpected write reply: {other:?}"))),
        }
    }

    pub fn exec_sync<F>(
        &self,
        remote: &RemotePath,
        program: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        stdin: Option<Vec<u8>>,
        capture_stdout: bool,
        capture_stderr: bool,
        poll_quit: F,
    ) -> Result<ExecResult, RpcError>
    where
        F: FnMut() -> bool,
    {
        let conn = self.get_or_connect(remote)?;
        let cwd = if remote.localname.is_empty() { conn.hello.home.clone() } else { remote.localname.clone() };
        match conn.call_quittable(
            Request::Exec { program, args, cwd, env, stdin, capture_stdout, capture_stderr },
            Duration::from_mins(5),
            poll_quit,
        )? {
            Response::Exec(res) => Ok(res),
            other => Err(RpcError::new(ErrorCode::Io, format!("unexpected exec reply: {other:?}"))),
        }
    }

    /// Spawn a multiplexed remote process (pipe or PTY) and return local OS pipe
    /// descriptors so `romacs-vm` or `romacs-term` can read/write it natively.
    pub fn spawn_process(
        &self,
        remote: &RemotePath,
        program: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        pty: Option<(u16, u16)>,
        separate_stderr: bool,
    ) -> Result<RemoteProcBridge, RpcError> {
        let conn = self.get_or_connect(remote)?;
        let cwd = if remote.localname.is_empty() { conn.hello.home.clone() } else { remote.localname.clone() };
        let (proc_id, remote_pid, tty_name) = match conn.call(Request::ProcSpawn {
            program, args, cwd, env, pty, separate_stderr,
        })? {
            Response::ProcSpawned { proc_id, pid, tty_name } => (proc_id, pid, tty_name),
            other => return Err(RpcError::new(ErrorCode::Io, format!("unexpected spawn reply: {other:?}"))),
        };
        let (out_r, out_w) = make_cloexec_pipe()?;
        let (in_r, in_w) = make_cloexec_pipe()?;
        let (err_r, err_w) = if separate_stderr {
            let (r, w) = make_cloexec_pipe()?;
            (Some(r), Some(File::from(w)))
        } else {
            (None, None)
        };
        let conn_key = conn.key.clone();
        self.procs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                (conn_key.clone(), proc_id),
                ProcPipeSink { stdout_tx: Some(File::from(out_w)), stderr_tx: err_w, exit_status: None },
            );
        spawn_stdin_forwarder(Arc::clone(&conn), proc_id, in_r);
        Ok(RemoteProcBridge {
            conn_key, proc_id, remote_pid, tty_name, stdout_read: out_r, stdin_write: in_w, stderr_read: err_r,
        })
    }

    pub fn signal_process(&self, conn_key: &str, proc_id: u64, sig: i32) -> Result<(), RpcError> {
        let conn = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(conn_key)
            .cloned()
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, "remote connection not found"))?;
        conn.fire_and_forget(Request::ProcSignal { proc_id, signal: sig })
    }

    pub fn resize_process(&self, conn_key: &str, proc_id: u64, cols: u16, rows: u16) -> Result<(), RpcError> {
        let conn = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(conn_key)
            .cloned()
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, "remote connection not found"))?;
        conn.fire_and_forget(Request::ProcResize { proc_id, cols, rows })
    }

    pub fn take_proc_exit(&self, conn_key: &str, proc_id: u64) -> Option<(Option<i32>, Option<i32>)> {
        let mut guard = self.procs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (conn_key.to_owned(), proc_id);
        let done = guard.get(&key).and_then(|s| s.exit_status);
        if done.is_some() {
            guard.remove(&key);
        }
        done
    }

    pub fn drain_watch_events(&self) -> Vec<QueuedWatchEvent> {
        self.watches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
            .collect()
    }

    pub fn statvfs(&self, remote: &RemotePath) -> Result<FsInfo, RpcError> {
        let conn = self.get_or_connect(remote)?;
        match conn.call(Request::StatVfs { path: remote.localname.clone() })? {
            Response::FsInfo(info) => Ok(info),
            other => Err(RpcError::new(ErrorCode::Io, format!("unexpected statvfs reply: {other:?}"))),
        }
    }

    pub fn project_files(&self, remote: &RemotePath, ignores: Vec<String>, max_entries: u32) -> Result<Vec<String>, RpcError> {
        let conn = self.get_or_connect(remote)?;
        match conn.call(Request::ProjectFiles { root: remote.localname.clone(), ignores, max_entries })? {
            Response::TextList(files) => Ok(files),
            other => Err(RpcError::new(ErrorCode::Io, format!("unexpected project_files reply: {other:?}"))),
        }
    }

    pub fn grep(&self, remote: &RemotePath, pattern: String, case_insensitive: bool, max_matches: u32) -> Result<Vec<GrepMatch>, RpcError> {
        let conn = self.get_or_connect(remote)?;
        match conn.call(Request::Grep { root: remote.localname.clone(), pattern, case_insensitive, max_matches })? {
            Response::GrepMatches(matches) => Ok(matches),
            other => Err(RpcError::new(ErrorCode::Io, format!("unexpected grep reply: {other:?}"))),
        }
    }

    pub fn system_processes(&self, remote: &RemotePath) -> Result<Vec<SysProcInfo>, RpcError> {
        let conn = self.get_or_connect(remote)?;
        match conn.call(Request::SystemProcesses)? {
            Response::SysProcs(procs) => Ok(procs),
            other => Err(RpcError::new(ErrorCode::Io, format!("unexpected sysprocs reply: {other:?}"))),
        }
    }
}

#[cfg(target_os = "linux")]
fn make_cloexec_pipe() -> Result<(OwnedFd, OwnedFd), RpcError> {
    rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
        .map_err(|e| RpcError::from_io(&io::Error::from(e)))
}

/// macOS has no pipe2: pipe(2), then close-on-exec on both ends. A fork on
/// another thread in between can inherit them.
#[cfg(not(target_os = "linux"))]
fn make_cloexec_pipe() -> Result<(OwnedFd, OwnedFd), RpcError> {
    let ends = rustix::pipe::pipe().and_then(|(r, w)| {
        rustix::io::fcntl_setfd(&r, rustix::io::FdFlags::CLOEXEC)?;
        rustix::io::fcntl_setfd(&w, rustix::io::FdFlags::CLOEXEC)?;
        Ok((r, w))
    });
    ends.map_err(|e| RpcError::from_io(&io::Error::from(e)))
}

fn spawn_stdin_forwarder(conn: Arc<RemoteConn>, proc_id: u64, in_r: OwnedFd) {
    let _ = thread::Builder::new().name(format!("romacs-rpin-{proc_id}")).spawn(move || {
        let mut reader = File::from(in_r);
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => {
                    let _ = conn.fire_and_forget(Request::ProcInput { proc_id, data: Vec::new(), eof: true });
                    break;
                }
                Ok(n) => {
                    if conn.fire_and_forget(Request::ProcInput { proc_id, data: buf[..n].to_vec(), eof: false }).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
}

fn handle_remote_event(conn_key: &str, ev: Event, procs: &ProcTable, watches: &WatchQueue) {
    match ev {
        Event::ProcOutput { proc_id, stderr, data } => {
            let mut guard = procs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(sink) = guard.get_mut(&(conn_key.to_owned(), proc_id)) {
                let target = if stderr { sink.stderr_tx.as_mut().or(sink.stdout_tx.as_mut()) } else { sink.stdout_tx.as_mut() };
                if let Some(file) = target {
                    let _ = file.write_all(&data);
                }
            }
        }
        Event::ProcExit { proc_id, exit_code, signal } => {
            let mut guard = procs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(sink) = guard.get_mut(&(conn_key.to_owned(), proc_id)) {
                sink.stdout_tx = None;
                sink.stderr_tx = None;
                sink.exit_status = Some((exit_code, signal));
            }
        }
        Event::WatchEvent { watch_id, path, kind, renamed_to } => {
            watches
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push_back(QueuedWatchEvent {
                    conn_key: conn_key.to_owned(),
                    watch_id,
                    path,
                    kind,
                    renamed_to,
                });
        }
        Event::CacheInvalidate { .. } | Event::PtyDetached { .. } => {}
    }
}
