//! Protocol message definitions shared by client and remote agent.
use base64::Engine;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub const CAP_PTY: u32 = 1 << 0;
pub const CAP_INOTIFY: u32 = 1 << 1;
pub const CAP_DAEMON_PERSIST: u32 = 1 << 2;
pub const CAP_GREP: u32 = 1 << 3;
pub const CAP_COMPACT_FS: u32 = 1 << 4;
pub const CAP_TAILSCALE_DIRECT: u32 = 1 << 5;
/// This session is served by the long-lived daemon, whose PTYs (`PtyOpen`)
/// survive the client's disconnect.
pub const CAP_PERSISTENT_PTY: u32 = 1 << 6;

mod wire_bytes {
    use std::fmt;

    use serde::de::{SeqAccess, Visitor};

    use super::{Deserialize, Deserializer, Engine, Serializer};

    struct BytesVisitor;

    impl<'de> Visitor<'de> for BytesVisitor {
        type Value = Vec<u8>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a byte buffer")
        }

        fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
            Ok(v.to_vec())
        }

        fn visit_byte_buf<E: serde::de::Error>(self, v: Vec<u8>) -> Result<Self::Value, E> {
            Ok(v)
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
            while let Some(b) = seq.next_element()? {
                out.push(b);
            }
            Ok(out)
        }
    }

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        if s.is_human_readable() {
            s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(bytes))
        } else {
            s.serialize_bytes(bytes)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        if d.is_human_readable() {
            let encoded = String::deserialize(d)?;
            base64::engine::general_purpose::STANDARD
                .decode(encoded.as_bytes())
                .map_err(serde::de::Error::custom)
        } else {
            d.deserialize_byte_buf(BytesVisitor)
        }
    }
}

mod opt_wire_bytes {
    use super::{Deserialize, Deserializer, Engine, Serializer};

    #[derive(serde::Serialize, serde::Deserialize)]
    struct Wrapped(#[serde(with = "super::wire_bytes")] Vec<u8>);

    #[expect(clippy::ref_option, reason = "serde(with) requires &Option<T> signature")]
    pub fn serialize<S: Serializer>(opt: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        match opt {
            Some(bytes) if s.is_human_readable() => {
                s.serialize_some(&base64::engine::general_purpose::STANDARD.encode(bytes))
            }
            Some(bytes) => {
                struct Borrowed<'a>(&'a [u8]);
                impl serde::Serialize for Borrowed<'_> {
                    fn serialize<S2: Serializer>(&self, s2: S2) -> Result<S2::Ok, S2::Error> {
                        s2.serialize_bytes(self.0)
                    }
                }
                s.serialize_some(&Borrowed(bytes))
            }
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        if d.is_human_readable() {
            let opt = Option::<String>::deserialize(d)?;
            opt.map(|enc| {
                base64::engine::general_purpose::STANDARD
                    .decode(enc.as_bytes())
                    .map_err(serde::de::Error::custom)
            })
            .transpose()
        } else {
            Ok(Option::<Wrapped>::deserialize(d)?.map(|w| w.0))
        }
    }
}

/// One framed message on the multiplexed wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Frame {
    Request { id: u64, op: Request },
    Response { id: u64, res: Response },
    Event(Event),
    Cancel { id: u64 },
}

/// Structured error returned by the remote agent (never closes the link).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: ErrorCode,
    pub errno: Option<i32>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCode {
    NotFound,
    PermissionDenied,
    AlreadyExists,
    IsDirectory,
    NotDirectory,
    InvalidInput,
    Unsupported,
    Cancelled,
    Io,
}

