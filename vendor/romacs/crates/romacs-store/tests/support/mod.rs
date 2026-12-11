//! A Lisp value stand-in and op builders for the store's tests.

use romacs_store::{Insert, Key, Op, Piece, Value};

/// nil, a number, or a list of symbols.
#[derive(Clone, Debug, PartialEq)]
pub enum V {
    Nil,
    N(u32),
    List(Vec<Key>),
}

impl Value for V {
    fn is_nil(&self) -> bool {
        *self == V::Nil || *self == V::List(Vec::new())
    }
    fn key_list(keys: &[Key]) -> Self {
        if keys.is_empty() {
            V::Nil
        } else {
            V::List(keys.to_vec())
        }
    }
    fn fixnum(n: u64) -> Self {
        V::N(u32::try_from(n).unwrap_or(u32::MAX))
    }
}

/// An insertion of S at AT that leaves point alone unless it is there.
pub fn insert(at: usize, s: &str) -> Op<V> {
    Op::Insert(Insert {
        at,
        piece: Piece::plain(s),
        props: vec![].into(),
        before_markers: false,
        moves_point: false,
    })
}

/// The buffer's whole text (UTF-8).
pub fn text(b: &romacs_store::Buffer<V>) -> String {
    b.text()
        .contiguous(0..b.text().len_bytes())
        .expect("valid range")
        .expect("utf8")
        .into_owned()
}
