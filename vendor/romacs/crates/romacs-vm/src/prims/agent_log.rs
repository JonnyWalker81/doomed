//! Agent harnesses' own logs read a page at a time (`crate::agent_log`,
//! over `prim/leaf/agent_log.rs`): a transcript open in this VM is a
//! fixnum handle, which also names its one unread part, its hole.
use super::*;

// (romacs--harness-log-open LOGS &optional HARNESS): open LOGS, a session's
// logs in order, each a file name, or (FILE . END) read to END bytes; a log
// is read to its size now otherwise. Optional HARNESS is `claude' (default),
// `codex', or `journal'. Return a handle, a fixnum, naming the transcript and
// its hole, all of it unread; nil when the logs hold no byte. A log that
// cannot be read signals `error'.
defsubr! { name = "romacs--harness-log-open", gnu = "romacs:agent-log", effect = Global,
fn agent_log_open(cx, logs: Value; optional harness: Value) {
    cx.agent_log_open(logs, harness)
}}

// (romacs--harness-log-fill HANDLE DIRECTION LINES BYTES SCAN): read the hole
// of HANDLE's transcript from its end (DIRECTION `up') or its start
// (`down'), about LINES lines and BYTES bytes shown and SCAN bytes read, no
// fill reading past the crate's cap. Return (:items ITEMS :hole MORE
// :writing W :scanned N :unpaired N :torn N): ITEMS in the file's order,
// each (line SEGMENT OFFSET TEXT), TEXT a log line's JSON; (seam SEGMENT
// OFFSET KIND), KIND `earlier' or `summarized', before the line at OFFSET
// (one a later fill tells may sit below lines an earlier page gave);
// (large SEGMENT OFFSET LENGTH), a record too long to show. MORE is
// non-nil while some of the hole is unread, before ITEMS reading up and
// after them reading down. A handle with nothing unread signals `error'.
defsubr! { name = "romacs--harness-log-fill", gnu = "romacs:agent-log", effect = Global,
fn agent_log_fill(cx, handle: Integer, direction: Value, lines: Integer, bytes: Integer, scan: Integer) {
    cx.agent_log_fill(handle.0, direction, [lines.0, bytes.0, scan.0])
}}

// (romacs--harness-log-close HANDLE): close HANDLE's transcript, its files
// with it. A handle closed already, or never given, is nothing to close.
defsubr! { name = "romacs--harness-log-close", gnu = "romacs:agent-log", effect = Global,
fn agent_log_close(cx, handle: Integer) {
    cx.agent_log_close(handle.0);
    Ok(Value::NIL)
}}

// (romacs--journal-turn-count PATH): count completed turns in `journal.jsonl'
// at PATH by scanning wire turn-end markers.
defsubr! { name = "romacs--journal-turn-count", gnu = "romacs:agent-log", effect = Global,
fn agent_journal_turns(cx, path: Value) {
    cx.agent_journal_turns(path)
}}

// (romacs--agent-rows-candidates ROOT EXCLUDE OFFSET LIMIT INCLUDE-CHILDREN
// INCLUDE-SETTLED): select filtered candidate IDs under ROOT in one scan.
// Return (:attention IDS :recent PAIRS :more N :total TOTAL), PAIRS a page
// [OFFSET, OFFSET + LIMIT) of (ID . DISPLAY-TIME) newest first.
defsubr! { name = "romacs--agent-rows-candidates", gnu = "romacs:agent-log", effect = Global,
fn agent_rows_candidates(cx, root: Value, exclude: Value, offset: Integer, limit: Integer,
                         include_children: Value, include_settled: Value) {
    cx.agent_rows_candidates(
        root,
        exclude,
        offset.0,
        limit.0,
        include_children != Value::NIL,
        include_settled != Value::NIL,
    )
}}

// (romacs--agent-rows-all ROOT PARENT EXCLUDE): read every non-excluded row
// under ROOT (optionally filtered to PARENT's direct children), newest first.
defsubr! { name = "romacs--agent-rows-all", gnu = "romacs:agent-log", effect = Global,
fn agent_rows_all(cx, root: Value, parent: Value, exclude: Value) {
    cx.agent_rows_all(root, parent, exclude)
}}

// (romacs--agent-rows-one ROOT ID): read session ID's row under ROOT from disk,
// or nil when absent.
defsubr! { name = "romacs--agent-rows-one", gnu = "romacs:agent-log", effect = Global,
fn agent_rows_one(cx, root: Value, id: Value) {
    cx.agent_rows_one(root, id)
}}

// (romacs--agent-rows-ids ROOT PREFIX): list session IDs under ROOT matching
// PREFIX (nil for all), using statx only (no file reads).
defsubr! { name = "romacs--agent-rows-ids", gnu = "romacs:agent-log", effect = Global,
fn agent_rows_ids(cx, root: Value, prefix: Value) {
    cx.agent_rows_ids(root, prefix)
}}

// (romacs--agent-rows-since ROOT PLACE): return (IDS . NEXT-PLACE) for
// sessions under ROOT whose status.json, host.json, journal.jsonl,
// manifest.json, stopped, or cancelled mtime advanced past PLACE, a (SEC . NSEC)
// cons or nil; zero file reads.
defsubr! { name = "romacs--agent-rows-since", gnu = "romacs:agent-log", effect = Global,
fn agent_rows_since(cx, root: Value, place: Value) {
    cx.agent_rows_since(root, place)
}}

// (romacs--agent-rows-requested ROOT PARENT REQUEST EXCLUDE): return the id of
// the newest non-excluded session under ROOT matching PARENT and REQUEST, or nil.
defsubr! { name = "romacs--agent-rows-requested", gnu = "romacs:agent-log", effect = Global,
fn agent_rows_requested(cx, root: Value, parent: Value, request: Value, exclude: Value) {
    cx.agent_rows_requested(root, parent, request, exclude)
}}

// (romacs--agent-owner-lock ROOT ACTION): manage exclusive ownership of
// ROOT/owner.lock: ACTION is `acquire' (returns t if owned or newly locked,
// nil if another process holds it), `held' (t if held by this VM), or
// `release' (drops this VM's lock and returns t).
defsubr! { name = "romacs--agent-owner-lock", gnu = "romacs:agent-log", effect = Global,
fn agent_owner_lock(cx, root: Value, action: Value) {
    cx.agent_owner_lock(root, action)
}}

// (romacs--agent-transcript-describe PATH SIZE HARNESS): incrementally read up
// to 1 MiB of Claude/Codex transcript PATH and return (:unreadable BOOL :id ID
// :cwd CWD :prompt PROMPT).
defsubr! { name = "romacs--agent-transcript-describe", gnu = "romacs:agent-log", effect = Global,
fn agent_transcript_describe(cx, path: Value, size: Integer, harness: Value) {
    cx.agent_transcript_describe(path, size.0, harness)
}}

// (romacs--agent-transcripts-scan PLACES LIMIT CACHE): scan PLACES (list of
// (DIR HARNESS PROVIDER CONFIG-DIR) for `claude' and `codex'), up to LIMIT
// newest transcripts per place. CACHE is a list of (PATH SIZE MTIME) entries
// already described so unchanged files are not opened.
defsubr! { name = "romacs--agent-transcripts-scan", gnu = "romacs:agent-log", effect = Global,
fn agent_transcripts_scan(cx, places: Value, limit: Integer, cache: Value) {
    cx.agent_transcripts_scan(places, limit.0, cache)
}}
