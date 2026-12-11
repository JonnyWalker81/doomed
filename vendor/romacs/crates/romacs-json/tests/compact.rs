use romacs_json::{compact::copy, scanner::ErrorKind};
use serde_json::Value;

#[test]
fn copy_sorts_and_deduplicates_without_rewriting_scalar_bytes() {
    let input = br#" {"z":"\/ \u00E9 \uABCD \u0000", "nested":{"b":{}, "a": [ ]},
                     "\u0061":"first","a":"last", "n":1.2500e+003, "zero":-0,
                     "s":-9223372036854775809, "u":18446744073709551617}  "#;
    let expected = br#"{"a":"last","n":1.2500e+003,"nested":{"a":[],"b":{}},"s":-9223372036854775809,"u":18446744073709551617,"z":"\/ \u00E9 \uABCD \u0000","zero":-0}"#;
    assert_eq!(copy(input).unwrap(), expected);
    assert_eq!(copy(br#"{"a":false,"\u0061":true}"#).unwrap(), br#"{"\u0061":true}"#);
    assert_eq!(copy(r#"{"é":0,"\u00E9":1,"b":2}"#.as_bytes()).unwrap(), br#"{"b":2,"\u00E9":1}"#);
}

#[test]
fn copy_orders_by_utf8_and_keeps_the_last_of_many_duplicates() {
    // U+FF5E sorts before U+1F60A in UTF-8, after its surrogates in UTF-16.
    let input = r#"{"😊":1,"～":2,"a":1,"\u0061":2,"a":3}"#;
    assert_eq!(copy(input.as_bytes()).unwrap(), r#"{"a":3,"～":2,"😊":1}"#.as_bytes());
}

#[test]
fn copy_repairs_lone_surrogates_and_retains_pairs() {
    let input = br#"{"\ud800":0,"\uFFFD":1,"a":"\ud800x\uDC00\ud800\uD83D\uDE00\ud800\n"}"#;
    let expected = r#"{"a":"�x��\uD83D\uDE00�\n","\uFFFD":1}"#;
    assert_eq!(copy(input).unwrap(), expected.as_bytes());
    assert_eq!(copy(br#"{"\uFFFD":0,"\ud800":1}"#).unwrap(), r#"{"�":1}"#.as_bytes());
    assert_eq!(copy(br#"["\ud83d\ude00","\u0000","\"", "\uD800\/"]"#).unwrap(),
               r#"["\ud83d\ude00","\u0000","\"","�\/"]"#.as_bytes());
}

#[test]
fn invalid_payload_is_refused_for_the_callers_fallback() {
    use ErrorKind::*;
    let cases: &[(&[u8], ErrorKind)] = &[
        (b"", Eof), (b"\xef\xbb\xbf{}", Syntax), (b"\"\0\"", Syntax),
        (b"0\0", Trailing), (b"\"\xff\"", Utf8), (br#""\u00GG""#, Escape),
        (br#""\ud800\x""#, Escape), (b"NaN", Syntax), (b"01", Trailing),
        (b"1e+", Eof), (b"1e400", NumberRange), (b"-1e999999", NumberRange),
        (b"[1,]", Syntax), (b"{} {}", Trailing), (b"null@", Trailing),
    ];
    for &(input, kind) in cases {
        assert_eq!(copy(input).unwrap_err().kind, kind, "{input:?}");
    }
    assert_eq!(copy(&vec![b'9'; 400]).unwrap_err().kind, NumberRange);
    assert_eq!(copy(b"[1e400]").unwrap_err().position, 6);
    assert_eq!(copy(b"1e-400").unwrap(), b"1e-400");
}

#[test]
fn copy_bounds_container_depth_before_writing() {
    let nested = |levels| {
        let mut input = vec![b'['; levels];
        input.extend(std::iter::repeat_n(b']', levels));
        input
    };
    let allowed = nested(126);
    let copied = copy(&allowed).unwrap();
    assert_eq!(copied, allowed);
    let record = format!("{{\"out\":{}}}", String::from_utf8(copied).unwrap());
    assert!(serde_json::from_str::<Value>(&record).is_ok());
    assert_eq!(copy(&nested(127)).unwrap_err().kind, ErrorKind::Depth);
    assert!(serde_json::from_str::<Value>(&record.replace("[]", "[[]]")).is_err());
}

fn random(state: &mut u64) -> usize {
    *state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    (*state >> 32) as usize
}

fn document(seed: &mut u64, depth: usize) -> String {
    let n = random(seed);
    match n % if depth > 0 { 7 } else { 5 } {
        0 => "null".into(),
        1 => if n & 1 == 0 { "true" } else { "false" }.into(),
        2 => (n as i32).to_string(),
        3 => serde_json::to_string(&format!("🙂 \" é / \\ \n\0 @{n}")).unwrap(),
        4 => serde_json::to_string(&(n as f64 * -0.125)).unwrap(),
        5 => format!("[ {} ]", (0..n % 5).map(|_| document(seed, depth - 1)).collect::<Vec<_>>().join(" , ")),
        _ => {
            let fields = (0..n % 6).map(|_| {
                let key = ["z", "a", "ä", "é", "😊", ""][random(seed) % 6];
                format!(" {key:?} : {}", document(seed, depth - 1))
            }).collect::<Vec<_>>();
            format!("{{ {} }}", fields.join(" , "))
        }
    }
}

#[test]
fn generated_documents_match_serde_for_canonical_scalar_spelling() {
    let order: Value = serde_json::from_str(r#"{"z":0,"a":1}"#).unwrap();
    assert_eq!(order.to_string(), r#"{"a":1,"z":0}"#, "serde_json preserve_order must be off");
    let mut seed = 0x9f6e_3d26_983a_b90a;
    for _ in 0..3000 {
        let input = document(&mut seed, 5);
        let expected = serde_json::from_str::<Value>(&input).unwrap().to_string();
        assert_eq!(copy(input.as_bytes()).unwrap(), expected.as_bytes(), "{input}");
    }
}
