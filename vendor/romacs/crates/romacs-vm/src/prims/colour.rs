//! Colour arithmetic for lisp/ui/romacs-theme.el, which keeps the rules: sRGB,
//! CIE XYZ and Oklab as GNU's lisp/color.el computes them, in its order of
//! operations, and WCAG 2's relative luminance.  A theme's contrast floors
//! ask for thousands of these when it loads.
//!
//! Portions Copyright (C) 2010-2026 Free Software Foundation, Inc.
use super::leaf_scalars::number;
use super::orderless::{elements, list};
use super::*;

type Triple = [f64; 3];

/// Decode a single ASCII hex digit, or None.
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decode two ASCII hex digits into a byte, defaulting to 0 on invalid digits.
fn hex_byte(hi: u8, lo: u8) -> u8 {
    match (hex_nibble(hi), hex_nibble(lo)) {
        (Some(h), Some(l)) => (h << 4) | l,
        _ => 0,
    }
}

/// Decode `bytes[1..7]` of `"#rrggbb"` into `[R, G, B]`.
fn decode_rgb(bytes: &[u8]) -> [u8; 3] {
    [hex_byte(bytes[1], bytes[2]), hex_byte(bytes[3], bytes[4]), hex_byte(bytes[5], bytes[6])]
}

/// HEX, "#rrggbb", as 8-bit sRGB channels [R, G, B].
fn rgb_bytes(cx: &mut Leaf<'_>, hex: Value) -> std::result::Result<[u8; 3], Fault> {
    let Some(view) = cx.string_ref(hex) else {
        return Err(Fault::Wrong("stringp", hex));
    };
    if view.bytes.len() < 7 {
        let data = list(cx, &[hex]);
        return Err(Fault::Signal(cx.intern("args-out-of-range"), data));
    }
    Ok(decode_rgb(view.bytes))
}

/// 8-bit sRGB [R, G, B] as Oklab [L, A, B], through CIE XYZ as color.el's `color-srgb-to-oklab`.
fn oklab_of([r, g, b]: [u8; 3]) -> Triple {
    let [r, g, b] = [r, g, b].map(|c| linear(f64::from(c) / 255.0));
    let x = 0.4124564 * r + 0.3575761 * g + 0.1804375 * b;
    let y = 0.21266729 * r + 0.7151522 * g + 0.0721750 * b;
    let z = 0.0193339 * r + 0.1191920 * g + 0.9503041 * b;
    let l = cbrt(x * 0.8189330101 + y * 0.3618667424 + z * -0.1288597137);
    let m = cbrt(x * 0.0329845436 + y * 0.9293118715 + z * 0.0361456387);
    let s = cbrt(x * 0.0482003018 + y * 0.2643662691 + z * 0.6338517070);
    [l * 0.2104542553 + m * 0.7936177850 + s * -0.0040720468,
     l * 1.9779984951 + m * -2.4285922050 + s * 0.4505937099,
     l * 0.0259040371 + m * 0.7827717662 + s * -0.8086757660]
}

/// Oklab [L, A, B] clamped and rounded to 8-bit sRGB [R, G, B].
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to [0.0, 255.0]")]
fn from_oklab_rgb(lab: Triple) -> [u8; 3] {
    oklab_linear(lab).map(|c| (255.0 * gamma(c.clamp(0.0, 1.0)).clamp(0.0, 1.0)).round_ties_even() as u8)
}

/// Elisp-compatible `min` on floats (NaN-propagating, never panics).
fn lisp_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else if b < a { b } else { a }
}

/// Elisp-compatible `max` on floats (NaN-propagating, never panics).
fn lisp_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else if b > a { b } else { a }
}

/// Oklab colour of lightness L, CHROMA and HUE (radians), brought into sRGB.
fn oklch_lab(l: f64, mut chroma: f64, hue: f64) -> Triple {
    let (cos_h, sin_h) = (hue.cos(), hue.sin());
    let mut lab = [l, chroma * cos_h, chroma * sin_h];
    while chroma.is_finite() && chroma > 0.0001 && !in_gamut(lab) {
        chroma *= 0.95;
        lab = [l, chroma * cos_h, chroma * sin_h];
    }
    lab
}

/// 8-bit sRGB [R, G, B] as Oklab polar form [L, CHROMA, HUE].
fn lch_of(rgb: [u8; 3]) -> Triple {
    let [l, a, b] = oklab_of(rgb);
    [l, (a * a + b * b).sqrt(), b.atan2(a)]
}

