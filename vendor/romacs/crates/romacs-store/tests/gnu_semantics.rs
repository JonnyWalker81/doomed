//! GNU buffer semantics the store keeps, one test each.

mod support;

use romacs_store::internal::{Unheld, encode};
use romacs_store::ops::{OverlayEdit, PropEdit};
use romacs_store::props::{FaceKey, Sticky, Typed};
use romacs_store::view::Shown as View;
use romacs_store::{
    AnchorId, Bias, Buffer, CommitError, Delta, Error, Inherit, Insert, Key, Op, Piece, Place,
    Recode, Store, TextId,
};
use std::ops::{Deref, Range};
use std::sync::Arc;
use support::{V, insert, text};

const FACE: Key = Key(1);
const REAR: Key = Key(2);
const CATEGORY: Key = Key(3);
const FRONT: Key = Key(4);

fn id(serial: u32) -> AnchorId {
    AnchorId { origin: 0, serial }
}

/// A text and the place of the one buffer showing it.
struct Shown {
    b: Buffer<V>,
    p: Place,
}

impl Deref for Shown {
    type Target = Buffer<V>;
    fn deref(&self) -> &Buffer<V> {
        &self.b
    }
}

impl Shown {
    fn apply(&mut self, op: Op<V>) -> Result<Delta<V>, Error> {
        self.b.apply(op, &mut self.p)
    }
    fn ok(&mut self, op: Op<V>) {
        assert!(self.apply(op).is_ok());
    }
    fn goto(&mut self, at: usize) {
        assert!(self.b.goto(&mut self.p, at).is_ok());
    }
    fn narrow(&mut self, range: Range<usize>) {
        assert!(self.b.narrow(&mut self.p, range).is_ok());
    }
    fn insert_here(&mut self, s: &str, inherit: bool) {
        self.insert_with(s, inherit.then(|| Inherit::plain(FRONT, REAR)).as_ref());
    }
    fn insert_with(&mut self, s: &str, how: Option<&Inherit<V>>) {
        let op = self.b.insert_op(Piece::plain(s), None, how, &self.p);
        self.ok(op);
    }
}

fn buffer(s: &str) -> Shown {
    let b = Buffer::new(&Piece::plain(s), true);
    let p = b.whole();
    Shown { b, p }
}

#[test]
fn char_and_byte_positions_multibyte_and_unibyte() {
    let mut bytes = "aé".as_bytes().to_vec();
    bytes.extend(encode(0x3F_FF90).expect("raw byte"));
    bytes.push(b'z');
    let b: Buffer<V> = Buffer::new(&Piece::internal(&bytes).expect("held"), true);
    let t = b.text();
    assert_eq!((t.len_chars(), t.len_bytes()), (4, 6));
    assert_eq!((t.byte_of_char(2), t.char_of_byte(5)), (3, 3));
    assert_eq!(t.code_at(3), Some(0x3F_FF90));
    assert_eq!(t.internal(0..6), bytes);
    let u: Buffer<V> = Buffer::new(&Piece::octets(b"a\xe9z"), false);
    assert!(!u.text().is_multibyte());
    assert_eq!((u.text().len_chars(), u.text().len_bytes()), (3, 3));
    assert_eq!(u.text().code_at(1), Some(0xE9));
}

#[test]
fn marker_insertion_types_and_insert_before_markers() {
    let mut b = buffer("hello");
    b.ok(Op::Marker {
        id: id(1),
        at: Some((2, Bias::Left)),
    });
    b.ok(Op::Marker {
        id: id(2),
        at: Some((2, Bias::Right)),
    });
    b.ok(insert(2, "XX"));
    assert_eq!(
        (b.markers().resolve(id(1)), b.markers().resolve(id(2))),
        (Some(2), Some(4))
    );
    let before = Op::Insert(Insert {
        at: 2,
        piece: Piece::plain("Y"),
        props: vec![].into(),
        before_markers: true,
        moves_point: false,
    });
    b.ok(before);
    assert_eq!(
        (b.markers().resolve(id(1)), b.markers().resolve(id(2))),
        (Some(3), Some(5))
    );
}

#[test]
fn overlay_advance_evaporation_and_order() {
    let mut b = buffer("0123456789");
    let make = |range, front_advance, rear_advance| OverlayEdit::Make {
        range,
        front_advance,
        rear_advance,
        owner: 0,
    };
    b.ok(Op::Overlay {
        id: id(1),
        edit: make(2..5, false, true),
    });
    b.ok(Op::Overlay {
        id: id(2),
        edit: make(2..8, true, false),
    });
    b.ok(insert(2, "a"));
    b.ok(insert(6, "b"));
    assert_eq!(b.overlays().range(id(1)), Some(2..7));
    assert_eq!(b.overlays().range(id(2)), Some(3..10));
    assert_eq!(b.overlays_in(0, 0..12), vec![id(1), id(2)]);
    b.ok(Op::Overlay {
        id: id(1),
        edit: OverlayEdit::Evaporate(true),
    });
    let gone = b
        .apply(Op::Delete {
            range: 1..8,
            keep: true,
        })
        .expect("in range")
        .evaporated;
    assert_eq!(gone, vec![id(1)]);
    assert_eq!(b.overlays().get(id(1)).map(|_| ()), None);
    assert_eq!(b.overlays().range(id(2)), Some(1..3));
}

