//! Persistent Unix socket daemon, SSH `attach` bridge, and direct Tailscale
//! WireGuard-encrypted TCP server with ephemeral token authentication.
//!
//! The Unix daemon is the one process per user that owns persistent PTYs;
//! `attach` and the Tailscale listener both reach it by byte-bridging.
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::pty::PtyRegistry;
use super::serve_session;

const TOKEN_LEN: usize = 32;
static EPOCH_COUNTER: AtomicU64 = AtomicU64::new(1);

pub fn default_socket_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        PathBuf::from(dir).join("romacs/remote.sock")
    } else {
        let uid = rustix::process::getuid().as_raw();
        PathBuf::from(format!("/tmp/romacs-remote-{uid}/remote.sock"))
    }
}

/// Create `path`'s directory (0700) if absent, and make sure it is a real
/// directory of this user: never a symlink or another user's directory
/// planted in `/tmp`.
fn ensure_private_parent(path: &Path) -> Result<(), String> {
    let Some(parent) = path.parent() else { return Ok(()) };
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|e| format!("create {}: {e}", parent.display()))?;
    verify_private_dir(parent)
}

/// Refuse `dir` unless it is a directory (not a symlink) this user owns.
pub fn verify_private_dir(dir: &Path) -> Result<(), String> {
    let st = rustix::fs::lstat(dir).map_err(|e| format!("stat {}: {e}", dir.display()))?;
    let is_dir = rustix::fs::FileType::from_raw_mode(st.st_mode) == rustix::fs::FileType::Directory;
    if is_dir && st.st_uid == rustix::process::getuid().as_raw() {
        Ok(())
    } else {
        Err(format!("{} is not a private directory of this user", dir.display()))
    }
}

/// Refuse a Unix socket whose peer runs as another user.
pub fn verify_peer(stream: &UnixStream) -> Result<(), String> {
    let cred = rustix::net::sockopt::socket_peercred(stream).map_err(|e| format!("peer credentials: {e}"))?;
    if cred.uid == rustix::process::getuid() {
        Ok(())
    } else {
        Err(format!("daemon socket peer runs as uid {}", cred.uid.as_raw()))
    }
}

/// Run the persistent Unix socket daemon.
pub fn run_daemon(socket_path: &Path) -> Result<(), String> {
    ensure_private_parent(socket_path)?;
    if socket_path.exists() {
        if UnixStream::connect(socket_path).is_ok() {
            return Ok(());
        }
        let _ = std::fs::remove_file(socket_path);
    }
    let listener = UnixListener::bind(socket_path)
        .map_err(|e| format!("bind {}: {e}", socket_path.display()))?;
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| d.as_secs());
    let ptys = Arc::new(PtyRegistry::default());
    for stream in listener.incoming().flatten() {
        if verify_peer(&stream).is_err() {
            continue;
        }
        let client_epoch = epoch ^ EPOCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let Ok(writer) = stream.try_clone() else { continue };
        let ptys = Arc::clone(&ptys);
        let _ = thread::Builder::new().name("romacs-remote-conn".into()).spawn(move || {
            let _ = serve_session(stream, writer, client_epoch, Some(ptys));
        });
    }
    Ok(())
}

/// Connect to the persistent Unix daemon, starting it if absent. Its
/// directory must be this user's own and its peer must run as this user.
pub fn connect_or_start(socket_path: &Path) -> Result<UnixStream, String> {
    ensure_private_parent(socket_path)?;
    let stream = if let Ok(s) = UnixStream::connect(socket_path) {
        s
    } else {
        spawn_background_daemon(socket_path)?;
        wait_for_socket(socket_path, Duration::from_secs(3))?
    };
    verify_peer(&stream)?;
    Ok(stream)
}

/// Attach stdin/stdout to the persistent Unix daemon, starting it if absent.
pub fn attach_or_start(socket_path: &Path) -> Result<(), String> {
    bridge_stdio_to_stream(connect_or_start(socket_path)?)
}

fn self_executable() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("ROMACS_REMOTE_EXE")
        && !p.is_empty()
    {
        return Ok(PathBuf::from(p));
    }
    std::env::current_exe().map_err(|e| format!("current_exe: {e}"))
}

fn spawn_background_daemon(socket_path: &Path) -> Result<(), String> {
    let exe = self_executable()?;
    // Its own process group: a hangup of the starting terminal or SSH
    // session does not take the daemon and its persistent PTYs with it.
    let child = Command::new(exe)
        .process_group(0)
        .arg("daemon")
        .arg("--socket")
        .arg(socket_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn daemon: {e}"))?;
    let _ = child.id();
    Ok(())
}

fn wait_for_socket(path: &Path, timeout: Duration) -> Result<UnixStream, String> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Ok(s) = UnixStream::connect(path) {
            return Ok(s);
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!("timed out waiting for {}", path.display()));
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn bridge_stdio_to_stream(stream: UnixStream) -> Result<(), String> {
    let mut sock_r = stream.try_clone().map_err(|e| e.to_string())?;
    let mut sock_w = stream;
    let pump_in = thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let _ = io::copy(&mut stdin, &mut sock_w);
        let _ = sock_w.shutdown(std::net::Shutdown::Write);
    });
    let mut stdout = io::stdout().lock();
    let _ = io::copy(&mut sock_r, &mut stdout);
    let _ = stdout.flush();
    let _ = pump_in.join();
    Ok(())
}

pub fn default_tailscale_endpoint_path() -> PathBuf {
    default_socket_path().with_file_name("tailscale-endpoint.json")
}

