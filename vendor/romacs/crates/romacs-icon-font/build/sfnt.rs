//! The font file around the glyphs: allsorts writes each table, and this
//! lays out the file around them.
use super::glyphs::{ADVANCE_UNITS, Contours};
use allsorts::binary::read::ReadArrayCow;
use allsorts::binary::write::{WriteBinary, WriteBinaryDep, WriteBuffer};
use allsorts::post::{Header, PostTable};
use allsorts::tables::glyf::{BoundingBox, GlyfRecord, GlyfTable, SimpleGlyph, SimpleGlyphFlag, SimpleGlyphFlags};
use allsorts::tables::loca::owned::LocaTable;
use allsorts::tables::os2::{FsSelectionFlag, Os2, Version0, Version1, Version2to4};
use allsorts::tables::owned::{NameRecord, NameTable};
use allsorts::tables::{Fixed, HeadTable, HheaTable, HmtxTable, IndexToLocFormat, LongHorMetric, MaxpTable,
                       MaxpVersion1SubTable};
use allsorts::tag;

const VERSION: &str = "2.000";
const COPYRIGHT: &str = "Copyright (c) 2014, Ryan L McIntyre (Symbols Nerd Font Mono, Nerd Fonts 3.4.0), of which this is a \
    Modified Version, and the copyright holders of its glyph sets: see assets/icons/LICENSE in Romacs";
const LICENSE: &str = "This Font Software is licensed under the SIL Open Font License, Version 1.1; each glyph set also \
    under its own licence (MIT, Apache License 2.0, CC BY 4.0, SIL OFL 1.1, the Unlicense). \
    See assets/fonts/OFL.txt and assets/icons/LICENSE in Romacs.";
const ASCENT: i16 = 800;
const DESCENT: i16 = 200;

/// The font of GLYPHS, each with its codepoints, as FAMILY.
pub fn font(glyphs: Vec<(Vec<u32>, Contours)>, family: &str) -> Result<Vec<u8>, String> {
    let mut simple = Vec::new();
    let mut chars: Vec<(u32, u16)> = Vec::new();
    for (glyph, (codes, contours)) in (1u16..).zip(glyphs) {
        simple.push(simple_glyph(&contours)?);
        chars.extend(codes.into_iter().map(|code| (code, glyph)));
    }
    chars.sort_unstable();
    let extent = Extent::of(&simple)?;
    // The .notdef glyph, empty, then each glyph.
    let metrics: Vec<LongHorMetric> = std::iter::once(0).chain(simple.iter().map(|glyph| glyph.bounding_box.x_min))
        .map(|lsb| LongHorMetric { advance_width: ADVANCE_UNITS, lsb }).collect();
    let records: Vec<GlyfRecord<'_>> = std::iter::once(GlyfRecord::empty()).chain(simple.into_iter().map(GlyfRecord::from)).collect();
    let num_glyphs = u16::try_from(records.len()).map_err(|e| e.to_string())?;
    let mut glyf = WriteBuffer::new();
    let loca: LocaTable = GlyfTable::write_dep(&mut glyf, GlyfTable::new(records).map_err(error)?, IndexToLocFormat::Long).map_err(error)?;
    let mut loca_bytes = WriteBuffer::new();
    LocaTable::write_dep(&mut loca_bytes, loca, IndexToLocFormat::Long).map_err(error)?;
    let hmtx = HmtxTable { h_metrics: ReadArrayCow::Owned(metrics), left_side_bearings: ReadArrayCow::Owned(Vec::new()) };
    Ok(sfnt(vec![
        (tag::HEAD, table(&extent.head())?), (tag::HHEA, table(&extent.hhea(num_glyphs))?),
        (tag::MAXP, table(&extent.maxp(num_glyphs))?), (tag::HMTX, table(&hmtx)?), (tag::NAME, table(&names(family))?),
        (tag::OS_2, table(&os2(&chars))?), (tag::POST, table(&post())?), (tag::CMAP, cmap(&chars)),
        (tag::GLYF, glyf.into_inner()), (tag::LOCA, loca_bytes.into_inner()),
    ]))
}

fn simple_glyph(contours: &Contours) -> Result<SimpleGlyph, String> {
    let mut coordinates = Vec::new();
    let mut end_pts_of_contours = Vec::new();
    for contour in contours {
        for &(point, on) in contour {
            let flags = if on { SimpleGlyphFlag::ON_CURVE_POINT.into() } else { SimpleGlyphFlags::empty() };
            coordinates.push((flags, point));
        }
        end_pts_of_contours.push(u16::try_from(coordinates.len() - 1).map_err(|e| e.to_string())?);
    }
    let bounding_box = BoundingBox::from_points(coordinates.iter().map(|&(_, point)| point));
    Ok(SimpleGlyph { bounding_box, end_pts_of_contours, instructions: Box::default(), coordinates, phantom_points: None })
}

