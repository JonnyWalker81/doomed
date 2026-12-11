//! Pure arbitrary-precision and mixed-numeric kernels, free of `Vm` state.
//!
//! `Bignum` stores an immutable arbitrary-precision integer in 24 bytes
//! (`Box<[u64]>` + `bool`), fitting directly inside the 32-byte `Object` enum
//! without a second `Box<BigInt>` heap allocation. Hot arithmetic, comparison,
//! top-limb quotient estimation, `f64` rounding, and `f64` comparison operate
//! directly on `&[u64]` limbs with zero cloning and single-pass allocation.
use crate::Value;
use num_bigint::{BigInt, Sign};
use std::cmp::Ordering;
use std::fmt;

/// Immutable heap integer stored inline in `Object::Bignum` (24 bytes).
///
/// Invariants:
/// - `limbs` is little-endian `u64` words with no trailing zero words.
/// - Zero is represented as `limbs: []`, `negative: false`.
#[derive(Clone, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) struct Bignum {
    limbs: Box<[u64]>,
    negative: bool,
}

const _: [(); 24] = [(); size_of::<Bignum>()];

impl Bignum {
    #[inline]
    pub(crate) fn from_limbs(negative: bool, limbs: Box<[u64]>) -> Self {
        debug_assert!(limbs.last() != Some(&0));
        Self {
            negative: negative && !limbs.is_empty(),
            limbs,
        }
    }

    pub(crate) fn from_bigint(n: BigInt) -> Self {
        let negative = n.sign() == Sign::Minus;
        let limbs: Box<[u64]> = n.magnitude().iter_u64_digits().collect();
        Self::from_limbs(negative, limbs)
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "splitting u128 magnitude into its low and high 64-bit limbs"
    )]
    pub(crate) fn from_i128(n: i128) -> Self {
        let negative = n < 0;
        let mag = n.unsigned_abs();
        let lo = mag as u64;
        let hi = (mag >> 64) as u64;
        let limbs: Box<[u64]> = if hi != 0 {
            Box::from([lo, hi])
        } else if lo != 0 {
            Box::from([lo])
        } else {
            Box::from([])
        };
        Self::from_limbs(negative, limbs)
    }

    pub(crate) fn from_signed_bytes_le(bytes: &[u8]) -> Self {
        Self::from_bigint(BigInt::from_signed_bytes_le(bytes))
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "splitting each 64-bit limb into two little-endian 32-bit digits"
    )]
    pub(crate) fn to_bigint(&self) -> BigInt {
        if self.limbs.is_empty() {
            return BigInt::from(0);
        }
        let mut digits = Vec::with_capacity(self.limbs.len() * 2);
        for &w in &self.limbs {
            digits.push(w as u32);
            digits.push((w >> 32) as u32);
        }
        BigInt::new(self.sign(), digits)
    }

    pub(crate) fn to_signed_bytes_le(&self) -> Vec<u8> {
        self.to_bigint().to_signed_bytes_le()
    }

    #[inline]
    pub(crate) fn sign(&self) -> Sign {
        if self.limbs.is_empty() {
            Sign::NoSign
        } else if self.negative {
            Sign::Minus
        } else {
            Sign::Plus
        }
    }

    #[inline]
    pub(crate) fn is_negative(&self) -> bool {
        self.negative
    }

    #[inline]
    pub(crate) fn limbs(&self) -> &[u64] {
        &self.limbs
    }

    #[inline]
    pub(crate) fn bits(&self) -> u64 {
        let Some(&top) = self.limbs.last() else {
            return 0;
        };
        ((self.limbs.len() as u64 - 1) << 6) + u64::from(64 - top.leading_zeros())
    }

    #[inline]
    pub(crate) fn negated(&self) -> Self {
        Self::from_limbs(!self.negative, self.limbs.clone())
    }

    #[inline]
    pub(crate) fn try_to_i64(&self) -> Option<i64> {
        match *self.limbs {
            [] => Some(0),
            [lo] if !self.negative => i64::try_from(lo).ok(),
            [lo] if lo <= i64::MIN.cast_unsigned() => Some(0i64.wrapping_sub(lo.cast_signed())),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn try_to_i128(&self) -> Option<i128> {
        let mag = match *self.limbs {
            [] => return Some(0),
            [lo] => u128::from(lo),
            [lo, hi] => u128::from(lo) | (u128::from(hi) << 64),
            _ => return None,
        };
        if !self.negative {
            i128::try_from(mag).ok()
        } else if mag <= i128::MIN.cast_unsigned() {
            Some(0i128.wrapping_sub(mag.cast_signed()))
        } else {
            None
        }
    }

    #[inline]
    pub(crate) fn cmp_i64(&self, b: i64) -> Ordering {
        let b_sign = match b.cmp(&0) {
            Ordering::Less => Sign::Minus,
            Ordering::Equal => Sign::NoSign,
            Ordering::Greater => Sign::Plus,
        };
        match self.sign().cmp(&b_sign) {
            Ordering::Equal => {}
            ord => return ord,
        }
        if b_sign == Sign::NoSign {
            return Ordering::Equal;
        }
        let mag_ord = match *self.limbs {
            [] => Ordering::Less,
            [lo] => lo.cmp(&b.unsigned_abs()),
            _ => Ordering::Greater,
        };
        if self.negative { mag_ord.reverse() } else { mag_ord }
    }
}

impl Ord for Bignum {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        match self.sign().cmp(&other.sign()) {
            Ordering::Equal => {}
            ord => return ord,
        }
        let mag = cmp_mag(&self.limbs, &other.limbs);
        if self.negative { mag.reverse() } else { mag }
    }
}

