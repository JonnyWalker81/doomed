//! Session summary rows read directly from session directories on disk
//! (`manifest.json`, `status.json`, `host.json`, `journal.jsonl`, and
//! stop/cancel markers), without `SQLite`.
//!
//! Single keyed resolver rule (`read_one`): `status.json` is authoritative when
//! `host.json` exists, is not `notesOnly`, has a non-empty `hostRun` matching
//! `status.json`, and `status.json`'s `harness` matches `manifest.json`
//! (regardless of `ring`). Any pre-ring or stale directory derives its row
//! directly from `manifest.json`, markers, and `journal.jsonl` mtime.

use rustix::fd::OwnedFd;
use serde_json::Value as Json;
use std::collections::HashSet;
use std::fs::File;
use std::hash::BuildHasher;
use std::io::{self, Read};
use std::path::Path;

/// A nanosecond wall-clock timestamp `(seconds, nanoseconds)`.
pub type Stamp = (i64, i64);

/// Exact watermark for `rows_since`: the high-water `(sec, nsec)` floor plus
/// the `(id/file:ino:size)` keys already reported at that exact floor so
/// same-tick renames are never lost.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SincePlace {
    pub stamp: Stamp,
    pub at_floor: Vec<String>,
}

/// A session's summary row, matching the 23 columns of
/// `romacs-agent-store--row-columns` plus `request` for idempotency lookups.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionRow {
    pub id: String,
    pub dir: String,
    pub harness: String,
    pub provider: String,
    pub model: Option<String>,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub parent: Option<String>,
    pub state: String,
    pub last_time: Option<f64>,
    pub cost: Option<f64>,
    pub input_seq: Option<i64>,
    pub done_seq: i64,
    pub seen_seq: Option<i64>,
    pub settled_seq: Option<i64>,
    pub effort: Option<String>,
    pub plan: bool,
    pub permission_mode: Option<String>,
    pub context_used: Option<i64>,
    pub context_window: Option<i64>,
    pub resume_time: Option<f64>,
    pub failed: bool,
    pub plan_offer: Option<i64>,
    pub request: Option<String>,
    pub config_dir: Option<String>,
    pub harness_session: Option<String>,
    pub imported_path: Option<String>,
}

/// Result of an ID-only candidate selection scan (`read_candidates`).
#[derive(Clone, Debug, Default)]
pub struct CandidatesResult {
    /// Non-excluded IDs whose `status.json` sniffed an attention state.
    pub attention: Vec<String>,
    /// Page `[offset, offset + limit)` of non-excluded `(id, mtime_secs)`
    /// candidates ordered newest-first.
    pub recent: Vec<(String, f64)>,
    /// Remaining non-excluded candidates after this page.
    pub more: usize,
    /// Total session directories found in the root.
    pub total: usize,
}

/// One candidate discovered by scanning a session directory.
#[derive(Clone, Debug)]
struct CandidateEntry {
    id: String,
    time: f64,
    attention: bool,
    visible: bool,
}

enum ScannedDir {
    Counted,
    Entry(CandidateEntry),
}

/// Filtering options for `read_candidates`.
#[derive(Clone, Copy, Debug)]
pub struct CandidateFilter {
    pub include_children: bool,
    pub include_settled: bool,
    pub want_attention: bool,
}

/// Open `root` as a directory fd, or `None` when `root` does not exist.
fn open_root(root: &Path) -> io::Result<Option<OwnedFd>> {
    #[cfg(target_os = "linux")]
    let flags = rustix::fs::OFlags::PATH | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC;
    // No O_PATH on macOS: a read-only directory descriptor.
    #[cfg(not(target_os = "linux"))]
    let flags = rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC;
    // HOST(rustix::file, acquisition): open agent state root directory for relative statx and reads
    match rustix::fs::open(root, flags, rustix::fs::Mode::empty()) {
        Ok(fd) => Ok(Some(fd)),
        Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR) => Ok(None),
        Err(err) => Err(io::Error::from(err)),
    }
}

#[cfg(not(target_os = "linux"))]
fn stat_at(dir: impl std::os::fd::AsFd, rel: impl rustix::path::Arg) -> Option<rustix::fs::Stat> {
    // No statx on macOS: fstatat gives the same fields.
    rustix::fs::statat(dir, rel, rustix::fs::AtFlags::empty()).ok()
}

/// Read the `mtime` of `rel` under `root_fd` using `statx`, or `None` if absent.
fn statx_mtime(root_fd: &OwnedFd, rel: &str) -> Option<Stamp> {
    // HOST(rustix::file, pure): read session metadata mtime without opening the file
    #[cfg(target_os = "linux")]
    {
        let st = rustix::fs::statx(root_fd, rel, rustix::fs::AtFlags::empty(), rustix::fs::StatxFlags::MTIME).ok()?;
        Some((st.stx_mtime.tv_sec, i64::from(st.stx_mtime.tv_nsec)))
    }
    #[cfg(not(target_os = "linux"))]
    { let st = stat_at(root_fd, rel)?; Some((st.st_mtime, st.st_mtime_nsec)) }
}

/// Whether `rel` exists under `root_fd`.
fn statx_exists(root_fd: &OwnedFd, rel: &str) -> bool {
    // HOST(rustix::file, pure): check presence of session marker file without opening it
    #[cfg(target_os = "linux")]
    { rustix::fs::statx(root_fd, rel, rustix::fs::AtFlags::empty(), rustix::fs::StatxFlags::TYPE).is_ok() }
    #[cfg(not(target_os = "linux"))]
    { stat_at(root_fd, rel).is_some() }
}

/// Read raw bytes of `rel` under `root_fd` into `buf`, returning true on success.
fn read_bytes_at(root_fd: &OwnedFd, rel: &str, buf: &mut Vec<u8>) -> bool {
    let flags = rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC | rustix::fs::OFlags::NONBLOCK;
    // HOST(rustix::file, acquisition): open session metadata file non-blocking relative to root fd
    let Ok(fd) = rustix::fs::openat(root_fd, rel, flags, rustix::fs::Mode::empty()) else {
        return false;
    };
    buf.clear();
    File::from(fd).read_to_end(buf).is_ok()
}