/// What the head, hhea and maxp tables say of all the glyphs together.
struct Extent {
    bounds: BoundingBox,
    min_lsb: i16,
    min_rsb: i16,
    max_points: u16,
    max_contours: u16,
}

impl Extent {
    fn of(glyphs: &[SimpleGlyph]) -> Result<Extent, String> {
        let mut extent = Extent { bounds: BoundingBox { x_min: i16::MAX, y_min: i16::MAX, x_max: i16::MIN, y_max: i16::MIN },
                                  min_lsb: i16::MAX, min_rsb: i16::MAX, max_points: 0, max_contours: 0 };
        for glyph in glyphs {
            let b = glyph.bounding_box;
            extent.bounds = BoundingBox { x_min: extent.bounds.x_min.min(b.x_min), y_min: extent.bounds.y_min.min(b.y_min),
                                          x_max: extent.bounds.x_max.max(b.x_max), y_max: extent.bounds.y_max.max(b.y_max) };
            extent.min_lsb = extent.min_lsb.min(b.x_min);
            extent.min_rsb = extent.min_rsb.min(ADVANCE_UNITS.cast_signed() - b.x_max);
            extent.max_points = extent.max_points.max(u16::try_from(glyph.coordinates.len()).map_err(|e| e.to_string())?);
            extent.max_contours = extent.max_contours.max(u16::try_from(glyph.end_pts_of_contours.len()).map_err(|e| e.to_string())?);
        }
        Ok(extent)
    }

    fn head(&self) -> HeadTable {
        let BoundingBox { x_min, y_min, x_max, y_max } = self.bounds;
        HeadTable {
            major_version: 1, minor_version: 0, font_revision: Fixed::from(2.0f32), check_sum_adjustment: 0,
            magic_number: 0x5F0F_3CF5, flags: 3, units_per_em: 1000, created: 0, modified: 0,
            x_min, y_min, x_max, y_max, mac_style: allsorts::tables::MacStyle::empty(), lowest_rec_ppem: 3,
            font_direction_hint: 2, index_to_loc_format: IndexToLocFormat::Long, glyph_data_format: 0,
        }
    }

    fn hhea(&self, num_glyphs: u16) -> HheaTable {
        HheaTable {
            ascender: ASCENT, descender: -DESCENT, line_gap: 0, advance_width_max: ADVANCE_UNITS,
            min_left_side_bearing: self.min_lsb, min_right_side_bearing: self.min_rsb,
            x_max_extent: self.bounds.x_max, caret_slope_rise: 1, caret_slope_run: 0, caret_offset: 0, num_h_metrics: num_glyphs,
        }
    }

    fn maxp(&self, num_glyphs: u16) -> MaxpTable {
        MaxpTable {
            num_glyphs,
            version1_sub_table: Some(MaxpVersion1SubTable {
                max_points: self.max_points, max_contours: self.max_contours, max_composite_points: 0,
                max_composite_contours: 0, max_zones: 2, max_twilight_points: 0, max_storage: 0, max_function_defs: 0,
                max_instruction_defs: 0, max_stack_elements: 0, max_size_of_instructions: 0, max_component_elements: 0,
                max_component_depth: 0,
            }),
        }
    }
}

fn names(family: &str) -> NameTable<'static> {
    let utf16be = |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_be_bytes).collect() };
    let names = [(0, COPYRIGHT.to_owned()), (1, family.to_owned()), (2, "Regular".to_owned()),
                 (3, format!("{family} {VERSION}")), (4, format!("{family} Regular")), (5, format!("Version {VERSION}")),
                 (6, "RomacsIcons-Regular".to_owned()), (13, LICENSE.to_owned()), (14, "https://openfontlicense.org".to_owned())];
    NameTable {
        name_records: names.into_iter().map(|(name_id, text)| NameRecord {
            platform_id: 3, encoding_id: 1, language_id: 0x409, name_id, string: utf16be(&text).into(),
        }).collect(),
        langtag_records: Vec::new(),
    }
}

fn os2(chars: &[(u32, u16)]) -> Os2 {
    let first = chars.first().map_or(0, |(c, _)| *c);
    let last = chars.last().map_or(0, |(c, _)| *c);
    Os2 {
        version: 4, x_avg_char_width: ADVANCE_UNITS.cast_signed(), us_weight_class: 400, us_width_class: 5, fs_type: 0,
        y_subscript_x_size: 650, y_subscript_y_size: 600, y_subscript_x_offset: 0, y_subscript_y_offset: 75,
        y_superscript_x_size: 650, y_superscript_y_size: 600, y_superscript_x_offset: 0, y_superscript_y_offset: 350,
        y_strikeout_size: 50, y_strikeout_position: 300, s_family_class: 0, panose: [0; 10],
        // Bit 57: characters beyond the BMP; bit 60: the BMP's Private Use
        // Area; bit 90: the supplementary private use planes.
        ul_unicode_range1: 0, ul_unicode_range2: (1 << (57 - 32)) | (1 << (60 - 32)), ul_unicode_range3: 1 << (90 - 64),
        ul_unicode_range4: 0, ach_vend_id: u32::from_be_bytes(*b"RMCS"), fs_selection: FsSelectionFlag::REGULAR.into(),
        us_first_char_index: u16::try_from(first).unwrap_or(0xFFFF), us_last_char_index: u16::try_from(last).unwrap_or(0xFFFF),
        version0: Some(Version0 { s_typo_ascender: ASCENT, s_typo_descender: -DESCENT, s_typo_line_gap: 0,
                                  us_win_ascent: ASCENT.unsigned_abs(), us_win_descent: DESCENT.unsigned_abs() }),
        version1: Some(Version1 { ul_code_page_range1: 0, ul_code_page_range2: 0 }),
        version2to4: Some(Version2to4 { s_x_height: 0, s_cap_height: 0, us_default_char: 0, us_break_char: 32, us_max_context: 0 }),
        version5: None,
    }
}

