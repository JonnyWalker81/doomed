//! Native file watcher (V26): one kernel watch per directory, basename
//! routing, rename pairing on a dedicated watcher thread, and synchronous
//! add/remove/valid on main.
mod inotify;
pub(crate) mod table;

pub(crate) use inotify::FileWatch;
pub(crate) use table::{Action, Client, Delivery, Spec, Target};