impl PartialOrd for Bignum {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Bignum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.to_bigint(), f)
    }
}

/// A borrowed integer operand: either an immediate fixnum or an unboxed bignum.
#[derive(Clone, Copy)]
pub(crate) enum IntRef<'a> {
    Fix(i64),
    Big(&'a Bignum),
}

/// A borrowed numeric operand after marker coercion.
#[derive(Clone, Copy)]
pub(crate) enum NumRef<'a> {
    Fix(i64),
    Big(&'a Bignum),
    Float(f64),
}

/// Result of an exact integer calculation before VM allocation.
pub(crate) enum IntResult {
    Fix(Value),
    Big(Bignum),
}

impl IntResult {
    #[inline]
    pub(crate) fn from_i128(n: i128) -> Self {
        if let Ok(small) = i64::try_from(n)
            && let Some(v) = Value::fixnum(small)
        {
            return Self::Fix(v);
        }
        Self::Big(Bignum::from_i128(n))
    }

    #[inline]
    pub(crate) fn from_bignum(n: Bignum) -> Self {
        if let Some(small) = n.try_to_i64()
            && let Some(v) = Value::fixnum(small)
        {
            return Self::Fix(v);
        }
        Self::Big(n)
    }

    #[inline]
    pub(crate) fn from_bigint(n: BigInt) -> Self {
        if let Ok(small) = i64::try_from(&n)
            && let Some(v) = Value::fixnum(small)
        {
            return Self::Fix(v);
        }
        Self::Big(Bignum::from_bigint(n))
    }
}

impl IntRef<'_> {
    #[inline]
    pub(crate) fn is_zero(self) -> bool {
        match self {
            Self::Fix(n) => n == 0,
            Self::Big(n) => n.limbs.is_empty(),
        }
    }

    #[inline]
    pub(crate) fn sign(self) -> Sign {
        match self {
            Self::Fix(n) if n < 0 => Sign::Minus,
            Self::Fix(0) => Sign::NoSign,
            Self::Fix(_) => Sign::Plus,
            Self::Big(n) => n.sign(),
        }
    }
}

impl NumRef<'_> {
    #[expect(
        clippy::cast_precision_loss,
        reason = "Emacs Lisp float conversion rounds 61-bit fixnums to nearest f64"
    )]
    #[inline]
    pub(crate) fn to_f64(self) -> f64 {
        match self {
            Self::Fix(n) => n as f64,
            Self::Big(n) => bignum_to_f64(n),
            Self::Float(f) => f,
        }
    }
}

#[inline]
fn cmp_mag(a: &[u64], b: &[u64]) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| {
        for (&x, &y) in a.iter().rev().zip(b.iter().rev()) {
            if x != y {
                return x.cmp(&y);
            }
        }
        Ordering::Equal
    })
}

