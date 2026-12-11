//! Native remote machine primitives (`romacs--remote-*`), backed by
//! `crates/romacs-remote` (multiplexed binary RPC + push-invalidated cache).
#![expect(clippy::unnecessary_wraps, reason = "leaf primitive bodies return Out")]
use super::{Integer, Value};

// Return non-nil if FILENAME uses remote syntax (such as /ssh:host:/path or /tailscale:host:/path).
defsubr! { name = "romacs--remote-file-p", gnu = "romacs:remote", effect = Pure,
fn remote_file_p(cx, filename: Value) { cx.remote_file_p(filename) }}

// Parse remote FILENAME into (METHOD USER HOST PORT LOCALNAME PREFIX CONN-KEY), or nil if local.
defsubr! { name = "romacs--remote-parse", gnu = "romacs:remote", effect = Pure,
fn remote_parse(cx, filename: Value) { cx.remote_parse(filename) }}

// Build a remote file name string from METHOD, USER, HOST, PORT, and LOCALNAME.
defsubr! { name = "romacs--remote-make-name", gnu = "romacs:remote", effect = Pure,
fn remote_make_name(cx, method: Value, user: Value, host: Value, port: Value, localname: Value) {
    cx.remote_make_name(method, user, host, port, localname)
}}

// Expand remote NAME against optional DEFAULT-DIR, resolving `~' on the remote host when needed.
defsubr! { name = "romacs--remote-expand-file-name", gnu = "romacs:remote", effect = Reads,
fn remote_expand_file_name(cx, name: Value; optional default_dir: Value) {
    cx.remote_expand_file_name(name, default_dir)
}}

// Return non-nil if the remote connection for FILENAME is currently open and alive.
defsubr! { name = "romacs--remote-connected-p", gnu = "romacs:remote", effect = Reads,
fn remote_connected_p(cx, filename: Value) { cx.remote_connected_p(filename) }}

// Return Emacs `file-attributes' 12-element list for remote FILENAME, following symlinks if FOLLOW is non-nil.
defsubr! { name = "romacs--remote-stat", gnu = "romacs:remote", effect = Global,
fn remote_stat(cx, filename: Value; optional follow: Value, id_format: Value) {
    cx.remote_stat(filename, follow != Value::NIL, id_format)
}}

// Check POSIX access bitmask MODE (0=exists, 1=exec, 2=write, 4=read) on remote FILENAME.
defsubr! { name = "romacs--remote-access", gnu = "romacs:remote", effect = Global,
fn remote_access(cx, filename: Value, mode: Integer) {
    cx.remote_access(filename, mode.0)
}}

// Return the canonicalized truename (with remote prefix) of remote FILENAME.
defsubr! { name = "romacs--remote-truename", gnu = "romacs:remote", effect = Global,
fn remote_truename(cx, filename: Value) { cx.remote_truename(filename) }}

// Return the symlink target string of remote FILENAME, or nil if it is not a symlink.
defsubr! { name = "romacs--remote-read-link", gnu = "romacs:remote", effect = Global,
fn remote_read_link(cx, filename: Value) { cx.remote_read_link(filename) }}

// Run a single-RTT compound probe for remote FILENAME, returning a plist with :attr, :truename, :readable, :writable, :vc-root, and :vc-kind.
defsubr! { name = "romacs--remote-open-probe", gnu = "romacs:remote", effect = Global,
fn remote_open_probe(cx, filename: Value; optional find_vc: Value) {
    cx.remote_open_probe(filename, find_vc != Value::NIL)
}}

// List entries of remote directory FILENAME, optionally paired with `file-attributes' in ID-FORMAT.
defsubr! { name = "romacs--remote-read-dir", gnu = "romacs:remote", effect = Global,
fn remote_read_dir(cx, filename: Value; optional with_attrs: Value, id_format: Value) {
    cx.remote_read_dir(filename, with_attrs != Value::NIL, id_format)
}}

// Read remote FILENAME starting at OFFSET up to MAX-BYTES, returning (STRING TOTAL-SIZE MTIME IS-UTF8) directly decoded as UTF-8 when TRY-UTF8 is non-nil and valid.
defsubr! { name = "romacs--remote-read-file-text", gnu = "romacs:remote", effect = Global,
fn remote_read_file_text(cx, filename: Value; optional offset: Value, max_bytes: Value, try_utf8: Value) {
    cx.remote_read_file_text(filename, offset, max_bytes, try_utf8 != Value::NIL)
}}

// Read raw bytes from remote FILENAME starting at OFFSET up to MAX-BYTES; return (UNIBYTE-STRING TOTAL-SIZE MTIME).
defsubr! { name = "romacs--remote-read-file", gnu = "romacs:remote", effect = Global,
fn remote_read_file(cx, filename: Value; optional offset: Value, max_bytes: Value) {
    cx.remote_read_file(filename, offset, max_bytes)
}}