impl RpcError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self { code, errno: None, message: message.into() }
    }

    pub fn from_io(err: &std::io::Error) -> Self {
        let code = match err.kind() {
            std::io::ErrorKind::NotFound => ErrorCode::NotFound,
            std::io::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
            std::io::ErrorKind::AlreadyExists => ErrorCode::AlreadyExists,
            std::io::ErrorKind::InvalidInput => ErrorCode::InvalidInput,
            std::io::ErrorKind::Unsupported => ErrorCode::Unsupported,
            _ => match err.raw_os_error() {
                Some(21) => ErrorCode::IsDirectory,
                Some(20) => ErrorCode::NotDirectory,
                _ => ErrorCode::Io,
            },
        };
        Self { code, errno: err.raw_os_error(), message: err.to_string() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileKind {
    Regular,
    Directory,
    Symlink,
    Fifo,
    Socket,
    CharDevice,
    BlockDevice,
    Other,
}

/// Complete POSIX stat attributes matching Emacs `file-attributes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileAttr {
    pub kind: FileKind,
    pub symlink_target: Option<String>,
    pub nlinks: u64,
    pub uid: u32,
    pub gid: u32,
    pub atime_sec: i64,
    pub atime_nsec: u32,
    pub mtime_sec: i64,
    pub mtime_nsec: u32,
    pub ctime_sec: i64,
    pub ctime_nsec: u32,
    pub size: u64,
    pub mode: u32,
    pub inode: u64,
    pub dev: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    pub attr: Option<FileAttr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloOk {
    pub server_version: u16,
    pub uid: u32,
    pub gid: u32,
    pub user: String,
    pub home: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub pid: u32,
    pub capabilities: u32,
    pub daemon_epoch: u64,
    pub backend: String,
}

/// Compound 1-RTT probe for opening a remote file and detecting VC roots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenProbeResult {
    pub attr: Option<FileAttr>,
    pub truename: String,
    pub readable: bool,
    pub writable: bool,
    pub vc_root: Option<String>,
    pub vc_kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsInfo {
    pub total: u64,
    pub free: u64,
    pub avail: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecResult {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    #[serde(with = "wire_bytes")]
    pub stdout: Vec<u8>,
    #[serde(with = "wire_bytes")]
    pub stderr: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrepMatch {
    pub path: String,
    pub line: u32,
    pub column: u32,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysProcInfo {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub user: String,
    pub comm: String,
    pub args: String,
    pub state: String,
}

/// One daemon-owned persistent PTY, as `PtyList` and `PtyAttach` report it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyInfo {
    pub proc_id: u64,
    pub name: Option<String>,
    pub pid: u32,
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
    pub attached: bool,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WatchEventKind {
    Created,
    Deleted,
    Changed,
    Renamed,
    AttributeChanged,
    Stopped,
}

/// Client-to-server RPC request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    Hello {
        client_version: u16,
        capabilities: u32,
    },
    Ping,
    Stat {
        path: String,
        follow_links: bool,
    },
    Access {
        path: String,
        mode: u8,
    },
    Truename {
        path: String,
    },
    ReadLink {
        path: String,
    },
    OpenProbe {
        path: String,
        find_vc: bool,
    },
    ReadDir {
        path: String,
        with_attrs: bool,
        watch: bool,
    },
    ReadFile {
        path: String,
        offset: u64,
        max_bytes: Option<u64>,
        #[serde(with = "opt_wire_bytes")]
        if_hash_differs: Option<Vec<u8>>,
    },
    WriteFile {
        path: String,
        #[serde(with = "wire_bytes")]
        data: Vec<u8>,
        offset: Option<u64>,
        append: bool,
        atomic: bool,
        mode: Option<u32>,
    },
    Mkdir {
        path: String,
        parents: bool,
        mode: Option<u32>,
    },
    Remove {
        path: String,
        recursive: bool,
        is_dir: bool,
    },
    Rename {
        from: String,
        to: String,
        replace: bool,
    },
    Copy {
        from: String,
        to: String,
        replace: bool,
        preserve_time: bool,
    },
    Symlink {
        target: String,
        link_path: String,
        replace: bool,
    },
    HardLink {
        target: String,
        link_path: String,
        replace: bool,
    },
    SetModes {
        path: String,
        mode: u32,
    },
    SetTimes {
        path: String,
        atime_sec: i64,
        atime_nsec: u32,
        mtime_sec: i64,
        mtime_nsec: u32,
    },
    StatVfs {
        path: String,
    },
    ResolveExecPath {
        extra_paths: Vec<String>,
    },
    Exec {
        program: String,
        args: Vec<String>,
        cwd: String,
        env: Vec<(String, String)>,
        #[serde(with = "opt_wire_bytes")]
        stdin: Option<Vec<u8>>,
        capture_stdout: bool,
        capture_stderr: bool,
    },
    ProcSpawn {
        program: String,
        args: Vec<String>,
        cwd: String,
        env: Vec<(String, String)>,
        pty: Option<(u16, u16)>,
        separate_stderr: bool,
    },
    ProcInput {
        proc_id: u64,
        #[serde(with = "wire_bytes")]
        data: Vec<u8>,
        eof: bool,
    },
    ProcResize {
        proc_id: u64,
        cols: u16,
        rows: u16,
    },
    ProcSignal {
        proc_id: u64,
        signal: i32,
    },
    WatchAdd {
        path: String,
        watch_attributes: bool,
    },
    WatchRemove {
        watch_id: u64,
    },
    ProjectFiles {
        root: String,
        ignores: Vec<String>,
        max_entries: u32,
    },
    Grep {
        root: String,
        pattern: String,
        case_insensitive: bool,
        max_matches: u32,
    },
    SystemProcesses,
    /// Create a daemon-owned PTY, or return the running one called `name`.
    /// Never attaches: the caller sends `PtyAttach` once it routes output.
    PtyOpen {
        name: Option<String>,
        program: String,
        args: Vec<String>,
        cwd: String,
        env: Vec<(String, String)>,
        cols: u16,
        rows: u16,
    },
    PtyList,
    /// Route the PTY's output to this session (taking it over from any
    /// other), resize it, and replay its recent output before live bytes.
    PtyAttach {
        proc_id: u64,
        cols: u16,
        rows: u16,
    },
    PtyDetach {
        proc_id: u64,
    },
    /// Hang the PTY up (SIGHUP, then SIGKILL after a bound) and forget it.
    PtyClose {
        proc_id: u64,
    },
}

/// Server-to-client RPC response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    Ok,
    Error(RpcError),
    Hello(HelloOk),
    Pong,
    Bool(bool),
    Text(String),
    OptText(Option<String>),
    TextList(Vec<String>),
    Stat(Option<FileAttr>),
    OpenProbe(OpenProbeResult),
    DirListing {
        entries: Vec<DirEntry>,
        uid_names: Vec<(u32, String)>,
        gid_names: Vec<(u32, String)>,
        watched: bool,
    },
    FileData {
        #[serde(with = "wire_bytes")]
        data: Vec<u8>,
        total_size: u64,
        mtime_sec: i64,
        mtime_nsec: u32,
        #[serde(with = "wire_bytes")]
        sha256: Vec<u8>,
        unchanged: bool,
    },
    WriteOk {
        written: u64,
        attr: Option<FileAttr>,
    },
    FsInfo(FsInfo),
    Exec(ExecResult),
    ProcSpawned {
        proc_id: u64,
        pid: u32,
        tty_name: Option<String>,
    },
    WatchId(u64),
    GrepMatches(Vec<GrepMatch>),
    SysProcs(Vec<SysProcInfo>),
    PtyOpened {
        info: PtyInfo,
        created: bool,
    },
    PtyList(Vec<PtyInfo>),
    PtyAttached(PtyInfo),
}

/// Unsolicited server-to-client push event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    ProcOutput {
        proc_id: u64,
        stderr: bool,
        #[serde(with = "wire_bytes")]
        data: Vec<u8>,
    },
    ProcExit {
        proc_id: u64,
        exit_code: Option<i32>,
        signal: Option<i32>,
    },
    WatchEvent {
        watch_id: u64,
        path: String,
        kind: WatchEventKind,
        renamed_to: Option<String>,
    },
    CacheInvalidate {
        paths: Vec<String>,
    },
    /// The persistent PTY no longer streams to this client: another client
    /// took it over, or this one fell too far behind. The PTY runs on.
    PtyDetached {
        proc_id: u64,
    },
}

