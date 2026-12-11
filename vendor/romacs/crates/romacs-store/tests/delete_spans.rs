//! `Buffer::delete_spans` against what it stands for: an `Op::Delete`
//! applied for each span in turn. Texts of several chunks, multibyte and
//! raw characters, property runs, markers of both insertion types at every
//! tenth position, overlays (some evaporating), a narrowing and point.

mod support;

use romacs_store::{AnchorId, Bias, Buffer, Insert, Key, Op, OverlayEdit, Piece, Place, PropEdit, Typed};
use std::ops::Range;
use support::V;

const FACE: Key = Key(1);

/// A small deterministic generator (xorshift).
struct Rng(u64);

impl Rng {
    fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % below as u64).unwrap_or(0)
    }
}

fn id(serial: usize) -> AnchorId {
    AnchorId { origin: 0, serial: u32::try_from(serial).unwrap_or(u32::MAX) }
}

/// Lines of ASCII, multibyte and blank text, with runs of raw bytes: about
/// LINES lines.
fn buffer(rng: &mut Rng, lines: usize) -> Buffer<V> {
    let mut b = Buffer::new(&Piece::plain(""), true);
    let mut place = b.whole();
    let words = ["alpha ", "é", "漢字", "\t", " ", "x"];
    for _ in 0..lines {
        let at = b.text().len_bytes();
        let op = if rng.next(40) == 0 {
            let piece = Piece::raw_multibyte(&[0x80, b'r', 0xFF, 0xC3]);
            Op::Insert(Insert { at, piece, props: vec![].into(), before_markers: false, moves_point: false })
        } else {
            let line: String = (0..rng.next(12)).map(|_| words[rng.next(words.len())]).collect();
            support::insert(at, &format!("{line}\n"))
        };
        assert!(b.apply(op, &mut place).is_ok());
    }
    b
}

/// Properties, markers and overlays over B's text.
fn annotate(b: &mut Buffer<V>, rng: &mut Rng) -> usize {
    let len = b.text().len_bytes();
    let mut place = b.whole();
    let boundary = |b: &Buffer<V>, mut at: usize| { while !b.text().is_boundary(at) { at -= 1; } at };
    for k in 0..len / 500 {
        let (s, e) = (boundary(b, rng.next(len)), boundary(b, rng.next(len)));
        let range = s.min(e)..s.max(e);
        let edit = PropEdit::Put { key: FACE, value: V::N(u32::try_from(k % 3).unwrap_or(0)), typed: Typed::None };
        assert!(b.apply(Op::Props { range, edit }, &mut place).is_ok());
    }
    let mut serial = 0;
    let positions: Vec<usize> = (0..=len).step_by(10).map(|at| boundary(b, at)).collect();
    for at in positions {
        for bias in [Bias::Left, Bias::Right] {
            serial += 1;
            assert!(b.apply(Op::Marker { id: id(serial), at: Some((at, bias)) }, &mut place).is_ok());
        }
    }
    for k in 0..len / 300 {
        let (s, e) = (boundary(b, rng.next(len)), boundary(b, rng.next(len)));
        let make = OverlayEdit::Make { range: s.min(e)..s.max(e), front_advance: k % 2 == 0, rear_advance: k % 3 == 0, owner: 0 };
        serial += 1;
        assert!(b.apply(Op::Overlay { id: id(serial), edit: make }, &mut place).is_ok());
        if k % 4 == 0 {
            assert!(b.apply(Op::Overlay { id: id(serial), edit: OverlayEdit::Evaporate(true) }, &mut place).is_ok());
        }
    }
    serial
}

/// Ascending disjoint spans of B's text from BEGV to ZV, on character
/// boundaries, as the deletions before each leave the text: short ones,
/// runs of adjacent ones, and a long one across chunks.
fn spans(b: &Buffer<V>, rng: &mut Rng, begv: usize, zv: usize) -> Vec<Range<usize>> {
    let boundary = |mut at: usize| { while !b.text().is_boundary(at) { at += 1; } at };
    let (mut at, mut gone, mut out) = (begv, 0, Vec::new());
    while at < zv {
        let start = boundary((at + if rng.next(3) == 0 { 0 } else { rng.next(200) }).min(zv));
        let length = if out.len() == 20 { 40_000 } else { 1 + rng.next(30) };
        let end = boundary((start + length).min(zv)).min(zv);
        if start >= end || end > zv { break; }
        out.push(start - gone..end - gone);
        gone += end - start;
        at = end;
    }
    out
}

/// What a test compares of a buffer.
#[derive(Debug, PartialEq)]
struct Seen {
    text: Vec<u8>,
    chars: usize,
    lines: usize,
    props: Vec<(usize, String)>,
    anchors: Vec<Option<(usize, Option<Range<usize>>)>>,
    version: u64,
    modiff: u64,
}

