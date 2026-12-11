//! The glyphs of Romacs Icons: Symbols Nerd Font Mono's, each placed in one
//! cell, the R drawn in assets/icons/romacs.svg, and the ellipsis.
//!
//! An upstream glyph is scaled whole to at most `WIDTH` wide and `HEIGHT`
//! tall and centred on the cell's middle, `MIDDLE` above the baseline, so
//! every icon reads at one size. `WIDTH` is wider than the cell: a square
//! icon, as most are, reads at cap height and reaches a little, evenly,
//! into the room either side, which the space an icon stands beside holds.
//! Its growth stops at `GROWTH` times the scale that maps the upstream cell
//! onto ours, so a glyph its set draws small (a dot) stays smaller than one
//! it draws full. Outlines stay TrueType's quadratic contours, in their own
//! direction.
use allsorts::binary::read::ReadScope;
use allsorts::font_data::FontData;
use allsorts::tables::glyf::{Glyph, LocaGlyf, Point, SimpleGlyph, SimpleGlyphFlag, SimpleGlyphFlags};
use allsorts::tables::FontTableProvider;
use allsorts::tag;
use kurbo::{BezPath, CubicBez, Point as KPoint, Shape};

/// The cell: its advance, the widest and tallest an icon may be in it, and
/// the height of its middle above the baseline, in units of a 1000 em. The
/// layout gives an icon one column whatever its advance, and draws it from
/// the column's left edge: the advance is a column of a half-em font, so
/// the ink is centred on the column.
pub const ADVANCE_UNITS: u16 = 500;
const ADVANCE: f64 = ADVANCE_UNITS as f64;
const WIDTH: f64 = 624.0;
const HEIGHT: f64 = 780.0;
const MIDDLE: f64 = 315.0;
/// The SVG's baseline, y down from its top.
const SVG_BASELINE: f64 = 800.0;
const GROWTH: f64 = 1.5;
/// The diameter of each of the ellipsis's dots.
const DOT: f64 = 100.0;

/// A glyph's contours, as (point, on curve) runs.
pub type Contours = Vec<Vec<(Point, bool)>>;

/// Font units, rounded half up.
#[expect(clippy::cast_possible_truncation, reason = "a glyph's coordinates lie within a few ems of its origin")]
fn round(value: f64) -> i16 {
    (value + 0.5).floor() as i16
}

/// Whether CODE is in a Private Use Area: Romacs Icons maps no other, so it
/// never draws a character another font has a meaning for.
fn private_use(code: u32) -> bool {
    (0xE000..=0xF8FF).contains(&code) || code >= 0xF_0000
}

/// FONT's glyphs at their Private Use codepoints, in glyph order: each with
/// every codepoint that maps to it, placed in a cell.
pub fn upstream(font: &[u8]) -> Result<Vec<(Vec<u32>, Contours)>, String> {
    let file = ReadScope::new(font).read::<FontData<'_>>().map_err(error)?;
    let provider = file.table_provider(0).map_err(error)?;
    let units = ReadScope::new(&provider.read_table_data(tag::HEAD).map_err(error)?)
        .read::<allsorts::tables::HeadTable>().map_err(error)?.units_per_em;
    let cmap_data = provider.read_table_data(tag::CMAP).map_err(error)?;
    let cmap = ReadScope::new(&cmap_data).read::<allsorts::tables::cmap::Cmap<'_>>().map_err(error)?;
    let (_, subtable) = allsorts::font::read_cmap_subtable(&cmap).map_err(error)?.ok_or("no Unicode cmap")?;
    let mut codes: std::collections::BTreeMap<u16, Vec<u32>> = std::collections::BTreeMap::new();
    subtable.mappings_fn(|code, glyph| if private_use(code) { codes.entry(glyph).or_default().push(code) }).map_err(error)?;
    let mut glyphs = LocaGlyf::load(&provider).map_err(error)?;
    let uniform = WIDTH / f64::from(units);
    let mut placed = Vec::new();
    for (id, mut points) in codes {
        let Glyph::Simple(glyph) = &*glyphs.glyph(id).map_err(error)? else { continue };
        points.sort_unstable();
        placed.push((points, place(glyph, uniform * GROWTH)));
    }
    Ok(placed)
}

/// GLYPH scaled by at most LIMIT and centred in the cell.
fn place(glyph: &SimpleGlyph, limit: f64) -> Contours {
    let runs: Vec<Vec<(KPoint, bool)>> = glyph.contours()
        .map(|run| run.iter().map(|(flags, p)| (KPoint::new(f64::from(p.0), f64::from(p.1)), on_curve(*flags))).collect())
        .collect();
    let mut outline = BezPath::new();
    for run in &runs {
        outline.extend(quadratic_path(run));
    }
    let bounds = outline.bounding_box();
    let scale = (WIDTH / bounds.width()).min(HEIGHT / bounds.height()).min(limit);
    let centre = bounds.center();
    let put = |p: KPoint| Point(round(scale * (p.x - centre.x) + ADVANCE / 2.0), round(scale * (p.y - centre.y) + MIDDLE));
    runs.iter().map(|run| run.iter().map(|&(p, on)| (put(p), on)).collect()).collect()
}

fn on_curve(flags: SimpleGlyphFlags) -> bool {
    flags.contains(SimpleGlyphFlag::ON_CURVE_POINT)
}

