//! Native POSIX filesystem operations for the remote agent.
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::Path;

use romacs_remote_proto::msg::{
    DirEntry, ErrorCode, FileAttr, FileKind, FsInfo, GrepMatch, OpenProbeResult, Response,
    RpcError, SysProcInfo,
};
use rustc_hash::FxHashMap;
use sha2::{Digest, Sha256};

const VC_MARKERS: [(&str, &str); 4] = [
    (".git", "Git"),
    (".hg", "Hg"),
    (".svn", "SVN"),
    (".bzr", "Bzr"),
];

pub fn file_attr_from_meta(meta: &fs::Metadata, link_target: Option<String>) -> FileAttr {
    let ft = meta.file_type();
    let kind = if ft.is_symlink() {
        FileKind::Symlink
    } else if ft.is_dir() {
        FileKind::Directory
    } else if ft.is_file() {
        FileKind::Regular
    } else if ft.is_fifo() {
        FileKind::Fifo
    } else if ft.is_socket() {
        FileKind::Socket
    } else if ft.is_char_device() {
        FileKind::CharDevice
    } else if ft.is_block_device() {
        FileKind::BlockDevice
    } else {
        FileKind::Other
    };
    FileAttr {
        kind,
        symlink_target: link_target,
        nlinks: meta.nlink(),
        uid: meta.uid(),
        gid: meta.gid(),
        atime_sec: meta.atime(),
        atime_nsec: meta.atime_nsec().try_into().unwrap_or(0),
        mtime_sec: meta.mtime(),
        mtime_nsec: meta.mtime_nsec().try_into().unwrap_or(0),
        ctime_sec: meta.ctime(),
        ctime_nsec: meta.ctime_nsec().try_into().unwrap_or(0),
        size: meta.len(),
        mode: meta.mode(),
        inode: meta.ino(),
        dev: meta.dev(),
    }
}

pub fn stat_path(path: &Path, follow_links: bool) -> Result<Option<FileAttr>, RpcError> {
    let meta_res = if follow_links { fs::metadata(path) } else { fs::symlink_metadata(path) };
    let meta = match meta_res {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(20) => return Ok(None),
        Err(e) => return Err(RpcError::from_io(&e)),
    };
    let link_target = if meta.file_type().is_symlink() {
        fs::read_link(path).ok().map(|p| p.to_string_lossy().into_owned())
    } else {
        None
    };
    Ok(Some(file_attr_from_meta(&meta, link_target)))
}

pub fn access_path(path: &Path, mode: u8) -> bool {
    let mut flags = rustix::fs::Access::EXISTS;
    if mode & 4 != 0 {
        flags |= rustix::fs::Access::READ_OK;
    }
    if mode & 2 != 0 {
        flags |= rustix::fs::Access::WRITE_OK;
    }
    if mode & 1 != 0 {
        flags |= rustix::fs::Access::EXEC_OK;
    }
    rustix::fs::access(path, flags).is_ok()
}

pub fn truename(path: &Path) -> String {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon.to_string_lossy().into_owned();
    }
    // Resolve longest existing prefix, then append remaining normalized tail.
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path;
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        match cur.parent() {
            Some(parent) => {
                cur = parent;
                if let Ok(mut canon) = fs::canonicalize(cur) {
                    for seg in tail.into_iter().rev() {
                        canon.push(seg);
                    }
                    return canon.to_string_lossy().into_owned();
                }
            }
            None => break,
        }
    }
    path.to_string_lossy().into_owned()
}

pub fn find_vc_root(path: &Path) -> Option<(String, String)> {
    let start = if path.is_dir() { path } else { path.parent()? };
    let mut cur = Some(start);
    while let Some(dir) = cur {
        for (marker, kind) in VC_MARKERS {
            if dir.join(marker).exists() {
                return Some((dir.to_string_lossy().into_owned(), kind.to_owned()));
            }
        }
        cur = dir.parent();
    }
    None
}

pub fn open_probe(path: &Path, find_vc: bool) -> Result<OpenProbeResult, RpcError> {
    let attr = stat_path(path, false)?;
    let canonical = truename(path);
    let readable = access_path(path, 4);
    let writable = if attr.is_some() {
        access_path(path, 2)
    } else {
        path.parent().is_some_and(|p| access_path(p, 2))
    };
    let (vc_root, vc_kind) = if find_vc {
        find_vc_root(Path::new(&canonical)).map_or((None, None), |(r, k)| (Some(r), Some(k)))
    } else {
        (None, None)
    };
    Ok(OpenProbeResult { attr, truename: canonical, readable, writable, vc_root, vc_kind })
}

pub struct IdNames {
    users: FxHashMap<u32, String>,
    groups: FxHashMap<u32, String>,
}

