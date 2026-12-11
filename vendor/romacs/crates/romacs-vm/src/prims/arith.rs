//! Numeric comparisons from GNU `src/data.c` (`arithcompare`, data.c:2718).
//!
//! GNU coerces a marker to its position, then compares a fixnum and a float
//! exactly: the fixnum is converted to a double, and a floating tie is broken
//! by comparing the integer values, so `(<= most-positive-fixnum 2.0e18...)`
//! never rounds a distinct integer into equality. NaN compares false.
//! `arithcompare_driver` (data.c:2856) stops at the first failing pair, so an
//! argument after it is never type-checked, and a single argument is not
//! checked at all.
use super::*;
use crate::numbers::bignum_ops::{self, IntRef, NumRef};
use crate::prim::Fault;
use num_bigint::{BigInt, Sign};
use std::cmp::Ordering;

const LT: u8 = 1;
const GT: u8 = 2;
const EQ: u8 = 4;

/// GNU `coerce_marker` followed by the type dispatch of `arithcompare`, which
/// signals `(wrong-type-argument number-or-marker-p X)` via
/// `not_number_or_marker` (data.c:2711).
#[inline]
fn number<'a>(cx: &'a Leaf<'_>, v: Value) -> std::result::Result<NumRef<'a>, Fault> {
    if let Some(n) = v.integer_value() {
        return Ok(NumRef::Fix(n));
    }
    if let Some(n) = cx.bignum_ref(v) {
        return Ok(NumRef::Big(n));
    }
    if let Some(position) = cx.marker_position(v) {
        return position
            .map(NumRef::Fix)
            .ok_or_else(|| Fault::Error("Marker does not point anywhere".into()));
    }
    cx.float_value(v)
        .map(NumRef::Float)
        .map_err(|_| Fault::Wrong("number-or-marker-p", v))
}

fn order_bits(order: Option<Ordering>) -> u8 {
    match order {
        Some(Ordering::Less) => LT,
        Some(Ordering::Greater) => GT,
        Some(Ordering::Equal) => EQ,
        None => 0,
    }
}

/// GNU coerce_marker's failure; data.c arithcompare meets it for either
/// operand before it type-checks the first.
fn unset_marker(cx: &Leaf<'_>, v: Value) -> std::result::Result<(), Fault> {
    match cx.marker_position(v) {
        Some(None) => Err(Fault::Error("Marker does not point anywhere".into())),
        _ => Ok(()),
    }
}

fn arithcompare(cx: &Leaf<'_>, a: Value, b: Value) -> std::result::Result<u8, Fault> {
    if let Some(order) = cx.quick_compare(a, b) {
        return Ok(order_bits(order));
    }
    unset_marker(cx, a)?;
    unset_marker(cx, b)?;
    let x = number(cx, a)?;
    let y = number(cx, b)?;
    let order = match (x, y) {
        (NumRef::Fix(x), NumRef::Fix(y)) => Some(x.cmp(&y)),
        (NumRef::Big(x), NumRef::Big(y)) => Some(x.cmp(y)),
        (NumRef::Big(x), NumRef::Fix(y)) => Some(x.cmp_i64(y)),
        (NumRef::Fix(x), NumRef::Big(y)) => Some(y.cmp_i64(x).reverse()),
        (NumRef::Float(x), NumRef::Float(y)) => x.partial_cmp(&y),
        (NumRef::Big(x), NumRef::Float(y)) => bignum_ops::int_float_cmp(x, y),
        (NumRef::Float(x), NumRef::Big(y)) => bignum_ops::int_float_cmp(y, x).map(Ordering::reverse),
        (NumRef::Fix(x), NumRef::Float(y)) => crate::numbers::fixnum_float_cmp(x, y),
        (NumRef::Float(x), NumRef::Fix(y)) => {
            crate::numbers::fixnum_float_cmp(y, x).map(Ordering::reverse)
        }
    };
    Ok(order_bits(order))
}

fn driver(cx: &Leaf<'_>, first: Value, rest: &[Value], mask: u8) -> Out {
    let mut previous = first;
    for &next in rest {
        if arithcompare(cx, previous, next)? & mask == 0 {
            return Ok(Value::NIL);
        }
        previous = next;
    }
    Ok(Value::TRUE)
}

defsubr! { name = "car-less-than-car", gnu = "fileio.c:5870", effect = Reads,
fn car_less_than_car(cx, a: Value, b: Value) {
    let car = |v| if v == Value::NIL { Ok(Value::NIL) }
        else { cx.pair(v).map(|p| p.0).ok_or_else(|| Fault::Wrong("listp", v)) };
    Ok(if arithcompare(cx, car(a)?, car(b)?)? & LT != 0 { Value::TRUE } else { Value::NIL })
}}

#[cfg(test)]
mod car_less_tests {
    #[test]
    fn compares_cars_numerically() {
        let mut vm = crate::Vm::new();
        let v = vm.eval_source_raw("(list (car-less-than-car '(1 x) '(2 y)) (car-less-than-car '(2) '(1)) (car-less-than-car '(1.5) '(2)) (condition-case e (car-less-than-car 3 '(4)) (error e)))").unwrap();
        assert_eq!(vm.display(v).unwrap(), "(t nil t (wrong-type-argument listp 3))");
    }
}

