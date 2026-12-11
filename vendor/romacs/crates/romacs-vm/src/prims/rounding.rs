//! `floor`, `round`, `ceiling` and `truncate`, GNU `rounding_driver` (floatfns.c:404),
//! measured on the window journey: GNU's own `split-window` rounds a new
//! window's pixel size to a character multiple with `round`
//! (window.el:5846) and `window--min-size-1` uses `ceiling`.
//!
//! GNU divides exactly: a float operand is scaled to an integer
//! (`double_integer_scale`, `rescale_for_division`) and the quotient is an
//! mpz division, so `(round 1.5 0.5)` and `(ceiling 0.1 0.01)` see the exact
//! binary values, never a rounded float quotient. VM2 does the same with each
//! double as an odd integer times a power of two, in big integers; fixnums
//! divide directly.
use super::*;
use crate::numbers::bignum_ops::{self, NumRef};
use num_bigint::{BigInt, Sign};
use num_integer::Integer;
use std::result::Result;

/// `CHECK_NUMBER`: an integer or a float, never a marker.
#[inline]
fn number<'a>(cx: &'a Leaf<'_>, v: Value) -> Result<NumRef<'a>, Fault> {
    if let Some(n) = v.integer_value() {
        return Ok(NumRef::Fix(n));
    }
    if let Some(n) = cx.bignum_ref(v) {
        return Ok(NumRef::Big(n));
    }
    cx.float_value(v)
        .map(NumRef::Float)
        .map_err(|_| Fault::Wrong("numberp", v))
}

fn signal(cx: &mut Leaf<'_>, condition: &str) -> Fault {
    let condition = cx.intern(condition);
    Fault::Signal(condition, Value::NIL)
}

/// make_integer: a fixnum, or a bignum past the fixnum range.
#[inline]
fn integer(cx: &mut Leaf<'_>, n: i128) -> Out {
    if let Ok(small) = i64::try_from(n)
        && let Some(v) = Value::fixnum(small)
    {
        return Ok(v);
    }
    Ok(cx.bigint(BigInt::from(n)))
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Floor,
    Ceiling,
    Round,
    Truncate,
}

/// A finite double as (odd-or-zero mantissa, exponent): D = M * 2^E.
fn decompose(d: f64) -> (BigInt, i32) {
    if d == 0.0 {
        return (BigInt::from(0), 0);
    }
    let bits = d.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = (bits & ((1 << 52) - 1)) as i64;
    let (mut m, mut e) = if exponent == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1 << 52), exponent - 1075)
    };
    while m & 1 == 0 {
        m >>= 1;
        e += 1;
    }
    (BigInt::from(if d < 0.0 { -m } else { m }), e)
}

fn round_away(mode: Mode, negative: bool, q: &BigInt, r: &BigInt, d: &BigInt) -> bool {
    let exact = r.sign() == Sign::NoSign;
    match mode {
        Mode::Truncate => false,
        Mode::Floor => !exact && negative,
        Mode::Ceiling => !exact && !negative,
        Mode::Round => {
            let twice = r.magnitude() * 2u32;
            match twice.cmp(d.magnitude()) {
                std::cmp::Ordering::Greater => true,
                std::cmp::Ordering::Equal => q.bit(0),
                std::cmp::Ordering::Less => false,
            }
        }
    }
}

fn finish_div_rem(mode: Mode, negative: bool, q: BigInt, r: &BigInt, d: &BigInt) -> BigInt {
    if round_away(mode, negative, &q, r, d) {
        if negative { q - 1i64 } else { q + 1i64 }
    } else {
        q
    }
}

/// The exact quotient of (NM * 2^NE) / (DM * 2^DE), rounded by MODE:
/// floor2, ceiling2 and round2 (floatfns.c:448, :466) on Q, truncated toward
/// zero, and its remainder R.
fn exact(cx: &mut Leaf<'_>, mode: Mode, (nm, ne): (BigInt, i32), (dm, de): (BigInt, i32)) -> Out {
    let n = if ne > de { nm << (ne - de) as usize } else { nm };
    let d = if de > ne { dm << (de - ne) as usize } else { dm };
    if mode == Mode::Truncate {
        return Ok(cx.bigint(n / d));
    }
    let (q, r) = n.div_rem(&d);
    let negative = (n.sign() == Sign::Minus) != (d.sign() == Sign::Minus);
    Ok(cx.bigint(finish_div_rem(mode, negative, q, &r, &d)))
}

/// GNU `double_integer_scale` > DBL_MANT_DIG - DBL_MIN_EXP, i.e. not finite.
fn finite(cx: &mut Leaf<'_>, x: f64) -> Result<(), Fault> {
    if x.is_finite() { Ok(()) } else { Err(signal(cx, "overflow-error")) }
}

fn round_i128(n: i128, d: i128, mode: Mode) -> i128 {
    let (q, r) = (n / d, n % d);
    match mode {
        Mode::Truncate => q,
        Mode::Floor => q - i128::from(r != 0 && (n < 0) != (d < 0)),
        Mode::Ceiling => q + i128::from(r != 0 && (n < 0) == (d < 0)),
        Mode::Round => {
            let abs_r = r.unsigned_abs();
            let abs_r1 = d.unsigned_abs() - abs_r;
            if abs_r1 < abs_r + u128::from((q & 1) != 0) {
                q + if (d < 0) == (r < 0) { 1 } else { -1 }
            } else {
                q
            }
        }
    }
}