/// Single-pass `a * k` for `k >= 2`, `!a.is_empty()` with exact-size allocation.
#[expect(
    clippy::cast_possible_truncation,
    reason = "low 64-bit limb and carry (< k <= u64::MAX) both fit in u64"
)]
fn mul_mag_u64(a: &[u64], k: u64) -> Box<[u64]> {
    let n = a.len();
    if k.is_power_of_two() {
        return shl_mag_small(a, k.trailing_zeros());
    }
    let top = u128::from(a[n - 1]) * u128::from(k);
    let hi_min = top >> 64;
    let hi_max = (top + u128::from(k - 1)) >> 64;
    if hi_min == hi_max {
        let mut out = vec![0u64; n + usize::from(hi_min != 0)].into_boxed_slice();
        let mut carry = 0u128;
        let dst = &mut out[..n];
        for i in 0..n {
            let prod = u128::from(a[i]) * u128::from(k) + carry;
            dst[i] = prod as u64;
            carry = prod >> 64;
        }
        if hi_min != 0 {
            out[n] = carry as u64;
        }
        return out;
    }
    let mut out = Vec::with_capacity(n + 1);
    let mut carry = 0u128;
    for &src in a {
        let prod = u128::from(src) * u128::from(k) + carry;
        out.push(prod as u64);
        carry = prod >> 64;
    }
    if carry != 0 {
        out.push(carry as u64);
    }
    out.into_boxed_slice()
}

/// Single-pass `a << shift` for `1 <= shift < 64`, `!a.is_empty()`.
fn shl_mag_small(a: &[u64], shift: u32) -> Box<[u64]> {
    let n = a.len();
    let rshift = 64 - shift;
    let hi = a[n - 1] >> rshift;
    let mut out = vec![0u64; n + usize::from(hi != 0)].into_boxed_slice();
    let mut carry = 0u64;
    let dst = &mut out[..n];
    for i in 0..n {
        let src = a[i];
        dst[i] = (src << shift) | carry;
        carry = src >> rshift;
    }
    if hi != 0 {
        out[n] = carry;
    }
    out
}

/// Single-pass `a + b` for non-empty magnitudes (`a.len() >= b.len()`).
fn add_mag_ordered(a: &[u64], b: &[u64]) -> Box<[u64]> {
    let (na, nb) = (a.len(), b.len());
    let known = if na > nb {
        (a[na - 1] != u64::MAX).then_some(na)
    } else {
        let sum = u128::from(a[na - 1]) + u128::from(b[na - 1]);
        if sum < u128::from(u64::MAX) {
            Some(na)
        } else if sum >= (1u128 << 64) {
            Some(na + 1)
        } else {
            None
        }
    };
    if let Some(out_len) = known {
        let mut out = vec![0u64; out_len].into_boxed_slice();
        let carry = add_mag_into(&mut out[..na], a, b);
        if out_len > na {
            out[na] = u64::from(carry);
        }
        return out;
    }
    let mut out = vec![0u64; na];
    if add_mag_into(&mut out, a, b) {
        out.push(1);
    }
    out.into_boxed_slice()
}

#[inline]
fn add_mag_into(dst: &mut [u64], a: &[u64], b: &[u64]) -> bool {
    let nb = b.len();
    let mut carry = false;
    for i in 0..nb {
        let (s1, c1) = a[i].overflowing_add(b[i]);
        let (s2, c2) = s1.overflowing_add(u64::from(carry));
        dst[i] = s2;
        carry = c1 | c2;
    }
    for i in nb..a.len() {
        let (sum, c_out) = a[i].overflowing_add(u64::from(carry));
        dst[i] = sum;
        carry = c_out;
    }
    carry
}

fn add_mag(a: &[u64], b: &[u64]) -> Box<[u64]> {
    if a.len() >= b.len() {
        add_mag_ordered(a, b)
    } else {
        add_mag_ordered(b, a)
    }
}

/// Single-pass `a - b` where `cmp_mag(a, b) == Ordering::Greater`.
fn sub_mag(a: &[u64], b: &[u64]) -> Box<[u64]> {
    let (na, nb) = (a.len(), b.len());
    let no_shrink = if na > nb {
        a[na - 1] > 1
    } else {
        a[na - 1] > b[na - 1].saturating_add(1)
    };
    if no_shrink {
        let mut out = vec![0u64; na].into_boxed_slice();
        sub_mag_into(&mut out, a, b);
        return out;
    }
    let mut out = vec![0u64; na];
    sub_mag_into(&mut out, a, b);
    while out.last() == Some(&0) {
        out.pop();
    }
    out.into_boxed_slice()
}