#[cfg(test)]
mod tests {
    use super::{Event, PtyInfo, Request, Response};

    fn postcard(value: &impl serde::Serialize) -> Vec<u8> {
        postcard::to_allocvec(value).expect("postcard encode")
    }

    #[test]
    fn persistent_pty_ops_append_without_moving_old_variants() {
        assert_eq!(postcard(&Request::Ping), [1]);
        assert_eq!(postcard(&Request::SystemProcesses), [29]);
        assert_eq!(postcard(&Request::PtyList), [31]);
        assert_eq!(postcard(&Request::PtyClose { proc_id: 3 }), [34, 3]);
        assert_eq!(postcard(&Response::SysProcs(Vec::new())), [18, 0]);
        assert_eq!(postcard(&Response::PtyList(Vec::new())), [20, 0]);
        assert_eq!(postcard(&Event::CacheInvalidate { paths: Vec::new() }), [3, 0]);
        assert_eq!(postcard(&Event::PtyDetached { proc_id: 2 }), [4, 2]);
    }

    #[test]
    fn pty_info_roundtrips_both_codecs() {
        let info = PtyInfo {
            proc_id: 1 << 40,
            name: Some("main".into()),
            pid: 42,
            cwd: "/srv".into(),
            cols: 120,
            rows: 40,
            attached: false,
            running: true,
            exit_code: None,
            signal: None,
            title: Some("vim".into()),
        };
        let res = Response::PtyOpened { info, created: true };
        let bin: Response = postcard::from_bytes(&postcard(&res)).expect("postcard decode");
        assert_eq!(bin, res);
        let json = serde_json::to_string(&res).expect("json encode");
        assert_eq!(serde_json::from_str::<Response>(&json).expect("json decode"), res);
    }
}