fn round_big_big(n: &bignum_ops::Bignum, d: &bignum_ops::Bignum, mode: Mode) -> Result<i128, BigInt> {
    let negative = n.is_negative() != d.is_negative();
    if mode != Mode::Round
        && let Some((q, rem_nonzero)) = bignum_ops::try_exact_small_quotient(n, d)
    {
        let signed = if negative { -i128::from(q) } else { i128::from(q) };
        let adjusted = match mode {
            Mode::Truncate => signed,
            Mode::Floor => signed - i128::from(rem_nonzero && negative),
            Mode::Ceiling => signed + i128::from(rem_nonzero && !negative),
            Mode::Round => unreachable!(),
        };
        return Ok(adjusted);
    }
    let (nb, db) = (n.to_bigint(), d.to_bigint());
    if mode == Mode::Truncate {
        return Err(nb / db);
    }
    let (q, r) = nb.div_rem(&db);
    Err(finish_div_rem(mode, negative, q, &r, &db))
}

#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "y is already rounded to an integral value within fixnum range"
)]
fn driver_float_only(cx: &mut Leaf<'_>, x: f64, mode: Mode) -> Out {
    // emacs_rint is rint (ties to even); ceiling is ceil. Then
    // double_to_integer: a non-finite value is overflow-error.
    finite(cx, x)?;
    let y = match mode {
        Mode::Round => x.round_ties_even(),
        Mode::Floor => x.floor(),
        Mode::Ceiling => x.ceil(),
        Mode::Truncate => x.trunc(),
    };
    if y >= (Value::MIN_FIXNUM as f64)
        && y <= (Value::MAX_FIXNUM as f64)
        && let Some(v) = Value::fixnum(y as i64)
    {
        return Ok(v);
    }
    // An integral double is M * 2^E exactly.
    let (n, e) = decompose(y);
    Ok(cx.bigint(if e >= 0 { n << e.cast_unsigned() } else { n >> (-e).cast_unsigned() }))
}

fn driver_mixed(cx: &mut Leaf<'_>, arg: Value, divisor: Value, mode: Mode) -> Out {
    let (nf, df) = match (number(cx, arg)?, number(cx, divisor)?) {
        (NumRef::Float(x), NumRef::Float(y)) => (Some(x), Some(y)),
        (NumRef::Float(x), _) => (Some(x), None),
        (_, NumRef::Float(y)) => (None, Some(y)),
        _ => unreachable!(),
    };
    if let Some(y) = df {
        if y.is_infinite() && nf.is_none_or(f64::is_finite) {
            return integer(cx, 0);
        }
        finite(cx, y)?;
    }
    if let Some(x) = nf {
        finite(cx, x)?;
    }
    let part = |v: NumRef<'_>| match v {
        NumRef::Fix(i) => (BigInt::from(i), 0),
        NumRef::Big(i) => (i.to_bigint(), 0),
        NumRef::Float(x) => decompose(x),
    };
    let n = part(number(cx, arg)?);
    let d = part(number(cx, divisor)?);
    exact(cx, mode, n, d)
}

fn driver(cx: &mut Leaf<'_>, arg: Value, divisor: Value, mode: Mode) -> Out {
    let n = number(cx, arg)?;
    if divisor == Value::NIL {
        return match n {
            NumRef::Fix(_) | NumRef::Big(_) => Ok(arg),
            NumRef::Float(x) => driver_float_only(cx, x, mode),
        };
    }
    let d = number(cx, divisor)?;
    match d {
        NumRef::Fix(0) => return Err(signal(cx, "arith-error")),
        NumRef::Float(0.0) => return Err(signal(cx, "arith-error")),
        NumRef::Big(b) if b.sign() == Sign::NoSign => return Err(signal(cx, "arith-error")),
        _ => {}
    }
    match (n, d) {
        (NumRef::Fix(n), NumRef::Fix(d)) => {
            integer(cx, round_i128(i128::from(n), i128::from(d), mode))
        }
        (NumRef::Big(n), NumRef::Big(d)) => match round_big_big(n, d, mode) {
            Ok(q) => integer(cx, q),
            Err(q) => Ok(cx.bigint(q)),
        },
        (NumRef::Big(n), NumRef::Fix(d)) => {
            if d == 1 {
                return Ok(cx.bigint(n.to_bigint()));
            }
            if d == -1 {
                let neg = n.to_bigint();
                return Ok(cx.bigint(-neg));
            }
            let d_big = bignum_ops::Bignum::from_i128(i128::from(d));
            match round_big_big(n, &d_big, mode) {
                Ok(q) => integer(cx, q),
                Err(q) => Ok(cx.bigint(q)),
            }
        }
        (NumRef::Fix(n), NumRef::Big(d)) => {
            if let Some(di) = d.try_to_i128() {
                return integer(cx, round_i128(i128::from(n), di, mode));
            }
            let n_big = bignum_ops::Bignum::from_i128(i128::from(n));
            match round_big_big(&n_big, d, mode) {
                Ok(q) => integer(cx, q),
                Err(q) => Ok(cx.bigint(q)),
            }
        }
        _ => driver_mixed(cx, arg, divisor, mode),
    }
}

defsubr! { name = "ceiling", gnu = "floatfns.c:524", effect = Pure,
fn ceiling(cx, arg: Value; optional divisor: Value) {
    driver(cx, arg, divisor, Mode::Ceiling)
}}

defsubr! { name = "round", gnu = "floatfns.c:542", effect = Pure,
fn round(cx, arg: Value; optional divisor: Value) {
    driver(cx, arg, divisor, Mode::Round)
}}

defsubr! { name = "truncate", gnu = "floatfns.c:559", effect = Pure,
fn truncate(cx, arg: Value; optional divisor: Value) {
    driver(cx, arg, divisor, Mode::Truncate)
}}

defsubr! { name = "floor", gnu = "floatfns.c:530", effect = Pure,
fn floor(cx, arg: Value; optional divisor: Value) {
    driver(cx, arg, divisor, Mode::Floor)
}}
