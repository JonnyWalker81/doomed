//! Remote agent server session: multiplexed request dispatcher over any
//! `Read + Write` transport.
pub mod daemon;
pub mod fs;
pub mod proc;
pub mod pty;
pub mod watch;

use std::collections::HashMap;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use crossbeam_channel::{Receiver, Sender, unbounded};
use romacs_remote_proto::frame::{
    Codec, PROTOCOL_VERSION, read_frame_with_hint, read_handshake, write_frame_opts,
    write_handshake,
};
use romacs_remote_proto::msg::{
    CAP_COMPACT_FS, CAP_DAEMON_PERSIST, CAP_GREP, CAP_INOTIFY, CAP_PERSISTENT_PTY, CAP_PTY,
    CAP_TAILSCALE_DIRECT, ErrorCode, Frame, HelloOk, Request, Response, RpcError,
};

use self::fs::IdNames;
use self::proc::ProcManager;
use self::pty::{OpenSpec, PtyRegistry, is_persistent_id};
use self::watch::Watcher;

struct SessionCtx {
    ids: IdNames,
    procs: ProcManager,
    /// The daemon's persistent PTYs; `None` for a one-shot `stdio` session.
    ptys: Option<Arc<PtyRegistry>>,
    session: u64,
    watcher: Option<Watcher>,
    tx: Sender<Frame>,
    in_flight: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    daemon_epoch: u64,
}

/// Serve one remote client over `reader` and `writer` until EOF or error.
pub fn serve_stream<R, W>(reader: R, writer: W, daemon_epoch: u64) -> Result<(), String>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    serve_session(reader, writer, daemon_epoch, None)
}

/// [`serve_stream`] for a long-lived server: with `ptys`, the session may
/// open and attach persistent PTYs, which its EOF only detaches.
pub fn serve_session<R, W>(
    reader: R,
    writer: W,
    daemon_epoch: u64,
    ptys: Option<Arc<PtyRegistry>>,
) -> Result<(), String>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let mut reader = BufReader::with_capacity(64 * 1024, reader);
    let mut writer = BufWriter::with_capacity(64 * 1024, writer);
    write_handshake(&mut writer, Codec::Postcard).map_err(|e| e.to_string())?;
    let (_ver, codec) = read_handshake(&mut reader).map_err(|e| e.to_string())?;
    let (tx, rx) = unbounded::<Frame>();

    let watcher = Watcher::start(tx.clone()).ok();
    let ctx = Arc::new(SessionCtx {
        ids: IdNames::load(),
        procs: ProcManager::new(tx.clone()),
        session: ptys.as_ref().map_or(0, |p| p.new_session()),
        ptys,
        watcher,
        tx: tx.clone(),
        in_flight: Mutex::new(HashMap::new()),
        daemon_epoch,
    });
    // Push unsolicited Hello immediately (id 0) so the client pays 0 extra RTTs.
    let _ = tx.send(Frame::Response { id: 0, res: hello_response(&ctx) });
    let want_compress = Arc::new(AtomicBool::new(false));
    let writer_thread = spawn_writer(writer, rx, codec, Arc::clone(&want_compress));

    while let Ok((frame, peer_compress)) = read_frame_with_hint(&mut reader, codec) {
        want_compress.store(peer_compress, Ordering::Relaxed);
        match frame {
            Frame::Request { id, op } => dispatch_request(Arc::clone(&ctx), id, op),
            Frame::Cancel { id } => cancel_request(&ctx, id),
            Frame::Response { .. } | Frame::Event(_) => {}
        }
    }

    ctx.procs.kill_all();
    if let Some(ptys) = &ctx.ptys {
        ptys.detach_session(ctx.session);
    }
    drop(tx);
    drop(ctx);
    let _ = writer_thread.join();
    Ok(())
}

fn spawn_writer<W: Write + Send + 'static>(
    mut writer: BufWriter<W>,
    rx: Receiver<Frame>,
    codec: Codec,
    want_compress: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("romacs-remote-tx".into())
        .spawn(move || {
            while let Ok(frame) = rx.recv() {
                let large_file = matches!(
                    &frame,
                    Frame::Response { res: Response::FileData { data, .. }, .. } if data.len() >= 32_768
                );
                let compress = want_compress.load(Ordering::Relaxed) || large_file;
                if write_frame_opts(&mut writer, &frame, codec, compress).is_err() {
                    break;
                }
                if rx.is_empty() && writer.flush().is_err() {
                    break;
                }
            }
        })
        .unwrap_or_else(|_| thread::spawn(|| {}))
}

fn cancel_request(ctx: &SessionCtx, id: u64) {
    if let Some(flag) = ctx
        .in_flight
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&id)
    {
        flag.store(true, Ordering::Relaxed);
    }
}