/// Read `rel` under `root_fd` into `buf` as parsed JSON, or `None` if missing/invalid.
fn read_json_at(root_fd: &OwnedFd, rel: &str, buf: &mut Vec<u8>) -> Option<Json> {
    read_bytes_at(root_fd, rel, buf).then(|| serde_json::from_slice(buf).ok()).flatten()
}

/// Whether a directory name in the state root can be a session directory.
fn is_candidate_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && name != "marks"
}

/// List candidate subdirectory names in `root` using `d_type` when available.
fn dir_names(root: &Path) -> io::Result<Vec<String>> {
    // HOST(std::fs, read_dir, pure): list session directories under the agent state root
    let entries = match std::fs::read_dir(root) {
        Ok(it) => it,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        // HOST(Path::is_dir, Path::is_symlink, pure): inspect DirEntry d_type without extra stat
        if !ft.is_dir() && !ft.is_symlink() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else { continue };
        if is_candidate_name(&name) {
            out.push(name);
        }
    }
    Ok(out)
}

fn rel_path<'a>(rel: &'a mut String, id: &str, suffix: &str) -> &'a str {
    rel.clear();
    rel.push_str(id);
    rel.push_str(suffix);
    rel.as_str()
}

/// List session directory names under `root`, optionally matching `prefix`,
/// checking `manifest.json` presence via `statx` with zero file reads.
///
/// # Errors
/// Returns an I/O error if `root` exists but cannot be opened or listed.
pub fn list_ids(root: &Path, prefix: Option<&str>) -> io::Result<Vec<String>> {
    let Some(root_fd) = open_root(root)? else {
        return Ok(Vec::new());
    };
    let mut ids = Vec::new();
    let mut rel = String::with_capacity(64);
    for id in dir_names(root)? {
        if prefix.is_none_or(|p| id.starts_with(p)) && statx_exists(&root_fd, rel_path(&mut rel, &id, "/manifest.json")) {
            ids.push(id);
        }
    }
    ids.sort();
    Ok(ids)
}

/// Parse Linux `/proc/<pid>/stat` into `(state_byte, starttime_ticks)`.
fn parse_proc_stat(text: &str) -> Option<(u8, u64)> {
    let after = text.rsplit_once(')')?.1;
    let mut fields = after.split_whitespace();
    let state = fields.next()?.as_bytes().first().copied()?;
    let start_ticks = fields.nth(18)?.parse().ok()?;
    Some((state, start_ticks))
}

fn host_pid(host: &Json) -> Option<u32> {
    if let Some(pid) = host.get("pid").and_then(Json::as_u64).and_then(|p| u32::try_from(p).ok()) {
        return Some(pid);
    }
    host.get("hostRun")
        .and_then(Json::as_str)
        .and_then(|run| run.split_once('-'))
        .and_then(|(pid, _)| pid.parse::<u32>().ok())
}

/// One liveness rule for every harness: a host with a PID in `host.json` or
/// `hostRun` is alive iff `/proc/<pid>/stat` exists, is not zombie/dead, and
/// matches `host.json`'s `startTime` when recorded.
fn host_pid_alive(host: &Json) -> bool {
    let Some(pid) = host_pid(host) else {
        return true;
    };
    let path = format!("/proc/{pid}/stat");
    // HOST(std::fs, pure): check supervisor liveness and start time in /proc
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let Some((state, start_ticks)) = parse_proc_stat(&text) else {
        return false;
    };
    if matches!(state, b'Z' | b'X') {
        return false;
    }
    host.get("startTime").and_then(Json::as_u64).is_none_or(|expected| start_ticks == expected)
}

fn read_valid_status(
    root_fd: &OwnedFd,
    id: &str,
    manifest: &Json,
    rel: &mut String,
    buf: &mut Vec<u8>,
) -> Option<(Json, Json)> {
    let status = read_json_at(root_fd, rel_path(rel, id, "/status.json"), buf)?;
    let host = read_json_at(root_fd, rel_path(rel, id, "/host.json"), buf)?;
    status_matches(manifest, &status, &host).then_some((status, host))
}

fn row_is_settled(settled_seq: Option<i64>, status: Option<&Json>, seen_seq: Option<i64>) -> bool {
    let Some(settled) = settled_seq else {
        return false;
    };
    if settled == -1 {
        return true;
    }
    let input = status.and_then(|s| json_i64(s, "turnSeq")).unwrap_or(0);
    let done = status.and_then(|s| json_i64(s, "doneSeq")).or(seen_seq).unwrap_or(0);
    settled >= input.max(done)
}

fn row_display_time(
    root_fd: &OwnedFd,
    id: &str,
    manifest: &Json,
    status: Option<&Json>,
    journal_stamp: Option<Stamp>,
    rel: &mut String,
) -> Option<f64> {
    if let Some(st) = status {
        json_f64(st, "updated")
            .or_else(|| statx_mtime(root_fd, rel_path(rel, id, "/status.json")).map(stamp_secs))
            .or_else(|| json_f64(manifest, "created"))
    } else {
        journal_stamp
            .map(stamp_secs)
            .or_else(|| json_f64(manifest, "created"))
            .or_else(|| statx_mtime(root_fd, rel_path(rel, id, "/manifest.json")).map(stamp_secs))
    }
}

fn inspect_candidate(
    root_fd: &OwnedFd,
    id: &str,
    filter: CandidateFilter,
    rel: &mut String,
    buf: &mut Vec<u8>,
) -> Option<ScannedDir> {
    let manifest = read_json_at(root_fd, rel_path(rel, id, "/manifest.json"), buf)?;
    if !manifest.is_object() {
        return None;
    }
    let settled_seq = json_i64(&manifest, "settledSeq");
    if !filter.include_settled && settled_seq == Some(-1) {
        return Some(ScannedDir::Counted);
    }
    let is_child = manifest.get("options").and_then(|o| o.get("parent")).and_then(Json::as_str).is_some();
    if !filter.include_children && is_child && !filter.want_attention {
        return Some(ScannedDir::Counted);
    }
    let valid = read_valid_status(root_fd, id, &manifest, rel, buf);
    let status_ref = valid.as_ref().map(|(s, _)| s);
    let attention = filter.want_attention
        && settled_seq != Some(-1)
        && valid.as_ref().is_some_and(|(st, host)| status_is_attention(root_fd, id, st, host, rel, buf));
    let visible = (filter.include_children || !is_child)
        && (filter.include_settled || !row_is_settled(settled_seq, status_ref, json_i64(&manifest, "seenSeq")));
    if !attention && !visible {
        return Some(ScannedDir::Counted);
    }
    let journal_stamp = if visible && valid.is_none() {
        statx_mtime(root_fd, rel_path(rel, id, "/journal.jsonl"))
    } else {
        None
    };
    let time = if visible {
        row_display_time(root_fd, id, &manifest, status_ref, journal_stamp, rel).unwrap_or(0.0)
    } else {
        0.0
    };
    Some(ScannedDir::Entry(CandidateEntry { id: id.to_owned(), time, attention, visible }))
}