#[test]
fn an_empty_overlay_evaporates_when_set_and_when_moved_empty() {
    // GNU's overlay-put and move-overlay delete it at once (review S7).
    let mut b = buffer("abcdef");
    let make = |range| OverlayEdit::Make {
        range,
        front_advance: false,
        rear_advance: false,
        owner: 0,
    };
    b.ok(Op::Overlay {
        id: id(1),
        edit: make(2..2),
    });
    let set = b.apply(Op::Overlay {
        id: id(1),
        edit: OverlayEdit::Evaporate(true),
    });
    assert_eq!(set.expect("known").evaporated, vec![id(1)]);
    b.ok(Op::Overlay {
        id: id(2),
        edit: make(1..4),
    });
    b.ok(Op::Overlay {
        id: id(2),
        edit: OverlayEdit::Evaporate(true),
    });
    assert!(b.overlays().get(id(2)).is_some());
    let moved = b.apply(Op::Overlay {
        id: id(2),
        edit: OverlayEdit::Move { range: 3..3 },
    });
    assert_eq!(moved.expect("known").evaporated, vec![id(2)]);
    assert!(b.overlays().is_empty());
}

#[test]
fn insert_and_inherit_follows_stickiness() {
    let mut b = buffer("abcd");
    let face = PropEdit::Put {
        key: FACE,
        value: V::N(7),
        typed: Typed::Face(FaceKey(7)),
    };
    b.ok(Op::Props {
        range: 0..2,
        edit: face,
    });
    b.goto(2);
    b.insert_here("X", true);
    assert_eq!(b.props_at(2).face(), Some(FaceKey(7)));
    b.insert_here("Y", false);
    assert!(b.props_at(3).is_empty());
    let rear = PropEdit::Put {
        key: REAR,
        value: V::List(vec![FACE]),
        typed: Typed::RearNonsticky(Sticky::Keys(Arc::from([FACE]))),
    };
    b.ok(Op::Props {
        range: 0..3,
        edit: rear,
    });
    b.goto(3);
    b.insert_here("Z", true);
    assert_eq!(b.props_at(3).face(), None);
}

#[test]
fn narrowing_moves_with_edits_and_bounds_point() {
    let mut b = buffer("0123456789");
    b.narrow(2..6);
    b.goto(6);
    b.ok(insert(6, "ab"));
    assert_eq!(b.p.accessible(), 2..8);
    b.ok(insert(2, "c"));
    assert_eq!(b.p.accessible(), 2..9);
    b.ok(Op::Delete {
        range: 2..5,
        keep: true,
    });
    assert_eq!(b.p.accessible(), 2..6);
    b.narrow(0..1);
    assert_eq!(b.p.point, 1);
}

#[test]
fn edits_outside_the_narrowing_are_refused() {
    // GNU signals args-out-of-range for these (review S9).
    let mut b = buffer("abcd");
    b.narrow(1..3);
    let face = PropEdit::Put {
        key: FACE,
        value: V::N(1),
        typed: Typed::None,
    };
    assert!(
        b.apply(Op::Delete {
            range: 0..1,
            keep: true
        })
        .is_err()
    );
    assert!(
        b.apply(Op::Props {
            range: 0..1,
            edit: face
        })
        .is_err()
    );
    assert!(b.apply(insert(4, "x")).is_err());
    assert_eq!(text(&b), "abcd");
    b.ok(insert(3, "x"));
    assert_eq!(b.p.accessible(), 1..4);
}

#[test]
fn a_commit_lands_on_its_base_and_a_moved_head_is_a_conflict() {
    let mut store: Store<V> = Store::default();
    let id_ = TextId(1);
    let b: Buffer<V> = Buffer::new(&Piece::plain("abc"), true);
    let mut place = b.whole();
    store.insert(id_, b);
    let mut txn = store.begin(id_, place).expect("text");
    let mark = txn.new_id();
    assert_eq!(txn.apply(insert(0, "x")), Ok(()));
    assert_eq!(
        txn.apply(Op::Marker {
            id: mark,
            at: Some((2, Bias::Left))
        }),
        Ok(())
    );
    assert_eq!(store.head(id_).map(text), Some("abc".to_owned()));
    place = txn.place();
    assert_eq!(store.commit(txn), Ok(2));
    let head = store.head(id_).expect("head");
    assert_eq!(
        (text(head), head.markers().resolve(mark)),
        ("xabc".to_owned(), Some(2))
    );
    let mut stale = store.begin(id_, place).expect("text");
    assert_eq!(stale.apply(insert(0, "y")), Ok(()));
    assert_eq!(store.apply(id_, insert(4, "T"), &mut place), Some(Ok(3)));
    assert_eq!(
        store.commit(stale),
        Err(CommitError::Conflict { base: 2, head: 3 })
    );
    assert_eq!(store.head(id_).map(text), Some("xabcT".to_owned()));
}