#[inline]
fn sub_mag_into(dst: &mut [u64], a: &[u64], b: &[u64]) {
    let nb = b.len();
    let mut borrow = false;
    for i in 0..nb {
        let (d1, b1) = a[i].overflowing_sub(b[i]);
        let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
        dst[i] = d2;
        borrow = b1 | b2;
    }
    for i in nb..a.len() {
        let (d, b1) = a[i].overflowing_sub(u64::from(borrow));
        dst[i] = d;
        borrow = b1;
    }
}

fn add_signed_mags(a_neg: bool, a: &[u64], b_neg: bool, b: &[u64]) -> IntResult {
    if a_neg == b_neg {
        return IntResult::from_bignum(Bignum::from_limbs(a_neg, add_mag(a, b)));
    }
    match cmp_mag(a, b) {
        Ordering::Equal => IntResult::from_i128(0),
        Ordering::Greater => IntResult::from_bignum(Bignum::from_limbs(a_neg, sub_mag(a, b))),
        Ordering::Less => IntResult::from_bignum(Bignum::from_limbs(b_neg, sub_mag(b, a))),
    }
}

/// Extract `floor(limbs / 2^shift)` as a `u128` in O(1) via direct slice indexing.
#[inline]
pub(crate) fn shift_right_to_u128(limbs: &[u64], shift: u64) -> u128 {
    let word_shift = (shift / 64) as usize;
    let bit_shift = (shift % 64) as u32;
    let len = limbs.len();
    let count = len.saturating_sub(word_shift);
    match count {
        0 => 0,
        1 => u128::from(limbs[len - 1] >> bit_shift),
        2 => ((u128::from(limbs[len - 1]) << 64) | u128::from(limbs[len - 2])) >> bit_shift,
        _ => {
            debug_assert!(bit_shift > 0 && count == 3);
            (u128::from(limbs[len - 1]) << (128 - bit_shift))
                | (u128::from(limbs[len - 2]) << (64 - bit_shift))
                | u128::from(limbs[len - 3] >> bit_shift)
        }
    }
}

/// Whether any bit strictly below position `low_bits` is set in `limbs`.
#[inline]
pub(crate) fn has_lower_bits(limbs: &[u64], low_bits: u64) -> bool {
    if low_bits == 0 {
        return false;
    }
    let full_words = ((low_bits / 64) as usize).min(limbs.len());
    if limbs[..full_words].iter().any(|&w| w != 0) {
        return true;
    }
    let rem_bits = (low_bits % 64) as u32;
    if rem_bits > 0 && full_words < limbs.len() {
        return (limbs[full_words] & ((1u64 << rem_bits) - 1)) != 0;
    }
    false
}

/// Exact O(1) quotient `(q, remainder_known_nonzero)` for `|n| / |d|` when
/// `floor(|n| / |d|)` is uniquely pinned by the top 63 bits of `|d|` and the
/// aligned top bits of `|n|`. Returns `None` when full division is needed.
#[expect(
    clippy::cast_possible_truncation,
    reason = "shift = d_bits - 63 leaves 63 bits in d_hi, which always fits in u64"
)]
#[inline]
pub(crate) fn try_exact_small_quotient(u: &Bignum, d: &Bignum) -> Option<(u64, bool)> {
    let u_bits = u.bits();
    let d_bits = d.bits();
    if d_bits == 0 {
        return None;
    }
    if u_bits < d_bits {
        return Some((0, u_bits != 0));
    }
    if u_bits - d_bits >= 60 {
        return None;
    }
    if d_bits < 64 {
        let u_val = shift_right_to_u128(&u.limbs, 0);
        let d_val = u128::from(d.limbs[0]);
        let (q, r) = (u_val / d_val, u_val % d_val);
        return u64::try_from(q).ok().map(|q| (q, r != 0));
    }
    let shift = d_bits - 63;
    let d_hi = shift_right_to_u128(&d.limbs, shift) as u64;
    let u_hi = shift_right_to_u128(&u.limbs, shift);
    let q_hi = u_hi / u128::from(d_hi);
    let q_lo = u_hi / u128::from(d_hi + 1);
    if q_lo == q_hi
        && let Ok(q) = u64::try_from(q_hi)
    {
        return Some((q, if q == 0 { u_bits != 0 } else { true }));
    }
    None
}

