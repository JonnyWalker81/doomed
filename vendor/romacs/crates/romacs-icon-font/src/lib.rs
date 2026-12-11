//! Romacs Icons, Romacs's icon font, as build.rs builds it: every glyph of
//! Symbols Nerd Font Mono 3.4.0 at Nerd Fonts' own codepoints, one text
//! column wide, the R of Romacs's mark at `ROMACS` and a one-column
//! ellipsis at `ELLIPSIS`; and the glyphs'
//! Nerd Fonts names (`glyph`).

use std::path::{Path, PathBuf};

include!("family.rs");
include!(concat!(env!("OUT_DIR"), "/names.rs"));
include!(concat!(env!("OUT_DIR"), "/digest.rs"));

/// The font file's bytes.
pub const TTF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/RomacsIcons.ttf"));

/// The codepoint of the glyph Nerd Fonts names NAME (`nf-md-folder`, or
/// without its `nf-`), or `None` where no glyph has that name. A few names
/// are of characters outside the Private Use Areas, which Romacs Icons does
/// not draw.
#[must_use]
pub fn glyph(name: &str) -> Option<char> {
    let name = name.strip_prefix("nf-").unwrap_or(name);
    let at = NAMES.binary_search_by(|(entry, _)| (*entry).cmp(name)).ok()?;
    char::from_u32(NAMES[at].1)
}

/// The names, without `nf-`, of the glyphs whose name starts with PREFIX
/// (without `nf-`), in order.
pub fn names(prefix: &str) -> impl Iterator<Item = &'static str> + '_ {
    let start = NAMES.partition_point(|(name, _)| *name < prefix);
    NAMES[start..].iter().map(|(name, _)| *name).take_while(move |name| name.starts_with(prefix))
}

/// The calls of `file_in` in this process, which name their temporary files.
static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The content-addressed path of the font file in DIR, named by its build-time
/// full-content SHA-256 digest (`TTF_SHA256`), so binaries with different icon
/// builds keep distinct files without runtime hashing.
#[must_use]
pub fn path_in(dir: &Path) -> PathBuf {
    dir.join(format!("RomacsIcons-{TTF_SHA256}.ttf"))
}

/// Atomically write `TTF` to `path_in(dir)` through a temporary staging file so
/// no reader or concurrent writer observes partial bytes. Used both on cold
/// cache miss and to self-heal a corrupt cache file.
///
/// # Errors
///
/// When DIR cannot be created or written.
pub fn write_in(dir: &Path) -> std::io::Result<PathBuf> {
    let path = path_in(dir);
    std::fs::create_dir_all(dir)?;
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let partial = dir.join(format!(".RomacsIcons-{}-{call}.partial", std::process::id()));
    std::fs::write(&partial, TTF)?;
    std::fs::rename(&partial, &path)?;
    Ok(path)
}

/// The font as a file in DIR, for a catalog that reads fonts from files:
/// named by its build-time full-content SHA-256 (`TTF_SHA256`), reused on warm
/// launches only when the cached bytes match `TTF` exactly, and otherwise
/// atomically written via [`write_in`].
///
/// # Errors
///
/// When DIR cannot be made or written.
pub fn file_in(dir: &Path) -> std::io::Result<PathBuf> {
    let path = path_in(dir);
    if std::fs::read(&path).is_ok_and(|bytes| bytes == TTF) {
        return Ok(path);
    }
    write_in(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_finds_its_glyph_with_or_without_nf() {
        assert_eq!(glyph("nf-md-folder_outline"), Some('\u{F0256}'));
        assert_eq!(glyph("dev-rust"), Some('\u{E7A8}'));
        assert_eq!(glyph("nf-no-such-glyph"), None);
        assert!(NAMES.windows(2).all(|pair| pair[0].0 < pair[1].0), "sorted, no name twice");
        assert!(names("md-folder_").all(|name| name.starts_with("md-folder_")));
        assert!(names("md-folder_").any(|name| name == "md-folder_outline"));
        assert_eq!(names("").count(), NAMES.len());
    }

    #[test]
    fn build_time_digest_matches_full_ttf_and_file_helpers_reuse_or_overwrite() {
        use sha2::Digest;
        use std::fmt::Write as _;
        let mut expected = String::with_capacity(64);
        for byte in sha2::Sha256::digest(TTF) {
            let _ = write!(expected, "{byte:02x}");
        }
        assert_eq!(TTF_SHA256, expected);
        let dir = std::env::temp_dir().join(format!("romacs-icon-font-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = file_in(&dir).unwrap();
        assert_eq!(first, path_in(&dir));
        assert_eq!(std::fs::read(&first).unwrap(), TTF);
        let mtime = std::fs::metadata(&first).unwrap().modified().unwrap();
        assert_eq!(file_in(&dir).unwrap(), first);
        assert_eq!(std::fs::metadata(&first).unwrap().modified().unwrap(), mtime);
        // Corrupt a 4 KiB page mid-file while preserving length: file_in detects
        // the mismatch and repairs it atomically before any caller uses it.
        let mut damaged = TTF.to_vec();
        let mid = damaged.len() / 2;
        damaged[mid..mid + 4096].fill(0);
        std::fs::write(&first, &damaged).unwrap();
        let repaired = file_in(&dir).unwrap();
        assert_eq!(repaired, first);
        assert_eq!(std::fs::read(&repaired).unwrap(), TTF);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