#[test]
fn an_edit_reports_what_it_changed_and_moves_its_ticks() {
    let mut b = buffer("abcdef");
    let face = |n| PropEdit::Put {
        key: FACE,
        value: V::N(n),
        typed: Typed::None,
    };
    b.ok(Op::Props {
        range: 2..4,
        edit: face(1),
    });
    let deleted = b
        .apply(Op::Delete {
            range: 1..3,
            keep: true,
        })
        .expect("in range");
    let (piece, props) = deleted.removed.expect("removed text");
    assert_eq!((deleted.old, deleted.new_len, piece.len()), (1..3, 0, 2));
    assert_eq!(props.len(), 2);
    assert_eq!(b.chars_modiff(), b.modiff());
    b.b.mark_saved();
    let put = b
        .apply(Op::Props {
            range: 0..4,
            edit: face(2),
        })
        .expect("in range");
    assert_eq!(put.props.first().map(|(r, _, _)| r.start), Some(0));
    assert!(b.modified() && b.chars_modiff() < b.modiff());
    let again = b
        .apply(Op::Props {
            range: 0..4,
            edit: face(2),
        })
        .expect("in range");
    assert!(again.props.is_empty());
    let quiet = b
        .apply(Op::Delete {
            range: 0..1,
            keep: false,
        })
        .expect("in range");
    assert!(quiet.removed.is_none());
}

#[test]
fn inheriting_sees_hidden_neighbours_and_keeps_a_run_whole() {
    // Review S8: GNU inherits across the narrowing edge, and an insertion
    // inside a run joins it, `front-sticky t` included.
    let mut b = buffer("ab");
    let face = PropEdit::Put {
        key: FACE,
        value: V::N(7),
        typed: Typed::Face(FaceKey(7)),
    };
    b.ok(Op::Props {
        range: 0..1,
        edit: face,
    });
    b.narrow(1..2);
    b.goto(1);
    b.insert_here("X", true);
    assert_eq!(b.props_at(1).face(), Some(FaceKey(7)));
    let mut c = buffer("ab");
    let all = PropEdit::Put {
        key: FRONT,
        value: V::N(1),
        typed: Typed::FrontSticky(Sticky::All),
    };
    c.ok(Op::Props {
        range: 0..2,
        edit: all,
    });
    c.goto(1);
    c.insert_here("X", true);
    assert_eq!(c.props_at(1), c.props_at(0));
}

#[test]
fn a_parked_place_moves_with_another_buffers_edits() {
    // An indirect buffer shares the text; the one not current is parked as
    // anchors (point and BEGV left, ZV right), like GNU's pt_marker.
    let mut base = buffer("0123456789");
    let mut other = base.p;
    assert!(base.b.narrow(&mut other, 2..6).is_ok());
    assert!(base.b.goto(&mut other, 4).is_ok());
    base.b.park(7, &other);
    base.ok(insert(4, "ab"));
    base.ok(insert(2, "c"));
    base.ok(insert(9, "d"));
    let back = base.b.unpark(7).expect("parked");
    assert_eq!((back.point, back.begv, back.zv), (5, 2, 10));
    assert_eq!(base.b.unpark(7), None);
}

#[test]
fn a_category_supplies_stickiness_at_insert_time() {
    // `rear-nonsticky (face)` on the category's plist stops `face` at the
    // end of the buffer; the VM answers the lookup when the insert runs.
    let mut b = buffer("ab");
    let face = PropEdit::Put {
        key: FACE,
        value: V::N(7),
        typed: Typed::Face(FaceKey(7)),
    };
    let cat = PropEdit::Put {
        key: CATEGORY,
        value: V::N(1),
        typed: Typed::None,
    };
    b.ok(Op::Props {
        range: 0..2,
        edit: face,
    });
    b.ok(Op::Props {
        range: 0..2,
        edit: cat,
    });
    let category = |set: &romacs_store::PropSet<V>, front: bool| {
        (!front && set.get(CATEGORY).is_some()).then(|| Sticky::Keys(Arc::from([FACE])))
    };
    let how = Inherit {
        category: &category,
        ..Inherit::plain(FRONT, REAR)
    };
    let mut plain = buffer("");
    plain.b = b.b.clone();
    b.goto(2);
    b.insert_with("X", Some(&how));
    assert_eq!(b.props_at(2).face(), None);
    assert!(b.props_at(2).get(CATEGORY).is_some());
    plain.goto(2);
    plain.insert_here("X", true);
    assert_eq!(plain.props_at(2).face(), Some(FaceKey(7)));
}

