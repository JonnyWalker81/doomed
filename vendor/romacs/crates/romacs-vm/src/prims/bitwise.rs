//! GNU data.c arithmetic driver (3199) and bitwise DEFUNs (3494ff).
use crate::Value;
use crate::numbers::bignum_ops::IntRef;
use crate::prim::{Fault, Leaf};
use num_bigint::{BigInt, Sign};

fn integer_marker<'a>(cx: &'a Leaf<'_>, value: Value, first: bool) -> Result<IntRef<'a>, Fault> {
    if let Some(n) = cx.int_ref(value) {
        return Ok(n);
    }
    if let Some(position) = cx.marker_position(value) {
        return position
            .map(IntRef::Fix)
            .ok_or_else(|| Fault::Error("Marker does not point anywhere".into()));
    }
    let predicate = if first || cx.is_float(value) {
        "integer-or-marker-p"
    } else {
        "number-or-marker-p"
    };
    Err(Fault::Wrong(predicate, value))
}

/// ARGS folded by OP from IDENTITY when every one is a fixnum, as GNU's
/// `arith_driver` folds them in machine words before it reaches for a bignum.
/// The bitwise operations of two fixnums are fixnums.
#[expect(
    clippy::inline_always,
    reason = "specializes hot fixnum bitwise folds per closure"
)]
#[inline(always)]
fn fold_fixnums<F: Fn(i64, i64) -> i64>(args: &[Value], identity: i64, op: F) -> Option<Value> {
    let mut result = identity;
    for value in args {
        result = op(result, value.integer_value()?);
    }
    Value::fixnum(result)
}

defsubr! { name = "logior", gnu = "data.c:3506", effect = Reads,
    fn logior(cx; rest args) {
        if let [a, b] = *args && a.tag_is(1) && b.tag_is(1) {
            return Ok(Value(a.0 | b.0));
        }
        if let Some(value) = fold_fixnums(args, 0, |a, b| a | b) { return Ok(value); }
        if args.len() == 1 && cx.int_ref(args[0]).is_some() { return Ok(args[0]); }
        let mut result = BigInt::from(0);
        for (i, value) in args.iter().copied().enumerate() {
            match integer_marker(cx, value, i == 0)? {
                IntRef::Fix(n) => result |= BigInt::from(n),
                IntRef::Big(n) => result |= n.to_bigint(),
            }
        }
        Ok(cx.bigint(result))
    }
}

defsubr! { name = "logand", gnu = "data.c:3494", effect = Reads,
    fn logand(cx; rest args) {
        if let [a, b] = *args && a.tag_is(1) && b.tag_is(1) {
            return Ok(Value(a.0 & b.0));
        }
        if let Some(value) = fold_fixnums(args, -1, |a, b| a & b) { return Ok(value); }
        if args.len() == 1 && cx.int_ref(args[0]).is_some() { return Ok(args[0]); }
        let mut result = BigInt::from(-1);
        for (i, value) in args.iter().copied().enumerate() {
            match integer_marker(cx, value, i == 0)? {
                IntRef::Fix(n) => result &= BigInt::from(n),
                IntRef::Big(n) => result &= n.to_bigint(),
            }
        }
        Ok(cx.bigint(result))
    }
}

defsubr! { name = "logxor", gnu = "data.c:3518", effect = Reads,
    fn logxor(cx; rest args) {
        if let [a, b] = *args && a.tag_is(1) && b.tag_is(1) {
            return Ok(Value((a.0 ^ b.0) | 1));
        }
        if let Some(value) = fold_fixnums(args, 0, |a, b| a ^ b) { return Ok(value); }
        if args.len() == 1 && cx.int_ref(args[0]).is_some() { return Ok(args[0]); }
        let mut result = BigInt::from(0);
        for (i, value) in args.iter().copied().enumerate() {
            match integer_marker(cx, value, i == 0)? {
                IntRef::Fix(n) => result ^= BigInt::from(n),
                IntRef::Big(n) => result ^= n.to_bigint(),
            }
        }
        Ok(cx.bigint(result))
    }
}