/// Convert `n` to IEEE-754 `f64` with exact round-to-nearest-even (GNU
/// `mpz_get_d_rounded`), without decimal formatting or heap allocation.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "bits <= 53 is exact in f64 and shift = bits - 53 leaves 54 bits in top54"
)]
pub(crate) fn bignum_to_f64(n: &Bignum) -> f64 {
    let bits = n.bits();
    if bits == 0 {
        return 0.0;
    }
    let neg = n.negative;
    if bits <= 53 {
        let v = n.limbs[0] as f64;
        return if neg { -v } else { v };
    }
    if bits > 1024 {
        return if neg { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    let shift = bits - 53;
    let top54 = shift_right_to_u128(&n.limbs, shift - 1) as u64;
    let mut mantissa = top54 >> 1;
    let round_bit = (top54 & 1) != 0;
    if round_bit && ((mantissa & 1) != 0 || has_lower_bits(&n.limbs, shift - 1)) {
        mantissa += 1;
    }
    let mut exp = bits - 1;
    if mantissa == (1u64 << 53) {
        mantissa >>= 1;
        exp += 1;
    }
    if exp > 1023 {
        return if neg { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    let sign_bit = if neg { 1u64 << 63 } else { 0 };
    f64::from_bits(sign_bit | ((exp + 1023) << 52) | (mantissa & ((1u64 << 52) - 1)))
}

/// Exact comparison of a `Bignum` against an `f64` without heap allocation.
pub(crate) fn int_float_cmp(i: &Bignum, f: f64) -> Option<Ordering> {
    if f.is_nan() {
        return None;
    }
    if f.is_infinite() {
        return Some(if f.is_sign_positive() { Ordering::Less } else { Ordering::Greater });
    }
    if f == 0.0 {
        return Some(i.sign().cmp(&Sign::NoSign));
    }
    let f_neg = f.is_sign_negative();
    let i_neg = match i.sign() {
        Sign::NoSign => return Some(if f_neg { Ordering::Greater } else { Ordering::Less }),
        Sign::Minus => true,
        Sign::Plus => false,
    };
    if i_neg != f_neg {
        return Some(if i_neg { Ordering::Less } else { Ordering::Greater });
    }
    let mag_ord = mag_abs_float_cmp(i, f.abs());
    Some(if i_neg { mag_ord.reverse() } else { mag_ord })
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "exp <= 52 implies <= 53 bits (exact in f64) and top53 has 53 bits"
)]
fn mag_abs_float_cmp(i: &Bignum, abs_f: f64) -> Ordering {
    if abs_f < 1.0 {
        return Ordering::Greater;
    }
    let bits = abs_f.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32 - 1023;
    let f_int_bits = u64::from((exp + 1).cast_unsigned());
    let i_bits = i.bits();
    if i_bits != f_int_bits {
        return i_bits.cmp(&f_int_bits);
    }
    if exp <= 52 {
        let i_val = i.limbs[0] as f64;
        return i_val.partial_cmp(&abs_f).unwrap_or(Ordering::Equal);
    }
    let mantissa = (bits & ((1u64 << 52) - 1)) | (1u64 << 52);
    let shift = u64::from((exp - 52).cast_unsigned());
    let top53 = shift_right_to_u128(&i.limbs, shift) as u64;
    match top53.cmp(&mantissa) {
        Ordering::Equal => {
            if has_lower_bits(&i.limbs, shift) { Ordering::Greater } else { Ordering::Equal }
        }
        other => other,
    }
}

/// Borrowed binary integer arithmetic (`Add`, `Sub`, `Mul`, `Div`).
/// Returns `Err(())` only on integer division by zero.
#[inline]
pub(crate) fn int_binary(op: u8, a: IntRef<'_>, b: IntRef<'_>) -> Result<IntResult, ()> {
    use crate::numbers::op as nop;
    match (a, b) {
        (IntRef::Fix(x), IntRef::Fix(y)) => {
            let (x, y) = (i128::from(x), i128::from(y));
            let res = match op {
                nop::ADD => x + y,
                nop::SUB => x - y,
                nop::MUL => x * y,
                nop::DIV => if y == 0 { return Err(()); } else { x / y },
                _ => unreachable!(),
            };
            Ok(IntResult::from_i128(res))
        }
        (IntRef::Big(x), IntRef::Big(y)) => bignum_binary_bb(op, x, y),
        (IntRef::Big(x), IntRef::Fix(y)) => bignum_binary_bf(op, x, y),
        (IntRef::Fix(x), IntRef::Big(y)) => bignum_binary_fb(op, x, y),
    }
}

fn bignum_binary_bb(op: u8, x: &Bignum, y: &Bignum) -> Result<IntResult, ()> {
    use crate::numbers::op as nop;
    match op {
        nop::ADD => Ok(add_signed_mags(x.negative, &x.limbs, y.negative, &y.limbs)),
        nop::SUB => Ok(add_signed_mags(x.negative, &x.limbs, !y.negative, &y.limbs)),
        nop::MUL => Ok(IntResult::from_bigint(x.to_bigint() * y.to_bigint())),
        nop::DIV => {
            if y.limbs.is_empty() {
                return Err(());
            }
            if let Some((q, _)) = try_exact_small_quotient(x, y) {
                let neg = x.negative != y.negative;
                return Ok(IntResult::from_i128(if neg { -i128::from(q) } else { i128::from(q) }));
            }
            Ok(IntResult::from_bigint(x.to_bigint() / y.to_bigint()))
        }
        _ => unreachable!(),
    }
}

fn bignum_binary_bf(op: u8, x: &Bignum, y: i64) -> Result<IntResult, ()> {
    use crate::numbers::op as nop;
    match op {
        nop::ADD => {
            if y == 0 {
                return Ok(IntResult::from_bignum(x.clone()));
            }
            Ok(add_signed_mags(x.negative, &x.limbs, y < 0, &[y.unsigned_abs()]))
        }
        nop::SUB => {
            if y == 0 {
                return Ok(IntResult::from_bignum(x.clone()));
            }
            Ok(add_signed_mags(x.negative, &x.limbs, y > 0, &[y.unsigned_abs()]))
        }
        nop::MUL => match y {
            0 => Ok(IntResult::from_i128(0)),
            1 => Ok(IntResult::from_bignum(x.clone())),
            -1 => Ok(IntResult::from_bignum(x.negated())),
            _ => {
                let limbs = mul_mag_u64(&x.limbs, y.unsigned_abs());
                Ok(IntResult::from_bignum(Bignum::from_limbs(x.negative ^ (y < 0), limbs)))
            }
        },
        nop::DIV => match y {
            0 => Err(()),
            1 => Ok(IntResult::from_bignum(x.clone())),
            -1 => Ok(IntResult::from_bignum(x.negated())),
            _ => Ok(IntResult::from_bigint(x.to_bigint() / y)),
        },
        _ => unreachable!(),
    }
}

fn bignum_binary_fb(op: u8, x: i64, y: &Bignum) -> Result<IntResult, ()> {
    use crate::numbers::op as nop;
    match op {
        nop::ADD => bignum_binary_bf(nop::ADD, y, x),
        nop::SUB => {
            if x == 0 {
                return Ok(IntResult::from_bignum(y.negated()));
            }
            Ok(add_signed_mags(x < 0, &[x.unsigned_abs()], !y.negative, &y.limbs))
        }
        nop::MUL => bignum_binary_bf(nop::MUL, y, x),
        nop::DIV => {
            if y.limbs.is_empty() {
                return Err(());
            }
            if let Some(yi) = y.try_to_i128() {
                return Ok(IntResult::from_i128(i128::from(x) / yi));
            }
            Ok(IntResult::from_i128(0))
        }
        _ => unreachable!(),
    }
}

/// Add or subtract 1 from a `Bignum` in a single pass.
pub(crate) fn bignum_add_i64(x: &Bignum, y: i64) -> IntResult {
    if y == 0 {
        return IntResult::from_bignum(x.clone());
    }
    add_signed_mags(x.negative, &x.limbs, y < 0, &[y.unsigned_abs()])
}

#[cfg(test)]
#[path = "bignum_ops_tests.rs"]
mod tests;