fn is_blocking_request(op: &Request) -> bool {
    matches!(
        op,
        Request::Exec { .. }
            | Request::Grep { .. }
            | Request::ProjectFiles { .. }
            | Request::ReadFile { .. }
            | Request::WriteFile { .. }
            | Request::PtyClose { .. }
    )
}

fn dispatch_request(ctx: Arc<SessionCtx>, id: u64, op: Request) {
    let cancelled = Arc::new(AtomicBool::new(false));
    if is_blocking_request(&op) {
        ctx.in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, Arc::clone(&cancelled));
        let _ = thread::Builder::new().name(format!("romacs-rpc-{id}")).spawn(move || {
            let res = handle_request(&ctx, op, &cancelled);
            ctx.in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&id);
            let _ = ctx.tx.send(Frame::Response { id, res });
        });
    } else {
        let res = handle_request(&ctx, op, &cancelled);
        let _ = ctx.tx.send(Frame::Response { id, res });
    }
}

fn handle_request(ctx: &SessionCtx, op: Request, cancelled: &AtomicBool) -> Response {
    let result = match op {
        Request::Hello { .. } => Ok(hello_response(ctx)),
        Request::Ping => Ok(Response::Pong),
        Request::Exec { program, args, cwd, env, stdin, capture_stdout, capture_stderr } => {
            proc::exec_sync(&program, &args, &cwd, &env, stdin.as_deref(), capture_stdout, capture_stderr, cancelled)
        }
        Request::ProcSpawn { program, args, cwd, env, pty, separate_stderr } => {
            ctx.procs.spawn_async(&program, &args, &cwd, &env, pty, separate_stderr)
        }
        Request::ProcInput { proc_id, .. }
        | Request::ProcResize { proc_id, .. }
        | Request::ProcSignal { proc_id, .. }
            if is_persistent_id(proc_id) =>
        {
            handle_pty_request(ctx, op)
        }
        Request::ProcInput { proc_id, data, eof } => ctx.procs.send_input(proc_id, &data, eof),
        Request::ProcResize { proc_id, cols, rows } => ctx.procs.resize(proc_id, cols, rows),
        Request::ProcSignal { proc_id, signal } => ctx.procs.signal(proc_id, signal),
        Request::PtyOpen { .. }
        | Request::PtyList
        | Request::PtyAttach { .. }
        | Request::PtyDetach { .. }
        | Request::PtyClose { .. } => handle_pty_request(ctx, op),
        Request::WatchAdd { path, watch_attributes } => handle_watch_add(ctx, &path, watch_attributes),
        Request::WatchRemove { watch_id } => handle_watch_remove(ctx, watch_id),
        Request::SystemProcesses => Ok(Response::SysProcs(fs::system_processes(&ctx.ids))),
        other => handle_fs_request(ctx, other),
    };
    match result {
        Ok(resp) => resp,
        Err(err) => Response::Error(err),
    }
}

fn handle_pty_request(ctx: &SessionCtx, op: Request) -> Result<Response, RpcError> {
    let Some(ptys) = &ctx.ptys else {
        return Err(RpcError::new(ErrorCode::Unsupported, "persistent PTYs need the romacs-remote daemon"));
    };
    match op {
        Request::PtyOpen { name, program, args, cwd, env, cols, rows } => {
            ptys.open(OpenSpec { name, program, args, cwd, env, cols, rows })
        }
        Request::PtyList => Ok(ptys.list()),
        Request::PtyAttach { proc_id, cols, rows } => ptys.attach(proc_id, ctx.session, &ctx.tx, cols, rows),
        Request::PtyDetach { proc_id } => ptys.detach(proc_id, ctx.session),
        Request::PtyClose { proc_id } => ptys.close(proc_id),
        Request::ProcInput { proc_id, data, eof } => ptys.input(proc_id, ctx.session, &data, eof),
        Request::ProcResize { proc_id, cols, rows } => ptys.resize(proc_id, ctx.session, cols, rows),
        Request::ProcSignal { proc_id, signal } => ptys.signal(proc_id, ctx.session, signal),
        _ => Err(RpcError::new(ErrorCode::Unsupported, "not a persistent PTY request")),
    }
}

fn watch_parent_for_cache(ctx: &SessionCtx, path: &Path) {
    let Some(ref w) = ctx.watcher else { return };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        w.watch_dir_for_cache(parent);
    }
}

