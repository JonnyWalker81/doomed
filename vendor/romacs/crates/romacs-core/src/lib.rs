//! The editor core: turn, wait and claim types the VM's command loop runs
//! on, and pure editor modules split out of `romacs-vm`.
//!
//! `romacs-core` never depends on `romacs-vm`. Editor objects appear here
//! as ids; the VM keeps its own Lisp values.

#![forbid(unsafe_code)]

pub mod bidi;
pub mod claims;
pub mod turn;
pub mod window_geometry;

pub use turn::{BufferId, Busy, Step, TurnId, Wait, Woke};