impl IdNames {
    pub fn load() -> Self {
        Self {
            users: parse_colon_table("/etc/passwd"),
            groups: parse_colon_table("/etc/group"),
        }
    }

    pub fn user(&self, uid: u32) -> Option<&str> {
        self.users.get(&uid).map(String::as_str)
    }

    pub fn group(&self, gid: u32) -> Option<&str> {
        self.groups.get(&gid).map(String::as_str)
    }
}

fn parse_colon_table(path: &str) -> FxHashMap<u32, String> {
    let mut map = FxHashMap::default();
    let Ok(file) = File::open(path) else { return map };
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let mut parts = line.split(':');
        let (Some(name), Some(_), Some(id_str)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if let Ok(id) = id_str.parse::<u32>() {
            map.entry(id).or_insert_with(|| name.to_owned());
        }
    }
    map
}

pub fn read_dir(path: &Path, with_attrs: bool, ids: &IdNames) -> Result<Response, RpcError> {
    let rd = fs::read_dir(path).map_err(|e| RpcError::from_io(&e))?;
    let mut entries = Vec::new();
    let mut seen_u = FxHashMap::default();
    let mut seen_g = FxHashMap::default();
    if with_attrs {
        for special in [".", ".."] {
            let p = path.join(special);
            let attr = stat_path(&p, false).ok().flatten();
            record_ids(attr.as_ref(), ids, &mut seen_u, &mut seen_g);
            entries.push(DirEntry { name: special.to_owned(), attr });
        }
    }
    for entry in rd {
        let entry = entry.map_err(|e| RpcError::from_io(&e))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let attr = if with_attrs {
            let a = stat_path(&entry.path(), false).ok().flatten();
            record_ids(a.as_ref(), ids, &mut seen_u, &mut seen_g);
            a
        } else {
            None
        };
        entries.push(DirEntry { name, attr });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Response::DirListing {
        entries,
        uid_names: seen_u.into_iter().collect(),
        gid_names: seen_g.into_iter().collect(),
        watched: false,
    })
}

fn record_ids(
    attr: Option<&FileAttr>,
    ids: &IdNames,
    users: &mut FxHashMap<u32, String>,
    groups: &mut FxHashMap<u32, String>,
) {
    let Some(a) = attr else { return };
    if let Some(u) = ids.user(a.uid) {
        users.entry(a.uid).or_insert_with(|| u.to_owned());
    }
    if let Some(g) = ids.group(a.gid) {
        groups.entry(a.gid).or_insert_with(|| g.to_owned());
    }
}

pub fn read_file(
    path: &Path,
    offset: u64,
    max_bytes: Option<u64>,
    if_hash_differs: Option<&[u8]>,
) -> Result<Response, RpcError> {
    let mut file = File::open(path).map_err(|e| RpcError::from_io(&e))?;
    let meta = file.metadata().map_err(|e| RpcError::from_io(&e))?;
    let total_size = meta.len();
    let mtime_sec = meta.mtime();
    let mtime_nsec = meta.mtime_nsec().try_into().unwrap_or(0);
    if offset > 0 {
        file.seek(SeekFrom::Start(offset)).map_err(|e| RpcError::from_io(&e))?;
    }
    let remaining = total_size.saturating_sub(offset);
    let hint = max_bytes.map_or(remaining, |limit| remaining.min(limit)).min(16 * 1024 * 1024);
    let mut data = Vec::with_capacity(usize::try_from(hint).unwrap_or(0));
    match max_bytes {
        Some(limit) => {
            file.take(limit).read_to_end(&mut data).map_err(|e| RpcError::from_io(&e))?;
        }
        None => {
            file.read_to_end(&mut data).map_err(|e| RpcError::from_io(&e))?;
        }
    }
    let sha256 = Sha256::digest(&data).to_vec();
    if if_hash_differs.is_some_and(|h| h == sha256.as_slice()) {
        return Ok(Response::FileData {
            data: Vec::new(),
            total_size,
            mtime_sec,
            mtime_nsec,
            sha256,
            unchanged: true,
        });
    }
    Ok(Response::FileData { data, total_size, mtime_sec, mtime_nsec, sha256, unchanged: false })
}

pub fn write_file(
    path: &Path,
    data: &[u8],
    offset: Option<u64>,
    append: bool,
    atomic: bool,
    mode: Option<u32>,
) -> Result<Response, RpcError> {
    if atomic && !append && offset.is_none() {
        return write_file_atomic(path, data, mode);
    }
    let mut opts = OpenOptions::new();
    opts.create(true).write(true);
    if append {
        opts.append(true);
    } else if offset.is_none() {
        opts.truncate(true);
    }
    if let Some(m) = mode {
        opts.mode(m);
    }
    let mut file = opts.open(path).map_err(|e| RpcError::from_io(&e))?;
    if let Some(pos) = offset {
        file.seek(SeekFrom::Start(pos)).map_err(|e| RpcError::from_io(&e))?;
    }
    file.write_all(data).map_err(|e| RpcError::from_io(&e))?;
    let attr = stat_path(path, false).ok().flatten();
    Ok(Response::WriteOk { written: data.len() as u64, attr })
}

