//! Direct filesystem scanner and single-pass bounded head reader for Claude
//! Code and Codex CLI harness transcripts (`romacs-agent-history`), without
//! `SQLite` or a batch subprocess.

use serde_json::Value as Json;
use std::collections::HashMap;
use std::fs::File;
use std::hash::BuildHasher;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Maximum bytes read from a transcript's head (1 MiB).
const MAX_HEAD_BYTES: u64 = 1_048_576;
/// Incremental read chunk size (16 KiB).
const CHUNK_BYTES: usize = 16_384;

/// Harness kinds supported by the native transcript scanner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscriptHarness {
    Claude,
    Codex,
}

impl TranscriptHarness {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

/// One configured harness history directory to scan.
#[derive(Clone, Debug)]
pub struct TranscriptPlace {
    pub dir: PathBuf,
    pub harness: TranscriptHarness,
    pub provider: String,
    pub config_dir: Option<String>,
}

/// Outcome of reading a single transcript head.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeadResult {
    /// True when opening or reading the file hit an I/O error (never cached).
    pub unreadable: bool,
    pub id: Option<String>,
    pub cwd: Option<String>,
    pub prompt: Option<String>,
}

/// One transcript entry returned by `scan_transcripts`.
#[derive(Clone, Debug, PartialEq)]
pub struct ScannedTranscript {
    pub cached: bool,
    pub unreadable: bool,
    pub path: String,
    pub size: u64,
    pub mtime: f64,
    pub harness: TranscriptHarness,
    pub provider: String,
    pub config_dir: Option<String>,
    pub id: Option<String>,
    pub cwd: Option<String>,
    pub prompt: Option<String>,
}

struct UncachedFile {
    slot: usize,
    path: PathBuf,
    path_str: String,
    size: u64,
    mtime: f64,
    harness: TranscriptHarness,
    provider: String,
    config_dir: Option<String>,
}

#[expect(clippy::cast_precision_loss, reason = "Unix epoch timestamps fit in f64 with sub-microsecond precision")]
fn statx_size_mtime(path: &Path) -> Option<(u64, f64)> {
    #[cfg(target_os = "linux")]
    {
        let mask = rustix::fs::StatxFlags::SIZE | rustix::fs::StatxFlags::MTIME;
        // HOST(rustix::file, pure): read transcript file size and mtime without opening it
        let st = rustix::fs::statx(rustix::fs::CWD, path, rustix::fs::AtFlags::empty(), mask).ok()?;
        Some((st.stx_size, st.stx_mtime.tv_sec as f64 + f64::from(st.stx_mtime.tv_nsec) * 1e-9))
    }
    // No statx on macOS: stat gives the same fields.
    #[cfg(not(target_os = "linux"))]
    {
        let st = rustix::fs::stat(path).ok()?;
        Some((st.st_size as u64, st.st_mtime as f64 + st.st_mtime_nsec as f64 * 1e-9))
    }
}