/// RUN, one TrueType contour, as a closed path: between two off-curve
/// points lies the on-curve point midway, as TrueType implies it.
fn quadratic_path(run: &[(KPoint, bool)]) -> BezPath {
    let mut path = BezPath::new();
    if run.is_empty() { return path; }
    let Some(first) = run.iter().position(|&(_, on)| on) else {
        // All off-curve: the contour starts midway between its last and first.
        let start = run[run.len() - 1].0.midpoint(run[0].0);
        path.move_to(start);
        for i in 0..run.len() {
            let (control, next) = (run[i].0, run[(i + 1) % run.len()].0);
            path.quad_to(control, control.midpoint(next));
        }
        path.close_path();
        return path;
    };
    path.move_to(run[first].0);
    let mut control: Option<KPoint> = None;
    for step in 1..=run.len() {
        let (p, on) = run[(first + step) % run.len()];
        match (on, control) {
            (true, None) => path.line_to(p),
            (true, Some(c)) => { path.quad_to(c, p); control = None; }
            (false, None) => control = Some(p),
            (false, Some(c)) => { path.quad_to(c, c.midpoint(p)); control = Some(p); }
        }
    }
    path.close_path();
    path
}

/// The R: assets/icons/romacs.svg's one path, at its own size, centred on
/// the cell. Too small to read as the mark when fitted, it is wider than
/// its cell; only a pane header's tab pill draws it, with a space
/// cell either side that holds the overhang.
pub fn drawing(svg: &str) -> Result<Contours, String> {
    let start = svg.find(" d=\"").ok_or("romacs.svg: no path")? + 4;
    let d = &svg[start..start + svg[start..].find('"').ok_or("romacs.svg: an open path")?];
    let path = svg_path(d)?;
    let middle = path.bounding_box().center().x;
    // SVG y grows down from the top of the box; font y up from the baseline.
    let place = |p: KPoint| Point(round(p.x + ADVANCE / 2.0 - middle), round(SVG_BASELINE - p.y));
    let mut contours: Contours = Vec::new();
    let mut last = KPoint::ZERO;
    for element in path.elements() {
        use kurbo::PathEl as E;
        match *element {
            E::MoveTo(p) => contours.push(vec![(place(p), true)]),
            E::LineTo(p) => contours.last_mut().ok_or("a line before a move")?.push((place(p), true)),
            E::QuadTo(c, p) => contours.last_mut().ok_or("a curve before a move")?.extend([(place(c), false), (place(p), true)]),
            E::CurveTo(c1, c2, p) => {
                let contour = contours.last_mut().ok_or("a curve before a move")?;
                for (_, _, quad) in CubicBez::new(last, c1, c2, p).to_quads(1.0) {
                    contour.extend([(place(quad.p1), false), (place(quad.p2), true)]);
                }
            }
            E::ClosePath => {}
        }
        if let E::MoveTo(p) | E::LineTo(p) | E::QuadTo(_, p) | E::CurveTo(_, _, p) = *element { last = p; }
    }
    for contour in &mut contours {
        // A closing point on the start is the start.
        if contour.len() > 1 && contour.last() == contour.first() { contour.pop(); }
        // The flip made the drawing's direction counter-clockwise: reverse
        // each contour about its first point.
        contour[1..].reverse();
    }
    // A lone move, or a path back to where it began, draws nothing.
    contours.retain(|contour| contour.len() > 1);
    Ok(contours)
}

/// The ellipsis: three round dots standing on the baseline, evenly across
/// the cell, a sixth, a half and five sixths of the way.
pub fn ellipsis() -> Contours {
    (0..3).map(|i| dot(ADVANCE * f64::from(2 * i + 1) / 6.0, DOT / 2.0)).collect()
}

/// A round dot `DOT` across, centred at (X, Y): eight quadratic arcs,
/// clockwise from the top, each on-curve point between two controls.
fn dot(x: f64, y: f64) -> Vec<(Point, bool)> {
    use std::f64::consts::{FRAC_PI_2, PI};
    let radius = DOT / 2.0;
    // An arc's control stands where the tangents at its ends meet.
    let control = radius / (PI / 8.0).cos();
    (0..16_u8).map(|step| {
        let angle = FRAC_PI_2 - f64::from(step) * PI / 8.0;
        let on = step % 2 == 0;
        let reach = if on { radius } else { control };
        (Point(round(x + reach * angle.cos()), round(y + reach * angle.sin())), on)
    }).collect()
}

/// The SVG path data D as one path, in the SVG's coordinates.
fn svg_path(d: &str) -> Result<BezPath, String> {
    use svgtypes::SimplePathSegment as S;
    let mut path = BezPath::new();
    for segment in svgtypes::SimplifyingPathParser::from(d) {
        match segment.map_err(|e| e.to_string())? {
            S::MoveTo { x, y } => path.move_to((x, y)),
            S::LineTo { x, y } => path.line_to((x, y)),
            S::Quadratic { x1, y1, x, y } => path.quad_to((x1, y1), (x, y)),
            S::CurveTo { x1, y1, x2, y2, x, y } => path.curve_to((x1, y1), (x2, y2), (x, y)),
            S::ClosePath => path.close_path(),
        }
    }
    Ok(path)
}

/// An allsorts error as text.
fn error(e: impl std::fmt::Debug) -> String {
    format!("{e:?}")
}