fn status_is_attention(
    root_fd: &OwnedFd,
    id: &str,
    status: &Json,
    host: &Json,
    rel: &mut String,
    buf: &mut Vec<u8>,
) -> bool {
    let failed = matches!(status.get("failed"), Some(Json::String(_) | Json::Bool(true)));
    let plan_offer = json_i64(status, "planOffer").is_some();
    if failed || plan_offer {
        return true;
    }
    let mapped = map_host_state(status.get("state").and_then(Json::as_str).unwrap_or("detached"));
    if !matches!(mapped, "starting" | "running" | "waiting-approval") {
        return false;
    }
    !statx_exists(root_fd, rel_path(rel, id, "/cancelled"))
        && read_stopped_state(root_fd, id, rel, buf).is_none()
        && host_pid_alive(host)
}

fn scan_chunk<S: BuildHasher + Sync>(
    root_fd: &OwnedFd,
    ids: &[String],
    exclude: &HashSet<String, S>,
    filter: CandidateFilter,
) -> (usize, Vec<CandidateEntry>) {
    let (mut total, mut entries) = (0usize, Vec::new());
    let (mut rel, mut buf) = (String::with_capacity(64), Vec::with_capacity(2048));
    for id in ids {
        if let Some(scanned) = inspect_candidate(root_fd, id, filter, &mut rel, &mut buf) {
            total += 1;
            if let ScannedDir::Entry(entry) = scanned
                && !exclude.contains(&entry.id)
            {
                entries.push(entry);
            }
        }
    }
    (total, entries)
}

fn scan_candidates<S: BuildHasher + Sync>(
    root: &Path,
    root_fd: &OwnedFd,
    exclude: &HashSet<String, S>,
    filter: CandidateFilter,
) -> io::Result<(usize, Vec<CandidateEntry>)> {
    let names = dir_names(root)?;
    let (mut total, mut out) = (0usize, Vec::new());
    for (n, chunk) in super::par_map_chunks(&names, 256, |chunk| scan_chunk(root_fd, chunk, exclude, filter)) {
        total += n;
        out.extend(chunk);
    }
    Ok((total, out))
}

/// Convert a `(sec, nsec)` stamp to floating-point Unix seconds.
#[expect(clippy::cast_precision_loss, reason = "Unix epoch timestamps fit in f64 with sub-microsecond precision")]
fn stamp_secs(stamp: Stamp) -> f64 {
    stamp.0 as f64 + (stamp.1 as f64) * 1e-9
}

/// Map a ring host `status.json` state string to the board/row state name.
fn map_host_state(raw: &str) -> &'static str {
    match raw {
        "ask" | "waiting-approval" => "waiting-approval",
        "exited" | "ended" => "ended",
        "starting" => "starting",
        "running" => "running",
        "idle" => "idle",
        "unstarted" => "unstarted",
        _ => "detached",
    }
}

/// Extract an optional non-null string field from a JSON object.
fn json_str(obj: &Json, key: &str) -> Option<String> {
    obj.get(key).and_then(Json::as_str).map(str::to_owned)
}

/// Extract an optional integer field from a JSON object.
fn json_i64(obj: &Json, key: &str) -> Option<i64> {
    obj.get(key).and_then(Json::as_i64)
}

/// Extract an optional finite floating-point field from a JSON object.
fn json_f64(obj: &Json, key: &str) -> Option<f64> {
    obj.get(key).and_then(Json::as_f64).filter(|v| v.is_finite())
}

/// Status authority check: `host.json` must not be `notesOnly`, its non-empty
/// `hostRun` must match `status.json`, and `status.json`'s `harness` must match
/// `manifest.json` (regardless of whether `ring` is set).
fn status_matches(manifest: &Json, status: &Json, host: &Json) -> bool {
    if host.get("notesOnly").and_then(Json::as_bool) == Some(true) {
        return false;
    }
    let Some(host_run) = host.get("hostRun").and_then(Json::as_str).filter(|s| !s.is_empty()) else {
        return false;
    };
    if status.get("hostRun").and_then(Json::as_str) != Some(host_run) {
        return false;
    }
    let Some(m_harness) = manifest.get("harness").and_then(Json::as_str).filter(|s| !s.is_empty()) else {
        return false;
    };
    status.get("harness").and_then(Json::as_str) == Some(m_harness)
}

fn read_stopped_state(root_fd: &OwnedFd, id: &str, rel: &mut String, buf: &mut Vec<u8>) -> Option<&'static str> {
    let path = rel_path(rel, id, "/stopped");
    statx_exists(root_fd, path).then(|| {
        if read_bytes_at(root_fd, path, buf) && buf.as_slice() == b"reaped" { "idle" } else { "ended" }
    })
}

fn derive_state(
    root_fd: &OwnedFd,
    id: &str,
    manifest: &Json,
    valid: Option<&(Json, Json)>,
    has_journal: bool,
    rel: &mut String,
    buf: &mut Vec<u8>,
) -> &'static str {
    if statx_exists(root_fd, rel_path(rel, id, "/cancelled")) {
        "ended"
    } else if let Some(st) = read_stopped_state(root_fd, id, rel, buf) {
        st
    } else if let Some((st, host)) = valid {
        let mapped = map_host_state(st.get("state").and_then(Json::as_str).unwrap_or("detached"));
        if matches!(mapped, "starting" | "running" | "waiting-approval") && !host_pid_alive(host) {
            "ended"
        } else {
            mapped
        }
    } else if has_journal || json_i64(manifest, "seenSeq").is_some() {
        "idle"
    } else {
        "unstarted"
    }
}

