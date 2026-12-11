use super::*;

#[test]
fn exact_small_quotient_matches_full_division() {
    for shift in [64u32, 65, 100, 127, 128, 129, 250, 1000] {
        let d_big = (BigInt::from(1) << shift) + BigInt::from(0x1234_5678_9abc_def1u64);
        let d = Bignum::from_bigint(d_big.clone());
        for q in [0u64, 1, 2, 3, 9, 10, 42, 1000, (1u64 << 58) + 7] {
            let base = &d_big * q;
            for delta in [0u64, 1, 2, 7] {
                let u = Bignum::from_bigint(&base + delta);
                if let Some((got, non_zero)) = try_exact_small_quotient(&u, &d) {
                    assert_eq!(got, q, "shift={shift} q={q} delta={delta}");
                    assert_eq!(non_zero, delta != 0);
                }
                if q > 0 && delta > 0 {
                    let u_below = Bignum::from_bigint(&base - delta);
                    if let Some((got, non_zero)) = try_exact_small_quotient(&u_below, &d) {
                        assert_eq!(got, q - 1, "below shift={shift} q={q} delta={delta}");
                        assert!(non_zero);
                    }
                }
            }
        }
    }
}

#[test]
fn bignum_to_f64_matches_decimal_roundtrip() {
    let cases: Vec<BigInt> = vec![
        BigInt::from(0),
        BigInt::from(1),
        BigInt::from(-1),
        BigInt::from((1u64 << 53) - 1),
        BigInt::from(1u64 << 53),
        BigInt::from((1u64 << 53) + 1),
        BigInt::from((1u64 << 54) + 2),
        BigInt::from((1u64 << 54) + 3),
        BigInt::from((1u64 << 54) + 6),
        BigInt::from(i128::MAX),
        BigInt::from(i128::MIN),
        (BigInt::from(1) << 1024u32) - (BigInt::from(1) << 970u32) - 1,
        (BigInt::from(1) << 1024u32) - (BigInt::from(1) << 970u32),
        -(BigInt::from(1) << 1024u32) + (BigInt::from(1) << 970u32),
        BigInt::from(1) << 1025u32,
        -(BigInt::from(1) << 2000u32),
        (BigInt::from(1) << 500u32) + (BigInt::from(1) << 447u32),
        (BigInt::from(1) << 500u32) + (BigInt::from(1) << 447u32) + 1,
    ];
    for n in cases {
        let expected: f64 = n.to_string().parse().unwrap();
        let bn = Bignum::from_bigint(n.clone());
        let got = bignum_to_f64(&bn);
        assert_eq!(got.to_bits(), expected.to_bits(), "mismatch for {n}");
    }
}

#[test]
#[expect(
    clippy::cast_precision_loss,
    reason = "testing exact boundary comparisons at 2^53"
)]
fn int_float_cmp_matches_reference() {
    use num_bigint::ToBigInt;
    let floats = [
        0.0, -0.0, 0.5, -0.5, 1.0, -1.0, 1.5, -1.5,
        (1u64 << 53) as f64, -((1u64 << 53) as f64),
        f64::MAX, f64::MIN, f64::INFINITY, f64::NEG_INFINITY, f64::NAN,
        2.0f64.powi(100), -2.0f64.powi(100),
    ];
    let ints = [
        BigInt::from(0), BigInt::from(1), BigInt::from(-1), BigInt::from(2),
        BigInt::from(1u64 << 53), BigInt::from((1u64 << 53) + 1), BigInt::from((1u64 << 53) - 1),
        BigInt::from(1) << 100u32, (BigInt::from(1) << 100u32) + 1, (BigInt::from(1) << 100u32) - 1,
        -(BigInt::from(1) << 100u32), -(BigInt::from(1) << 100u32) - 1,
        BigInt::from(1) << 1024u32, -(BigInt::from(1) << 1024u32),
    ];
    for i in &ints {
        let bn = Bignum::from_bigint(i.clone());
        for &f in &floats {
            let expected = if f.is_nan() {
                None
            } else if f.is_infinite() {
                Some(if f.is_sign_positive() { Ordering::Less } else { Ordering::Greater })
            } else {
                let t = f.to_bigint().unwrap();
                let o = i.cmp(&t);
                if o == Ordering::Equal { 0.0f64.partial_cmp(&f.fract()) } else { Some(o) }
            };
            assert_eq!(int_float_cmp(&bn, f), expected, "i={i} f={f}");
        }
    }
}

#[test]
fn limb_add_sub_mul_match_bigint() {
    let vals: [BigInt; 6] = [
        (BigInt::from(1) << 64u32) - 1i32,
        BigInt::from(1) << 64u32,
        (BigInt::from(1) << 128u32) - 1i32,
        (BigInt::from(1) << 192u32) + BigInt::from(0xdead_beef_cafe_babeu64),
        -((BigInt::from(1) << 128u32) - 1i32),
        -((BigInt::from(1) << 192u32) + BigInt::from(17u64)),
    ];
    for a in &vals {
        let ba = Bignum::from_bigint(a.clone());
        for b in &vals {
            let bb = Bignum::from_bigint(b.clone());
            for (op, expected) in [
                (crate::numbers::op::ADD, a + b),
                (crate::numbers::op::SUB, a - b),
            ] {
                let got = match int_binary(op, IntRef::Big(&ba), IntRef::Big(&bb)).unwrap() {
                    IntResult::Fix(v) => BigInt::from(v.integer_value().unwrap()),
                    IntResult::Big(n) => n.to_bigint(),
                };
                assert_eq!(got, expected, "op={op} a={a} b={b}");
            }
        }
        for k in [-10i64, -2, -1, 0, 1, 2, 3, 10, 1001, Value::MAX_FIXNUM, Value::MIN_FIXNUM] {
            for (op, expected) in [
                (crate::numbers::op::ADD, a + k),
                (crate::numbers::op::SUB, a - k),
                (crate::numbers::op::MUL, a * k),
            ] {
                let got = match int_binary(op, IntRef::Big(&ba), IntRef::Fix(k)).unwrap() {
                    IntResult::Fix(v) => BigInt::from(v.integer_value().unwrap()),
                    IntResult::Big(n) => n.to_bigint(),
                };
                assert_eq!(got, expected, "bf op={op} a={a} k={k}");
            }
        }
    }
}