fn write_file_atomic(path: &Path, data: &[u8], mode: Option<u32>) -> Result<Response, RpcError> {
    let existing_mode = fs::metadata(path).ok().map(|m| m.mode() & 0o7777);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("tmp");
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let tmp = parent.join(format!(".{fname}.romacs-tmp-{pid}-{nanos}"));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    if let Some(m) = mode.or(existing_mode) {
        opts.mode(m);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.flush()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(RpcError::from_io(&e));
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(RpcError::from_io(&e));
    }
    let attr = stat_path(path, false).ok().flatten();
    Ok(Response::WriteOk { written: data.len() as u64, attr })
}

pub fn mkdir(path: &Path, parents: bool, mode: Option<u32>) -> Result<Response, RpcError> {
    let res = if parents { fs::create_dir_all(path) } else { fs::create_dir(path) };
    res.map_err(|e| RpcError::from_io(&e))?;
    if let Some(m) = mode {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(m));
    }
    Ok(Response::Ok)
}

pub fn remove(path: &Path, recursive: bool, is_dir: bool) -> Result<Response, RpcError> {
    let res = if recursive {
        fs::remove_dir_all(path)
    } else if is_dir {
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    };
    res.map_err(|e| RpcError::from_io(&e))?;
    Ok(Response::Ok)
}

pub fn rename(from: &Path, to: &Path, replace: bool) -> Result<Response, RpcError> {
    if !replace && to.exists() {
        return Err(RpcError::new(ErrorCode::AlreadyExists, format!("File already exists: {}", to.display())));
    }
    fs::rename(from, to).map_err(|e| RpcError::from_io(&e))?;
    Ok(Response::Ok)
}

pub fn copy_file(from: &Path, to: &Path, replace: bool, preserve_time: bool) -> Result<Response, RpcError> {
    if !replace && to.exists() {
        return Err(RpcError::new(ErrorCode::AlreadyExists, format!("File already exists: {}", to.display())));
    }
    let src_meta = fs::metadata(from).map_err(|e| RpcError::from_io(&e))?;
    fs::copy(from, to).map_err(|e| RpcError::from_io(&e))?;
    if preserve_time {
        let _ = set_times(
            to,
            src_meta.atime(),
            src_meta.atime_nsec().try_into().unwrap_or(0),
            src_meta.mtime(),
            src_meta.mtime_nsec().try_into().unwrap_or(0),
        );
    }
    Ok(Response::Ok)
}

pub fn make_symlink(target: &Path, link_path: &Path, replace: bool) -> Result<Response, RpcError> {
    if replace && link_path.symlink_metadata().is_ok() {
        let _ = fs::remove_file(link_path);
    }
    symlink(target, link_path).map_err(|e| RpcError::from_io(&e))?;
    Ok(Response::Ok)
}

pub fn make_hard_link(target: &Path, link_path: &Path, replace: bool) -> Result<Response, RpcError> {
    if replace && link_path.symlink_metadata().is_ok() {
        let _ = fs::remove_file(link_path);
    }
    fs::hard_link(target, link_path).map_err(|e| RpcError::from_io(&e))?;
    Ok(Response::Ok)
}

pub fn set_modes(path: &Path, mode: u32) -> Result<Response, RpcError> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|e| RpcError::from_io(&e))?;
    Ok(Response::Ok)
}

pub fn set_times(
    path: &Path,
    atime_sec: i64,
    atime_nsec: u32,
    mtime_sec: i64,
    mtime_nsec: u32,
) -> Result<Response, RpcError> {
    let times = rustix::fs::Timestamps {
        last_access: rustix::fs::Timespec { tv_sec: atime_sec, tv_nsec: i64::from(atime_nsec) },
        last_modification: rustix::fs::Timespec { tv_sec: mtime_sec, tv_nsec: i64::from(mtime_nsec) },
    };
    rustix::fs::utimensat(rustix::fs::CWD, path, &times, rustix::fs::AtFlags::empty())
        .map_err(|e| RpcError::from_io(&std::io::Error::from(e)))?;
    Ok(Response::Ok)
}

pub fn statvfs(path: &Path) -> Result<Response, RpcError> {
    let st = rustix::fs::statvfs(path).map_err(|e| RpcError::from_io(&std::io::Error::from(e)))?;
    let frsize = st.f_frsize;
    Ok(Response::FsInfo(FsInfo {
        total: st.f_blocks.saturating_mul(frsize),
        free: st.f_bfree.saturating_mul(frsize),
        avail: st.f_bavail.saturating_mul(frsize),
    }))
}