/// Build a `SessionRow` from `manifest.json` plus optional validated `status.json`.
fn build_row(
    fallback_id: &str,
    dir: String,
    manifest: &Json,
    status: Option<&Json>,
    state: String,
    last_time: Option<f64>,
) -> Option<SessionRow> {
    if !manifest.is_object() {
        return None;
    }
    let harness = json_str(manifest, "harness").unwrap_or_else(|| "claude".to_owned());
    let options = manifest.get("options").filter(|v| v.is_object());
    let seen_seq = json_i64(manifest, "seenSeq");
    Some(SessionRow {
        id: json_str(manifest, "id").unwrap_or_else(|| fallback_id.to_owned()),
        dir,
        provider: json_str(manifest, "provider").unwrap_or_else(|| harness.clone()),
        harness,
        model: status.and_then(|s| json_str(s, "model")).or_else(|| options.and_then(|o| json_str(o, "model"))),
        title: json_str(manifest, "title"),
        cwd: json_str(manifest, "cwd"),
        parent: options.and_then(|o| json_str(o, "parent")),
        state,
        last_time,
        cost: status.and_then(|s| json_f64(s, "cost")),
        input_seq: status.and_then(|s| json_i64(s, "turnSeq")),
        done_seq: status.and_then(|s| json_i64(s, "doneSeq")).or(seen_seq).unwrap_or(0),
        seen_seq,
        settled_seq: json_i64(manifest, "settledSeq"),
        effort: options.and_then(|o| json_str(o, "effort")),
        plan: options.and_then(|o| o.get("plan")).and_then(Json::as_bool).unwrap_or(false),
        permission_mode: status.and_then(|s| json_str(s, "permissionMode")),
        context_used: status.and_then(|s| json_i64(s, "contextUsed")),
        context_window: status.and_then(|s| json_i64(s, "contextWindow")),
        resume_time: json_f64(manifest, "resumeAt"),
        failed: status.is_some_and(|s| matches!(s.get("failed"), Some(Json::String(_) | Json::Bool(true)))),
        plan_offer: status.and_then(|s| json_i64(s, "planOffer")),
        request: options.and_then(|o| json_str(o, "request")),
        config_dir: json_str(manifest, "configDir"),
        harness_session: json_str(manifest, "harnessSession"),
        imported_path: manifest.get("imported").and_then(|v| v.get("path")).and_then(Json::as_str).map(str::to_owned),
    })
}

/// Read one session directory into `SessionRow` (using validated `status.json`
/// when `host.json` matches and the supervisor PID is live, else deriving
/// legacy/ended state from `manifest.json`, markers, and `journal.jsonl`).
/// Whether JSON text `buf` may hold the string `needle` as a value: its
/// bytes appear raw, or `buf` has an escape, which only decoding can judge.
/// Cheap rejection before a parse, never a match on its own.
fn may_hold(buf: &[u8], needle: &str) -> bool {
    memchr::memmem::find(buf, needle.as_bytes()).is_some() || memchr::memchr(b'\\', buf).is_some()
}

/// The decoded `options.parent` of a session manifest.
fn manifest_parent(manifest: &Json) -> Option<&str> {
    manifest.get("options").filter(|v| v.is_object()).and_then(|o| o.get("parent")).and_then(Json::as_str)
}

fn read_dir_row(
    root: &Path,
    root_fd: &OwnedFd,
    id: &str,
    parent_filter: Option<&str>,
    rel: &mut String,
    buf: &mut Vec<u8>,
) -> Option<SessionRow> {
    if !read_bytes_at(root_fd, rel_path(rel, id, "/manifest.json"), buf) {
        return None;
    }
    if parent_filter.is_some_and(|p| !may_hold(buf, p)) {
        return None;
    }
    let manifest: Json = serde_json::from_slice(buf).ok()?;
    if parent_filter.is_some_and(|p| manifest_parent(&manifest) != Some(p)) {
        return None;
    }
    let valid = read_valid_status(root_fd, id, &manifest, rel, buf);
    let journal_stamp = if valid.is_none() {
        statx_mtime(root_fd, rel_path(rel, id, "/journal.jsonl"))
    } else {
        None
    };
    let state = derive_state(root_fd, id, &manifest, valid.as_ref(), journal_stamp.is_some(), rel, buf);
    let last_time = row_display_time(root_fd, id, &manifest, valid.as_ref().map(|(s, _)| s), journal_stamp, rel);
    let dir = root.join(id).to_string_lossy().into_owned();
    build_row(id, dir, &manifest, valid.as_ref().map(|(s, _)| s), state.to_owned(), last_time)
}

fn sort_rows_desc(rows: &mut [SessionRow]) {
    rows.sort_by(|a, b| b.last_time.unwrap_or(0.0).total_cmp(&a.last_time.unwrap_or(0.0)).then_with(|| b.id.cmp(&a.id)));
}

/// Read a single session row by `id` from disk, or `None` if absent.
///
/// # Errors
/// Returns an I/O error if `root` exists but cannot be opened.
pub fn read_one(root: &Path, id: &str) -> io::Result<Option<SessionRow>> {
    if !is_candidate_name(id) || id.contains('/') {
        return Ok(None);
    }
    let Some(root_fd) = open_root(root)? else {
        return Ok(None);
    };
    let mut rel = String::with_capacity(id.len() + 16);
    let mut buf = Vec::with_capacity(4096);
    Ok(read_dir_row(root, &root_fd, id, None, &mut rel, &mut buf))
}

