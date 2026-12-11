//! Romacs Icons (`RomacsIcons.ttf`) and its glyph names (`names.rs`), into
//! `OUT_DIR`.
//!
//! The glyphs are every glyph of Symbols Nerd Font Mono 3.4.0
//! (`assets/icons/SymbolsNerdFontMono-Regular.ttf`, as Nerd Fonts released
//! it) at its own codepoint in the Private Use Areas, the R of Romacs's
//! mark (`assets/icons/romacs.svg`) at `ROMACS`, and a one-column ellipsis
//! (three dots on the baseline) at `ELLIPSIS`. The font is 1000 units per
//! em, every advance 500, ascent 800 and descent 200: an icon is one column,
//! its ink a little wider. Each upstream glyph is scaled whole and centred
//! in its cell (build/glyphs.rs); the R keeps its size. `assets/icons/glyphnames.json`,
//! from the same release, names the glyphs: names.rs is its list sorted by
//! name, for `romacs_icon_font::glyph`. `assets/icons/sources.txt` records
//! both upstream files' SHA-256, and the build refuses any other file. The
//! build is deterministic: no timestamps, glyphs in codepoint order.
use std::fmt::Write as _;
use std::path::Path;

#[path = "build/glyphs.rs"]
mod glyphs;
#[path = "build/sfnt.rs"]
mod sfnt;
include!("src/family.rs");

fn main() {
    // Relative to the package, the directory Cargo runs this script in: a
    // path baked in by `env!` would be the checkout that compiled the script,
    // which a target directory shared between checkouts runs for the others.
    let icons = Path::new("../../assets/icons");
    println!("cargo::rerun-if-changed={}", icons.display());
    let out = Path::new(&std::env::var_os("OUT_DIR").expect("OUT_DIR")).to_owned();
    let (font, names) = build(icons).unwrap_or_else(|e| panic!("RomacsIcons.ttf: {e}"));
    let digest = format!(
        "/// Full-content SHA-256 hex digest of [`TTF`], computed at build time.\npub const TTF_SHA256: &str = {:?};\n",
        sha256_hex(&font),
    );
    for (file, bytes) in [("RomacsIcons.ttf", font), ("names.rs", names.into_bytes()), ("digest.rs", digest.into_bytes())] {
        std::fs::write(out.join(file), bytes).unwrap_or_else(|e| panic!("{file}: {e}"));
    }
}

fn build(icons: &Path) -> Result<(Vec<u8>, String), String> {
    let sources = std::fs::read_to_string(icons.join("sources.txt")).map_err(|e| format!("assets/icons/sources.txt: {e}"))?;
    let upstream = |file: &str| checked(icons, &sources, file);
    let mut found = glyphs::upstream(&upstream("SymbolsNerdFontMono-Regular.ttf")?)?;
    let svg = std::fs::read_to_string(icons.join("romacs.svg")).map_err(|e| format!("assets/icons/romacs.svg: {e}"))?;
    found.push((vec![ROMACS], glyphs::drawing(&svg)?));
    found.push((vec![u32::from(ELLIPSIS)], glyphs::ellipsis()));
    let font = sfnt::font(found, FAMILY)?;
    let names = String::from_utf8(upstream("glyphnames.json")?).map_err(|e| e.to_string())?;
    Ok((font, names_table(&names)?))
}

/// Lowercase hex SHA-256 digest of BYTES.
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    let mut hex = String::with_capacity(64);
    for byte in sha2::Sha256::digest(bytes) {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// FILE's bytes, once its SHA-256 is the one SOURCES records for it.
fn checked(icons: &Path, sources: &str, file: &str) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(icons.join(file)).map_err(|e| format!("assets/icons/{file}: {e}"))?;
    let recorded = sources.lines().filter(|line| !line.starts_with('#'))
        .find_map(|line| line.split_once(' ').filter(|(name, _)| *name == file).map(|(_, digest)| digest.trim()))
        .ok_or_else(|| format!("assets/icons/sources.txt records no SHA-256 for {file}"))?;
    let actual = sha256_hex(&bytes);
    if actual != recorded {
        return Err(format!("assets/icons/{file} has SHA-256 {actual}, not the {recorded} sources.txt records"));
    }
    Ok(bytes)
}

/// glyphnames.json's names, each without Nerd Fonts' `nf-`, and their
/// codepoints, as a Rust slice sorted by name.
fn names_table(json: &str) -> Result<String, String> {
    let all: serde_json::Map<String, serde_json::Value> = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let mut names: Vec<(&str, u32)> = Vec::new();
    for (name, entry) in all.iter().filter(|(name, _)| *name != "METADATA") {
        let code = entry.get("code").and_then(serde_json::Value::as_str).ok_or_else(|| format!("glyphnames.json: {name} has no code"))?;
        names.push((name, u32::from_str_radix(code, 16).map_err(|e| format!("glyphnames.json: {name}: {e}"))?));
    }
    names.sort_unstable();
    let mut rows = String::new();
    for (name, code) in names {
        let _ = writeln!(rows, "    ({name:?}, 0x{code:X}),");
    }
    Ok(format!("/// Each glyph's Nerd Fonts name, without `nf-`, and codepoint, by name.\npub(crate) static NAMES: &[(&str, u32)] = &[\n{rows}];\n"))
}