fn seen(b: &Buffer<V>, serials: usize) -> Seen {
    let text = b.text();
    Seen {
        text: text.internal(0..text.len_bytes()),
        chars: text.len_chars(),
        lines: text.len_lines(),
        props: b.props().runs().map(|(len, set)| (len, format!("{set:?}"))).collect(),
        anchors: (1..=serials)
            .map(|k| b.markers().resolve(id(k)).map(|at| (at, None)).or_else(|| b.overlays().range(id(k)).map(|r| (0, Some(r)))))
            .collect(),
        version: b.version(),
        modiff: b.modiff(),
    }
}

#[test]
fn spans_deleted_at_once_are_spans_deleted_in_turn() {
    for seed in 1..=12_u64 {
        let mut rng = Rng(seed * 0x9E37_79B9_7F4A_7C15);
        let mut b = buffer(&mut rng, 6_000);
        let serials = annotate(&mut b, &mut rng);
        let len = b.text().len_bytes();
        let (begv, zv) = if seed % 2 == 0 { (0, len) } else { (len / 10, len - len / 10) };
        let spans = spans(&b, &mut rng, begv, zv);
        assert!(spans.len() > 100, "seed {seed}: {} spans over {len} bytes, {begv}..{zv}: {:?}", spans.len(), &spans[spans.len().saturating_sub(3)..]);
        let place = Place { point: usize::midpoint(begv, zv), begv, zv };
        let snapshot = b.clone();
        let before = seen(&snapshot, serials);

        let (mut one, mut p1) = (b.clone(), place);
        let (mut evaporated, mut emptied) = (Vec::new(), Vec::new());
        for span in &spans {
            let delta = one.apply(Op::Delete { range: span.clone(), keep: false }, &mut p1).expect("in turn");
            evaporated.extend(delta.evaporated);
            emptied.extend(delta.emptied);
        }
        let mut p2 = place;
        let deleted = b.delete_spans(&spans, &mut p2).expect("at once");

        assert_eq!(seen(&b, serials), seen(&one, serials), "seed {seed}");
        assert_eq!((p2.point, p2.begv, p2.zv), (p1.point, p1.begv, p1.zv), "seed {seed}");
        assert_eq!((deleted.evaporated, deleted.emptied), (evaporated, emptied), "seed {seed}");
        assert_eq!(b.changes_since(snapshot.version()), one.changes_since(snapshot.version()), "seed {seed}");
        assert_eq!(seen(&snapshot, serials), before, "seed {seed}: the snapshot changed");
    }
}

#[test]
fn a_span_out_of_place_refuses_the_pass() {
    let mut b = Buffer::<V>::new(&Piece::plain("ab\nécd\n"), true);
    let before = seen(&b, 0);
    let cases: [&[(usize, usize)]; 6] = [&[(3, 4)], &[(0, 1), (0, 0)], &[(2, 3), (1, 2)], &[(0, 9)], &[(0, 1), (6, 9)], &[(2, 4), (1, 3)]];
    for pairs in cases {
        let spans: Vec<Range<usize>> = pairs.iter().map(|&(a, z)| a..z).collect();
        let mut place = b.whole();
        assert!(b.delete_spans(&spans, &mut place).is_err(), "{spans:?}");
        assert_eq!(seen(&b, 0), before, "{spans:?}");
    }
    let mut narrowed = Place { point: 2, begv: 2, zv: 6 };
    let spans: Vec<Range<usize>> = [(1, 3)].iter().map(|&(a, z)| a..z).collect();
    assert!(b.delete_spans(&spans, &mut narrowed).is_err());
    assert_eq!(support::text(&b), "ab\nécd\n");
}

#[test]
fn no_spans_change_nothing() {
    let mut b = Buffer::<V>::new(&Piece::plain("ab\ncd\n"), true);
    let mut place = b.whole();
    assert!(b.apply(Op::Delete { range: 0..1, keep: false }, &mut place).is_ok());
    let edit = PropEdit::Put { key: FACE, value: V::N(1), typed: Typed::None };
    assert!(b.apply(Op::Props { range: 0..2, edit }, &mut place).is_ok());
    assert!(b.modiff() > b.chars_modiff(), "a property change leaves the characters' tick behind");
    let (before, ticks) = (seen(&b, 0), (b.modiff(), b.chars_modiff()));
    assert!(b.delete_spans(&[], &mut place).is_ok());
    assert_eq!((seen(&b, 0), (b.modiff(), b.chars_modiff())), (before, ticks));
}