fn int_mod_big(a: IntRef<'_>, b: IntRef<'_>) -> Option<BigInt> {
    if b.is_zero() {
        return None;
    }
    let mut rem = match (a, b) {
        (IntRef::Big(a), IntRef::Big(b)) => a.to_bigint() % b.to_bigint(),
        (IntRef::Big(a), IntRef::Fix(b)) => a.to_bigint() % b,
        (IntRef::Fix(a), IntRef::Big(b)) => BigInt::from(a) % b.to_bigint(),
        (IntRef::Fix(a), IntRef::Fix(b)) => BigInt::from(i128::from(a) % i128::from(b)),
    };
    if rem.sign() != Sign::NoSign && rem.sign() != b.sign() {
        match b {
            IntRef::Fix(b) => rem += b,
            IntRef::Big(b) => rem += b.to_bigint(),
        }
    }
    Some(rem)
}

defsubr! { name = "mod", gnu = "data.c:3448", effect = Reads,
fn modulo(cx, x: Value, y: Value) {
    if let (Some(a), Some(b)) = (x.integer_value(), y.integer_value()) {
        if b == 0 {
            return Err(Fault::Signal(cx.intern("arith-error"), Value::NIL));
        }
        let (a, b) = (i128::from(a), i128::from(b));
        let mut r = a % b;
        if r != 0 && (r < 0) != (b < 0) {
            r += b;
        }
        if let Some(v) = i64::try_from(r).ok().and_then(Value::fixnum) {
            return Ok(v);
        }
        return Ok(cx.bigint(BigInt::from(r)));
    }
    let result = match (number(cx, x)?, number(cx, y)?) {
        (NumRef::Fix(a), NumRef::Fix(b)) => Ok(int_mod_big(IntRef::Fix(a), IntRef::Fix(b))),
        (NumRef::Big(a), NumRef::Big(b)) => Ok(int_mod_big(IntRef::Big(a), IntRef::Big(b))),
        (NumRef::Big(a), NumRef::Fix(b)) => Ok(int_mod_big(IntRef::Big(a), IntRef::Fix(b))),
        (NumRef::Fix(a), NumRef::Big(b)) => Ok(int_mod_big(IntRef::Fix(a), IntRef::Big(b))),
        (a, b) => {
            let (a, b) = (a.to_f64(), b.to_f64());
            let mut remainder = a % b;
            if if b < 0.0 { remainder > 0.0 } else { remainder < 0.0 } {
                remainder += b;
            }
            Err(remainder)
        }
    };
    match result {
        Ok(Some(rem)) => Ok(cx.bigint(rem)),
        Ok(None) => Err(Fault::Signal(cx.intern("arith-error"), Value::NIL)),
        Err(f) => Ok(cx.float(f)),
    }
}}

defsubr! { name = "<=", gnu = "data.c:2894", effect = Pure,
fn leq(cx, first: Value; rest rest) {
    driver(cx, first, rest, LT | EQ)
}}

defsubr! { name = ">", gnu = "data.c:2883", effect = Pure,
fn gtr(cx, first: Value; rest rest) {
    driver(cx, first, rest, GT)
}}

defsubr! { name = ">=", gnu = "data.c:2905", effect = Pure,
fn geq(cx, first: Value; rest rest) {
    driver(cx, first, rest, GT | EQ)
}}

defsubr! { name = "/=", gnu = "data.c:2916", effect = Pure,
fn neq(cx, num1: Value, num2: Value) {
    Ok(if arithcompare(cx, num1, num2)? & EQ != 0 { Value::NIL } else { Value::TRUE })
}}

/// CHECK_INTEGER_COERCE_MARKER.
fn integer_or_marker<'a>(cx: &'a Leaf<'_>, v: Value) -> std::result::Result<IntRef<'a>, Fault> {
    match number(cx, v) {
        Ok(NumRef::Fix(n)) => Ok(IntRef::Fix(n)),
        Ok(NumRef::Big(n)) => Ok(IntRef::Big(n)),
        Ok(NumRef::Float(_)) | Err(Fault::Wrong(..)) => Err(Fault::Wrong("integer-or-marker-p", v)),
        Err(fault) => Err(fault),
    }
}

// Frem: the remainder with X's sign, of integers of any size.
defsubr! { name = "%", gnu = "data.c:3438", effect = Reads,
fn rem(cx, x: Value, y: Value) {
    if let (Some(a), Some(b)) = (x.integer_value(), y.integer_value()) {
        if b == 0 {
            return Err(Fault::Signal(cx.intern("arith-error"), Value::NIL));
        }
        let r = i128::from(a) % i128::from(b);
        if let Some(v) = i64::try_from(r).ok().and_then(Value::fixnum) {
            return Ok(v);
        }
        return Ok(cx.bigint(BigInt::from(r)));
    }
    let remainder = match (integer_or_marker(cx, x)?, integer_or_marker(cx, y)?) {
        (_, b) if b.is_zero() => None,
        (IntRef::Fix(a), IntRef::Fix(b)) => Some(BigInt::from(i128::from(a) % i128::from(b))),
        (IntRef::Big(a), IntRef::Big(b)) => Some(a.to_bigint() % b.to_bigint()),
        (IntRef::Big(a), IntRef::Fix(b)) => Some(a.to_bigint() % b),
        (IntRef::Fix(a), IntRef::Big(b)) => Some(BigInt::from(a) % b.to_bigint()),
    };
    match remainder {
        Some(r) => Ok(cx.bigint(r)),
        None => Err(Fault::Signal(cx.intern("arith-error"), Value::NIL)),
    }
}}