pub fn resolve_exec_path(extra: &[String]) -> Vec<String> {
    let mut dirs: Vec<String> = std::env::var_os("PATH")
        .map(|v| std::env::split_paths(&v).map(|p| p.to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    for item in extra {
        if !dirs.iter().any(|d| d == item) && Path::new(item).is_dir() {
            dirs.push(item.clone());
        }
    }
    dirs
}

pub fn project_files(root: &Path, ignores: &[String], max_entries: u32) -> Result<Response, RpcError> {
    let limit = max_entries.max(1) as usize;
    let mut out = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back(root.to_path_buf());
    while let Some(dir) = queue.pop_front() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" || name == "target" || name == "node_modules" || ignores.iter().any(|ig| ig == &name) {
                continue;
            }
            let p = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                queue.push_back(p);
            } else if ft.is_file()
                && let Ok(rel) = p.strip_prefix(root)
            {
                out.push(rel.to_string_lossy().into_owned());
                if out.len() >= limit {
                    out.sort();
                    return Ok(Response::TextList(out));
                }
            }
        }
    }
    out.sort();
    Ok(Response::TextList(out))
}

pub fn grep_dir(
    root: &Path,
    pattern: &str,
    case_insensitive: bool,
    max_matches: u32,
) -> Result<Response, RpcError> {
    let needle = if case_insensitive { pattern.to_lowercase() } else { pattern.to_owned() };
    let limit = max_matches.max(1) as usize;
    let mut matches = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back(root.to_path_buf());
    while let Some(dir) = queue.pop_front() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" || name == "target" || name == "node_modules" {
                continue;
            }
            let p = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                queue.push_back(p);
            } else if ft.is_file() {
                grep_file(root, &p, &needle, case_insensitive, limit, &mut matches);
                if matches.len() >= limit {
                    return Ok(Response::GrepMatches(matches));
                }
            }
        }
    }
    Ok(Response::GrepMatches(matches))
}

fn grep_file(
    root: &Path,
    path: &Path,
    needle: &str,
    case_insensitive: bool,
    limit: usize,
    out: &mut Vec<GrepMatch>,
) {
    let Ok(meta) = fs::metadata(path) else { return };
    if meta.len() > 4 * 1024 * 1024 {
        return;
    }
    let Ok(bytes) = fs::read(path) else { return };
    if bytes.iter().take(512).any(|&b| b == 0) {
        return;
    }
    let Ok(text) = std::str::from_utf8(&bytes) else { return };
    let rel = path.strip_prefix(root).unwrap_or(path).to_string_lossy().into_owned();
    for (idx, line) in text.lines().enumerate() {
        let pos = if case_insensitive {
            line.to_lowercase().find(needle)
        } else {
            line.find(needle)
        };
        if let Some(col) = pos {
            out.push(GrepMatch {
                path: rel.clone(),
                line: (idx + 1) as u32,
                column: (col + 1) as u32,
                text: line.chars().take(240).collect(),
            });
            if out.len() >= limit {
                return;
            }
        }
    }
}

pub fn system_processes(ids: &IdNames) -> Vec<SysProcInfo> {
    let Ok(rd) = fs::read_dir("/proc") else { return Vec::new() };
    let mut procs = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        let base = entry.path();
        if let Some(info) = read_proc_info(pid, &base, ids) {
            procs.push(info);
        }
    }
    procs.sort_by_key(|p| p.pid);
    procs
}

fn read_proc_info(pid: u32, base: &Path, ids: &IdNames) -> Option<SysProcInfo> {
    let status = fs::read_to_string(base.join("status")).ok()?;
    let mut comm = String::new();
    let mut state = String::new();
    let mut ppid = 0u32;
    let mut uid = 0u32;
    for line in status.lines() {
        if let Some(v) = line.strip_prefix("Name:\t") {
            v.trim().clone_into(&mut comm);
        } else if let Some(v) = line.strip_prefix("State:\t") {
            v.split_whitespace().next().unwrap_or("").clone_into(&mut state);
        } else if let Some(v) = line.strip_prefix("PPid:\t") {
            ppid = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("Uid:\t") {
            uid = v.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
        }
    }
    let cmd_bytes = fs::read(base.join("cmdline")).unwrap_or_default();
    let args = if cmd_bytes.is_empty() {
        comm.clone()
    } else {
        cmd_bytes
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let user = ids.user(uid).map_or_else(|| uid.to_string(), str::to_owned);
    Some(SysProcInfo { pid, ppid, uid, user, comm, args, state })
}