fn post() -> PostTable<'static> {
    PostTable {
        header: Header { version: 0x0003_0000, italic_angle: 0, underline_position: 0, underline_thickness: 0,
                         is_fixed_pitch: 0, min_mem_type_42: 0, max_mem_type_42: 0, min_mem_type_1: 0, max_mem_type_1: 0 },
        opt_sub_table: None,
    }
}

/// The table T's bytes, as allsorts writes it.
fn table<'a, T: WriteBinary<&'a T>>(value: &'a T) -> Result<Vec<u8>, String> {
    let mut buffer = WriteBuffer::new();
    T::write(&mut buffer, value).map_err(|e| format!("{e:?}"))?;
    Ok(buffer.into_inner())
}

/// A cmap of format 12 for (0, 4) and (3, 10), CHARS in codepoint order:
/// most icons are beyond the BMP.
fn cmap(chars: &[(u32, u16)]) -> Vec<u8> {
    let mut groups: Vec<(u32, u32, u32)> = Vec::new();
    for &(char, glyph) in chars {
        match groups.last_mut() {
            Some((start, end, start_glyph)) if *end + 1 == char && *start_glyph + (char - *start) == u32::from(glyph) => *end = char,
            _ => groups.push((char, char, u32::from(glyph))),
        }
    }
    let subtable_len = 16 + 12 * groups.len();
    let mut out = Vec::new();
    out.extend(0u16.to_be_bytes());
    out.extend(2u16.to_be_bytes());
    for (platform, encoding) in [(0u16, 4u16), (3, 10)] {
        out.extend(platform.to_be_bytes());
        out.extend(encoding.to_be_bytes());
        out.extend(20u32.to_be_bytes());
    }
    out.extend(12u16.to_be_bytes());
    out.extend(0u16.to_be_bytes());
    out.extend(u32::try_from(subtable_len).expect("a cmap under 4 GiB").to_be_bytes());
    out.extend(0u32.to_be_bytes());
    out.extend(u32::try_from(groups.len()).expect("a cmap under 4 GiB").to_be_bytes());
    for (start, end, glyph) in groups {
        out.extend(start.to_be_bytes());
        out.extend(end.to_be_bytes());
        out.extend(glyph.to_be_bytes());
    }
    out
}

fn checksum(data: &[u8]) -> u32 {
    data.chunks(4).fold(0u32, |sum, chunk| {
        let mut word = [0u8; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        sum.wrapping_add(u32::from_be_bytes(word))
    })
}

/// The font file of TABLES, tag and bytes each: the table directory, each
/// table four-byte aligned, and head's `checkSumAdjustment`.
fn sfnt(mut tables: Vec<(u32, Vec<u8>)>) -> Vec<u8> {
    tables.sort_by_key(|(tag, _)| *tag);
    let count = u16::try_from(tables.len()).expect("a few tables");
    let power = 1u16 << count.ilog2();
    let mut out = Vec::new();
    out.extend(0x0001_0000u32.to_be_bytes());
    out.extend(count.to_be_bytes());
    out.extend((power * 16).to_be_bytes());
    out.extend(u16::try_from(power.trailing_zeros()).expect("a small log").to_be_bytes());
    out.extend((count * 16 - power * 16).to_be_bytes());
    let mut offset = 12 + 16 * tables.len();
    let mut head_at = None;
    for (tag, data) in &tables {
        out.extend(tag.to_be_bytes());
        out.extend(checksum(data).to_be_bytes());
        out.extend(u32::try_from(offset).expect("a font under 4 GiB").to_be_bytes());
        out.extend(u32::try_from(data.len()).expect("a table under 4 GiB").to_be_bytes());
        if *tag == tag::HEAD {
            head_at = Some(offset);
        }
        offset += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        out.extend(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    let head = head_at.expect("a head table") + 8;
    let adjustment = 0xB1B0_AFBAu32.wrapping_sub(checksum(&out));
    out[head..head + 4].copy_from_slice(&adjustment.to_be_bytes());
    out
}

/// An allsorts error as text.
fn error(e: impl std::fmt::Debug) -> String {
    format!("{e:?}")
}
