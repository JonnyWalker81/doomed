//! Transports for `romacs-remote`: SSH single-shot bootstrapper (native daemon
//! with automatic Python 3 fallback), direct Tailscale `WireGuard` TCP,
//! Docker/Podman exec, multi-hop SSH (`-J`), and in-process loopback mock.
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use romacs_remote_proto::msg::{ErrorCode, RpcError};
use romacs_remote_proto::path::{Hop, Method, RemotePath};

use crate::FALLBACK_PYTHON_AGENT;

use super::conn::{EventSink, RemoteConn};
use super::tailscale::{
    CachedEndpoint, EndpointState, load_endpoint_state, mark_endpoint_unreachable,
    resolve_tailscale_ip, save_cached_endpoint,
};

/// Which remote server a connection reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Serve {
    /// A one-shot `romacs-remote stdio` session, gone with the connection.
    Stdio,
    /// The user's long-lived daemon (`romacs-remote attach`), which owns
    /// persistent PTYs; `/mock:` reaches the local machine's daemon.
    Daemon,
}

impl Serve {
    fn subcommand(self) -> &'static str {
        match self {
            Serve::Stdio => "stdio",
            Serve::Daemon => "attach",
        }
    }
}

/// The remote shell script that execs the native agent for `serve`, or the
/// Python 3 fallback when the host has no `romacs-remote`.
fn bootstrap_script(serve: Serve) -> String {
    format!(
        "BIN=\"\"; \
         if command -v romacs-remote >/dev/null 2>&1; then BIN=\"$(command -v romacs-remote)\"; \
         elif [ -x \"$HOME/.cache/romacs/bin/romacs-remote\" ]; then BIN=\"$HOME/.cache/romacs/bin/romacs-remote\"; fi; \
         if [ -n \"$BIN\" ]; then exec \"$BIN\" {}; fi; \
         if command -v python3 >/dev/null 2>&1; then \
         printf 'RMPY3\\n'; \
         exec python3 -u -c 'import sys; n=int(sys.stdin.buffer.readline()); \
         exec(compile(sys.stdin.buffer.read(n),\"<romacs-remote>\",\"exec\"))'; \
         fi; \
         echo 'romacs-remote: neither romacs-remote nor python3 found on remote host' >&2; exit 127",
        serve.subcommand()
    )
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Reader that replays `prefix` bytes before delegating to `inner`.
struct PrefixedReader<R> {
    prefix: Vec<u8>,
    pos: usize,
    inner: R,
}

impl<R: Read> Read for PrefixedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos < self.prefix.len() {
            let n = (self.prefix.len() - self.pos).min(buf.len());
            buf[..n].copy_from_slice(&self.prefix[self.pos..self.pos + n]);
            self.pos += n;
            return Ok(n);
        }
        self.inner.read(buf)
    }
}

/// Open a live multiplexed connection for `remote`.
pub fn connect_remote(
    remote: &RemotePath,
    cache_ttl: Duration,
    event_sink: EventSink,
) -> Result<Arc<RemoteConn>, RpcError> {
    connect_serving(remote, Serve::Stdio, cache_ttl, event_sink)
}

/// Open a connection for `remote` that the server named by `serve` answers.
pub fn connect_serving(
    remote: &RemotePath,
    serve: Serve,
    cache_ttl: Duration,
    event_sink: EventSink,
) -> Result<Arc<RemoteConn>, RpcError> {
    let target = remote
        .target()
        .ok_or_else(|| RpcError::new(ErrorCode::InvalidInput, "empty remote hops"))?;
    let key = remote.connection_key();
    let script = bootstrap_script(serve);
    match target.method {
        Method::Mock if serve == Serve::Daemon => connect_local_daemon(key, cache_ttl, event_sink),
        Method::Mock => connect_mock(key, cache_ttl, event_sink),
        Method::Docker => connect_container(key, "docker", &target.host, &script, cache_ttl, event_sink),
        Method::Podman => connect_container(key, "podman", &target.host, &script, cache_ttl, event_sink),
        Method::Tailscale => connect_tailscale(key, remote, &script, cache_ttl, event_sink),
        Method::Ssh | Method::Custom(_) => connect_ssh(key, remote, &script, cache_ttl, event_sink),
    }
}