// Write raw BYTES to remote FILENAME with optional OFFSET, APPEND, ATOMIC rename, and MODE; return (WRITTEN . ATTRS).
defsubr! { name = "romacs--remote-write-file", gnu = "romacs:remote", effect = Global,
fn remote_write_file(cx, filename: Value, bytes: Value; optional offset: Value, append: Value, atomic: Value, mode: Value) {
    cx.remote_write_file(filename, bytes, offset, append != Value::NIL, atomic != Value::NIL, mode)
}}

// Create remote directory FILENAME, creating parent directories if PARENTS is non-nil and applying optional MODE.
defsubr! { name = "romacs--remote-mkdir", gnu = "romacs:remote", effect = Global,
fn remote_mkdir(cx, filename: Value; optional parents: Value, mode: Value) {
    cx.remote_mutate_op("mkdir", filename, Value::NIL, parents != Value::NIL, false, mode)
}}

// Delete remote FILENAME (or directory when IS-DIR/RECURSIVE is non-nil).
defsubr! { name = "romacs--remote-delete", gnu = "romacs:remote", effect = Global,
fn remote_delete(cx, filename: Value; optional recursive: Value, is_dir: Value) {
    cx.remote_mutate_op("delete", filename, Value::NIL, recursive != Value::NIL, is_dir != Value::NIL, Value::NIL)
}}

// Rename remote file FROM to TO on the same remote host, overwriting if REPLACE is non-nil.
defsubr! { name = "romacs--remote-rename", gnu = "romacs:remote", effect = Global,
fn remote_rename(cx, from: Value, to: Value; optional replace: Value) {
    cx.remote_mutate_op("rename", from, to, replace != Value::NIL, false, Value::NIL)
}}

// Copy remote file FROM to TO directly on the remote host without transferring bytes locally.
defsubr! { name = "romacs--remote-copy", gnu = "romacs:remote", effect = Global,
fn remote_copy(cx, from: Value, to: Value; optional replace: Value, preserve_time: Value) {
    cx.remote_mutate_op("copy", from, to, replace != Value::NIL, preserve_time != Value::NIL, Value::NIL)
}}

// Create remote symlink LINKNAME pointing to TARGET, replacing an existing link if REPLACE is non-nil.
defsubr! { name = "romacs--remote-symlink", gnu = "romacs:remote", effect = Global,
fn remote_symlink(cx, target: Value, linkname: Value; optional replace: Value) {
    cx.remote_mutate_op("symlink", linkname, target, replace != Value::NIL, false, Value::NIL)
}}

// Create remote hard link LINKNAME pointing to TARGET, replacing if REPLACE is non-nil.
defsubr! { name = "romacs--remote-hard-link", gnu = "romacs:remote", effect = Global,
fn remote_hard_link(cx, target: Value, linkname: Value; optional replace: Value) {
    cx.remote_mutate_op("hard-link", linkname, target, replace != Value::NIL, false, Value::NIL)
}}

// Set POSIX file mode bits MODE on remote FILENAME.
defsubr! { name = "romacs--remote-set-modes", gnu = "romacs:remote", effect = Global,
fn remote_set_modes(cx, filename: Value, mode: Integer) {
    let m = Value::integer(mode.0).unwrap_or(Value::NIL);
    cx.remote_mutate_op("set-modes", filename, Value::NIL, false, false, m)
}}

// Set access (ASEC, ANSEC) and modification (MSEC, MNSEC) timestamps on remote FILENAME.
defsubr! { name = "romacs--remote-set-times", gnu = "romacs:remote", effect = Global,
fn remote_set_times(cx, filename: Value, asec: Integer, ansec: Integer, msec: Integer, mnsec: Integer) {
    cx.remote_set_times(filename, asec.0, ansec.0, msec.0, mnsec.0)
}}

// Return (TOTAL FREE AVAIL) filesystem byte counts for remote FILENAME.
defsubr! { name = "romacs--remote-statvfs", gnu = "romacs:remote", effect = Global,
fn remote_statvfs(cx, filename: Value) { cx.remote_statvfs(filename) }}

// Return the remote host's PATH directories plus any existing EXTRA directories.
defsubr! { name = "romacs--remote-exec-path", gnu = "romacs:remote", effect = Global,
fn remote_exec_path(cx, filename: Value; optional extra: Value) {
    cx.remote_exec_path(filename, extra)
}}

// Run PROGRAM with ARGS synchronously in remote DIR with optional ENV and STDIN; return (STATUS STDOUT STDERR).
defsubr! { name = "romacs--remote-exec", gnu = "romacs:remote", effect = Global,
fn remote_exec(cx, dir: Value, program: Value, args: Value; optional env: Value, stdin: Value, capture_stdout: Value, capture_stderr: Value) {
    cx.remote_exec(dir, program, args, env, stdin, capture_stdout != Value::NIL, capture_stderr != Value::NIL)
}}

