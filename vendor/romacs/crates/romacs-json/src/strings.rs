//! The escapes of strings a scanner has accepted.

use crate::scanner::{Cursor, Error, Surrogates};

/// Append to OUTPUT the decoded bytes of INSIDE, what stands between the
/// quotes of a string or key accepted by `Scanner::new`. A string whose
/// flags say it holds no escape is its own decoding and needs no call.
///
/// Only escapes are read: every other byte is copied as it is, so the
/// result is UTF-8 because the scanner checked INSIDE, and decoding such
/// a string cannot fail. An error's position counts from INSIDE's first
/// byte, and leaves OUTPUT as it was.
pub fn decode_string(inside: &[u8], output: &mut Vec<u8>) -> Result<(), Error> {
    let len = output.len();
    let result = rewrite(inside, output, Surrogates::Strict, Rewrite::All);
    if result.is_err() {
        output.truncate(len);
    }
    result
}

/// Which escapes give way to their character.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rewrite {
    All,
    Repaired,
}

/// Copy stretches between escapes at once.
pub(crate) fn rewrite(
    input: &[u8],
    output: &mut Vec<u8>,
    policy: Surrogates,
    which: Rewrite,
) -> Result<(), Error> {
    let mut cursor = Cursor { input, at: 0 };
    let mut from = 0;
    while let Some(plain) = input[cursor.at..].iter().position(|&byte| byte == b'\\') {
        let slash = cursor.at + plain;
        cursor.at = slash + 1;
        let (scalar, repaired) = match cursor.escape(policy) {
            Ok(escape) => escape,
            Err(kind) => {
                return Err(Error {
                    kind,
                    position: cursor.at,
                });
            }
        };
        if which == Rewrite::All || repaired {
            output.extend_from_slice(&input[from..slash]);
            output.extend_from_slice(scalar.encode_utf8(&mut [0; 4]).as_bytes());
            from = cursor.at;
        }
    }
    output.extend_from_slice(&input[from..]);
    Ok(())
}