/// This machine's own daemon over its Unix socket, started if absent.
fn connect_local_daemon(
    key: String,
    cache_ttl: Duration,
    event_sink: EventSink,
) -> Result<Arc<RemoteConn>, RpcError> {
    let socket = crate::server::daemon::default_socket_path();
    let stream = crate::server::daemon::connect_or_start(&socket)
        .map_err(|e| RpcError::new(ErrorCode::Io, e))?;
    let writer = stream.try_clone().map_err(|e| RpcError::from_io(&e))?;
    RemoteConn::from_streams(key, "local-daemon".to_owned(), stream, writer, cache_ttl, event_sink, None)
}

/// In-process loopback transport over real OS pipes for offline unit/ERT tests.
fn connect_mock(
    key: String,
    cache_ttl: Duration,
    event_sink: EventSink,
) -> Result<Arc<RemoteConn>, RpcError> {
    let (c2s_r, c2s_w) = super::make_cloexec_pipe()?;
    let (s2c_r, s2c_w) = super::make_cloexec_pipe()?;
    let _ = thread::Builder::new().name("romacs-remote-mock".into()).spawn(move || {
        let _ = crate::server::serve_stream(File::from(c2s_r), File::from(s2c_w), 1);
    });
    RemoteConn::from_streams(
        key,
        "mock-native".to_owned(),
        File::from(s2c_r),
        File::from(c2s_w),
        cache_ttl,
        event_sink,
        None,
    )
}