// Spawn a multiplexed remote process in DIR running ARGV and attach its bridged descriptors to Emacs process PROC.
defsubr! { name = "romacs--remote-proc-spawn", gnu = "romacs:remote", effect = Global,
fn remote_proc_spawn(cx, proc: Value, dir: Value, argv: Value; optional env: Value, pty_cols: Value, pty_rows: Value, stderrproc: Value) {
    cx.remote_proc_spawn(proc, dir, argv, env, pty_cols, pty_rows, stderrproc)
}}

// Register a native remote inotify watch on FILENAME and return (CONN-KEY . WATCH-ID).
defsubr! { name = "romacs--remote-watch-add", gnu = "romacs:remote", effect = Global,
fn remote_watch_add(cx, filename: Value; optional watch_attributes: Value) {
    cx.remote_watch_add(filename, watch_attributes != Value::NIL)
}}

// Remove remote watch WATCH-ID on connection CONN-KEY.
defsubr! { name = "romacs--remote-watch-rm", gnu = "romacs:remote", effect = Global,
fn remote_watch_rm(cx, conn_key: Value, watch_id: Integer) {
    cx.remote_watch_rm(conn_key, watch_id.0)
}}

// Drain queued remote file-watch events as a list of (CONN-KEY WATCH-ID PATH KIND RENAMED-TO).
defsubr! { name = "romacs--remote-drain-watches", gnu = "romacs:remote", effect = Global,
fn remote_drain_watches(cx) { cx.remote_drain_watches() }}

// Recursively list project files under remote DIR on the remote host, skipping IGNORES up to MAX-ENTRIES.
defsubr! { name = "romacs--remote-project-files", gnu = "romacs:remote", effect = Global,
fn remote_project_files(cx, dir: Value; optional ignores: Value, max_entries: Value) {
    cx.remote_project_files(dir, ignores, max_entries)
}}

// Search for PATTERN under remote DIR on the remote host; return list of (REL-PATH LINE COL TEXT).
defsubr! { name = "romacs--remote-grep", gnu = "romacs:remote", effect = Global,
fn remote_grep(cx, dir: Value, pattern: Value; optional case_insensitive: Value, max_matches: Value) {
    cx.remote_grep(dir, pattern, case_insensitive != Value::NIL, max_matches)
}}

// List remote system processes as an alist of (PID . ATTRIBUTES-ALIST) for `proced'.
defsubr! { name = "romacs--remote-system-processes", gnu = "romacs:remote", effect = Global,
fn remote_system_processes(cx, dir: Value) { cx.remote_system_processes(dir) }}

// Return a list of status plists for all open remote connections.
defsubr! { name = "romacs--remote-connections", gnu = "romacs:remote", effect = Reads,
fn remote_connections(cx) { cx.remote_connections() }}

// Close the remote connection identified by KEY; return non-nil if it was open.
defsubr! { name = "romacs--remote-disconnect", gnu = "romacs:remote", effect = Global,
fn remote_disconnect(cx, key: Value) {
    let k = cx.string_text(key)?;
    Ok(if cx.vm_remote_disconnect(&k) { Value::TRUE } else { Value::NIL })
}}

// Close all open remote connections and return the number closed.
defsubr! { name = "romacs--remote-disconnect-all", gnu = "romacs:remote", effect = Global,
fn remote_disconnect_all(cx) { Ok(cx.vm_remote_disconnect_all()) }}

// Measure round-trip latency to the remote host of FILENAME in microseconds.
defsubr! { name = "romacs--remote-ping", gnu = "romacs:remote", effect = Global,
fn remote_ping(cx, filename: Value) { cx.remote_ping(filename) }}

// Invalidate cached metadata and directory entries for remote FILENAME.
defsubr! { name = "romacs--remote-invalidate", gnu = "romacs:remote", effect = Global,
fn remote_invalidate(cx, filename: Value) { cx.remote_invalidate(filename) }}

// Discover Tailscale peers as a list of plists (:name :dns :ip :os :online :relay).
defsubr! { name = "romacs--remote-tailscale-peers", gnu = "romacs:remote", effect = Global,
fn remote_tailscale_peers(cx) { cx.remote_tailscale_peers() }}

// Discover concrete Host aliases from ~/.ssh/config.
defsubr! { name = "romacs--remote-ssh-hosts", gnu = "romacs:remote", effect = Global,
fn remote_ssh_hosts(cx) { cx.remote_ssh_hosts() }}

// Deploy the local `romacs-remote' binary to the remote host of FILENAME and reconnect natively.
defsubr! { name = "romacs--remote-deploy", gnu = "romacs:remote", effect = Global,
fn remote_deploy(cx, filename: Value; optional local_bin: Value) {
    cx.remote_deploy(filename, local_bin)
}}