fn handle_fs_request(ctx: &SessionCtx, op: Request) -> Result<Response, RpcError> {
    match op {
        Request::Stat { path, follow_links } => {
            watch_parent_for_cache(ctx, Path::new(&path));
            fs::stat_path(Path::new(&path), follow_links).map(Response::Stat)
        }
        Request::Access { path, mode } => Ok(Response::Bool(fs::access_path(Path::new(&path), mode))),
        Request::Truename { path } => Ok(Response::Text(fs::truename(Path::new(&path)))),
        Request::ReadLink { path } => Ok(Response::OptText(
            std::fs::read_link(&path).ok().map(|p| p.to_string_lossy().into_owned()),
        )),
        Request::OpenProbe { path, find_vc } => {
            watch_parent_for_cache(ctx, Path::new(&path));
            fs::open_probe(Path::new(&path), find_vc).map(Response::OpenProbe)
        }
        Request::ReadDir { path, with_attrs, watch } => handle_read_dir(ctx, &path, with_attrs, watch),
        Request::ReadFile { path, offset, max_bytes, if_hash_differs } => {
            watch_parent_for_cache(ctx, Path::new(&path));
            fs::read_file(Path::new(&path), offset, max_bytes, if_hash_differs.as_deref())
        }
        Request::StatVfs { path } => fs::statvfs(Path::new(&path)),
        Request::ResolveExecPath { extra_paths } => Ok(Response::TextList(fs::resolve_exec_path(&extra_paths))),
        Request::ProjectFiles { root, ignores, max_entries } => {
            fs::project_files(Path::new(&root), &ignores, max_entries)
        }
        Request::Grep { root, pattern, case_insensitive, max_matches } => {
            fs::grep_dir(Path::new(&root), &pattern, case_insensitive, max_matches)
        }
        other => handle_fs_mutation(other),
    }
}

fn handle_fs_mutation(op: Request) -> Result<Response, RpcError> {
    match op {
        Request::WriteFile { path, data, offset, append, atomic, mode } => {
            fs::write_file(Path::new(&path), &data, offset, append, atomic, mode)
        }
        Request::Mkdir { path, parents, mode } => fs::mkdir(Path::new(&path), parents, mode),
        Request::Remove { path, recursive, is_dir } => fs::remove(Path::new(&path), recursive, is_dir),
        Request::Rename { from, to, replace } => fs::rename(Path::new(&from), Path::new(&to), replace),
        Request::Copy { from, to, replace, preserve_time } => {
            fs::copy_file(Path::new(&from), Path::new(&to), replace, preserve_time)
        }
        Request::Symlink { target, link_path, replace } => {
            fs::make_symlink(Path::new(&target), Path::new(&link_path), replace)
        }
        Request::HardLink { target, link_path, replace } => {
            fs::make_hard_link(Path::new(&target), Path::new(&link_path), replace)
        }
        Request::SetModes { path, mode } => fs::set_modes(Path::new(&path), mode),
        Request::SetTimes { path, atime_sec, atime_nsec, mtime_sec, mtime_nsec } => {
            fs::set_times(Path::new(&path), atime_sec, atime_nsec, mtime_sec, mtime_nsec)
        }
        _ => Err(RpcError::new(ErrorCode::Unsupported, "unhandled request")),
    }
}

fn handle_read_dir(ctx: &SessionCtx, path: &str, with_attrs: bool, watch: bool) -> Result<Response, RpcError> {
    let mut resp = fs::read_dir(Path::new(path), with_attrs, &ctx.ids)?;
    if watch
        && let Some(ref w) = ctx.watcher
    {
        let watched = w.watch_dir_for_cache(Path::new(path));
        if let Response::DirListing { watched: ref mut flag, .. } = resp {
            *flag = watched;
        }
    }
    Ok(resp)
}

fn handle_watch_add(ctx: &SessionCtx, path: &str, watch_attributes: bool) -> Result<Response, RpcError> {
    let Some(ref watcher) = ctx.watcher else {
        return Err(RpcError::new(ErrorCode::Unsupported, "inotify unavailable"));
    };
    watcher.add_watch(Path::new(path), watch_attributes).map(Response::WatchId)
}

fn handle_watch_remove(ctx: &SessionCtx, watch_id: u64) -> Result<Response, RpcError> {
    if let Some(ref watcher) = ctx.watcher {
        watcher.remove_watch(watch_id)?;
    }
    Ok(Response::Ok)
}

fn hello_response(ctx: &SessionCtx) -> Response {
    let uid = rustix::process::getuid().as_raw();
    let gid = rustix::process::getgid().as_raw();
    let user = ctx
        .ids
        .user(uid)
        .map(str::to_owned)
        .or_else(|| std::env::var("USER").ok())
        .unwrap_or_else(|| uid.to_string());
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".to_owned());
    let hostname = rustix::system::uname().nodename().to_string_lossy().into_owned();
    let mut caps = CAP_PTY | CAP_COMPACT_FS | CAP_GREP | CAP_DAEMON_PERSIST | CAP_TAILSCALE_DIRECT;
    if ctx.watcher.is_some() {
        caps |= CAP_INOTIFY;
    }
    if ctx.ptys.is_some() {
        caps |= CAP_PERSISTENT_PTY;
    }
    Response::Hello(HelloOk {
        server_version: PROTOCOL_VERSION,
        uid,
        gid,
        user,
        home,
        hostname,
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        pid: std::process::id(),
        capabilities: caps,
        daemon_epoch: ctx.daemon_epoch,
        backend: "rust-native".to_owned(),
    })
}
