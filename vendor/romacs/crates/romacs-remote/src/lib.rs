//! Native multiplexed remote machine agent and client for Romacs.
//!
//! Replaces GNU TRAMP's shell-scraping PTY loop with a persistent binary RPC
//! protocol (`romacs-remote-proto`) over SSH stdio, direct Tailscale TCP,
//! containers, or an in-process mock transport.
#![forbid(unsafe_code)]
#![expect(clippy::missing_errors_doc, reason = "internal remote client/server crate; RpcError encodes every failure mode")]
#![expect(clippy::must_use_candidate, reason = "internal helpers do not require must_use boilerplate")]
#![expect(clippy::similar_names, reason = "POSIX atime/mtime/ctime and uid/gid pairs follow standard OS naming")]
#![expect(clippy::too_many_arguments, reason = "RPC wrappers mirror Emacs primitive argument lists")]
#![expect(clippy::cast_possible_truncation, reason = "bounded lengths, microsecond RTTs, and line counts fit target integer widths")]

pub mod client;
// The agent side waits on pidfds, watches with inotify and checks peers
// with SO_PEERCRED: Linux-only. Off Linux this machine is a client of a
// remote Linux agent, and `server_off.rs` refuses to serve.
#[cfg_attr(not(target_os = "linux"), path = "server_off.rs")]
pub mod server;

/// Zero-dependency Python 3 fallback agent speaking `RMTR` (`Codec::Json`).
pub const FALLBACK_PYTHON_AGENT: &str = include_str!("fallback_agent.py");