defsubr! { name = "lognot", gnu = "data.c:3684", effect = Reads,
    fn lognot(cx, number: Value) {
        if number.tag_is(1) { return Ok(Value((!number.0) ^ 3)); }
        let n = cx.bignum_ref(number).ok_or_else(|| Fault::Wrong("integerp", number))?;
        let out = !n.to_bigint();
        Ok(cx.bigint(out))
    }
}

defsubr! { name = "logcount", gnu = "data.c:3530", effect = Pure,
    fn logcount(cx, value: Value) {
        if let Some(n) = value.integer_value() {
            let ones = if n < 0 { !n } else { n }.count_ones();
            return Ok(Value::fixnum(i64::from(ones)).expect("a count of bits is a fixnum"));
        }
        let n = cx.bignum_ref(value).ok_or_else(|| Fault::Wrong("integerp", value))?;
        // A negative VALUE counts its zero bits: the ones of its complement.
        let ones: u64 = if n.is_negative() {
            (!n.to_bigint()).magnitude().count_ones()
        } else {
            n.limbs().iter().map(|w| u64::from(w.count_ones())).sum()
        };
        Value::integer(ones as i64).map_err(|e| Fault::Error(e.into()))
    }
}

/// GNU integer-width's default (bignum.c): results wider than this overflow.
pub(super) const INTEGER_WIDTH: u64 = 65536;

defsubr! { name = "ash", gnu = "data.c:3555", effect = Reads,
    fn ash(cx, value: Value, count: Value) {
        if let (Some(n), Some(c)) = (value.integer_value(), count.integer_value()) {
            // A right shift of a fixnum is a fixnum; a left shift is one
            // when the wide result still fits.
            let shifted = if c <= 0 { Some(n >> c.unsigned_abs().min(63)) }
                else if c < 64 { i64::try_from(i128::from(n) << c).ok() } else { None };
            if let Some(value) = shifted.and_then(Value::fixnum) { return Ok(value); }
        }
        let n = cx.int_ref(value).ok_or_else(|| Fault::Wrong("integerp", value))?;
        let c = cx.int_ref(count).ok_or_else(|| Fault::Wrong("integerp", count))?;
        if n.is_zero() { return Ok(value); }
        let (n_neg, n_bits) = match n {
            IntRef::Fix(v) => (v < 0, u64::from(64 - v.unsigned_abs().leading_zeros())),
            IntRef::Big(v) => (v.sign() == Sign::Minus, v.bits()),
        };
        let shift = match c {
            IntRef::Fix(s) if u32::try_from(s.unsigned_abs()).is_ok() => Some(Ok(s)),
            IntRef::Fix(s) if s < 0 => Some(Err(())),
            IntRef::Big(s) if s.sign() == Sign::Minus => Some(Err(())),
            _ => None,
        };
        let shifted = match shift {
            Some(Err(())) => return Ok(cx.bigint(BigInt::from(if n_neg { -1 } else { 0 }))),
            None => None,
            Some(Ok(s)) if s >= 0 => {
                if n_bits + s.cast_unsigned() > INTEGER_WIDTH { None }
                else {
                    let sh = usize::try_from(s.cast_unsigned()).unwrap_or(usize::MAX);
                    Some(match n {
                        IntRef::Fix(v) => BigInt::from(v) << sh,
                        IntRef::Big(v) => v.to_bigint() << sh,
                    })
                }
            }
            Some(Ok(s)) => {
                let sh = usize::try_from(s.unsigned_abs()).unwrap_or(usize::MAX);
                Some(match n {
                    IntRef::Fix(v) => BigInt::from(v) >> sh,
                    IntRef::Big(v) => v.to_bigint() >> sh,
                })
            }
        };
        if let Some(out) = shifted {
            Ok(cx.bigint(out))
        } else {
            let symbol = cx.intern("overflow-error");
            Err(Fault::Signal(symbol, Value::NIL))
        }
    }
}