/// Ensure a detached background `serve-tailscale` daemon is running, printing
/// its JSON endpoint banner (`{"addr","port","token"}`) and exiting immediately.
pub fn ensure_tailscale_daemon(bind_ip: Option<&str>, port: u16) -> Result<(), String> {
    let ep_path = default_tailscale_endpoint_path();
    if let Ok(text) = std::fs::read_to_string(&ep_path)
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&text)
        && let (Some(addr), Some(p)) = (val.get("addr").and_then(serde_json::Value::as_str), val.get("port").and_then(serde_json::Value::as_u64))
        && TcpStream::connect_timeout(
            &SocketAddr::new(addr.parse::<IpAddr>().map_err(|e| e.to_string())?, p as u16),
            Duration::from_millis(250),
        ).is_ok()
    {
        println!("{}", text.trim());
        let _ = io::stdout().flush();
        return Ok(());
    }
    let _ = std::fs::remove_file(&ep_path);
    let exe = self_executable()?;
    let mut cmd = Command::new(exe);
    cmd.arg("serve-tailscale").arg("--port").arg(port.to_string());
    if let Some(ip) = bind_ip {
        cmd.arg("--bind").arg(ip);
    }
    let _child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn tailscale daemon: {e}"))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(text) = std::fs::read_to_string(&ep_path)
            && !text.trim().is_empty()
        {
            println!("{}", text.trim());
            let _ = io::stdout().flush();
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err("timed out waiting for tailscale daemon endpoint".into());
        }
        thread::sleep(Duration::from_millis(15));
    }
}

/// Direct Tailscale VPN listener: binds ONLY to the Tailscale IP (`100.x.y.z`
/// or `fd7a:...`), records its endpoint in `$XDG_RUNTIME_DIR/romacs/tailscale-endpoint.json`,
/// prints a single JSON endpoint line (`{"addr","port","token"}`), and serves
/// direct low-latency multiplexed RPC.
pub fn run_tailscale_direct(bind_ip: Option<&str>, port: u16) -> Result<(), String> {
    let ip = match bind_ip {
        Some(raw) => raw.parse::<IpAddr>().map_err(|e| format!("invalid bind IP {raw}: {e}"))?,
        None => detect_tailscale_ip()?,
    };
    let listener = TcpListener::bind(SocketAddr::new(ip, port))
        .map_err(|e| format!("bind {ip}:{port}: {e}"))?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?;
    let token = generate_token()?;
    let token_hex = hex_encode(&token);
    let banner = serde_json::json!({
        "addr": bound.ip().to_string(),
        "port": bound.port(),
        "token": token_hex,
    });
    let ep_path = default_tailscale_endpoint_path();
    let _ = ensure_private_parent(&ep_path);
    let _ = write_private_file(&ep_path, &banner.to_string());
    println!("{banner}");
    let _ = io::stdout().flush();

    for stream in listener.incoming().flatten() {
        let expected = token;
        let _ = thread::Builder::new().name("romacs-ts-conn".into()).spawn(move || {
            let _ = handle_tailscale_client(stream, expected);
        });
    }
    Ok(())
}

fn write_private_file(path: &Path, content: &str) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(content.as_bytes())?;
    f.flush()?;
    std::fs::rename(tmp, path)
}

fn handle_tailscale_client(mut stream: TcpStream, expected: [u8; TOKEN_LEN]) -> Result<(), String> {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut supplied = [0u8; TOKEN_LEN];
    stream.read_exact(&mut supplied).map_err(|e| e.to_string())?;
    if !constant_time_eq(&supplied, &expected) {
        return Err("invalid Tailscale direct session token".into());
    }
    let _ = stream.set_read_timeout(None);
    let daemon = connect_or_start(&default_socket_path())?;
    bridge_tcp_to_daemon(stream, daemon)
}

/// Copy bytes both ways between a Tailscale client and the Unix daemon, so
/// both transports see the same persistent PTYs.
fn bridge_tcp_to_daemon(tcp: TcpStream, daemon: UnixStream) -> Result<(), String> {
    let mut tcp_r = tcp.try_clone().map_err(|e| e.to_string())?;
    let mut daemon_w = daemon.try_clone().map_err(|e| e.to_string())?;
    let upstream = thread::spawn(move || {
        let _ = io::copy(&mut tcp_r, &mut daemon_w);
        let _ = daemon_w.shutdown(std::net::Shutdown::Write);
    });
    let (mut daemon_r, mut tcp_w) = (daemon, tcp);
    let _ = io::copy(&mut daemon_r, &mut tcp_w);
    let _ = tcp_w.shutdown(std::net::Shutdown::Both);
    let _ = upstream.join();
    Ok(())
}

fn detect_tailscale_ip() -> Result<IpAddr, String> {
    let out = Command::new("tailscale")
        .args(["ip", "-4"])
        .output()
        .map_err(|e| format!("run tailscale ip -4: {e}"))?;
    if !out.status.success() {
        return Err("tailscale ip -4 failed; pass --bind IP explicitly".into());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next().unwrap_or("").trim();
    line.parse::<IpAddr>().map_err(|e| format!("parse tailscale ip '{line}': {e}"))
}

fn generate_token() -> Result<[u8; TOKEN_LEN], String> {
    let mut token = [0u8; TOKEN_LEN];
    getrandom::fill(&mut token).map_err(|e| format!("getrandom: {e}"))?;
    Ok(token)
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn constant_time_eq(a: &[u8; TOKEN_LEN], b: &[u8; TOKEN_LEN]) -> bool {
    let mut diff = 0u8;
    for i in 0..TOKEN_LEN {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}
