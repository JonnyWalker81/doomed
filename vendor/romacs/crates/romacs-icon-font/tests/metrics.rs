//! The built font's metrics: every advance one column of a half-em font,
//! an icon's ink centred on it at 1.3 times the 480 units it used to fit,
//! none past the ascent or descent, so an icon makes no row taller.
use allsorts::binary::read::ReadScope;
use allsorts::font_data::FontData;
use allsorts::tables::glyf::{BoundingBox, LocaGlyf};
use allsorts::tables::{FontTableProvider, HheaTable};
use allsorts::tag;
use romacs_icon_font::{ELLIPSIS, ROMACS, TTF};

const ASCENT: i16 = 800;
const DESCENT: i16 = 200;

/// Each mapped glyph's codepoints and ink bounds.
fn glyphs() -> (HheaTable, Vec<(Vec<u32>, BoundingBox)>) {
    let file = ReadScope::new(TTF).read::<FontData<'_>>().unwrap();
    let provider = file.table_provider(0).unwrap();
    let hhea = ReadScope::new(&provider.read_table_data(tag::HHEA).unwrap()).read::<HheaTable>().unwrap();
    let cmap_data = provider.read_table_data(tag::CMAP).unwrap();
    let cmap = ReadScope::new(&cmap_data).read::<allsorts::tables::cmap::Cmap<'_>>().unwrap();
    let (_, subtable) = allsorts::font::read_cmap_subtable(&cmap).unwrap().unwrap();
    let mut codes: std::collections::BTreeMap<u16, Vec<u32>> = std::collections::BTreeMap::new();
    subtable.mappings_fn(|code, glyph| codes.entry(glyph).or_default().push(code)).unwrap();
    let mut glyf = LocaGlyf::load(&provider).unwrap();
    let bounds = codes.into_iter()
        .filter_map(|(id, codes)| glyf.glyph(id).unwrap().bounding_box().map(|b| (codes, b)))
        .collect();
    (hhea, bounds)
}

#[test]
fn icons_are_one_column_centred_and_within_the_line() {
    let (hhea, glyphs) = glyphs();
    assert_eq!((hhea.ascender, hhea.descender, hhea.line_gap), (ASCENT, -DESCENT, 0));
    assert_eq!(hhea.advance_width_max, 500, "every advance one column");
    assert!(glyphs.len() > 10_000, "{} glyphs", glyphs.len());
    for (codes, b) in &glyphs {
        assert!(b.y_min >= -DESCENT && b.y_max <= ASCENT, "{codes:X?} {b:?} past the line");
        if codes.contains(&ROMACS) { continue; }
        // The ink is at most 624 wide and 780 tall; these bounds count the
        // off-curve points too, which may stand a little past it.
        assert!(b.x_max - b.x_min <= 624 + 40 && b.y_max - b.y_min <= 780 + 40, "{codes:X?} {b:?} too big");
    }
    // A square icon, all lines: 1.3 times the 480 it used to be, centred
    // on the column's middle and 315 above the baseline.
    let folder = glyphs.iter().find(|(codes, _)| codes.contains(&0xF024B)).unwrap().1;
    assert!((623..=625).contains(&(folder.x_max - folder.x_min)), "md-folder {folder:?}");
    assert!((i32::from(folder.x_min) + i32::from(folder.x_max) - 500).abs() <= 1, "md-folder {folder:?}");
    assert!((i32::from(folder.y_min) + i32::from(folder.y_max) - 630).abs() <= 1, "md-folder {folder:?}");
}

#[test]
fn the_ellipsis_is_three_dots_on_the_baseline_in_one_column() {
    let file = ReadScope::new(TTF).read::<FontData<'_>>().unwrap();
    let provider = file.table_provider(0).unwrap();
    let cmap_data = provider.read_table_data(tag::CMAP).unwrap();
    let cmap = ReadScope::new(&cmap_data).read::<allsorts::tables::cmap::Cmap<'_>>().unwrap();
    let (_, subtable) = allsorts::font::read_cmap_subtable(&cmap).unwrap().unwrap();
    let id = subtable.map_glyph(u32::from(ELLIPSIS)).unwrap().expect("ELLIPSIS is mapped");
    assert_eq!(subtable.map_glyph(0x2026).unwrap(), None, "U+2026 is left to the text's own font");
    let mut glyf = LocaGlyf::load(&provider).unwrap();
    let glyph = glyf.glyph(id).unwrap();
    let allsorts::tables::glyf::Glyph::Simple(simple) = &*glyph else { panic!("a simple glyph") };
    assert_eq!(simple.contours().count(), 3, "three dots");
    let b = glyph.bounding_box().unwrap();
    // On the baseline, well below an icon's middle, within the column.
    assert!(b.y_min.abs() <= 1 && b.y_max <= 120, "{b:?}");
    assert!(b.x_min >= 0 && b.x_max <= 500, "{b:?}");
    assert!((i32::from(b.x_min) + i32::from(b.x_max) - 500).abs() <= 1, "centred {b:?}");
    let hhea = ReadScope::new(&provider.read_table_data(tag::HHEA).unwrap()).read::<HheaTable>().unwrap();
    let maxp = ReadScope::new(&provider.read_table_data(tag::MAXP).unwrap()).read::<allsorts::tables::MaxpTable>().unwrap();
    let hmtx_data = provider.read_table_data(tag::HMTX).unwrap();
    let hmtx = ReadScope::new(&hmtx_data)
        .read_dep::<allsorts::tables::HmtxTable<'_>>((usize::from(maxp.num_glyphs), usize::from(hhea.num_h_metrics))).unwrap();
    assert_eq!(hmtx.horizontal_advance(id).unwrap(), 500, "one column");
}