/// Select filtered candidate IDs in one scan: attention IDs (on `offset == 0`)
/// plus page `[offset, offset + limit)` of non-excluded visible `(id, time)`
/// candidates sorted by displayed time newest-first.
///
/// # Errors
/// Returns an I/O error if `root` exists but cannot be opened or listed.
pub fn read_candidates<S: BuildHasher + Sync>(
    root: &Path,
    exclude: &HashSet<String, S>,
    offset: usize,
    limit: usize,
    include_children: bool,
    include_settled: bool,
) -> io::Result<CandidatesResult> {
    let Some(root_fd) = open_root(root)? else { return Ok(CandidatesResult::default()) };
    let filter = CandidateFilter { include_children, include_settled, want_attention: offset == 0 };
    let (total, entries) = scan_candidates(root, &root_fd, exclude, filter)?;
    let mut attention = Vec::new();
    let mut visible = Vec::new();
    for entry in entries {
        if entry.attention {
            attention.push(entry.id.clone());
        }
        if entry.visible {
            visible.push((entry.id, entry.time));
        }
    }
    visible.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    let start = offset.min(visible.len());
    let span = if offset == 0 { limit.saturating_add(attention.len()) } else { limit };
    let end = start.saturating_add(span).min(visible.len());
    let recent = visible[start..end].to_vec();
    Ok(CandidatesResult { attention, recent, more: visible.len() - end, total })
}

/// Read every non-excluded session row in `root` (optionally filtered to
/// direct children of `parent`), sorted newest first.
///
/// # Errors
/// Returns an I/O error if `root` exists but cannot be opened or listed.
pub fn read_all<S: BuildHasher + Sync>(root: &Path, parent: Option<&str>, exclude: &HashSet<String, S>) -> io::Result<Vec<SessionRow>> {
    let Some(root_fd) = open_root(root)? else { return Ok(Vec::new()) };
    let names = dir_names(root)?;
    let mut rows: Vec<SessionRow> = super::par_map_chunks(&names, 256, |chunk| {
        let (mut out, mut rel, mut buf) = (Vec::new(), String::with_capacity(64), Vec::with_capacity(4096));
        for id in chunk {
            if !exclude.contains(id)
                && let Some(row) = read_dir_row(root, &root_fd, id, parent, &mut rel, &mut buf)
            {
                out.push(row);
            }
        }
        out
    }).into_iter().flatten().collect();
    sort_rows_desc(&mut rows);
    Ok(rows)
}

/// Read `(mtime, ino, size)` of `rel` under `root_fd` in one `statx` call.
fn statx_meta(root_fd: &OwnedFd, rel: &str) -> Option<(Stamp, u64, u64)> {
    #[cfg(target_os = "linux")]
    {
        let mask = rustix::fs::StatxFlags::MTIME | rustix::fs::StatxFlags::INO | rustix::fs::StatxFlags::SIZE;
        // HOST(rustix::file, pure): read session metadata mtime, inode and size without opening the file
        let st = rustix::fs::statx(root_fd, rel, rustix::fs::AtFlags::empty(), mask).ok()?;
        Some(((st.stx_mtime.tv_sec, i64::from(st.stx_mtime.tv_nsec)), st.stx_ino, st.stx_size))
    }
    #[cfg(not(target_os = "linux"))]
    { let st = stat_at(root_fd, rel)?; Some(((st.st_mtime, st.st_mtime_nsec), st.st_ino, st.st_size as u64)) }
}

const WATCHED_SUFFIXES: [&str; 6] = [
    "/status.json",
    "/host.json",
    "/journal.jsonl",
    "/manifest.json",
    "/stopped",
    "/cancelled",
];

/// Return `(changed_ids, next_place)` for sessions whose `status.json`,
/// `host.json`, `journal.jsonl`, `manifest.json`, `stopped`, or `cancelled`
/// advanced past `since` (either strictly newer mtime, or at the exact floor
/// mtime with a `(id/file:ino:size)` key not yet reported at that floor), with
/// zero file reads.
///
/// # Errors
/// Returns an I/O error if `root` exists but cannot be opened or listed.
pub fn rows_since(root: &Path, since: Option<&SincePlace>) -> io::Result<(Vec<String>, SincePlace)> {
    let Some(root_fd) = open_root(root)? else {
        return Ok((Vec::new(), since.cloned().unwrap_or_default()));
    };
    let floor = since.map(|p| p.stamp);
    let seen: HashSet<&str> = since.map_or_else(HashSet::new, |p| p.at_floor.iter().map(String::as_str).collect());
    let mut max_stamp = floor.unwrap_or((0, 0));
    let mut at_max: Vec<String> = Vec::new();
    let mut changed = Vec::new();
    let mut rel = String::with_capacity(64);
    for id in dir_names(root)? {
        let mut id_changed = false;
        for suffix in WATCHED_SUFFIXES {
            let Some((stamp, ino, size)) = statx_meta(&root_fd, rel_path(&mut rel, &id, suffix)) else {
                continue;
            };
            let need_key = stamp >= max_stamp || floor == Some(stamp);
            let key = need_key.then(|| format!("{id}{suffix}:{ino}:{size}"));
            if stamp > max_stamp {
                max_stamp = stamp;
                at_max.clear();
                if let Some(k) = &key { at_max.push(k.clone()); }
            } else if stamp == max_stamp
                && let Some(k) = &key
            {
                at_max.push(k.clone());
            }
            if let Some(f) = floor
                && (stamp > f || (stamp == f && key.as_deref().is_some_and(|k| !seen.contains(k))))
            {
                id_changed = true;
            }
        }
        if id_changed {
            changed.push(id);
        }
    }
    at_max.sort();
    changed.sort();
    Ok((changed, SincePlace { stamp: max_stamp, at_floor: at_max }))
}

