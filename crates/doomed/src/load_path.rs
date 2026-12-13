//! The batch chain's `load-path`: GNU's Lisp directory grown as a dumped GNU
//! Emacs grows it (`normal-top-level`'s subdirs loop over the `subdirs.el`
//! GNU's build writes), then romacs's own directories from
//! `lisp/bundled.json`. Ported from romacs-vm-gui's loadup.rs and
//! lisp_layout.rs (`installed_load_path`, `apply_subdirs`, `update_subdirs`,
//! `bundled_load_path`), without their loadup report.

use std::collections::VecDeque;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// `lisp/bundled.json`'s layout: romacs's own directories under `lisp/`.
struct Layout {
    /// Subsystem directories, on the path after GNU's, in this order.
    directories: Vec<String>,
    /// The directory whose subdirectories are bundled packages.
    packages: String,
    /// Directories on no load-path.
    off_path: Vec<String>,
}

fn layout(lisp: &Path) -> Result<Layout, String> {
    let file = lisp.join("bundled.json");
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let json: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    let names = |key: &str| -> Result<Vec<String>, String> {
        json[key].as_array().ok_or(format!("bundled.json: no {key}"))?.iter()
            .map(|v| v.as_str().map(str::to_owned).ok_or(format!("bundled.json: malformed {key}"))).collect()
    };
    Ok(Layout {
        directories: names("directories")?,
        packages: json["packages"].as_str().ok_or("bundled.json: no packages")?.to_owned(),
        off_path: names("off_path")?,
    })
}

/// The whole batch load-path for the canonical Lisp directory LISP.
pub fn batch_load_path(lisp: &Path) -> Result<Vec<PathBuf>, String> {
    let layout = layout(lisp)?;
    let own: Vec<String> = layout.directories.iter().chain(&layout.off_path).chain([&layout.packages]).cloned().collect();
    let mut path: Vec<PathBuf> = apply_subdirs(vec![lisp.to_string_lossy().into_owned()], lisp, &own)?
        .into_iter().map(PathBuf::from).collect();
    path.extend(layout.directories.iter().map(|name| lisp.join(name)).filter(|p| p.is_dir()));
    let packages = lisp.join(&layout.packages);
    if packages.is_dir() {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&packages).map_err(|e| format!("{}: {e}", packages.display()))?
            .filter_map(Result::ok).map(|e| e.path()).filter(|p| p.is_dir()).collect();
        dirs.sort();
        path.extend(dirs);
    }
    Ok(path)
}

/// Names whose path through GNU's build and startup is reproduced exactly.
fn portable(name: &[u8]) -> bool {
    !name.is_empty() && name[0] != b'~' && name.iter().all(|&b| b.is_ascii_alphanumeric() || b"-_.+,@=~".contains(&b))
}

/// GNU's `build-aux/update-subdirs DIR` in the C locale: the subdirectory
/// names it writes, reverse glob order with `obsolete` last; None where it
/// writes no file.
fn update_subdirs(dir: &Path, skip: &[String]) -> Result<Option<Vec<String>>, String> {
    let mut names: Vec<std::ffi::OsString> = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?
        .map(|e| e.map(|e| e.file_name()).map_err(|e| e.to_string()))
        .collect::<Result<_, _>>()?;
    names.retain(|n| !n.as_bytes().starts_with(b"."));
    names.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    let mut order = VecDeque::new();
    for file in names {
        let b = file.as_bytes();
        let skipped = [&b".elc"[..], b".el", b"~", b".orig", b".rej"].iter().any(|s| b.ends_with(s))
            || [&b"term"[..], b"RCS", b"CVS", b"Old"].contains(&b) || b.starts_with(b"=");
        if skipped || skip.iter().any(|s| s.as_bytes() == b) || !dir.join(&file).is_dir() { continue; }
        if !portable(b) { return Err(format!("{}: subdirectory name {file:?} is outside the reproduced domain", dir.display())); }
        let file = file.to_string_lossy().into_owned();
        if file == "obsolete" { order.push_back(file) } else { order.push_front(file) }
    }
    Ok((!order.is_empty()).then(|| order.into()))
}

/// The names GNU's build writes into DIR's `subdirs.el`: only directories of
/// GNU's tree under LISP, never romacs's own (OWN), `cedet*` or `leim*`.
fn gnu_subdirs(lisp: &Path, dir: &Path, own: &[String]) -> Result<Option<Vec<String>>, String> {
    let Ok(real) = dir.canonicalize() else { return Ok(None) };
    let Ok(rel) = real.strip_prefix(lisp) else { return Ok(None) };
    if rel.components().next().is_some_and(|c| own.iter().any(|o| c.as_os_str() == o.as_str())) { return Ok(None); }
    let rel = rel.to_string_lossy();
    if rel.starts_with("cedet") || rel.starts_with("leim") { return Ok(None); }
    update_subdirs(&real, if rel.is_empty() { own } else { &[] })
}

/// `normal-top-level`'s subdirs loop: each entry in turn, including those an
/// earlier `subdirs.el` added, splices its subdirectories right after itself
/// (`normal-top-level-add-to-load-path`).
fn apply_subdirs(mut load_path: Vec<String>, lisp: &Path, own: &[String]) -> Result<Vec<String>, String> {
    let mut i = 0;
    while i < load_path.len() {
        let dir = load_path[i].clone();
        if let Some(names) = gnu_subdirs(lisp, Path::new(&dir), own)? {
            let expanded: Vec<String> = names.iter().map(|d| Path::new(&dir).join(d).to_string_lossy().into_owned()).collect();
            load_path.splice(i + 1..i + 1, expanded);
        }
        i += 1;
    }
    Ok(load_path)
}
