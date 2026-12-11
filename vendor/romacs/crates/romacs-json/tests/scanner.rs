use romacs_json::scanner::{Error, ErrorKind, Event, EventKind, NumberKind, Scanner, StringFlags};

fn events(input: &[u8], depth: usize) -> Result<(Vec<Event>, usize), Error> {
    let mut scanner = Scanner::new(depth);
    let mut events = Vec::new();
    while let Some(event) = scanner.next(input)? {
        events.push(event);
    }
    Ok((events, scanner.position()))
}

fn whole(input: &[u8], depth: usize) -> Result<(), Error> {
    let mut scanner = Scanner::new(depth);
    while scanner.next(input)?.is_some() {}
    scanner.finish(input)
}

#[test]
fn pull_events_keep_byte_offsets_and_leave_the_suffix() {
    use EventKind::*;
    let input = " {\"é\":[0,1e400,true,false,null,\"\\u0000\",{}]} tail".as_bytes();
    let (events, end) = events(input, 2).unwrap();
    let observed: Vec<_> = events.iter().map(|e| (e.kind, &input[e.start..e.end])).collect();
    let expected: &[(EventKind, &[u8])] = &[
        (ObjectStart, b"{"),
        (Key(StringFlags::default()), "\"é\"".as_bytes()),
        (ArrayStart, b"["),
        (Number(NumberKind::Integer), b"0"),
        (Number(NumberKind::Float), b"1e400"),
        (True, b"true"),
        (False, b"false"),
        (Null, b"null"),
        (String(StringFlags { escaped: true, repair: false }), br#""\u0000""#),
        (ObjectStart, b"{"),
        (ObjectEnd, b"}"),
        (ArrayEnd, b"]"),
        (ObjectEnd, b"}"),
    ];
    assert_eq!(observed, expected);
    assert_eq!(&input[end..], b" tail");
    assert_eq!(whole(input, 2), Err(Error { kind: ErrorKind::Trailing, position: end + 2 }));
}

#[test]
fn scanner_can_borrow_equal_slices_between_events() {
    let input = br#"{"keys": [1, {"other": "\ud83d\ude00"}, false]}"#;
    let (expected, end) = events(input, 3).unwrap();
    let mut scanner = Scanner::new(3);
    for want in expected {
        let same_bytes = input.to_vec();
        assert_eq!(scanner.next(&same_bytes), Ok(Some(want)));
    }
    assert_eq!(scanner.next(input), Ok(None));
    assert_eq!(scanner.position(), end);
}

#[test]
fn scanner_continues_after_the_inputs_storage_moves() {
    let first = br#"{"outer":[{}],"x":"text"}"#.to_vec();
    let moved = first.clone();
    assert_ne!(first.as_ptr(), moved.as_ptr());
    let (expected, end) = events(&first, 2).unwrap();
    let mut scanner = Scanner::new(2);
    for want in &expected[..3] {
        assert_eq!(scanner.next(&first), Ok(Some(*want)));
    }
    drop(first);
    for want in &expected[3..] {
        assert_eq!(scanner.next(&moved), Ok(Some(*want)));
    }
    assert_eq!(scanner.next(&moved), Ok(None));
    assert_eq!(scanner.position(), end);
}

#[test]
fn errors_report_the_gnu_consumed_byte_cursor() {
    use ErrorKind::*;
    let cases: &[(&[u8], ErrorKind, usize)] = &[
        (b"", Eof, 0),
        (b" ", Eof, 1),
        (b"[", Eof, 1),
        (b"{\"a\":", Eof, 5),
        (b"tru", Syntax, 3),
        (b"truex", Syntax, 5),
        (b"true x", Trailing, 6),
        (b"01", Trailing, 2),
        (b"[-01]", Syntax, 4),
        (b"1 2", Trailing, 3),
        (br#""\ud800""#, Surrogate, 8),
        (br#""\udc00""#, Surrogate, 7),
        (br#""\ud800x""#, Surrogate, 8),
        (br#""\u000z""#, Escape, 7),
        (br#""\x""#, Escape, 3),
        (b"\"\0\"", Syntax, 2),
        (b"\"a\nb\"", Syntax, 3),
        (b"[1,]", Syntax, 4),
        (b"{1:2}", Syntax, 2),
        ("{\"λ\":1,\n\"a\":}".as_bytes(), Syntax, 14),
        (b"\"\xff\"", Utf8, 3),
        (b"\"\xc0\x80\"", Utf8, 3),
        (b"\"\xed\xa0\x80\"", Utf8, 4),
        (b"\"\xf0\x90X\"", Utf8, 5),
        (b"\"\xf0\x90X", Eof, 4),
    ];
    for &(input, kind, position) in cases {
        assert_eq!(whole(input, 128), Err(Error { kind, position }), "{input:?}");
    }
}

#[test]
fn only_nonempty_containers_use_depth() {
    assert!(whole(b"[ ]", 0).is_ok());
    assert!(whole(b"{ }", 0).is_ok());
    assert!(whole(b"[{}]", 1).is_ok());
    assert_eq!(whole(b"[0]", 0), Err(Error { kind: ErrorKind::Depth, position: 2 }));
    assert_eq!(whole(b"[[0]]", 1), Err(Error { kind: ErrorKind::Depth, position: 3 }));
    let mut input = vec![b'['; 10_001];
    input.extend(std::iter::repeat_n(b']', 10_001));
    assert_eq!(whole(&input, 10_000), Ok(()));
}

#[test]
fn a_refusal_stays() {
    let mut scanner = Scanner::new(8);
    assert_eq!(scanner.next(b"[1,]"), Ok(Some(Event { kind: EventKind::ArrayStart, start: 0, end: 1 })));
    assert!(scanner.next(b"[1,]").is_ok());
    let refused = scanner.next(b"[1,]").unwrap_err();
    assert_eq!(refused, Error { kind: ErrorKind::Syntax, position: 4 });
    assert_eq!(scanner.next(b"[1,]"), Err(refused));
    assert_eq!(scanner.finish(b"[1,]"), Err(refused));
}

#[test]
fn mixed_containers_close_past_the_inline_levels() {
    let input = format!("{}0{}", "[{\"k\":".repeat(12), "}]".repeat(12));
    assert_eq!(whole(input.as_bytes(), 24), Ok(()));
    let crossed = input.replace("0}]", "0]}");
    assert_eq!(whole(crossed.as_bytes(), 24).unwrap_err().kind, ErrorKind::Syntax);
}