/// WCAG 2 relative luminance of 8-bit sRGB [R, G, B].
fn luminance_rgb([r, g, b]: [u8; 3]) -> f64 {
    let [r, g, b] = [r, g, b].map(|v| {
        let c = f64::from(v) / 255.0;
        if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// WCAG 2 contrast ratio from two relative luminances.
fn contrast_lum(x: f64, y: f64) -> f64 {
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// Format 8-bit sRGB [R, G, B] as "#rrggbb".
fn format_hex(cx: &mut Leaf<'_>, [r, g, b]: [u8; 3]) -> Value {
    cx.string(&format!("#{r:02x}{g:02x}{b:02x}"))
}

/// Lowest WCAG 2 contrast ratio of RGB against background luminances `bg_lums`.
fn worst_contrast(rgb: [u8; 3], bg_lums: &[f64]) -> f64 {
    let fl = luminance_rgb(rgb);
    bg_lums.iter().fold(f64::INFINITY, |worst, &bl| worst.min(contrast_lum(fl, bl)))
}

/// Move FG in Oklab lightness by STEP until reaching MINIMUM on `bg_lums`.
fn toward_rgb(fg: [u8; 3], [mut l, c, h]: Triple, bg_lums: &[f64], minimum: f64, step: f64) -> [u8; 3] {
    let mut moved = fg;
    while worst_contrast(moved, bg_lums) < minimum && if step > 0.0 { l < 1.0 } else { l > 0.0 } {
        l = (l + step).clamp(0.0, 1.0);
        moved = from_oklab_rgb(oklch_lab(l, c, h));
    }
    moved
}

/// Exhaustive lightness scan + fine refinement when coarse steps miss a narrow band.
fn scan_rgb(fg: [u8; 3], [own, c, h]: Triple, bg_lums: &[f64], minimum: f64) -> [u8; 3] {
    let (mut best, mut best_worst, mut best_dist) = (fg, -1.0_f64, 2.0_f64);
    for i in 0..=500 {
        let l = f64::from(i) / 500.0;
        let colour = from_oklab_rgb(oklch_lab(l, c, h));
        let worst = worst_contrast(colour, bg_lums);
        let dist = (l - own).abs();
        if (worst >= minimum && (best_worst < minimum || dist < best_dist))
            || (best_worst < minimum && worst > best_worst)
        {
            (best, best_worst, best_dist) = (colour, worst, dist);
        }
    }
    if best_worst >= minimum { return best; }
    let center = oklab_of(best)[0];
    let (mut l, high) = ((center - 0.004).max(0.0), (center + 0.004).min(1.0));
    let mut score = worst_contrast(best, bg_lums);
    while l <= high {
        let colour = from_oklab_rgb(oklch_lab(l, c, h));
        let worst = worst_contrast(colour, bg_lums);
        if worst > score { (best, score) = (colour, worst); }
        l += 0.00002;
    }
    best
}

/// Floor FG to WCAG contrast MINIMUM over BGS, moving only Oklab lightness.
fn floor_on_rgb(fg: [u8; 3], bgs: &[[u8; 3]], minimum: f64) -> [u8; 3] {
    let mut bg_lums: Vec<f64> = bgs.iter().map(|&bg| luminance_rgb(bg)).collect();
    let fl = luminance_rgb(fg);
    let mut worst_idx = 0;
    let mut worst_ratio = contrast_lum(fl, bg_lums[0]);
    for (i, &bl) in bg_lums.iter().enumerate().skip(1) {
        let ratio = contrast_lum(fl, bl);
        if ratio < worst_ratio { (worst_idx, worst_ratio) = (i, ratio); }
    }
    if worst_ratio >= minimum { return fg; }
    bg_lums.sort_unstable_by(f64::total_cmp);
    bg_lums.dedup();
    let lch = lch_of(fg);
    let lb = oklab_of(bgs[worst_idx])[0];
    let up = match lch[0].total_cmp(&lb) {
        std::cmp::Ordering::Equal => lb < 0.5,
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
    };
    let first = toward_rgb(fg, lch, &bg_lums, minimum, if up { 0.01 } else { -0.01 });
    if worst_contrast(first, &bg_lums) >= minimum { return first; }
    let second = toward_rgb(fg, lch, &bg_lums, minimum, if up { -0.01 } else { 0.01 });
    if worst_contrast(second, &bg_lums) >= minimum { return second; }
    scan_rgb(fg, lch, &bg_lums, minimum)
}

/// sRGB channel C made linear, as color.el's `color-srgb-to-xyz`.
fn linear(c: f64) -> f64 {
    if c <= 0.04045 { c / 12.95 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// Linear channel C as sRGB, as color.el's `color-xyz-to-srgb`.
fn gamma(c: f64) -> f64 {
    if c <= 0.0031308 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

/// The real cube root of F.
fn cbrt(f: f64) -> f64 {
    if f < 0.0 { -(-f).powf(1.0 / 3.0) } else { f.powf(1.0 / 3.0) }
}

/// LAB as linear sRGB (R G B), not clamped, as color.el's
/// `color-oklab-to-xyz` and `color-xyz-to-srgb` before the transfer curve.
fn oklab_linear([big_l, a, b]: Triple) -> Triple {
    let lc = 1.0 * big_l + 0.39633779 * a + 0.21580376 * b;
    let mc = 1.00000001 * big_l + -0.10556134 * a + -0.06385417 * b;
    let sc = 1.00000005 * big_l + -0.08948418 * a + -1.29148554 * b;
    let (l, m, s) = (lc * lc * lc, mc * mc * mc, sc * sc * sc);
    let x = l * 1.22701385 + m * -0.55779998 + s * 0.28125615;
    let y = l * -0.04058018 + m * 1.11225687 + s * -0.07167668;
    let z = l * -0.07638128 + m * -0.42148198 + s * 1.58616322;
    [3.2404542 * x + -1.5371385 * y + -0.4985314 * z,
     -0.9692660 * x + 1.8760108 * y + 0.0415560 * z,
     0.0556434 * x + -0.2040259 * y + 1.0572252 * z]
}

fn in_gamut(lab: Triple) -> bool {
    oklab_linear(lab).iter().all(|c| (-0.0001..=1.0001).contains(c))
}

fn triple(cx: &mut Leaf<'_>, values: Triple) -> Value {
    let floats = values.map(|v| cx.float(v));
    list(cx, &floats)
}

fn lab_of(cx: &mut Leaf<'_>, lab: Value) -> std::result::Result<Triple, Fault> {
    let items = elements(cx, lab)?;
    let component = |at: usize| number(cx, items.get(at).copied().unwrap_or(Value::NIL));
    Ok([component(0)?, component(1)?, component(2)?])
}

// HEX as Oklab (L A B), through CIE XYZ as color.el's `color-srgb-to-oklab'.
defsubr! { name = "romacs-color-oklab", gnu = "romacs:faces", effect = Pure,
fn romacs_color_oklab(cx, hex: Value) {
    let rgb = rgb_bytes(cx, hex)?;
    Ok(triple(cx, oklab_of(rgb)))
}}

// LAB as "#rrggbb", each channel clamped into sRGB.
defsubr! { name = "romacs-color-from-oklab", gnu = "romacs:faces", effect = Pure,
fn romacs_color_from_oklab(cx, lab: Value) {
    let lab = lab_of(cx, lab)?;
    Ok(format_hex(cx, from_oklab_rgb(lab)))
}}

// Whether LAB lies inside sRGB.
defsubr! { name = "romacs-color--in-gamut", gnu = "romacs:faces", effect = Pure,
fn romacs_color_in_gamut(cx, lab: Value) {
    let lab = lab_of(cx, lab)?;
    Ok(if in_gamut(lab) { Value::TRUE } else { Value::NIL })
}}

// The Oklab colour of lightness L, CHROMA and HUE (radians), brought into
// sRGB by reducing its chroma, hue and lightness kept.
defsubr! { name = "romacs-color--oklch", gnu = "romacs:faces", effect = Pure,
fn romacs_color_oklch(cx, l: Value, chroma: Value, hue: Value) {
    let (l, chroma, hue) = (number(cx, l)?, number(cx, chroma)?, number(cx, hue)?);
    Ok(triple(cx, oklch_lab(l, chroma, hue)))
}}

// HEX's relative luminance, as WCAG 2 defines it.
defsubr! { name = "romacs-color-luminance", gnu = "romacs:faces", effect = Pure,
fn romacs_color_luminance(cx, hex: Value) {
    let rgb = rgb_bytes(cx, hex)?;
    Ok(cx.float(luminance_rgb(rgb)))
}}

// The WCAG 2 contrast ratio of colours A and B, from 1 to 21.
defsubr! { name = "romacs-color-contrast", gnu = "romacs:faces", effect = Pure,
fn romacs_color_contrast(cx, a: Value, b: Value) {
    let (ra, rb) = (rgb_bytes(cx, a)?, rgb_bytes(cx, b)?);
    Ok(cx.float(contrast_lum(luminance_rgb(ra), luminance_rgb(rb))))
}}

// The colour AMOUNT (0 to 1) of the way from A to B, mixed in Oklab.
defsubr! { name = "romacs-color-mix", gnu = "romacs:faces", effect = Pure,
fn romacs_color_mix(cx, a: Value, b: Value, amount: Value) {
    let (la, lb, amount) = (oklab_of(rgb_bytes(cx, a)?), oklab_of(rgb_bytes(cx, b)?), number(cx, amount)?);
    let mixed = [la[0] + amount * (lb[0] - la[0]), la[1] + amount * (lb[1] - la[1]), la[2] + amount * (lb[2] - la[2])];
    Ok(format_hex(cx, from_oklab_rgb(mixed)))
}}

// HEX with its Oklab lightness moved by DELTA, hue and chroma kept as far as sRGB allows.
defsubr! { name = "romacs-color-lift", gnu = "romacs:faces", effect = Pure,
fn romacs_color_lift(cx, hex: Value, delta: Value) {
    let ([l, c, h], delta) = (lch_of(rgb_bytes(cx, hex)?), number(cx, delta)?);
    let moved = lisp_min(1.0, lisp_max(0.0, l + delta));
    Ok(format_hex(cx, from_oklab_rgb(oklch_lab(moved, c, h))))
}}

// HEX with its Oklab chroma scaled by FACTOR.
defsubr! { name = "romacs-color-chroma", gnu = "romacs:faces", effect = Pure,
fn romacs_color_chroma(cx, hex: Value, factor: Value) {
    let ([l, c, h], factor) = (lch_of(rgb_bytes(cx, hex)?), number(cx, factor)?);
    Ok(format_hex(cx, from_oklab_rgb(oklch_lab(l, factor * c, h))))
}}

// HEX with its Oklab hue turned by at most STEP degrees toward TARGET, in degrees.
defsubr! { name = "romacs-color-rotate", gnu = "romacs:faces", effect = Pure,
fn romacs_color_rotate(cx, hex: Value, target: Value, step: Value) {
    let ([l, c, h], target, step) = (lch_of(rgb_bytes(cx, hex)?), number(cx, target)?, number(cx, step)?);
    let radians = std::f64::consts::PI / 180.0;
    let gap = target * radians - h;
    let shortest = gap.sin().atan2(gap.cos());
    let limit = step * radians;
    let turned = lisp_max(-limit, lisp_min(limit, shortest));
    Ok(format_hex(cx, from_oklab_rgb(oklch_lab(l, c, h + turned))))
}}

// `romacs-color-floor-on', computed natively over Oklab lightness and WCAG 2 luminance.
defsubr! { name = "romacs-color--floor-on", gnu = "romacs:faces", effect = Pure,
fn romacs_color_floor_on_impl(cx, fg: Value, backgrounds: Value, minimum: Value) {
    cx.quittable(|cx| {
        cx.native_poll()?;
        let fg_rgb = rgb_bytes(cx, fg)?;
        let bg_vals = checked_elements(cx, backgrounds)?;
        if bg_vals.is_empty() { return Ok(fg); }
        let mut bgs = Vec::with_capacity(bg_vals.len());
        for (i, v) in bg_vals.into_iter().enumerate() {
            if i.is_multiple_of(1024) { cx.native_poll()?; }
            bgs.push(rgb_bytes(cx, v)?);
        }
        let minimum = number(cx, minimum)?;
        let moved = floor_on_rgb(fg_rgb, &bgs, minimum);
        if moved == fg_rgb { Ok(fg) } else { Ok(format_hex(cx, moved)) }
    })
}}

type HexColour = (Value, [u8; 3], [u8; 7]);

/// Parse a 7-byte "#rrggbb" Lisp string into (VALUE, [R, G, B], raw bytes), zero allocation.
fn hex_colour(cx: &Leaf<'_>, v: Value) -> Option<HexColour> {
    let view = cx.string_ref(v)?;
    let bytes = view.bytes;
    if bytes.len() != 7 || bytes[0] != b'#' { return None; }
    let mut raw = [0u8; 7];
    raw.copy_from_slice(bytes);
    Some((v, decode_rgb(&raw), raw))
}

const FACE_HAS_FG: u8 = 1;
const FACE_HAS_BG: u8 = 2;
const FACE_HAS_INH: u8 = 4;
const FACE_HAS_INV: u8 = 8;
const FACE_FG_OR_BG: u8 = 16;
const FACE_INV: u8 = 32;

#[derive(Clone, Copy)]
struct ParsedFace {
    fg: Option<HexColour>,
    bg: Option<HexColour>,
    parents: Value,
    flags: u8,
}

impl ParsedFace {
    fn empty() -> Self {
        Self { fg: None, bg: None, parents: Value::NIL, flags: 0 }
    }
    fn has(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }
}

/// The attribute plist of a face-spec CLAUSE.
fn clause_attrs(cx: &Leaf<'_>, clause: Value) -> Value {
    let rest = cx.pair(clause).map_or(Value::NIL, |(_, r)| r);
    match cx.pair(rest) {
        Some((first, _)) if cx.pair(first).is_some() => first,
        _ => rest,
    }
}

/// Cycle-checked, quit-checked collection of a proper Lisp list's elements.
fn checked_elements(cx: &mut Leaf<'_>, list_val: Value) -> std::result::Result<Vec<Value>, Fault> {
    let (mut tail, mut tortoise, mut steps, mut out) = (list_val, list_val, 0i64, Vec::new());
    while let Some((item, _)) = cx.pair(tail) {
        out.push(item);
        (tail, tortoise, steps) = super::fns_equal::for_each_tail_step(cx, tail, tortoise, steps)?;
        if steps % 1024 == 0 { cx.native_poll()?; }
    }
    if tail != Value::NIL { return Err(Fault::Wrong("listp", list_val)); }
    Ok(out)
}

/// Scan a face attribute plist into OUT, first occurrence of each key winning.
fn scan_plist(cx: &mut Leaf<'_>, mut rest: Value, keys: [Value; 4], out: &mut ParsedFace) -> std::result::Result<(), Fault> {
    let (mut tortoise, mut steps) = (rest, 0i64);
    while let Some((k, _)) = cx.pair(rest) {
        let (tail, t1, s1) = super::fns_equal::for_each_tail_step(cx, rest, tortoise, steps)?;
        let Some((v, _)) = cx.pair(tail) else { break };
        let (next, t2, s2) = super::fns_equal::for_each_tail_step(cx, tail, t1, s1)?;
        if k == keys[0] && !out.has(FACE_HAS_FG) {
            out.flags |= FACE_HAS_FG;
            if v != Value::NIL { out.flags |= FACE_FG_OR_BG; out.fg = hex_colour(cx, v); }
        } else if k == keys[1] && !out.has(FACE_HAS_BG) {
            out.flags |= FACE_HAS_BG;
            if v != Value::NIL { out.flags |= FACE_FG_OR_BG; out.bg = hex_colour(cx, v); }
        } else if k == keys[2] && !out.has(FACE_HAS_INH) {
            out.flags |= FACE_HAS_INH;
            out.parents = v;
        } else if k == keys[3] && !out.has(FACE_HAS_INV) {
            out.flags |= FACE_HAS_INV;
            if v != Value::NIL { out.flags |= FACE_INV; }
        }
        if s2 % 1024 == 0 { cx.native_poll()?; }
        (rest, tortoise, steps) = (next, t2, s2);
    }
    Ok(())
}

/// Parse SPEC's graphic display attributes (first non-default clause over `default`).
fn parse_face_spec(cx: &mut Leaf<'_>, spec: Value, default_sym: Value, keys: [Value; 4]) -> std::result::Result<ParsedFace, Fault> {
    let mut out = ParsedFace::empty();
    let (mut shown, mut base, mut tail, mut tortoise, mut steps) = (Value::NIL, Value::NIL, spec, spec, 0i64);
    while let Some((clause, _)) = cx.pair(tail) {
        let head = cx.pair(clause).map_or(Value::NIL, |(h, _)| h);
        if head == default_sym { base = clause; } else if shown == Value::NIL { shown = clause; }
        (tail, tortoise, steps) = super::fns_equal::for_each_tail_step(cx, tail, tortoise, steps)?;
        if steps % 1024 == 0 { cx.native_poll()?; }
    }
    if shown != Value::NIL { scan_plist(cx, clause_attrs(cx, shown), keys, &mut out)?; }
    if base != Value::NIL { scan_plist(cx, clause_attrs(cx, base), keys, &mut out)?; }
    Ok(out)
}

/// Collect carrier face-name prefixes passed from Lisp.
fn carrier_prefixes(cx: &mut Leaf<'_>, list_val: Value) -> std::result::Result<Vec<String>, Fault> {
    let items = checked_elements(cx, list_val)?;
    let mut out = Vec::with_capacity(items.len());
    for v in items {
        let Some(view) = cx.string_ref(v) else { return Err(Fault::Wrong("stringp", v)); };
        if let Ok(s) = std::str::from_utf8(view.bytes) { out.push(s.to_owned()); }
    }
    Ok(out)
}

/// Whether FACE carries terminal colours under PREFIXES passed from Lisp.
fn is_carrier_face(cx: &Leaf<'_>, face: Value, prefixes: &[String], case_fold: bool) -> bool {
    if prefixes.is_empty() { return false; }
    let Ok(name) = cx.symbol_name_ref(face) else { return false };
    prefixes.iter().any(|p| {
        if case_fold {
            name.len() >= p.len() && name.is_char_boundary(p.len()) && name[..p.len()].eq_ignore_ascii_case(p)
        } else {
            name.starts_with(p.as_str())
        }
    })
}

type EffColours = (Option<HexColour>, Option<HexColour>);
type IndexedFaces = (std::collections::HashMap<u64, ParsedFace>, Vec<(Value, ParsedFace)>);

struct InheritFrame {
    face: u64,
    fg: Option<HexColour>,
    bg: Option<HexColour>,
    parents: Vec<Value>,
    next_parent: usize,
}

/// Cycle-checked, quit-checked extraction of non-nil parent face symbols from `:inherit`.
fn collect_parents(cx: &mut Leaf<'_>, parents: Value) -> std::result::Result<Vec<Value>, Fault> {
    if parents == Value::NIL { return Ok(Vec::new()); }
    if cx.pair(parents).is_none() { return Ok(vec![parents]); }
    let (mut tail, mut tortoise, mut steps, mut out) = (parents, parents, 0i64, Vec::new());
    while let Some((parent, _)) = cx.pair(tail) {
        if parent != Value::NIL { out.push(parent); }
        (tail, tortoise, steps) = super::fns_equal::for_each_tail_step(cx, tail, tortoise, steps)?;
        if steps % 1024 == 0 { cx.native_poll()?; }
    }
    Ok(out)
}

/// Push FACE onto the explicit inheritance stack or return its immediately known colours.
fn start_inherit_frame(
    cx: &mut Leaf<'_>,
    face: Value,
    index: &std::collections::HashMap<u64, ParsedFace>,
    memo: &mut std::collections::HashMap<u64, EffColours>,
    stack: &mut Vec<InheritFrame>,
) -> std::result::Result<Option<EffColours>, Fault> {
    if let Some(&cached) = memo.get(&face.0) { return Ok(Some(cached)); }
    let Some(&entry) = index.get(&face.0) else {
        memo.insert(face.0, (None, None));
        return Ok(Some((None, None)));
    };
    if entry.parents == Value::NIL || (entry.fg.is_some() && entry.bg.is_some()) {
        let val = (entry.fg, entry.bg);
        memo.insert(face.0, val);
        return Ok(Some(val));
    }
    memo.insert(face.0, (None, None));
    let parents = collect_parents(cx, entry.parents)?;
    stack.push(InheritFrame { face: face.0, fg: entry.fg, bg: entry.bg, parents, next_parent: 0 });
    Ok(None)
}

/// Effective (FG, BG) for ROOT through `:inherit` in INDEX, iterative and stack-safe.
fn effective_colours(
    cx: &mut Leaf<'_>,
    root: Value,
    index: &std::collections::HashMap<u64, ParsedFace>,
    memo: &mut std::collections::HashMap<u64, EffColours>,
) -> std::result::Result<EffColours, Fault> {
    let mut stack = Vec::new();
    if let Some(done) = start_inherit_frame(cx, root, index, memo, &mut stack)? { return Ok(done); }
    let mut steps: usize = 0;
    while let Some(top) = stack.last_mut() {
        steps += 1;
        if steps.is_multiple_of(1024) { cx.native_poll()?; }
        if top.next_parent >= top.parents.len() || (top.fg.is_some() && top.bg.is_some()) {
            let (face_id, done) = (top.face, (top.fg, top.bg));
            stack.pop();
            memo.insert(face_id, done);
            if let Some(caller) = stack.last_mut() {
                caller.fg = caller.fg.or(done.0);
                caller.bg = caller.bg.or(done.1);
            } else {
                return Ok(done);
            }
        } else {
            let parent = top.parents[top.next_parent];
            top.next_parent += 1;
            if let Some(done) = start_inherit_frame(cx, parent, index, memo, &mut stack)?
                && let Some(caller) = stack.last_mut()
            {
                caller.fg = caller.fg.or(done.0);
                caller.bg = caller.bg.or(done.1);
            }
        }
    }
    Ok((None, None))
}

/// Collect a Lisp list of symbols into a u64 hash set.
fn symbol_set(cx: &mut Leaf<'_>, list_val: Value) -> std::result::Result<std::collections::HashSet<u64>, Fault> {
    Ok(checked_elements(cx, list_val)?.into_iter().map(|v| v.0).collect())
}

struct FloorPolicy {
    labels: std::collections::HashSet<u64>,
    dim: std::collections::HashSet<u64>,
    exempt: std::collections::HashSet<u64>,
    carriers: Vec<String>,
    case_fold: bool,
    dim_hex: Vec<[u8; 7]>,
    canvas: Option<HexColour>,
}

/// Index parsed face specs and filter floor candidates from ROWS.
fn index_floor_candidates(
    cx: &mut Leaf<'_>,
    rows: Value,
    policy: &FloorPolicy,
) -> std::result::Result<IndexedFaces, Fault> {
    let keys = [cx.intern(":foreground"), cx.intern(":background"), cx.intern(":inherit"), cx.intern(":inverse-video")];
    let default_sym = cx.intern("default");
    let row_items = checked_elements(cx, rows)?;
    let mut index = std::collections::HashMap::with_capacity(row_items.len());
    let mut candidates = Vec::with_capacity(row_items.len());
    for (i, row) in row_items.into_iter().enumerate() {
        if i.is_multiple_of(1024) { cx.native_poll()?; }
        let Some((face, rest)) = cx.pair(row) else { continue };
        let Some((spec, _)) = cx.pair(rest) else { continue };
        let parsed = parse_face_spec(cx, spec, default_sym, keys)?;
        if parsed.fg.is_some() || parsed.bg.is_some() || parsed.parents != Value::NIL {
            index.insert(face.0, parsed);
        }
        if parsed.has(FACE_FG_OR_BG) && !parsed.has(FACE_INV) && (parsed.fg.is_some() || parsed.parents != Value::NIL)
            && !policy.exempt.contains(&face.0) && !is_carrier_face(cx, face, &policy.carriers, policy.case_fold)
        {
            candidates.push((face, parsed));
        }
    }
    Ok((index, candidates))
}

/// Compute floor move rows (FACE FG MOVED BG MINIMUM) for CANDIDATES.
fn compute_floor_moves(
    cx: &mut Leaf<'_>,
    index: &std::collections::HashMap<u64, ParsedFace>,
    candidates: &[(Value, ParsedFace)],
    policy: &FloorPolicy,
) -> std::result::Result<Vec<Value>, Fault> {
    let mut memo = std::collections::HashMap::with_capacity(128);
    let mut pair_cache: std::collections::HashMap<([u8; 3], [u8; 3], u64), Option<Value>> = std::collections::HashMap::with_capacity(128);
    let mut out = Vec::new();
    for (i, &(face, parsed)) in candidates.iter().enumerate() {
        if i.is_multiple_of(1024) { cx.native_poll()?; }
        let (fg, bg) = if parsed.parents != Value::NIL && (parsed.fg.is_none() || parsed.bg.is_none()) {
            effective_colours(cx, face, index, &mut memo)?
        } else {
            (parsed.fg, parsed.bg)
        };
        let (Some((fg_val, fg_rgb, fg_raw)), Some((bg_val, bg_rgb, bg_raw))) = (fg, bg.or(policy.canvas)) else { continue };
        if fg_raw == bg_raw { continue; }
        let minimum: f64 = if policy.labels.contains(&face.0) {
            5.5
        } else if policy.dim.contains(&face.0) || policy.dim_hex.contains(&fg_raw) {
            3.0
        } else {
            4.5
        };
        let key = (fg_rgb, bg_rgb, minimum.to_bits());
        let moved = *pair_cache.entry(key).or_insert_with(|| {
            if contrast_lum(luminance_rgb(fg_rgb), luminance_rgb(bg_rgb)) >= minimum {
                None
            } else {
                let m = floor_on_rgb(fg_rgb, &[bg_rgb], minimum);
                (m != fg_rgb).then(|| format_hex(cx, m))
            }
        });
        if let Some(moved_val) = moved {
            let min_val = cx.float(minimum);
            out.push(list(cx, &[face, fg_val, moved_val, bg_val, min_val]));
        }
    }
    Ok(out)
}

// Compute contrast-floor moves (FACE FG MOVED BG MINIMUM) for ROWS on CANVAS.
// CARRIER_POLICY is `(EXEMPT . CARRIER-PREFIXES)' or `(EXEMPT CASE-FOLD . CARRIER-PREFIXES)'.
defsubr! { name = "romacs-color--floor-faces", gnu = "romacs:faces", effect = Pure,
fn romacs_color_floor_faces(cx, rows: Value, canvas: Value, dim_colours: Value, labels: Value, dim: Value, carrier_policy: Value) {
    cx.quittable(|cx| {
        cx.native_poll()?;
        let (exempt_val, rest) = cx.pair(carrier_policy).unwrap_or((carrier_policy, Value::NIL));
        let (case_fold, carriers_val) = match cx.pair(rest) {
            Some((flag, tail)) if flag == Value::TRUE || flag == Value::NIL => (flag != Value::NIL, tail),
            _ => (false, rest),
        };
        let policy = FloorPolicy {
            labels: symbol_set(cx, labels)?,
            dim: symbol_set(cx, dim)?,
            exempt: symbol_set(cx, exempt_val)?,
            carriers: carrier_prefixes(cx, carriers_val)?,
            case_fold,
            dim_hex: checked_elements(cx, dim_colours)?.into_iter().filter_map(|v| hex_colour(cx, v).map(|c| c.2)).collect(),
            canvas: hex_colour(cx, canvas),
        };
        let (index, candidates) = index_floor_candidates(cx, rows, &policy)?;
        let out = compute_floor_moves(cx, &index, &candidates, &policy)?;
        Ok(list(cx, &out))
    })
}}

/// COLOR's 16-bit (R G B) on Romacs's one display, which shows every
/// colour: a numeric spec, else a name of the X11 database.
fn rgb16(cx: &mut Leaf<'_>, color: Value) -> std::result::Result<Option<[u16; 3]>, Fault> {
    let bytes = cx.string_view(color)?.bytes().to_vec();
    if let Some((r, g, b)) = romacs_display_protocol::x11_color_spec_16bit(&bytes) {
        return Ok(Some([r, g, b]));
    }
    let name = std::str::from_utf8(&bytes).ok();
    Ok(name.and_then(romacs_display_protocol::x11_color_lookup)
        .map(|(r, g, b)| [r, g, b].map(|c| u16::from(c) * 257)))
}

// COLOR as (RED GREEN BLUE), each 0 to 65535, or nil when it names none.
defsubr! { name = "xw-color-values", gnu = "xfns.c", effect = Pure,
fn xw_color_values(cx, color: Value; optional _frame: Value) {
    let Some(rgb) = rgb16(cx, color)? else { return Ok(Value::NIL) };
    let values = rgb.map(|c| Value::integer(i64::from(c)).unwrap());
    Ok(list(cx, &values))
}}

// Whether COLOR names a colour.
defsubr! { name = "xw-color-defined-p", gnu = "xfns.c", effect = Pure,
fn xw_color_defined_p(cx, color: Value; optional _frame: Value) {
    Ok(if rgb16(cx, color)?.is_some() { Value::TRUE } else { Value::NIL })
}}

// The names of the X11 colour database.
defsubr! { name = "xw-defined-colors", gnu = "xfns.c", effect = Pure,
fn xw_defined_colors(cx; optional _frame: Value) {
    let names: Vec<Value> = romacs_display_protocol::X11_COLOR_NAMES.iter().map(|n| cx.string(n)).collect();
    Ok(list(cx, &names))
}}

#[cfg(test)]
mod tests {
    #[test]
    fn a_short_colour_signals() {
        let mut vm = crate::Vm::new();
        let got = vm.eval_source_raw(r##"(list (condition-case e (romacs-color-oklab "#12") (error (car e)))
                                               (condition-case e (romacs-color-luminance "") (error (car e)))
                                               (condition-case e (romacs-color-from-oklab nil) (error (car e)))
                                               (condition-case e (romacs-color--in-gamut '(0.5 0.1)) (error (car e)))
                                               (romacs-color-from-oklab (romacs-color-oklab "#50269a")))"##).unwrap();
        assert_eq!(vm.display(got).unwrap(),
                   r##"(args-out-of-range args-out-of-range wrong-type-argument wrong-type-argument "#50269a")"##);
    }

    #[test]
    fn xw_color_primitives_resolve_x11_and_specs() {
        let mut vm = crate::Vm::new();
        let got = vm.eval_source_raw(r##"(list (xw-color-values "red")
                                               (xw-color-values "#123456")
                                               (xw-color-values "nosuch")
                                               (xw-color-defined-p "chartreuse")
                                               (xw-color-defined-p "nosuch")
                                               (> (length (xw-defined-colors)) 500)
                                               (and (member "red" (xw-defined-colors)) t))"##).unwrap();
        assert_eq!(vm.display(got).unwrap(), "((65535 0 0) (4626 13364 22102) nil t nil t t)");
    }

    #[test]
    fn native_colour_ops_and_floor_faces_match_oklab_and_wcag() {
        let mut vm = crate::Vm::new();
        let got = vm.eval_source_raw(
            r##"(list (romacs-color-mix "#000000" "#ffffff" 0.5)
                      (romacs-color-lift "#3548cf" 0.2)
                      (romacs-color-chroma "#d48a20" 0.6)
                      (romacs-color-rotate "#336699" 29 12)
                      (= (romacs-color-contrast "#ffffff" "#000000") 21.0)
                      (romacs-color--floor-on "#333333" '("#000000") 4.5)
                      (romacs-color--floor-on "#cccccc" '("#ffffff") 4.5)
                      (romacs-color--floor-faces
                       '((ok ((t :foreground "#ffffff")))
                         (fail ((t :foreground "#333333")))
                         (ansi-color-red ((t :foreground "#333333"))))
                       "#000000" nil nil nil '(nil . ("ansi-color-"))))"##,
        ).unwrap();
        assert_eq!(
            vm.display(got).unwrap(),
            r##"("#636363" "#708eff" "#bf9361" "#44629b" t "#757575" "#767676" ((fail "#333333" "#757575" "#000000" 4.5)))"##
        );
    }

    #[test]
    fn rotate_and_oklch_handle_negative_step_nan_and_inf_without_panicking() {
        let mut vm = crate::Vm::new();
        let got = vm.eval_source_raw(
            r##"(let* ((lab (romacs-color-oklab "#336699"))
                       (c (sqrt (+ (* (nth 1 lab) (nth 1 lab)) (* (nth 2 lab) (nth 2 lab)))))
                       (h (atan (nth 2 lab) (nth 1 lab)))
                       (rad (/ 3.141592653589793 180))
                       (gap (- (* 29 rad) h))
                       (shortest (atan (sin gap) (cos gap)))
                       (limit (* -12 rad))
                       (expected-neg (romacs-color-from-oklab
                                      (romacs-color--oklch (nth 0 lab) c (+ h (max (- limit) (min limit shortest)))))))
                  (list (equal (romacs-color-rotate "#336699" 29 -12) expected-neg)
                        (stringp (romacs-color-rotate "#336699" 29 0.0e+NaN))
                        (stringp (romacs-color-rotate "#336699" 0.0e+NaN 12))
                        (stringp (romacs-color-lift "#336699" 0.0e+NaN))
                        (stringp (romacs-color-chroma "#336699" 1.0e+INF))))"##,
        ).unwrap();
        assert_eq!(vm.display(got).unwrap(), "(t t t t t)");
    }

    #[test]
    fn floor_faces_handles_cycles_deep_inherit_and_live_carrier_prefixes() {
        let mut vm = crate::Vm::new();
        let got = vm.eval_source_raw(
            r##"(let* ((circ-inh (list 'p))
                       (_ (setcdr circ-inh circ-inh))
                       (circ-plist (list :foreground "#ffffff"))
                       (_ (setcdr (cdr circ-plist) circ-plist))
                       (circ-spec (list (list t :foreground "#ffffff")))
                       (_ (setcdr circ-spec circ-spec))
                       (rows (list (list 'leaf '((t :foreground "#333333")))))
                       (prev 'leaf))
                  (let ((i 0))
                    (while (< i 5000)
                      (let ((name (intern (format "deep-%d" i))))
                        (setq rows (cons (list name (list (list t :inherit prev :background "#000000"))) rows)
                              prev name
                              i (1+ i)))))
                  (let ((deep-moves (romacs-color--floor-faces rows "#000000" nil nil nil nil))
                        (mutual (romacs-color--floor-faces
                                 '((a ((t :inherit b :background "#000000")))
                                   (b ((t :inherit a :foreground "#333333"))))
                                 "#000000" nil nil nil nil))
                        (narrow (romacs-color--floor-faces
                                 '((ansi-color-red ((t :foreground "#333333")))
                                   (ANSI-color-red ((t :foreground "#333333")))
                                   (term-color-red ((t :foreground "#333333"))))
                                 "#000000" nil nil nil '(nil t . ("ansi-color-")))))
                    (list (condition-case e (romacs-color--floor-faces (list (list 'c (list (list t :background "#000000" :inherit circ-inh)))) "#000000" nil nil nil nil) (error (car e)))
                          (condition-case e (romacs-color--floor-faces (list (list 'p (list (cons t circ-plist)))) "#000000" nil nil nil nil) (error (car e)))
                          (condition-case e (romacs-color--floor-faces (list (list 's circ-spec)) "#000000" nil nil nil nil) (error (car e)))
                          (condition-case e (let ((quit-flag t)) (romacs-color--floor-on "#333333" '("#000000") 4.5)) (quit (car e)))
                          (condition-case e (let ((quit-flag t)) (romacs-color--floor-faces rows "#000000" nil nil nil nil)) (quit (car e)))
                          (= (length deep-moves) 5001)
                          (eq (car (car deep-moves)) 'deep-4999)
                          (= (length mutual) 2)
                          (= (length narrow) 1)
                          (eq (car (car narrow)) 'term-color-red))))"##,
        ).unwrap();
        assert_eq!(vm.display(got).unwrap(), "(circular-list circular-list circular-list quit quit t t t t t)");
    }
}