fn connect_container(
    key: String,
    runtime: &str,
    container: &str,
    script: &str,
    cache_ttl: Duration,
    event_sink: EventSink,
) -> Result<Arc<RemoteConn>, RpcError> {
    let mut cmd = Command::new(runtime);
    cmd.args(["exec", "-i", container, "sh", "-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    connect_stdio_child(key, format!("{runtime}-exec"), cmd, cache_ttl, event_sink)
}

fn connect_ssh(
    key: String,
    remote: &RemotePath,
    script: &str,
    cache_ttl: Duration,
    event_sink: EventSink,
) -> Result<Arc<RemoteConn>, RpcError> {
    // Opportunistic zero-SSH fast path when a direct Tailscale daemon endpoint
    // is already cached for this single-hop user@host.
    if remote.hops.len() == 1
        && let Some(target) = remote.target()
        && target.port.is_none()
        && let ep_key = format_ssh_dest(target)
        && let EndpointState::Reachable(ep) = load_endpoint_state(&ep_key)
    {
        if let Ok(conn) = connect_tailscale_endpoint(&key, &ep, cache_ttl, Arc::clone(&event_sink)) {
            return Ok(conn);
        }
        mark_endpoint_unreachable(&ep_key);
    }
    let cmd = build_ssh_command(&remote.hops, script);
    connect_stdio_child(key, "ssh".to_owned(), cmd, cache_ttl, event_sink)
}

fn connect_tailscale(
    key: String,
    remote: &RemotePath,
    script: &str,
    cache_ttl: Duration,
    event_sink: EventSink,
) -> Result<Arc<RemoteConn>, RpcError> {
    let Some(target) = remote.target() else {
        return Err(RpcError::new(ErrorCode::InvalidInput, "missing tailscale target"));
    };
    let ep_key = format_ssh_dest(target);
    let mut skip_direct = false;
    match load_endpoint_state(&ep_key) {
        EndpointState::Reachable(ep) => {
            if let Ok(conn) = connect_tailscale_endpoint(&key, &ep, cache_ttl, Arc::clone(&event_sink)) {
                return Ok(conn);
            }
            mark_endpoint_unreachable(&ep_key);
            skip_direct = true;
        }
        EndpointState::Unreachable => skip_direct = true,
        EndpointState::Missing => {}
    }
    let ts_ip = if skip_direct { None } else { resolve_tailscale_ip(&target.host) };
    if let Some(ref ip) = ts_ip
        && let Ok(ep) = bootstrap_tailscale_daemon(target, ip)
    {
        if let Ok(conn) = connect_tailscale_endpoint(&key, &ep, cache_ttl, Arc::clone(&event_sink)) {
            save_cached_endpoint(&ep_key, &ep);
            return Ok(conn);
        }
        mark_endpoint_unreachable(&ep_key);
    }
    let mut hops = remote.hops.clone();
    if let (Some(last), Some(ip)) = (hops.last_mut(), ts_ip)
        && last.host != ip
        && !ssh_config_has_host(&last.host)
    {
        last.host = ip;
    }
    let cmd = build_ssh_command(&hops, script);
    connect_stdio_child(key, "tailscale-ssh".to_owned(), cmd, cache_ttl, event_sink)
}

fn connect_tailscale_endpoint(
    key: &str,
    ep: &CachedEndpoint,
    cache_ttl: Duration,
    event_sink: EventSink,
) -> Result<Arc<RemoteConn>, RpcError> {
    let token = hex_decode_32(&ep.token_hex)
        .ok_or_else(|| RpcError::new(ErrorCode::Io, "invalid tailscale token"))?;
    let addr: std::net::SocketAddr = format!("{}:{}", ep.addr, ep.port)
        .parse()
        .map_err(|e: std::net::AddrParseError| RpcError::new(ErrorCode::Io, e.to_string()))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(300))
        .map_err(|e| RpcError::from_io(&e))?;
    let _ = stream.set_nodelay(true);
    stream.write_all(&token).map_err(|e| RpcError::from_io(&e))?;
    stream.flush().map_err(|e| RpcError::from_io(&e))?;
    let writer = stream.try_clone().map_err(|e| RpcError::from_io(&e))?;
    RemoteConn::from_streams(
        key.to_owned(),
        "tailscale-direct".to_owned(),
        stream,
        writer,
        cache_ttl,
        event_sink,
        None,
    )
}

fn bootstrap_tailscale_daemon(target: &Hop, ts_ip: &str) -> Result<CachedEndpoint, RpcError> {
    let bootstrap = format!(
        "BIN=\"\"; \
         if command -v romacs-remote >/dev/null 2>&1; then BIN=\"$(command -v romacs-remote)\"; \
         elif [ -x \"$HOME/.cache/romacs/bin/romacs-remote\" ]; then BIN=\"$HOME/.cache/romacs/bin/romacs-remote\"; fi; \
         [ -n \"$BIN\" ] || exit 42; \
         exec \"$BIN\" serve-tailscale --daemon --bind {ts_ip} --port 0"
    );
    let mut cmd = build_ssh_command(std::slice::from_ref(target), &bootstrap);
    let out = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| RpcError::from_io(&e))?;
    if !out.status.success() {
        return Err(RpcError::new(ErrorCode::Io, "tailscale daemon bootstrap exited non-zero"));
    }
    let line = String::from_utf8_lossy(&out.stdout);
    let val: serde_json::Value = serde_json::from_str(line.trim())
        .map_err(|e| RpcError::new(ErrorCode::Io, format!("bad tailscale banner: {e}")))?;
    let addr = val.get("addr").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let port = val.get("port").and_then(serde_json::Value::as_u64).unwrap_or(0) as u16;
    let token_hex = val.get("token").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    if addr.is_empty() || port == 0 || token_hex.len() != 64 {
        return Err(RpcError::new(ErrorCode::Io, "incomplete tailscale banner"));
    }
    Ok(CachedEndpoint { addr, port, token_hex })
}

