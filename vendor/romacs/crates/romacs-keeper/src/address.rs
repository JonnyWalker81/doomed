//! The keeper's socket address, whatever the depth of its path.
//!
//! A unix socket address holds a path of 107 bytes, and a runtime
//! directory can be deeper than that. So the keeper binds, and a session
//! connects, through a descriptor of the socket's directory:
//! `/proc/self/fd/N/NAME` names the same file in under 40 bytes, and the
//! directory's own permissions still decide who may reach it. Both sides
//! name the socket by its whole path, so one path is one keeper. No
//! `chdir`: the session has other threads.

use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
use rustix::fs::{Mode, OFlags};

/// Run WITH on a short name for PATH, made through a descriptor of its
/// directory that lives as long as the call.
#[cfg(target_os = "linux")]
fn through_directory<T>(path: &Path, with: impl FnOnce(PathBuf) -> io::Result<T>) -> io::Result<T> {
    let directory = path.parent().map(|d| if d.as_os_str().is_empty() { Path::new(".") } else { d });
    let (Some(directory), Some(name)) = (directory, path.file_name()) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a socket's path", path.display())));
    };
    let directory = rustix::fs::open(directory, OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
    with(Path::new("/proc/self/fd").join(directory.as_raw_fd().to_string()).join(name))
}

/// macOS has no /proc/self/fd to shorten a path through, and no O_PATH:
/// WITH gets PATH itself, and the system refuses one longer than an
/// address holds (104 bytes) with its own error.
#[cfg(not(target_os = "linux"))]
fn through_directory<T>(path: &Path, with: impl FnOnce(PathBuf) -> io::Result<T>) -> io::Result<T> { with(path.to_owned()) }

/// Listen at PATH.
///
/// # Errors
/// The system's refusal to open PATH's directory, to bind or to listen.
pub fn bind(path: &Path) -> io::Result<UnixListener> { through_directory(path, UnixListener::bind) }

/// Connect to the socket at PATH.
///
/// # Errors
/// The system's refusal to open PATH's directory or to connect.
pub fn connect(path: &Path) -> io::Result<UnixStream> { through_directory(path, UnixStream::connect) }

/// Connect to the socket at PATH without waiting: the stream is
/// nonblocking, and a listener whose backlog is full is `WouldBlock`, for
/// the caller to try again (a local connect never completes later).
///
/// # Errors
/// As [`connect`], or `WouldBlock`.
pub fn connect_nonblocking(path: &Path) -> io::Result<UnixStream> {
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
    through_directory(path, |short| {
        #[cfg(target_os = "linux")]
        let socket = rustix::net::socket_with(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::NONBLOCK | SocketFlags::CLOEXEC, None)?;
        // No SOCK_NONBLOCK or SOCK_CLOEXEC at socket(2) here: set both after.
        #[cfg(not(target_os = "linux"))]
        let socket = {
            let socket = rustix::net::socket_with(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::empty(), None)?;
            rustix::io::fcntl_setfd(&socket, rustix::io::FdFlags::CLOEXEC)?;
            rustix::fs::fcntl_setfl(&socket, rustix::fs::OFlags::NONBLOCK)?;
            socket
        };
        rustix::net::connect(&socket, &SocketAddrUnix::new(short)?)?;
        Ok(UnixStream::from(socket))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_path_deeper_than_an_address_binds_and_connects() {
        let base = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, std::path::PathBuf::from);
        let top = base.join(format!("rk-address-{}", std::process::id()));
        let directory = top.join("d".repeat(60)).join("e".repeat(60));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("keeper.sock");
        assert!(path.as_os_str().len() > 107);
        assert!(UnixListener::bind(&path).is_err(), "too long for an address by itself");
        let listener = bind(&path).unwrap();
        assert!(path.exists(), "bound at the path itself");
        let _client = connect(&path).unwrap();
        assert!(listener.accept().is_ok());
        std::fs::remove_dir_all(&top).unwrap();
    }
}