fn unibyte(octets: &[u8]) -> Shown {
    let b = Buffer::new(&Piece::octets(octets), false);
    let p = b.whole();
    Shown { b, p }
}

/// The text's GNU internal bytes and character codes, to compare two texts whole.
fn whole(b: &Buffer<V>) -> (Vec<u8>, Vec<u32>) {
    let len = b.text().len_bytes();
    (
        b.text().internal(0..len),
        b.text().chars(0..len).expect("whole range").collect(),
    )
}

#[test]
fn set_buffer_multibyte_round_trips_every_byte() {
    let all: Vec<u8> = (0..=255).collect();
    let mut b = unibyte(&all);
    let before = whole(&b);
    b.ok(Op::SetMultibyte(Recode::Raw));
    assert!(b.text().is_multibyte());
    assert_eq!(b.text().len_chars(), 256);
    assert_eq!(
        b.text().code_at(b.text().byte_of_char(0x90)),
        Some(0x3F_FF90)
    );
    b.ok(Op::SetMultibyte(Recode::Unibyte));
    assert_eq!(whole(&b), before);
    for byte in 0..=255_u8 {
        let mut one = unibyte(&[byte]);
        one.ok(Op::SetMultibyte(Recode::Decode));
        let code = if byte < 0x80 {
            u32::from(byte)
        } else {
            0x3F_FF00 + u32::from(byte)
        };
        assert_eq!(one.text().code_at(0), Some(code));
        one.ok(Op::SetMultibyte(Recode::Unibyte));
        assert_eq!(whole(&one), whole(&unibyte(&[byte])), "{byte:x}");
    }
    let mut bytes = "aé日😀".as_bytes().to_vec();
    for code in [0x3F_FF90, 0xD800, 0x11_0000] {
        bytes.extend(encode(code).expect("encodable"));
    }
    bytes.push(b'z');
    let mut m = Shown {
        b: Buffer::new(&Piece::internal(&bytes).expect("held"), true),
        p: Place::whole(0),
    };
    m.p = m.b.whole();
    m.ok(Op::SetMultibyte(Recode::Unibyte));
    let raw_bytes = 1;
    assert_eq!(
        m.text().len_chars(),
        bytes.len() - raw_bytes,
        "a byte a character"
    );
    m.ok(Op::SetMultibyte(Recode::Decode));
    assert_eq!(m.text().internal(0..m.text().len_bytes()), bytes);
}

#[test]
fn set_buffer_multibyte_moves_positions_with_their_characters() {
    let mut b = buffer("aé日b");
    for (k, at) in [0, 1, 3, 6, 7].into_iter().enumerate() {
        let serial = u32::try_from(k).unwrap_or(0);
        b.ok(Op::Marker {
            id: id(serial),
            at: Some((at, Bias::Left)),
        });
    }
    let face = PropEdit::Put {
        key: FACE,
        value: V::N(7),
        typed: Typed::Face(FaceKey(7)),
    };
    b.ok(Op::Props {
        range: 1..6,
        edit: face,
    });
    b.ok(Op::Overlay {
        id: id(10),
        edit: OverlayEdit::Make {
            range: 3..6,
            front_advance: false,
            rear_advance: false,
            owner: 0,
        },
    });
    b.narrow(1..6);
    let refused = b.apply(Op::SetMultibyte(Recode::Unibyte)).err();
    assert_eq!(refused, Some(Error::Narrowed));
    b.narrow(0..7);
    b.goto(3);
    b.b.mark_saved();
    let v = b.version();
    b.ok(Op::SetMultibyte(Recode::Decode));
    assert_eq!(b.version(), v, "no change, nothing logged");
    let chars = |b: &Shown, at: usize| b.text().char_of_byte(at);
    let marks = |b: &Shown| -> Vec<usize> {
        (0..5)
            .filter_map(|k| b.markers().resolve(id(k)))
            .map(|at| chars(b, at))
            .collect()
    };
    let face_run = |b: &Shown| -> Vec<Range<usize>> {
        let len = b.text().len_bytes();
        b.prop_runs(0..len)
            .filter(|(_, set)| set.face().is_some())
            .map(|(r, _)| chars(b, r.start)..chars(b, r.end))
            .collect()
    };
    let places = |b: &Shown| (chars(b, b.p.begv), chars(b, b.p.point), chars(b, b.p.zv));
    b.ok(Op::SetMultibyte(Recode::Unibyte));
    assert_eq!(b.text().len_chars(), 7);
    assert_eq!(marks(&b), vec![0, 1, 3, 6, 7]);
    assert_eq!(face_run(&b), vec![1..6]);
    let ov = b.overlays().range(id(10)).expect("kept");
    assert_eq!(chars(&b, ov.start)..chars(&b, ov.end), 3..6);
    assert_eq!(places(&b), (0, 3, 7));
    assert!(!b.modified() && b.chars_modiff() > 0);
    assert_eq!(romacs_store::rows::follow(&b.b, v, 1), None);
    assert_eq!(romacs_store::rows::follow(&b.b, v, 0), Some(0));
    let view = View {
        text: &b.b,
        place: b.p,
        owner: 0,
    };
    assert_eq!(view.map_range(v, 1..2), None);
    assert!(view.changed_since(v, 1..2));
    b.ok(Op::SetMultibyte(Recode::Decode));
    assert_eq!(text(&b), "aé日b");
    assert_eq!(marks(&b), vec![0, 1, 2, 3, 4]);
    assert_eq!(face_run(&b), vec![1..3]);
    assert_eq!(b.overlays().range(id(10)), Some(3..6));
    assert_eq!(places(&b), (0, 2, 4));
}