fn connect_stdio_child(
    key: String,
    transport_kind: String,
    mut cmd: Command,
    cache_ttl: Duration,
    event_sink: EventSink,
) -> Result<Arc<RemoteConn>, RpcError> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| RpcError::from_io(&e))?;
    let Some(mut stdin) = child.stdin.take() else {
        return Err(RpcError::new(ErrorCode::Io, "missing child stdin"));
    };
    let Some(mut stdout) = child.stdout.take() else {
        return Err(RpcError::new(ErrorCode::Io, "missing child stdout"));
    };
    let stderr = child.stderr.take();
    match sniff_bootstrap(&mut stdout) {
        Ok(BootstrapProbe::Native(prefix)) => {
            let reader = PrefixedReader { prefix, pos: 0, inner: stdout };
            RemoteConn::from_streams(key, transport_kind, reader, stdin, cache_ttl, event_sink, Some(Box::new(ChildGuard(Some(child)))))
        }
        Ok(BootstrapProbe::Python3) => {
            send_python_bootstrap(&mut stdin)?;
            RemoteConn::from_streams(key, format!("{transport_kind}+py3"), stdout, stdin, cache_ttl, event_sink, Some(Box::new(ChildGuard(Some(child)))))
        }
        Err(err) => Err(bootstrap_failure(child, stderr, &err)),
    }
}

fn send_python_bootstrap(stdin: &mut impl Write) -> Result<(), RpcError> {
    let script = FALLBACK_PYTHON_AGENT.as_bytes();
    let header = format!("{}\n", script.len());
    stdin.write_all(header.as_bytes()).map_err(|e| RpcError::from_io(&e))?;
    stdin.write_all(script).map_err(|e| RpcError::from_io(&e))?;
    stdin.flush().map_err(|e| RpcError::from_io(&e))
}

fn bootstrap_failure(mut child: Child, stderr: Option<std::process::ChildStderr>, err: &str) -> RpcError {
    let mut err_text = String::new();
    if let Some(se) = stderr {
        let _ = se.take(2048).read_to_string(&mut err_text);
    }
    let _ = child.kill();
    let _ = child.wait();
    let detail = err_text.trim();
    let msg = if detail.is_empty() {
        format!("remote bootstrap failed: {err}")
    } else {
        format!("remote bootstrap failed: {detail}")
    };
    RpcError::new(ErrorCode::Io, msg)
}

enum BootstrapProbe {
    Native(Vec<u8>),
    Python3,
}

fn sniff_bootstrap(reader: &mut impl Read) -> Result<BootstrapProbe, String> {
    let mut window = Vec::with_capacity(64);
    let mut byte = [0u8; 1];
    for _ in 0..8192 {
        reader.read_exact(&mut byte).map_err(|e| e.to_string())?;
        window.push(byte[0]);
        if window.ends_with(b"RMTR") {
            return Ok(BootstrapProbe::Native(b"RMTR".to_vec()));
        }
        if window.ends_with(b"RMPY3\n") {
            return Ok(BootstrapProbe::Python3);
        }
    }
    Err("remote agent banner not detected within 8 KiB".into())
}

fn build_ssh_command(hops: &[Hop], remote_cmd: &str) -> Command {
    let mut cmd = Command::new("ssh");
    cmd.args([
        "-T",
        "-x",
        "-o",
        "BatchMode=yes",
        "-o",
        "ForwardX11=no",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "RemoteCommand=none",
        "-o",
        "ControlMaster=auto",
        "-o",
        "ControlPersist=600",
    ]);
    cmd.args(["-o", &control_path_arg()]);
    if hops.len() > 1 {
        let jumps: Vec<String> = hops[..hops.len() - 1].iter().map(format_ssh_dest).collect();
        cmd.args(["-J", &jumps.join(",")]);
    }
    if let Some(target) = hops.last() {
        if let Some(port) = target.port {
            cmd.args(["-p", &port.to_string()]);
        }
        cmd.arg(format_ssh_dest(target));
    }
    cmd.args(["--", "sh", "-c", remote_cmd]);
    cmd
}

fn format_ssh_dest(hop: &Hop) -> String {
    match &hop.user {
        Some(u) => format!("{u}@{}", hop.host),
        None => hop.host.clone(),
    }
}

fn control_path_arg() -> String {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from)
        .join("romacs");
    let _ = std::fs::create_dir_all(&dir);
    format!("ControlPath={}/ssh-%C", dir.display())
}

fn ssh_config_has_host(host: &str) -> bool {
    super::tailscale::discover_ssh_config_hosts().iter().any(|h| h == host)
}

fn hex_decode_32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