/// Find the first non-excluded session in `root` (newest-first) whose manifest
/// matches `parent` and `request`.
///
/// # Errors
/// Returns an I/O error if `root` exists but cannot be opened or listed.
pub fn find_requested<S: BuildHasher>(
    root: &Path,
    parent: Option<&str>,
    request: &str,
    exclude: &HashSet<String, S>,
) -> io::Result<Option<String>> {
    let Some(root_fd) = open_root(root)? else {
        return Ok(None);
    };
    let mut rel = String::with_capacity(64);
    let mut scored: Vec<(Stamp, String)> = Vec::new();
    for id in dir_names(root)? {
        if exclude.contains(&id) {
            continue;
        }
        rel.clear();
        rel.push_str(&id);
        rel.push_str("/manifest.json");
        if let Some(st) = statx_mtime(&root_fd, &rel) {
            scored.push((st, id));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut buf = Vec::with_capacity(4096);
    for (_, id) in scored {
        rel.clear();
        rel.push_str(&id);
        rel.push_str("/manifest.json");
        if !read_bytes_at(&root_fd, &rel, &mut buf) || !may_hold(&buf, request) {
            continue;
        }
        let Some(manifest) = serde_json::from_slice::<Json>(&buf).ok() else {
            continue;
        };
        let options = manifest.get("options").filter(|v| v.is_object());
        let req_match = options.and_then(|o| o.get("request")).and_then(Json::as_str) == Some(request);
        let par_match = manifest_parent(&manifest) == parent;
        if req_match && par_match {
            return Ok(Some(json_str(&manifest, "id").unwrap_or(id)));
        }
    }
    Ok(None)
}

/// Acquire a non-blocking exclusive `flock` on `root/owner.lock` (`0o600`).
/// Returns `Ok(Some(file))` when acquired, or `Ok(None)` when another process holds it.
///
/// # Errors
/// Returns an I/O error if `root` cannot be created or `owner.lock` cannot be opened.
pub fn try_lock_owner(root: &Path) -> io::Result<Option<File>> {
    // HOST(std::fs, escape): ensure agents state root exists before opening owner.lock
    std::fs::create_dir_all(root)?;
    let lock_path = root.join("owner.lock");
    let flags = rustix::fs::OFlags::RDWR | rustix::fs::OFlags::CREATE | rustix::fs::OFlags::CLOEXEC;
    let mode = rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR;
    // HOST(rustix::file, acquisition): open agents state root owner.lock for exclusive flock
    let fd = rustix::fs::open(&lock_path, flags, mode).map_err(io::Error::from)?;
    match rustix::fs::flock(&fd, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(File::from(fd))),
        Err(rustix::io::Errno::WOULDBLOCK) => Ok(None),
        Err(err) => Err(io::Error::from(err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::fs::{Timespec, Timestamps};
    use serde_json::json;
    use tempfile::TempDir;

    fn set_mtime(path: &Path, secs: i64, nsec: i64) {
        let ts = Timespec { tv_sec: secs, tv_nsec: nsec };
        let times = Timestamps { last_access: ts, last_modification: ts };
        rustix::fs::utimensat(rustix::fs::CWD, path, &times, rustix::fs::AtFlags::empty()).unwrap();
    }

    fn write_session(
        root: &Path,
        id: &str,
        harness: &str,
        parent: Option<&str>,
        settled: Option<i64>,
        status: Option<Json>,
        mtime: i64,
    ) {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let mut options = json!({"model": format!("{harness}-model"), "effort": "high", "plan": false});
        if let Some(p) = parent {
            options["parent"] = json!(p);
        }
        let manifest = json!({
            "id": id,
            "harness": harness,
            "provider": harness,
            "cwd": "/work/proj",
            "title": format!("Title {id}"),
            "created": stamp_secs((mtime - 10, 0)),
            "options": options,
            "seenSeq": 3,
            "settledSeq": settled,
        });
        let mpath = dir.join("manifest.json");
        std::fs::write(&mpath, manifest.to_string()).unwrap();
        set_mtime(&mpath, mtime, 0);
        if let Some(st) = status {
            let spath = dir.join("status.json");
            std::fs::write(&spath, st.to_string()).unwrap();
            set_mtime(&spath, mtime, 0);
        }
    }

    #[test]
    fn status_validation_accepts_all_harnesses_and_derives_legacy_fallback() {
        let tmp = TempDir::new().unwrap();
        // Valid Claude ring host.
        write_session(
            tmp.path(),
            "s-claude",
            "claude",
            None,
            Some(6),
            Some(json!({"harness": "claude", "hostRun": "r1", "state": "idle", "seq": 12, "turnSeq": 5, "doneSeq": 6, "failed": null, "updated": 1_700_000_100.5})),
            1_700_000_100,
        );
        std::fs::write(tmp.path().join("s-claude/host.json"), json!({"ring": true, "hostRun": "r1"}).to_string()).unwrap();

        // Valid non-ring Codex and agy hosts (no `ring: true`).
        write_session(
            tmp.path(),
            "s-codex",
            "codex",
            None,
            None,
            Some(json!({"harness": "codex", "hostRun": "rc", "state": "ask", "seq": 7, "turnSeq": 6, "doneSeq": 4, "attention": 1, "updated": 1_700_000_200.0})),
            1_700_000_200,
        );
        std::fs::write(tmp.path().join("s-codex/host.json"), json!({"hostRun": "rc"}).to_string()).unwrap();
        write_session(
            tmp.path(),
            "s-agy",
            "agy",
            None,
            None,
            Some(json!({"harness": "agy", "hostRun": "ra", "state": "running", "seq": 9, "turnSeq": 8, "doneSeq": 4, "updated": 1_700_000_210.0})),
            1_700_000_210,
        );
        std::fs::write(tmp.path().join("s-agy/host.json"), json!({"hostRun": "ra"}).to_string()).unwrap();

        // Pre-ring legacy dir without status.json -> derived from manifest + journal/markers.
        write_session(tmp.path(), "s-legacy", "codex", None, None, None, 1_700_000_050);
        let jpath = tmp.path().join("s-legacy/journal.jsonl");
        std::fs::write(&jpath, "{\"seq\":1}\n").unwrap();
        set_mtime(&jpath, 1_700_000_055, 0);

        // Notes-only host invalidates stale status.json -> falls back to derived idle (not ask).
        write_session(
            tmp.path(),
            "s-notes",
            "claude",
            None,
            None,
            Some(json!({"harness": "claude", "hostRun": "r3", "state": "ask", "seq": 4, "doneSeq": 4})),
            1_700_000_090,
        );
        std::fs::write(tmp.path().join("s-notes/host.json"), json!({"notesOnly": true}).to_string()).unwrap();

        // Mismatched harness or hostRun -> falls back to derived state (not stale status).
        write_session(
            tmp.path(),
            "s-stale",
            "codex",
            None,
            None,
            Some(json!({"harness": "claude", "hostRun": "old", "state": "ask", "seq": 4, "doneSeq": 4})),
            1_700_000_070,
        );
        std::fs::write(tmp.path().join("s-stale/host.json"), json!({"hostRun": "new"}).to_string()).unwrap();

        let claude = read_one(tmp.path(), "s-claude").unwrap().unwrap();
        assert_eq!(claude.input_seq, Some(5));
        assert_eq!(claude.done_seq, 6);
        assert_eq!(claude.settled_seq, Some(6));
        let codex = read_one(tmp.path(), "s-codex").unwrap().unwrap();
        assert_eq!(codex.state, "waiting-approval");
        assert_eq!(codex.harness, "codex");
        let agy = read_one(tmp.path(), "s-agy").unwrap().unwrap();
        assert_eq!(agy.state, "running");
        assert_eq!(agy.harness, "agy");
        let legacy = read_one(tmp.path(), "s-legacy").unwrap().unwrap();
        assert_eq!(legacy.state, "idle");
        assert_eq!(legacy.last_time, Some(1_700_000_055.0));
        assert_eq!(read_one(tmp.path(), "s-notes").unwrap().unwrap().state, "idle");
        assert_eq!(read_one(tmp.path(), "s-stale").unwrap().unwrap().state, "idle");
    }

    #[test]
    fn candidates_sniffs_attention_and_pages_recent_across_all_sessions() {
        let tmp = TempDir::new().unwrap();
        for i in 0..5_i64 {
            let id = format!("s{i:07x}");
            let st = if i == 0 { "ask" } else { "idle" };
            let harness = if i == 0 { "codex" } else { "claude" };
            write_session(
                tmp.path(),
                &id,
                harness,
                None,
                None,
                Some(json!({"harness": harness, "hostRun": "r1", "state": st, "seq": 2, "doneSeq": 2, "failed": null})),
                1_700_000_100 + i,
            );
            std::fs::write(tmp.path().join(format!("{id}/host.json")), json!({"hostRun": "r1"}).to_string()).unwrap();
        }
        write_session(tmp.path(), "slegacy1", "agy", None, None, None, 1_700_000_050);
        let page1 = read_candidates(tmp.path(), &HashSet::new(), 0, 2, false, false).unwrap();
        assert_eq!(page1.attention, vec!["s0000000"]);
        // offset==0 includes slack for attention.len() so Lisp fills limit in one call.
        assert_eq!(page1.recent.len(), 3);
        assert_eq!(page1.more, 3);
        assert_eq!(page1.total, 6);
        let page2 = read_candidates(tmp.path(), &HashSet::new(), 3, 10, false, false).unwrap();
        assert_eq!(page2.recent.len(), 3);
        assert_eq!(page2.more, 0);
    }

    #[test]
    fn dead_and_reused_host_pid_resolves_to_ended() {
        assert_eq!(
            parse_proc_stat("42 (romacs (agent)) S 1 42 42 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 123456 0"),
            Some((b'S', 123_456))
        );
        let tmp = TempDir::new().unwrap();
        // Dead PID -> ended.
        write_session(
            tmp.path(),
            "s-dead",
            "codex",
            None,
            None,
            Some(json!({"harness": "codex", "hostRun": "999999999-1", "state": "running", "seq": 5, "doneSeq": 0})),
            1_700_000_100,
        );
        std::fs::write(tmp.path().join("s-dead/host.json"), json!({"pid": 999_999_999_u32, "hostRun": "999999999-1"}).to_string()).unwrap();
        assert_eq!(read_one(tmp.path(), "s-dead").unwrap().unwrap().state, "ended");

        // Reused PID (our own PID, wrong startTime) -> ended.
        let pid = std::process::id();
        write_session(
            tmp.path(),
            "s-reused",
            "agy",
            None,
            None,
            Some(json!({"harness": "agy", "hostRun": format!("{pid}-1"), "state": "ask", "seq": 5, "doneSeq": 0})),
            1_700_000_100,
        );
        std::fs::write(tmp.path().join("s-reused/host.json"), json!({"pid": pid, "startTime": u64::MAX, "hostRun": format!("{pid}-1")}).to_string()).unwrap();
        assert_eq!(read_one(tmp.path(), "s-reused").unwrap().unwrap().state, "ended");

        // Live PID with matching startTime -> running.
        let self_stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let (_, self_start) = parse_proc_stat(&self_stat).unwrap();
        write_session(
            tmp.path(),
            "s-live",
            "claude",
            None,
            None,
            Some(json!({"harness": "claude", "hostRun": format!("{pid}-1"), "state": "running", "seq": 5, "doneSeq": 0})),
            1_700_000_100,
        );
        std::fs::write(tmp.path().join("s-live/host.json"), json!({"pid": pid, "startTime": self_start, "hostRun": format!("{pid}-1")}).to_string()).unwrap();
        assert_eq!(read_one(tmp.path(), "s-live").unwrap().unwrap().state, "running");
    }

    #[test]
    fn candidates_filters_settled_and_children_and_orders_by_display_time() {
        let tmp = TempDir::new().unwrap();
        // 5 settled roots with newest mtimes, 1 child, 2 old unstarted with rewritten manifest mtime, 1 newer journal session.
        for i in 0..5_i64 {
            write_session(tmp.path(), &format!("settled-{i}"), "codex", None, Some(-1), None, 1_720_000_000 + i);
        }
        write_session(tmp.path(), "child-1", "codex", Some("active-1"), None, None, 1_720_000_500);
        write_session(tmp.path(), "old-unstarted", "codex", None, None, None, 1_700_000_010);
        // Simulate rename: manifest mtime is newer than active-1, but `created` is older.
        set_mtime(&tmp.path().join("old-unstarted/manifest.json"), 1_730_000_000, 0);
        write_session(tmp.path(), "active-1", "codex", None, None, None, 1_700_000_900);
        let jpath = tmp.path().join("active-1/journal.jsonl");
        std::fs::write(&jpath, "{\"seq\":1}\n").unwrap();
        set_mtime(&jpath, 1_700_000_900, 0);
        // Invalid status.json with future mtime must not sort ahead of active-1.
        write_session(
            tmp.path(),
            "stale-status",
            "codex",
            None,
            None,
            Some(json!({"harness": "claude", "hostRun": "old", "state": "idle", "updated": 1_740_000_000.0})),
            1_700_000_020,
        );
        std::fs::write(tmp.path().join("stale-status/host.json"), json!({"hostRun": "new"}).to_string()).unwrap();
        set_mtime(&tmp.path().join("stale-status/status.json"), 1_740_000_000, 0);

        let res = read_candidates(tmp.path(), &HashSet::new(), 0, 10, false, false).unwrap();
        let ids: Vec<&str> = res.recent.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["active-1", "stale-status", "old-unstarted"]);
        assert_eq!(res.more, 0);
    }

    #[test]
    fn rows_since_detects_stopped_marker_host_json_and_tied_mtimes() {
        let tmp = TempDir::new().unwrap();
        write_session(
            tmp.path(),
            "aa000001",
            "claude",
            None,
            None,
            Some(json!({"state": "idle", "seq": 2, "doneSeq": 2, "updated": 1_700_000_010.0})),
            1_700_000_010,
        );
        let (_, place) = rows_since(tmp.path(), None).unwrap();
        let stopped = tmp.path().join("aa000001/stopped");
        std::fs::write(&stopped, "").unwrap();
        set_mtime(&stopped, 1_700_000_020, 5);
        let (changed, next) = rows_since(tmp.path(), Some(&place)).unwrap();
        assert_eq!(changed, vec!["aa000001"]);
        assert_eq!(next.stamp, (1_700_000_020, 5));

        // Write host.json at t=30, poll, then write status.json at the EXACT same mtime t=30.
        let host_json = tmp.path().join("aa000001/host.json");
        std::fs::write(&host_json, json!({"hostRun": "r-tie"}).to_string()).unwrap();
        set_mtime(&host_json, 1_700_000_030, 7);
        let (changed2, next2) = rows_since(tmp.path(), Some(&next)).unwrap();
        assert_eq!(changed2, vec!["aa000001"]);
        assert_eq!(next2.stamp, (1_700_000_030, 7));

        let status_json = tmp.path().join("aa000001/status.json");
        let status_tmp = tmp.path().join("aa000001/status.tmp");
        std::fs::write(&status_tmp, json!({"hostRun": "r-tie", "state": "starting"}).to_string()).unwrap();
        std::fs::rename(&status_tmp, &status_json).unwrap();
        set_mtime(&status_json, 1_700_000_030, 7);
        let (changed3, next3) = rows_since(tmp.path(), Some(&next2)).unwrap();
        assert_eq!(changed3, vec!["aa000001"]);
        assert_eq!(next3.stamp, (1_700_000_030, 7));

        // Unchanged poll at the same floor reports nothing.
        let (changed4, _) = rows_since(tmp.path(), Some(&next3)).unwrap();
        assert!(changed4.is_empty());

        // Atomic rename of status.json itself at the same mtime (new inode) still reports changed.
        std::fs::write(&status_tmp, json!({"hostRun": "r-tie", "state": "idle"}).to_string()).unwrap();
        std::fs::rename(&status_tmp, &status_json).unwrap();
        set_mtime(&status_json, 1_700_000_030, 7);
        let (changed5, _) = rows_since(tmp.path(), Some(&next3)).unwrap();
        assert_eq!(changed5, vec!["aa000001"]);
    }

    #[test]
    fn row_projects_native_identity_and_owner_lock_excludes_second_open() {
        let tmp = TempDir::new().unwrap();
        let d1 = tmp.path().join("aa000001");
        std::fs::create_dir_all(&d1).unwrap();
        std::fs::write(
            d1.join("manifest.json"),
            json!({"id": "aa000001", "harness": "claude", "configDir": "/c", "harnessSession": "nat-1", "imported": {"path": "/p/1.jsonl"}}).to_string(),
        ).unwrap();
        let row = read_one(tmp.path(), "aa000001").unwrap().unwrap();
        assert_eq!(row.config_dir.as_deref(), Some("/c"));
        assert_eq!(row.harness_session.as_deref(), Some("nat-1"));
        assert_eq!(row.imported_path.as_deref(), Some("/p/1.jsonl"));

        let lock1 = try_lock_owner(tmp.path()).unwrap();
        assert!(lock1.is_some());
        assert!(try_lock_owner(tmp.path()).unwrap().is_none());
        drop(lock1);
        assert!(try_lock_owner(tmp.path()).unwrap().is_some());
    }

    #[test]
    fn parent_and_request_filters_decode_escaped_manifests() {
        let tmp = TempDir::new().unwrap();
        let parent = "aa000000-0000-4000-8000-000000000000";
        write_session(tmp.path(), "bb000001", "claude", Some(parent), None, None, 1_700_000_001);
        write_session(tmp.path(), "bb000002", "claude", Some("cc000000-0000-4000-8000-000000000000"), None, None, 1_700_000_002);
        // A writer may escape any character: the parent's first `a` as a,
        // and a request holding a quote.
        let escaped = tmp.path().join("bb000003");
        std::fs::create_dir_all(&escaped).unwrap();
        std::fs::write(
            escaped.join("manifest.json"),
            concat!(r#"{"id":"bb000003","harness":"claude","options":{"parent":""#, "\\u0061",
                    r#"a000000-0000-4000-8000-000000000000","request":"say \"hi\""}}"#),
        ).unwrap();
        // Holding an escape and the parent's bytes elsewhere is no match.
        let decoy = tmp.path().join("bb000004");
        std::fs::create_dir_all(&decoy).unwrap();
        std::fs::write(
            decoy.join("manifest.json"),
            json!({"id": "bb000004", "harness": "claude", "title": format!("about \"{parent}\""), "options": {}}).to_string(),
        ).unwrap();
        let none: HashSet<String> = HashSet::new();
        let mut ids: Vec<String> = read_all(tmp.path(), Some(parent), &none).unwrap().into_iter().map(|r| r.id).collect();
        ids.sort();
        assert_eq!(ids, vec!["bb000001", "bb000003"]);
        let all = read_all(tmp.path(), None, &none).unwrap();
        let mut by_parent: Vec<&str> =
            all.iter().filter(|r| r.parent.as_deref() == Some(parent)).map(|r| r.id.as_str()).collect();
        by_parent.sort_unstable();
        assert_eq!(by_parent, vec!["bb000001", "bb000003"]);
        assert_eq!(
            find_requested(tmp.path(), Some(parent), "say \"hi\"", &none).unwrap().as_deref(),
            Some("bb000003")
        );
    }
}