/// A deletion evaporates the empty evaporating overlays at its start
/// once positions are updated (buffer.c's
/// `adjust_overlays_for_delete_in_buffer`), and no other. Decoding unibyte
/// `E3 81 82 x` leaves an evaporating overlay over 2..4 empty at 2:
/// deleting the `x` detaches it. With an `a` before, deleting the `a`
/// moves it to 2 and keeps it. GNU: `(nil nil)` and `(buffer 2)`.
#[test]
fn a_deletion_evaporates_the_empty_overlays_at_its_start() {
    for (prefix, cut, kept) in [(&b""[..], 3..4, None), (b"a", 0..1, Some(3..3))] {
        let octets = [prefix, &b"\xe3\x81\x82x"[..]].concat();
        let mut b = unibyte(&octets);
        let at = |b: &Shown, c: usize| b.text().byte_of_char(c);
        let range = at(&b, prefix.len() + 1)..at(&b, prefix.len() + 3);
        b.ok(Op::Overlay {
            id: id(1),
            edit: OverlayEdit::Make {
                range,
                front_advance: false,
                rear_advance: false,
                owner: 0,
            },
        });
        b.ok(Op::Overlay {
            id: id(1),
            edit: OverlayEdit::Evaporate(true),
        });
        b.ok(Op::SetMultibyte(Recode::Decode));
        let p = prefix.len() + 3;
        assert_eq!(b.overlays().range(id(1)), Some(p..p));
        let gone = b
            .apply(Op::Delete {
                range: cut,
                keep: false,
            })
            .expect("in range")
            .evaporated;
        assert_eq!(gone.is_empty(), kept.is_some());
        assert_eq!(b.overlays().range(id(1)), kept);
    }
}

/// An empty overlay at `overlays-in`'s end counts only at the text's end
/// (buffer.c's `overlays_in` tests Z): in `abcd` narrowed to 1..3, one at
/// 3 is not in `(overlays-in 1 3)`; at 5, unnarrowed, it is in
/// `(overlays-in 1 5)`.
#[test]
fn an_empty_overlay_at_the_end_counts_only_at_the_texts_end() {
    let mut b = buffer("abcd");
    for (k, at) in [(1, 2), (2, 4)] {
        b.ok(Op::Overlay {
            id: id(k),
            edit: OverlayEdit::Make {
                range: at..at,
                front_advance: false,
                rear_advance: false,
                owner: 0,
            },
        });
    }
    b.narrow(0..2);
    assert_eq!(b.overlays_in(0, 0..2), vec![]);
    b.narrow(0..4);
    assert_eq!(b.overlays_in(0, 0..4), vec![id(1), id(2)]);
    assert_eq!(b.overlays_in(0, 0..2), vec![]);
}

/// Flag `to` (archive-mode's) keeps every byte, so runs, point, markers
/// and overlays stay; so does any flag on an all-ASCII text. The pinned
/// GNU, from unibyte `abcd` or `a\xe3cd` with `middle` on 2..3, point 2, a
/// marker at 3 and an overlay on 2..3, under `to` or t: point, marker,
/// overlay and properties `(2 3 2 3 middle)`, nil at 1 and 3.
#[test]
fn a_recode_that_keeps_every_byte_keeps_every_position() {
    for (octets, how) in [
        (&b"abcd"[..], Recode::Raw),
        (b"a\xe3cd", Recode::Raw),
        (b"abcd", Recode::Decode),
    ] {
        let mut b = unibyte(octets);
        let at = |b: &Shown, c: usize| b.text().byte_of_char(c);
        let (one, two) = (at(&b, 1), at(&b, 2));
        b.ok(Op::Props {
            range: one..two,
            edit: PropEdit::Put {
                key: FACE,
                value: V::N(7),
                typed: Typed::Face(FaceKey(7)),
            },
        });
        b.ok(Op::Marker {
            id: id(1),
            at: Some((two, Bias::Left)),
        });
        b.ok(Op::Overlay {
            id: id(2),
            edit: OverlayEdit::Make {
                range: one..two,
                front_advance: false,
                rear_advance: false,
                owner: 0,
            },
        });
        b.goto(one);
        b.ok(Op::SetMultibyte(how));
        assert!(b.text().is_multibyte());
        assert_eq!(b.text().len_chars(), octets.len(), "{how:?}");
        let (one_after, two_after) = (at(&b, 1), at(&b, 2));
        assert_eq!(b.p.point, one_after);
        assert_eq!(b.markers().resolve(id(1)), Some(two_after));
        assert_eq!(b.overlays().range(id(2)), Some(one_after..two_after));
        assert_eq!(b.props_at(one_after).face(), Some(FaceKey(7)));
        assert_eq!(
            (b.props_at(0).face(), b.props_at(two_after).face()),
            (None, None)
        );
    }
}

