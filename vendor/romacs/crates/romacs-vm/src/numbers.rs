//! Numeric slow path for promoted integers and mixed floating arithmetic;
//! leaf allocation does not introduce a GC safepoint.
use super::*;
use num_bigint::{BigInt, Sign};
use std::cmp::Ordering;

#[path = "bignum_ops.rs"]
pub(crate) mod bignum_ops;
use bignum_ops::{Bignum, IntRef, IntResult, NumRef};

pub(super) fn print_float(n: f64) -> String {
    if n.is_nan() {
        return format!("{}0.0e+NaN", if n.is_sign_negative() { "-" } else { "" });
    }
    if n.is_infinite() {
        return format!("{}1.0e+INF", if n.is_sign_negative() { "-" } else { "" });
    }
    // gnulib dtoastr starts at DBL_DIG significant digits (1 below DBL_MIN,
    // where subnormals have fewer), increasing until the decimal
    // round-trips. %g's fixed/scientific threshold follows that precision.
    let first = if n.abs() < f64::MIN_POSITIVE { 1 } else { 15 };
    for precision in first..=17 {
        let scientific = format!("{:.*e}", precision - 1, n);
        if scientific
            .parse::<f64>()
            .is_ok_and(|v| v.to_bits() == n.to_bits())
        {
            let (mantissa, exponent) = scientific.split_once('e').unwrap();
            let exponent: i32 = exponent.parse().unwrap();
            if exponent >= -4 && exponent < precision as i32 {
                let digits = (precision as i32 - 1 - exponent).max(0) as usize;
                let mut out = format!("{n:.digits$}");
                if out.contains('.') {
                    while out.ends_with('0') {
                        out.pop();
                    }
                    if out.ends_with('.') {
                        out.push('0');
                    }
                } else {
                    out.push_str(".0");
                }
                return out;
            }
            let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
            return format!("{mantissa}e{exponent:+03}");
        }
    }
    unreachable!("17 significant digits round-trip binary64")
}

/// I against F, exactly (data.c arithcompare): F meets the double nearest I,
/// and a tie is settled between the integers, as that double may not be I.
/// None for a NaN.
pub(crate) fn fixnum_float_cmp(i: i64, f: f64) -> Option<Ordering> {
    match (i as f64).partial_cmp(&f)? {
        Ordering::Equal => Some(i.cmp(&(f as i64))),
        order => Some(order),
    }
}

pub(super) fn integer_float(n: &Bignum) -> f64 {
    bignum_ops::bignum_to_f64(n)
}

enum Number {
    Integer(BigInt),
    Float(f64),
}

/// A number the byte-op kernels compute on in place. A bignum or a marker
/// is neither, and keeps its primitive.
#[derive(Clone, Copy)]
enum Quick {
    Fixnum(i64),
    Float(f64),
}

/// The operations of `Vm::float_kernel', which is how a kernel names itself.
pub(super) mod op {
    pub const ADD: u8 = 0;
    pub const SUB: u8 = 1;
    pub const MUL: u8 = 2;
    pub const DIV: u8 = 3;
    pub const LESS: u8 = 4;
    pub const GREATER: u8 = 5;
    pub const LESS_EQUAL: u8 = 6;
    pub const GREATER_EQUAL: u8 = 7;
    pub const EQUAL: u8 = 8;
}

impl Number {
    fn float(&self) -> f64 {
        match self {
            Self::Integer(n) => integer_float(&Bignum::from_bigint(n.clone())),
            Self::Float(n) => *n,
        }
    }
}

/// A float byte op. GNU's C compiler puts the later operand first in a sum
/// and a product, so of two NaNs it answers with that one, sign included.
/// Writing `b + a' does not reach the machine: LLVM may commute it.
#[expect(
    clippy::inline_always,
    reason = "inlined directly into float_kernel's hot private-float path"
)]
#[inline(always)]
fn float_arithmetic(kernel: u8, a: f64, b: f64) -> f64 {
    let result = match kernel {
        op::ADD => a + b,
        op::SUB => a - b,
        op::MUL => a * b,
        _ => a / b,
    };
    if result.is_nan() && matches!(kernel, op::ADD | op::MUL) && a.is_nan() && b.is_nan() {
        return b;
    }
    result
}