fn is_claude_name(name: &str) -> bool {
    name.strip_suffix(".jsonl").is_some_and(|stem| {
        stem.len() == 36 && stem.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
    })
}

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b[8] == b'-' && b[13] == b'-' && b[18] == b'-' && b[23] == b'-'
        && b.iter().enumerate().all(|(i, &c)| matches!(i, 8 | 13 | 18 | 23) || matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn fallback_codex_id(path: &str) -> Option<String> {
    let stem = path.strip_suffix(".jsonl")?;
    stem.get(stem.len().checked_sub(36)?..).filter(|s| is_uuid(s)).map(str::to_owned)
}

fn read_dir_entries(dir: &Path) -> Vec<(String, PathBuf)> {
    // HOST(std::fs, read_dir, pure): list directory entries for transcript discovery
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries.flatten().filter_map(|e| e.file_name().to_str().map(|n| (n.to_owned(), e.path()))).collect()
}

fn discover_claude(dir: &Path, limit: usize) -> Vec<(PathBuf, u64, f64)> {
    let mut found = Vec::new();
    for (proj_name, proj_path) in read_dir_entries(&dir.join("projects")) {
        // HOST(Path::is_dir, pure): check whether project entry under Claude projects is a directory
        if proj_name.starts_with('.') || !proj_path.is_dir() { continue; }
        for (name, path) in read_dir_entries(&proj_path) {
            if is_claude_name(&name) && let Some((size, mtime)) = statx_size_mtime(&path) {
                found.push((path, size, mtime));
            }
        }
    }
    found.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    found.truncate(limit);
    found
}

fn numeric_subdirs_desc(parent: &Path) -> Vec<PathBuf> {
    let mut subs: Vec<_> = read_dir_entries(parent)
        .into_iter()
        .filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .collect();
    subs.sort_by(|a, b| b.0.cmp(&a.0));
    subs.into_iter().map(|(_, p)| p).collect()
}

fn discover_codex(dir: &Path, limit: usize) -> Vec<(PathBuf, u64, f64)> {
    let mut found = Vec::new();
    'walk: for year in numeric_subdirs_desc(&dir.join("sessions")) {
        for month in numeric_subdirs_desc(&year) {
            for day in numeric_subdirs_desc(&month) {
                for (name, path) in read_dir_entries(&day) {
                    if name.starts_with("rollout-") && name.strip_suffix(".jsonl").is_some()
                        && let Some((size, mtime)) = statx_size_mtime(&path)
                    {
                        found.push((path, size, mtime));
                    }
                }
                if found.len() >= limit { break 'walk; }
            }
        }
    }
    found.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    found.truncate(limit);
    found
}

fn is_valid_prompt(s: &str) -> bool {
    let t = s.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\r'));
    !t.is_empty() && !t.starts_with('<') && !t.starts_with("# AGENTS.md instructions")
}

fn text_of_blocks(blocks: &[Json]) -> String {
    let mut out = String::new();
    for b in blocks {
        if let Some(t) = b.get("text").and_then(Json::as_str)
            && !(t.starts_with("[Attached image saved at: ") && t.ends_with(']') && !t.contains('\n'))
        {
            out.push_str(t);
        }
    }
    out
}

fn feed_claude_line(line: &[u8], head: &mut HeadResult) {
    if memchr::memmem::find(line, b"\"user\"").is_none() { return; }
    let Ok(rec) = serde_json::from_slice::<Json>(line) else { return };
    if rec.get("type").and_then(Json::as_str) != Some("user")
        || rec.get("isSidechain").and_then(Json::as_bool) == Some(true)
    {
        return;
    }
    if head.cwd.is_none() { head.cwd = rec.get("cwd").and_then(Json::as_str).map(str::to_owned); }
    if head.prompt.is_some() || rec.get("isMeta").and_then(Json::as_bool) == Some(true) { return; }
    let Some(content) = rec.get("message").and_then(|m| m.get("content")) else { return };
    let text = match content {
        Json::String(s) => s.clone(),
        Json::Array(bs) if !bs.iter().any(|b| b.get("type").and_then(Json::as_str) == Some("tool_result")) => text_of_blocks(bs),
        _ => return,
    };
    if is_valid_prompt(&text) { head.prompt = Some(text); }
}

fn feed_codex_line(line: &[u8], head: &mut HeadResult) {
    if memchr::memmem::find(line, b"\"session_meta\"").is_none()
        && memchr::memmem::find(line, b"\"event_msg\"").is_none()
    {
        return;
    }
    let Ok(rec) = serde_json::from_slice::<Json>(line) else { return };
    let Some(payload) = rec.get("payload").filter(|v| v.is_object()) else { return };
    match rec.get("type").and_then(Json::as_str) {
        Some("session_meta") => {
            head.id = payload.get("id").and_then(Json::as_str).map(str::to_owned);
            head.cwd = payload.get("cwd").and_then(Json::as_str).map(str::to_owned);
        }
        Some("event_msg") if head.prompt.is_none() => {
            let text = match payload.get("type").and_then(Json::as_str) {
                Some("user_message") => payload.get("message").and_then(Json::as_str).map(str::to_owned),
                Some("item_completed") => payload.get("item").filter(|i| i.get("type").and_then(Json::as_str) == Some("UserMessage"))
                    .and_then(|i| i.get("content"))
                    .and_then(|c| match c {
                        Json::String(s) => Some(s.clone()),
                        Json::Array(bs) => Some(text_of_blocks(bs)),
                        _ => None,
                    }),
                _ => None,
            };
            if let Some(t) = text && is_valid_prompt(&t) { head.prompt = Some(t); }
        }
        _ => {}
    }
}

fn feed_line(harness: TranscriptHarness, line: &[u8], head: &mut HeadResult) {
    match harness {
        TranscriptHarness::Claude => feed_claude_line(line, head),
        TranscriptHarness::Codex => feed_codex_line(line, head),
    }
}

/// Incrementally read a transcript head up to 1 MiB, stopping as soon as a
/// qualifying user prompt is found. Distinguishes I/O errors (`unreadable`).
#[must_use]
pub fn describe_file(path: &Path, size: u64, harness: TranscriptHarness) -> HeadResult {
    // HOST(File::open, acquisition): open transcript file for bounded head scan
    let Ok(mut file) = File::open(path) else {
        return HeadResult { unreadable: true, ..HeadResult::default() };
    };
    let limit = usize::try_from(size.min(MAX_HEAD_BYTES)).unwrap_or(usize::MAX);
    let (mut head, mut pending, mut chunk, mut total) = (HeadResult::default(), Vec::new(), [0u8; CHUNK_BYTES], 0usize);
    let mut eof = false;
    while total < limit && head.prompt.is_none() {
        let want = (limit - total).min(chunk.len());
        match file.read(&mut chunk[..want]) {
            Ok(0) => { eof = true; break; }
            Ok(n) => {
                total += n;
                pending.extend_from_slice(&chunk[..n]);
                let mut pos = 0;
                while let Some(nl) = memchr::memchr(b'\n', &pending[pos..]) && head.prompt.is_none() {
                    feed_line(harness, &pending[pos..pos + nl], &mut head);
                    pos += nl + 1;
                }
                if pos > 0 { pending.drain(..pos); }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return HeadResult { unreadable: true, ..HeadResult::default() },
        }
    }
    if head.prompt.is_none() && !pending.is_empty() && (eof || (total as u64) >= size) {
        feed_line(harness, &pending, &mut head);
    }
    let path_str = path.to_string_lossy();
    let id = match harness {
        TranscriptHarness::Claude => head.cwd.as_ref().and_then(|_| path.file_stem().and_then(|s| s.to_str()).map(str::to_owned)),
        TranscriptHarness::Codex => head.id.or_else(|| fallback_codex_id(&path_str)).filter(|s| is_uuid(s)),
    };
    if id.is_some() && head.cwd.is_some() {
        HeadResult { unreadable: false, id, cwd: head.cwd, prompt: head.prompt }
    } else {
        HeadResult::default()
    }
}

/// Scan `places` for up to `limit` newest Claude/Codex transcripts per place.
#[must_use]
pub fn scan_transcripts<S: BuildHasher>(
    places: &[TranscriptPlace],
    limit: usize,
    cache: &HashMap<String, (u64, f64), S>,
) -> Vec<ScannedTranscript> {
    if limit == 0 { return Vec::new(); }
    let (mut slots, mut uncached) = (Vec::new(), Vec::new());
    for place in places {
        let files = match place.harness {
            TranscriptHarness::Claude => discover_claude(&place.dir, limit),
            TranscriptHarness::Codex => discover_codex(&place.dir, limit),
        };
        for (path, size, mtime) in files {
            let path_str = path.to_string_lossy().into_owned();
            let slot = slots.len();
            if cache.get(&path_str).is_some_and(|&(cs, cm)| cs == size && cm.to_bits() == mtime.to_bits()) {
                slots.push(Some(ScannedTranscript {
                    cached: true, unreadable: false, path: path_str, size, mtime, harness: place.harness,
                    provider: place.provider.clone(), config_dir: place.config_dir.clone(), id: None, cwd: None, prompt: None,
                }));
            } else {
                slots.push(None);
                uncached.push(UncachedFile {
                    slot, path, path_str, size, mtime, harness: place.harness,
                    provider: place.provider.clone(), config_dir: place.config_dir.clone(),
                });
            }
        }
    }
    for part in super::par_map_chunks(&uncached, 16, |chunk| {
        chunk.iter().map(|c| {
            let h = describe_file(&c.path, c.size, c.harness);
            (c.slot, ScannedTranscript {
                cached: false, unreadable: h.unreadable, path: c.path_str.clone(), size: c.size, mtime: c.mtime,
                harness: c.harness, provider: c.provider.clone(), config_dir: c.config_dir.clone(),
                id: h.id, cwd: h.cwd, prompt: h.prompt,
            })
        }).collect::<Vec<_>>()
    }) {
        for (slot, item) in part { slots[slot] = Some(item); }
    }
    slots.into_iter().flatten().collect()
}
