//! Rust source as tokens, for the source checks of the rooting rule
//! (`reentry_sites.rs` over the whole crate, `rooting_brand_rules.rs` over the
//! converted modules).

#[derive(Debug, PartialEq)]
pub enum Token {
    Ident(String),
    Punct(char),
}

/// Rust tokens with comments, strings and character literals removed:
/// identifiers and single punctuation characters, which is all the scan
/// needs to see calls, declarations and braces.
pub fn tokens(source: &str) -> Vec<Token> {
    tokens_at(source).into_iter().map(|(token, _)| token).collect()
}

/// `tokens`, each with the line it starts on, from 1: for a check that
/// reads what a comment beside a declaration says of it.
pub fn tokens_at(source: &str) -> Vec<(Token, usize)> {
    let chars: Vec<char> = source.chars().collect();
    // The index of each line's first character.
    let starts: Vec<usize> = std::iter::once(0).chain(chars.iter().enumerate().filter(|(_, c)| **c == '\n').map(|(i, _)| i + 1)).collect();
    let line = |i: usize| starts.partition_point(|&start| start <= i);
    let mut out = vec![];
    let mut i = 0;
    let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
    // A string literal at I, a token's start: `"`, `b"`, `c"`, or raw
    // `r"`, `br"`, `cr"` with any `#`s, as where its body starts and, when
    // raw, the `#`s that close it.
    let string_start = |i: usize| {
        let mut j = i + usize::from(matches!(at(i), 'b' | 'c'));
        let raw = at(j) == 'r';
        j += usize::from(raw);
        let hashes = if raw { (j..chars.len()).take_while(|&k| chars[k] == '#').count() } else { 0 };
        (at(j + hashes) == '"').then_some((j + hashes + 1, raw.then_some(hashes)))
    };
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '/' && at(i + 1) == '/' {
            while i < chars.len() && chars[i] != '\n' { i += 1; }
        } else if c == '/' && at(i + 1) == '*' {
            let mut depth = 0;
            loop {
                if at(i) == '/' && at(i + 1) == '*' { depth += 1; i += 2; }
                else if at(i) == '*' && at(i + 1) == '/' { depth -= 1; i += 2; if depth == 0 { break; } }
                else if i >= chars.len() { break; }
                else { i += 1; }
            }
        } else if let Some((body, raw)) = string_start(i) {
            i = body;
            if let Some(hashes) = raw {
                while i < chars.len() && !(chars[i] == '"' && (1..=hashes).all(|h| at(i + h) == '#')) { i += 1; }
                i += 1 + hashes;
            } else {
                while i < chars.len() && chars[i] != '"' { i += if chars[i] == '\\' { 2 } else { 1 }; }
                i += 1;
            }
        } else if c == '\'' || (c == 'b' && at(i + 1) == '\'') {
            // A character literal closes within a few characters; a lifetime
            // or label does not, and is skipped as a quote and an identifier.
            let j = i + if c == 'b' { 2 } else { 1 };
            let close = if at(j) == '\\' { (j + 2..j + 12).find(|&k| at(k) == '\'') } else { (at(j + 1) == '\'').then_some(j + 1) };
            i = close.map_or(j, |k| k + 1);
        } else if c.is_alphanumeric() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') { i += 1; }
            out.push((Token::Ident(chars[start..i].iter().collect()), line(start)));
        } else {
            out.push((Token::Punct(c), line(i)));
            i += 1;
        }
    }
    out
}