#[test]
fn a_position_inside_a_decoded_character_goes_to_its_end() {
    let mut b = unibyte("é".as_bytes());
    let mid = b.text().byte_of_char(1);
    assert_eq!(mid, 1);
    b.ok(Op::Marker {
        id: id(1),
        at: Some((mid, Bias::Left)),
    });
    b.ok(Op::Marker {
        id: id(2),
        at: Some((mid, Bias::Right)),
    });
    b.goto(mid);
    b.ok(Op::SetMultibyte(Recode::Decode));
    assert_eq!(text(&b), "é");
    assert_eq!(b.markers().resolve(id(1)), Some(2));
    assert_eq!(b.markers().resolve(id(2)), Some(2));
    assert_eq!(b.p.point, 2);
}

#[test]
fn a_five_byte_character_is_refused_and_nothing_changes() {
    let mut b = unibyte(b"a\xf8\x88\x80\x80\x80");
    let before = whole(&b);
    let refused = b.apply(Op::SetMultibyte(Recode::Decode)).err();
    assert_eq!(
        refused,
        Some(Error::Unheld(Unheld::FiveByte {
            code: 0x20_0000,
            chars: 1
        }))
    );
    assert!(!b.text().is_multibyte());
    assert_eq!((whole(&b), b.version()), (before, 0));
}

/// Unibyte OCTETS with property N over each (FROM, TO, N) in characters,
/// decoded: each character's one property, or None for none; a set of
/// several fails the test.
fn decoded(octets: &[u8], props: &[(usize, usize, u32)]) -> Vec<Option<u32>> {
    let mut b = unibyte(octets);
    for &(from, to, n) in props {
        let range = b.text().byte_of_char(from)..b.text().byte_of_char(to);
        let edit = PropEdit::Put {
            key: Key(n),
            value: V::N(n),
            typed: Typed::None,
        };
        b.ok(Op::Props { range, edit });
    }
    b.ok(Op::SetMultibyte(Recode::Decode));
    (0..b.text().len_chars())
        .map(|c| {
            let set = b.props_at(b.text().byte_of_char(c));
            match set.props() {
                [] => None,
                [prop] => {
                    assert_eq!(prop.value, V::N(prop.key.0));
                    Some(prop.key.0)
                }
                more => panic!("character {c}: an unexpected set {more:?}"),
            }
        })
        .collect()
}

/// A unibyte text whose properties split characters that decoding joins:
/// each character keeps the properties of its first byte. The pinned GNU
/// gives these answers (`set-buffer-multibyte` t, then
/// `text-properties-at` on each character); for other texts it differs,
/// in `a_decoded_characters_continuation_properties_do_not_leak`.
#[test]
fn decoding_keeps_the_properties_of_a_characters_first_byte() {
    type Case = (
        &'static [u8],
        &'static [(usize, usize, u32)],
        &'static [Option<u32>],
    );
    let cases: [Case; 7] = [
        (b"\xc3\xa9", &[(0, 1, 1), (1, 2, 2)], &[Some(1)]),
        (
            b"x\xc3\xa9y",
            &[(0, 2, 1), (2, 4, 2)],
            &[Some(1), Some(1), Some(2)],
        ),
        (
            b"\xe3\x81\x82",
            &[(0, 1, 1), (1, 2, 2), (2, 3, 3)],
            &[Some(1)],
        ),
        (b"\xc3\xa9", &[(1, 2, 2)], &[None]),
        (
            b"\x80\xc3\xa9",
            &[(0, 1, 1), (1, 2, 2), (2, 3, 3)],
            &[Some(1), Some(2)],
        ),
        (b"\xc3\xa9x", &[(0, 1, 1), (1, 2, 2)], &[Some(1), None]),
        (
            b"abcdefgh\xe3\x81\x82x",
            &[(0, 9, 1), (9, 11, 2)],
            &[
                Some(1),
                Some(1),
                Some(1),
                Some(1),
                Some(1),
                Some(1),
                Some(1),
                Some(1),
                Some(1),
                None,
            ],
        ),
    ];
    for (octets, props, want) in cases {
        assert_eq!(decoded(octets, props), want, "{octets:x?}");
    }
}

