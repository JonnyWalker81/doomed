use std::fs::File;
use std::io::{BufRead, BufReader};

use romacs_json::{compact::copy, scanner::Scanner};
use serde_json::Value;

/// Exercise every cut of short lines. Long lines get dense endpoint cuts
/// and even interior cuts, so a large result does not make this quadratic.
fn truncations(input: &[u8]) {
    let len = input.len();
    let step = (len / 512).max(1);
    let cuts = (0..len).step_by(step).chain(len.saturating_sub(16)..len);
    for end in cuts {
        let prefix = &input[..end];
        let mut scan = Scanner::new(128);
        while matches!(scan.next(prefix), Ok(Some(_))) {}
        let _ = copy(prefix);
    }
}

#[test]
fn truncated_wire_shapes_are_safe() {
    for line in [
        br#"{"api_message_id":"m","event":{"delta":{"text":"ab\uD83D\uDE00"},"index":0},"type":"stream_event"}"#.as_slice(),
        br#"{"method":"item/commandExecution/outputDelta","params":{"delta":"line\n","itemId":"i"}}"#,
        br#"{"type":"assistant","message":{"content":[{"text":"ok","type":"text"}],"id":"m"}}"#,
        r#"{"type":"result","result":"é🙂","values":[1e-90,-1.3e+12,null,true,false,{},[]]}"#.as_bytes(),
    ] {
        assert!(copy(line).is_ok());
        truncations(line);
    }
}

#[test]
#[ignore = "needs the synthetic W1 and W2 payload sample"]
fn stored_payloads_match_serde_and_survive_truncations() {
    let path = std::env::var_os("ROMACS_JSON_FIXTURE_SAMPLE").expect("path to 20,000 synthetic payloads");
    let file = BufReader::new(File::open(path).unwrap());
    let mut count = 0;
    for line in file.split(b'\n') {
        let line = line.unwrap();
        assert!(!line.is_empty());
        let serde = serde_json::from_slice::<Value>(&line).unwrap().to_string();
        assert_eq!(copy(&line).unwrap(), serde.as_bytes(), "sample line {}", count + 1);
        truncations(&line);
        count += 1;
    }
    assert_eq!(count, 20_000);
}
