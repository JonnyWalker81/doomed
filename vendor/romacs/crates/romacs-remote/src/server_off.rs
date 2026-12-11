//! The remote agent off Linux: every entry point refuses.

use std::io::{Read, Write};

const UNSUPPORTED: &str = "the romacs-remote agent is Linux-only (pidfds, inotify, SO_PEERCRED)";

/// # Errors
/// Always: the agent is Linux-only.
pub fn serve_stream<R, W>(_reader: R, _writer: W, _daemon_epoch: u64) -> Result<(), String>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    Err(UNSUPPORTED.into())
}

pub mod daemon {
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};

    use super::UNSUPPORTED;

    /// Where the Linux agent's daemon listens; never bound here.
    pub fn default_socket_path() -> PathBuf {
        if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
            PathBuf::from(dir).join("romacs/remote.sock")
        } else {
            let uid = rustix::process::getuid().as_raw();
            PathBuf::from(format!("/tmp/romacs-remote-{uid}/remote.sock"))
        }
    }

    pub fn run_daemon(_socket_path: &Path) -> Result<(), String> { Err(UNSUPPORTED.into()) }
    pub fn connect_or_start(_socket_path: &Path) -> Result<UnixStream, String> { Err(UNSUPPORTED.into()) }
    pub fn attach_or_start(_socket_path: &Path) -> Result<(), String> { Err(UNSUPPORTED.into()) }
    pub fn ensure_tailscale_daemon(_bind_ip: Option<&str>, _port: u16) -> Result<(), String> { Err(UNSUPPORTED.into()) }
    pub fn run_tailscale_direct(_bind_ip: Option<&str>, _port: u16) -> Result<(), String> { Err(UNSUPPORTED.into()) }
}