/// Divergence STORE-RECODE-PROPS: the store's rule holds where GNU's does
/// not. GNU merges an interval decoding leaves empty with a child's plist
/// (intervals.c's `set_intervals_multibyte_1`), so in `01234\xc3\xa9x`
/// and `ab\xc3\xa9xy` the pinned GNU gives `x` the continuation byte's
/// property (`(1 1 1 1 1 1 2)` and `(1 1 1 2 nil)`); the store gives it
/// none, as `x` never had one.
#[test]
fn a_decoded_characters_continuation_properties_do_not_leak() {
    let lead_then_continuation = |lead: usize| [(0, lead, 1), (lead, lead + 1, 2)];
    let got = decoded(b"01234\xc3\xa9x", &lead_then_continuation(6));
    assert_eq!(
        got,
        [Some(1); 6].into_iter().chain([None]).collect::<Vec<_>>()
    );
    let got = decoded(b"ab\xc3\xa9xy", &lead_then_continuation(3));
    assert_eq!(got, vec![Some(1), Some(1), Some(1), None, None]);
}

#[test]
fn raw_chunks_in_both_buffer_kinds_split_mixed_and_line_view() {
    use romacs_store::Slice;

    // Unibyte raw bytes: width 1, code is the byte value.
    let u: Buffer<V> = Buffer::new(&Piece::from_raw(b"a\x80\xffz".to_vec(), false), false);
    assert_eq!((u.text().len_bytes(), u.text().len_chars()), (4, 4));
    assert_eq!(u.text().code_at(1), Some(0x80));
    assert_eq!(u.text().code_at(2), Some(0xFF));
    assert_eq!(u.text().bytes(0..4).as_ref(), b"a\x80\xffz");

    // Multibyte raw bytes: bytes >= 0x80 are width 2 (#x3FFF00 + b); splitting
    // inside a raw chunk at a GNU position shifts markers cleanly and refuses
    // an interior (non-boundary) position.
    let mut b = Shown {
        b: Buffer::new(&Piece::from_raw(b"a\x80\xffb".to_vec(), true), true),
        p: Place::whole(0),
    };
    b.p = b.b.whole();
    assert_eq!((b.text().len_bytes(), b.text().len_chars()), (6, 4));
    assert_eq!(b.apply(insert(2, "X")).err(), Some(Error::Position(2)));
    b.ok(Op::Marker {
        id: id(1),
        at: Some((3, Bias::Right)),
    });
    b.ok(insert(3, "X"));
    assert_eq!(b.markers().resolve(id(1)), Some(4));
    assert_eq!(b.text().code_at(1), Some(0x3F_FF80));
    assert_eq!(b.text().code_at(3), Some(u32::from('X')));
    assert_eq!(b.text().code_at(4), Some(0x3F_FFFF));

    // Mixed UTF-8 + raw input exposed by kind through Shown::content.
    let mixed: Buffer<V> = Buffer::new(&Piece::from_bytes(b"ok \xc3\xa9\xff!".to_vec(), true), true);
    let view = View {
        text: &mixed,
        place: mixed.whole(),
        owner: 0,
    };
    let slices: Vec<_> = view
        .content()
        .chunks(0..mixed.text().len_bytes())
        .expect("valid")
        .collect();
    assert_eq!(
        slices,
        vec![
            (Slice::Utf8("ok é"), 0),
            (Slice::Raw(b"\xff"), 5),
            (Slice::Utf8("!"), 7),
        ]
    );
    assert_eq!(
        view.content().contiguous(0..5).expect("valid").as_deref(),
        Some("ok é")
    );
    assert_eq!(view.content().contiguous(0..8), Ok(None));
    assert_eq!(view.content().bytes(0..8).as_ref(), b"ok \xc3\xa9\xc1\xbf!");
}

