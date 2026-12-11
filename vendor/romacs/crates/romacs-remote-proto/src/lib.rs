//! Wire protocol, framing, and remote file-name syntax for `romacs-remote`.
//!
//! Pure data and codecs: no evaluator, no threads, no host I/O beyond generic
//! `Read`/`Write` framing. Shared between the client inside Romacs and the
//! remote agent daemon (`romacs-remote`).
#![forbid(unsafe_code)]
#![expect(clippy::missing_errors_doc, reason = "internal wire protocol library; error variants are self-describing via FrameError")]
#![expect(clippy::must_use_candidate, reason = "protocol builders and formatters are pure helpers")]

pub mod frame;
pub mod msg;
pub mod path;

pub use frame::{
    Codec, FrameError, HANDSHAKE_MAGIC, MAX_FRAME_LEN, PROTOCOL_VERSION, read_frame,
    read_frame_with_hint, read_handshake, write_frame, write_frame_opts, write_frame_with_hint,
    write_handshake,
};
pub use msg::{
    CAP_COMPACT_FS, CAP_DAEMON_PERSIST, CAP_GREP, CAP_INOTIFY, CAP_PERSISTENT_PTY, CAP_PTY,
    CAP_TAILSCALE_DIRECT,
    DirEntry, Event, ExecResult, FileAttr, FileKind, Frame, FsInfo, GrepMatch, HelloOk,
    OpenProbeResult, PtyInfo, Request, Response, RpcError, SysProcInfo, WatchEventKind,
};
pub use path::{Hop, Method, RemotePath, expand_remote_file_name, format_remote_path, parse_remote_path};
