use romacs_json::{scanner::ErrorKind, strings::decode_string};

fn decoded(inside: &[u8]) -> Vec<u8> {
    let mut output = b"kept ".to_vec();
    decode_string(inside, &mut output).unwrap();
    output.split_off(5)
}

#[test]
fn decoding_matches_serde_and_appends() {
    for inside in [
        "", "plain é🙂", r"aé", r#"\"\\\/\b\f\n\r\t"#, r"a\u0000b", r"😀", r"é\n�é",
    ] {
        let expected: String = serde_json::from_str(&format!("\"{inside}\"")).unwrap();
        assert_eq!(decoded(inside.as_bytes()), expected.as_bytes(), "{inside}");
    }
}

#[test]
fn a_refused_escape_is_placed_inside_the_slice_and_leaves_the_output() {
    use ErrorKind::*;
    let cases: &[(&[u8], ErrorKind, usize)] = &[
        (br"ab\x", Escape, 4),
        (br"\n\u00g0", Escape, 7),
        (br"a\ud800x", Surrogate, 8),
        (br"a\udc00", Surrogate, 7),
        (br"a\", Eof, 2),
    ];
    for &(inside, kind, position) in cases {
        let mut output = b"kept".to_vec();
        let error = decode_string(inside, &mut output).unwrap_err();
        assert_eq!((error.kind, error.position), (kind, position), "{inside:?}");
        assert_eq!(output, b"kept");
    }
}