fn kernel_of(p: Primitive) -> u8 {
    match p {
        Primitive::Add => op::ADD,
        Primitive::Sub => op::SUB,
        Primitive::Mul => op::MUL,
        Primitive::Div => op::DIV,
        _ => unreachable!(),
    }
}

impl Vm {
    /// Dedicated float allocation: skips generic `payload_bytes`,
    /// `profiled_bytes`, `consed.count` dispatches, and `referrers.list`.
    #[expect(
        clippy::inline_always,
        reason = "inlines into float_kernel so the private-float fast path stays a call-free leaf"
    )]
    #[inline(always)]
    pub(super) fn allocate_float(&mut self, value: f64) -> Value {
        self.allocation.allocated += size_of::<data::Object>() as u64;
        self.allocation.consed.floats += 1;
        Value::reference(self.objects.alloc_float(value) + 1, 0)
    }

    /// Dedicated bignum allocation: skips generic enum dispatches and
    /// `referrers.list` (a bignum holds no buffer reference).
    #[inline]
    pub(super) fn allocate_bignum(&mut self, n: Bignum) -> Value {
        let payload = usize::try_from(n.bits().div_ceil(8)).unwrap_or(usize::MAX);
        self.charge_payload(payload);
        self.allocation.allocated += size_of::<data::Object>() as u64;
        self.allocation.consed.vector_cells += (size_of::<data::Object>() / size_of::<Value>()) as u64;
        Value::reference(self.objects.alloc_object(data::Object::Bignum(n)) + 1, 0)
    }

    #[inline]
    pub(super) fn int_result(&mut self, result: IntResult) -> Value {
        match result {
            IntResult::Fix(v) => v,
            IntResult::Big(n) => self.allocate_bignum(n),
        }
    }

    #[inline]
    pub(super) fn bignum_ref(&self, v: Value) -> Option<&Bignum> {
        match self.object_if(v) {
            Some(data::Object::Bignum(n)) => Some(n),
            _ => None,
        }
    }

    #[inline]
    pub(super) fn int_ref(&self, v: Value) -> Option<IntRef<'_>> {
        if let Some(n) = v.integer_value() {
            return Some(IntRef::Fix(n));
        }
        self.bignum_ref(v).map(IntRef::Big)
    }

    pub(super) fn bigint_value(&self, v: Value) -> Option<BigInt> {
        if let Some(n) = v.integer_value() {
            return Some(n.into());
        }
        self.bignum_ref(v).map(Bignum::to_bigint)
    }

    pub(super) fn bigint(&mut self, n: BigInt) -> Value {
        self.int_result(IntResult::from_bigint(n))
    }

    pub(super) fn coerce_number(&self, v: Value, markers: bool) -> Result<Value> {
        if v.integer_value().is_some()
            || matches!(
                self.object_if(v),
                Some(data::Object::Bignum(_) | data::Object::Float(_))
            )
        {
            return Ok(v);
        }
        if markers && matches!(self.object_if(v), Some(data::Object::Marker(_))) {
            return self.marker_position_value(v).and_then(|position| {
                if position == Value::NIL {
                    Err("Marker does not point anywhere".into())
                } else {
                    Ok(position)
                }
            });
        }
        Err("number required".into())
    }

    #[inline]
    fn num_ref(&self, v: Value, markers: bool) -> Result<NumRef<'_>> {
        if let Some(n) = v.integer_value() {
            return Ok(NumRef::Fix(n));
        }
        match self.object_if(v) {
            Some(data::Object::Bignum(n)) => Ok(NumRef::Big(n)),
            Some(data::Object::Float(n)) => Ok(NumRef::Float(*n)),
            Some(data::Object::Marker(_)) if markers => {
                let pos = self.marker_position_value(v)?;
                if pos == Value::NIL {
                    Err("Marker does not point anywhere".into())
                } else {
                    Ok(NumRef::Fix(pos.as_integer()?))
                }
            }
            _ => Err("number required".into()),
        }
    }

    pub(super) fn number(&self, v: Value) -> Result<f64> {
        Ok(self.num_ref(v, false)?.to_f64())
    }

    #[expect(
        clippy::inline_always,
        reason = "inlined directly into float_kernel's hot private-float fast path"
    )]
    #[inline(always)]
    fn private_float(&self, v: Value) -> Option<f64> {
        let index = v.index_if(0)?;
        match self.objects.inline_get(index.wrapping_sub(1)) {
            Some(data::Object::Float(f)) => Some(*f),
            _ => None,
        }
    }

    #[inline]
    fn quick_number(&self, v: Value) -> Option<Quick> {
        match v.integer_value() {
            Some(n) => Some(Quick::Fixnum(n)),
            None => match self.object_if(v) {
                Some(data::Object::Float(f)) => Some(Quick::Float(*f)),
                _ => None,
            },
        }
    }

    /// X against Y when both are `Quick': data.c arithcompare with no bignum
    /// built. The inner None is a NaN.
    pub(super) fn quick_cmp(&self, x: Value, y: Value) -> Option<Option<Ordering>> {
        Some(match (self.quick_number(x)?, self.quick_number(y)?) {
            (Quick::Fixnum(a), Quick::Fixnum(b)) => Some(a.cmp(&b)),
            (Quick::Float(a), Quick::Float(b)) => a.partial_cmp(&b),
            (Quick::Fixnum(a), Quick::Float(b)) => fixnum_float_cmp(a, b),
            (Quick::Float(a), Quick::Fixnum(b)) => fixnum_float_cmp(b, a).map(Ordering::reverse),
        })
    }

    /// The byte op OP on X and Y, one of them not a fixnum. UNBOUND when
    /// either is not `Quick', or for two fixnums (an overflow or a zero
    /// divisor), which the primitive answers.
    #[inline(never)]
    pub(super) fn float_kernel(&mut self, kernel: u8, x: Value, y: Value) -> Value {
        if kernel < op::LESS
            && let Some(a) = self.private_float(x)
            && let Some(b) = self.private_float(y)
        {
            return self.allocate_float(float_arithmetic(kernel, a, b));
        }
        self.float_kernel_slow(kernel, x, y)
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Emacs Lisp mixed float/fixnum ops convert 61-bit fixnums to nearest f64"
    )]
    #[cold]
    #[inline(never)]
    fn float_kernel_slow(&mut self, kernel: u8, x: Value, y: Value) -> Value {
        if kernel < op::LESS {
            let (a, b) = match (self.quick_number(x), self.quick_number(y)) {
                (Some(Quick::Float(a)), Some(Quick::Float(b))) => (a, b),
                (Some(Quick::Float(a)), Some(Quick::Fixnum(b))) => (a, b as f64),
                (Some(Quick::Fixnum(a)), Some(Quick::Float(b))) => (a as f64, b),
                _ => return Value::UNBOUND,
            };
            return self.allocate_float(float_arithmetic(kernel, a, b));
        }
        let Some(order) = self.quick_cmp(x, y) else { return Value::UNBOUND };
        let holds = match kernel {
            op::LESS => order == Some(Ordering::Less),
            op::GREATER => order == Some(Ordering::Greater),
            op::LESS_EQUAL => matches!(order, Some(Ordering::Less | Ordering::Equal)),
            op::GREATER_EQUAL => matches!(order, Some(Ordering::Greater | Ordering::Equal)),
            _ => order == Some(Ordering::Equal),
        };
        if holds { Value::TRUE } else { Value::NIL }
    }

    /// V, a marker read as its position (GNU coerce_marker).
    fn coerce_marker(&self, v: Value) -> Result<Value> {
        if matches!(self.object_if(v), Some(data::Object::Marker(_))) {
            self.coerce_number(v, true)
        } else {
            Ok(v)
        }
    }

    pub(super) fn numeric_cmp(&self, x: Value, y: Value) -> Result<Option<Ordering>> {
        if let Some(order) = self.quick_cmp(x, y) {
            return Ok(order);
        }
        // data.c arithcompare coerces both before it type-checks either.
        let (x, y) = (self.coerce_marker(x)?, self.coerce_marker(y)?);
        let (nx, ny) = (self.num_ref(x, false)?, self.num_ref(y, false)?);
        Ok(match (nx, ny) {
            (NumRef::Fix(a), NumRef::Fix(b)) => Some(a.cmp(&b)),
            (NumRef::Big(a), NumRef::Big(b)) => Some(a.cmp(b)),
            (NumRef::Big(a), NumRef::Fix(b)) => Some(a.cmp_i64(b)),
            (NumRef::Fix(a), NumRef::Big(b)) => Some(b.cmp_i64(a).reverse()),
            (NumRef::Big(a), NumRef::Float(b)) => bignum_ops::int_float_cmp(a, b),
            (NumRef::Float(a), NumRef::Big(b)) => bignum_ops::int_float_cmp(b, a).map(Ordering::reverse),
            (NumRef::Fix(a), NumRef::Float(b)) => fixnum_float_cmp(a, b),
            (NumRef::Float(a), NumRef::Fix(b)) => fixnum_float_cmp(b, a).map(Ordering::reverse),
            (NumRef::Float(a), NumRef::Float(b)) => a.partial_cmp(&b),
        })
    }

    pub(super) fn add_primitive(&mut self, p: Primitive, start: usize, n: usize) -> Result<Value> {
        let mut sum = 0i64;
        for value in &self.mutator.stack[start..start + n] {
            let Some(next) = value.integer_value().and_then(|v| sum.checked_add(v)) else {
                return self.numeric_primitive(p, start, n);
            };
            sum = next;
        }
        match Value::fixnum(sum) {
            Some(value) => Ok(value),
            None => self.numeric_primitive(p, start, n),
        }
    }

    fn numeric_unary(&mut self, p: Primitive, first: Value) -> Result<Value> {
        use Primitive::{Abs, Dec, Div, Inc, Sub};
        let n = self.num_ref(first, false)?;
        let res = match n {
            NumRef::Fix(x) => {
                let x = i128::from(x);
                let out = match p {
                    Abs => x.abs(),
                    Inc => x + 1,
                    Dec => x - 1,
                    Sub => -x,
                    Div if x == 0 => return Err("arithmetic error".into()),
                    Div => 1 / x,
                    _ => unreachable!(),
                };
                IntResult::from_i128(out)
            }
            NumRef::Big(x) => match p {
                Abs => if x.is_negative() { IntResult::from_bignum(x.negated()) } else { return Ok(first) },
                Inc => bignum_ops::bignum_add_i64(x, 1),
                Dec => bignum_ops::bignum_add_i64(x, -1),
                Sub => IntResult::from_bignum(x.negated()),
                Div if x.sign() == Sign::NoSign => return Err("arithmetic error".into()),
                Div => IntResult::from_i128(0),
                _ => unreachable!(),
            },
            NumRef::Float(x) => {
                let f = match p {
                    Abs => x.abs(),
                    Inc => x + 1.0,
                    Dec => x - 1.0,
                    Sub => -x,
                    Div => 1.0 / x,
                    _ => unreachable!(),
                };
                return Ok(self.allocate_float(f));
            }
        };
        Ok(self.int_result(res))
    }

    fn numeric_binary(&mut self, prim: Primitive, lhs: Value, rhs: Value) -> Result<Value> {
        let kernel = kernel_of(prim);
        let nx = self.num_ref(lhs, true)?;
        let ny = self.num_ref(rhs, true)?;
        let pair = match (nx, ny) {
            (NumRef::Fix(a), NumRef::Fix(b)) => Some((IntRef::Fix(a), IntRef::Fix(b))),
            (NumRef::Big(a), NumRef::Big(b)) => Some((IntRef::Big(a), IntRef::Big(b))),
            (NumRef::Big(a), NumRef::Fix(b)) => Some((IntRef::Big(a), IntRef::Fix(b))),
            (NumRef::Fix(a), NumRef::Big(b)) => Some((IntRef::Fix(a), IntRef::Big(b))),
            _ => None,
        };
        if let Some((a, b)) = pair {
            let res = bignum_ops::int_binary(kernel, a, b)
                .map_err(|()| "arithmetic error".to_owned())?;
            return Ok(self.int_result(res));
        }
        Ok(self.allocate_float(float_arithmetic(kernel, nx.to_f64(), ny.to_f64())))
    }

    fn numeric_many(&mut self, p: Primitive, start: usize, n: usize, first: Value) -> Result<Value> {
        let kernel = kernel_of(p);
        let mut acc = match self.num_ref(first, false)? {
            NumRef::Fix(x) => Number::Integer(BigInt::from(x)),
            NumRef::Big(x) => Number::Integer(x.to_bigint()),
            NumRef::Float(x) => Number::Float(x),
        };
        if p == Primitive::Div
            && self.mutator.stack[start + 2.min(n)..start + n]
                .iter()
                .any(|v| matches!(self.object_if(*v), Some(data::Object::Float(_))))
        {
            acc = Number::Float(acc.float());
        }
        for index in start + 1..start + n {
            let next = self.num_ref(self.mutator.stack[index], true)?;
            acc = match (acc, next) {
                (Number::Integer(x), NumRef::Fix(y)) => Number::Integer(match p {
                    Primitive::Add => x + y,
                    Primitive::Sub => x - y,
                    Primitive::Mul => x * y,
                    Primitive::Div if y == 0 => return Err("arithmetic error".into()),
                    Primitive::Div => x / y,
                    _ => unreachable!(),
                }),
                (Number::Integer(x), NumRef::Big(y)) => {
                    let y = y.to_bigint();
                    Number::Integer(match p {
                        Primitive::Add => x + y,
                        Primitive::Sub => x - y,
                        Primitive::Mul => x * y,
                        Primitive::Div if y.sign() == Sign::NoSign => return Err("arithmetic error".into()),
                        Primitive::Div => x / y,
                        _ => unreachable!(),
                    })
                }
                (x, y) => Number::Float(float_arithmetic(kernel, x.float(), y.to_f64())),
            };
        }
        Ok(match acc {
            Number::Integer(n) => self.bigint(n),
            Number::Float(n) => self.allocate_float(n),
        })
    }

    pub(super) fn numeric_primitive(
        &mut self,
        p: Primitive,
        start: usize,
        n: usize,
    ) -> Result<Value> {
        use Primitive::*;
        if matches!(p, Abs | Inc | Dec) && n != 1 || matches!(p, Div | Less | Equal) && n == 0 {
            return Err("wrong primitive arity".into());
        }
        if matches!(p, Less | Equal) {
            let target = if p == Less { Ordering::Less } else { Ordering::Equal };
            for pair in self.mutator.stack[start..start + n].windows(2) {
                if self.numeric_cmp(pair[0], pair[1])? != Some(target) {
                    return Ok(Value::NIL);
                }
            }
            return Ok(Value::TRUE);
        }
        if n == 0 {
            return Value::integer(if p == Mul { 1 } else { 0 });
        }
        if n == 2 && matches!(p, Add | Sub | Mul | Div) {
            return self.numeric_binary(p, self.mutator.stack[start], self.mutator.stack[start + 1]);
        }
        let first = self.coerce_number(self.mutator.stack[start], p != Abs)?;
        if n == 1 && matches!(p, Add | Mul) {
            return Ok(first);
        }
        if p == Abs
            && match self.object_if(first) {
                Some(data::Object::Bignum(n)) => !n.is_negative(),
                Some(data::Object::Float(n)) => !n.is_sign_negative(),
                _ => first.integer_value().is_some_and(|n| n >= 0),
            }
        {
            return Ok(first);
        }
        if matches!(p, Abs | Inc | Dec) || n == 1 {
            return self.numeric_unary(p, first);
        }
        self.numeric_many(p, start, n, first)
    }
}