#[test]
fn cross_mode_insert_lowers_payload_properties_and_log_as_gnu() {
    use romacs_store::ops::Change;
    use romacs_store::PropSet;

    // Direction 1: unibyte 0xFF inserted after "x" in a multibyte buffer (RAW-01).
    let mut mb = buffer("x");
    mb.goto(1);
    mb.ok(Op::Marker {
        id: id(1),
        at: Some((1, Bias::Right)),
    });
    mb.ok(Op::Overlay {
        id: id(2),
        edit: OverlayEdit::Make {
            range: 0..1,
            front_advance: false,
            rear_advance: true,
            owner: 0,
        },
    });
    let v0 = mb.version();
    let prop = PropSet::default().put(FACE, &V::N(7), &Typed::Face(FaceKey(7)));
    let op = mb.b.insert_op(
        Piece::octets(&[0xFF]),
        Some(vec![(1, prop)]),
        None,
        &mb.p,
    );
    let delta = mb.apply(op).expect("applies");
    assert_eq!(delta.new_len, 2);
    assert_eq!(mb.text().len_bytes(), 3);
    assert_eq!(mb.p.point, 3);
    assert_eq!(mb.p.zv, 3);
    assert_eq!(mb.markers().resolve(id(1)), Some(3));
    assert_eq!(mb.overlays().range(id(2)), Some(0..3));
    assert_eq!(mb.props_at(1).face(), Some(FaceKey(7)));
    assert_eq!(
        mb.changes_since(v0),
        Some(vec![Change::Ins { at: 1, len: 2 }])
    );
    assert_eq!(romacs_store::rows::follow(&mb.b, v0, 1), Some(1));
    // Consecutive insert at point succeeds at byte 3.
    let op2 = mb.b.insert_op(Piece::plain("!"), None, None, &mb.p);
    mb.ok(op2);
    assert_eq!(mb.text().len_bytes(), 4);
    assert_eq!(mb.text().code_at(1), Some(0x3F_FFFF));
    assert_eq!(mb.text().code_at(3), Some(u32::from('!')));

    // Direction 2: multibyte "é日" inserted into a unibyte buffer becomes [0xE9, 0xE5].
    let mut uni = unibyte(b"x");
    uni.goto(1);
    uni.ok(Op::Marker {
        id: id(3),
        at: Some((1, Bias::Right)),
    });
    uni.ok(Op::Overlay {
        id: id(4),
        edit: OverlayEdit::Make {
            range: 0..1,
            front_advance: false,
            rear_advance: true,
            owner: 0,
        },
    });
    let vu = uni.version();
    let p1 = PropSet::default().put(FACE, &V::N(1), &Typed::Face(FaceKey(1)));
    let p2 = PropSet::default().put(FACE, &V::N(2), &Typed::Face(FaceKey(2)));
    let op = uni.b.insert_op(
        Piece::plain("é日"),
        Some(vec![(2, p1), (3, p2)]),
        None,
        &uni.p,
    );
    let delta = uni.apply(op).expect("applies");
    assert_eq!(delta.new_len, 2);
    assert_eq!(uni.text().len_bytes(), 3);
    assert_eq!(uni.text().len_chars(), 3);
    assert_eq!(uni.p.point, 3);
    assert_eq!(uni.markers().resolve(id(3)), Some(3));
    assert_eq!(uni.overlays().range(id(4)), Some(0..3));
    assert_eq!(uni.text().internal(0..3), vec![b'x', 0xE9, 0xE5]);
    assert_eq!(uni.props_at(1).face(), Some(FaceKey(1)));
    assert_eq!(uni.props_at(2).face(), Some(FaceKey(2)));
    assert_eq!(
        uni.changes_since(vu),
        Some(vec![Change::Ins { at: 1, len: 2 }])
    );
    let op2 = uni.b.insert_op(Piece::octets(b"!"), None, None, &uni.p);
    uni.ok(op2);
    assert_eq!(uni.text().internal(0..4), vec![b'x', 0xE9, 0xE5, b'!']);
}

#[test]
fn deleting_all_but_one_byte_releases_other_chunk_backings_after_log_trim() {
    // RAW-03 acceptance: 16 MiB chunked insert, delete all but byte 0, trim log.
    let chunk_size = 32 * 1024;
    let total_chunks = (16 * 1024 * 1024) / chunk_size;
    let raw_chunks: Vec<Vec<u8>> = (0..total_chunks)
        .map(|i| vec![u8::try_from(i & 0xFF).unwrap_or(0) | 0x80; chunk_size])
        .collect();
    let piece = Piece::from_raw_chunks(raw_chunks, false);
    let backings = piece.weak_backings();
    assert_eq!(backings.len(), total_chunks);

    let mut b = Shown {
        b: Buffer::new(&Piece::octets(b""), false),
        p: Place::whole(0),
    };
    let op = b.b.insert_op(piece, None, None, &b.p);
    b.ok(op);
    let len = b.text().len_bytes();
    assert_eq!(len, 16 * 1024 * 1024);
    b.ok(Op::Delete {
        range: 1..len,
        keep: false,
    });
    for _ in 0..4_200 {
        b.ok(Op::Marker {
            id: id(1),
            at: Some((0, Bias::Left)),
        });
    }
    let alive = backings.iter().filter(|w| w.strong_count() > 0).count();
    assert_eq!(alive, 1, "only the 1 surviving 32 KiB chunk may stay alive");

    let gone = b
        .apply(Op::Delete {
            range: 0..1,
            keep: true,
        })
        .expect("delete")
        .removed
        .expect("kept")
        .0;
    let op = b.b.insert_op(gone, None, None, &b.p);
    b.ok(op);
    b.ok(Op::Delete {
        range: 0..1,
        keep: false,
    });
    for _ in 0..4_200 {
        b.ok(Op::Marker {
            id: id(1),
            at: Some((0, Bias::Left)),
        });
    }
    let alive_after = backings.iter().filter(|w| w.strong_count() > 0).count();
    assert_eq!(alive_after, 0, "all chunk backings must be released");
}
