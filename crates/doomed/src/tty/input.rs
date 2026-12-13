//! The terminal's input bytes as Emacs events: characters with GNU's
//! modifier bits, function keys as symbols (`C-up`, `f5`), xterm's and
//! the kitty keyboard protocol's escape sequences, SGR mouse reports,
//! focus reports and bracketed paste. Pure: bytes in, events out.

use romacs_vm::{CommandEvent, PointerAction, PointerEvent};

/// GNU's modifier bits on a character event (lisp.h `CHAR_META` ...).
pub const META: i64 = 1 << 27;
pub const CTRL: i64 = 1 << 26;
pub const SHIFT: i64 = 1 << 25;
pub const SUPER: i64 = 1 << 23;

/// One thing the terminal said.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Key(CommandEvent),
    /// Bracketed paste's text.
    Paste(String),
    Focus(bool),
}

/// Modifiers as the escape sequences give them (xterm's `1 + bits`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Mods { shift: bool, meta: bool, ctrl: bool, sup: bool }

impl Mods {
    /// xterm's parameter: 1 + shift 1, alt 2, ctrl 4, meta (kitty: super) 8.
    fn of_param(param: u32) -> Self {
        let bits = param.saturating_sub(1);
        Mods { shift: bits & 1 != 0, meta: bits & 2 != 0 || bits & 32 != 0, ctrl: bits & 4 != 0, sup: bits & 8 != 0 }
    }
    /// GNU's symbol prefix, in its order (`A-C-H-M-S-s-`).
    fn prefix(self) -> String {
        let mut p = String::new();
        if self.ctrl { p.push_str("C-"); }
        if self.meta { p.push_str("M-"); }
        if self.shift { p.push_str("S-"); }
        if self.sup { p.push_str("s-"); }
        p
    }
}

/// The parser's state: bytes of a sequence not yet complete, and a paste
/// in progress.
#[derive(Debug, Default)]
pub struct Parser {
    pending: Vec<u8>,
    paste: Option<Vec<u8>>,
}

/// What a parse of the bytes so far left.
enum Parsed {
    /// An input and the bytes it took.
    Done(Option<Input>, usize),
    /// So many bytes of the terminal's reply to a query (xterm.el's
    /// `xterm--query': device attributes, colours, its version), which
    /// Lisp reads as GNU's keyboard does: byte by byte, as characters.
    Reply(usize),
    /// A sequence begun but not ended: more bytes may finish it.
    Partial,
}

impl Parser {
    /// Parse BYTES, appending the inputs they complete to OUT.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<Input>) {
        self.pending.extend_from_slice(bytes);
        self.drain(out, false);
    }

    /// Whether a sequence has begun that more bytes may finish: the host
    /// waits briefly before `flush` takes it as typed (a lone ESC).
    pub fn has_partial(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Take what is pending as complete: ESC alone is the escape key.
    pub fn flush(&mut self, out: &mut Vec<Input>) {
        self.drain(out, true);
    }

    fn drain(&mut self, out: &mut Vec<Input>, flush: bool) {
        let mut at = 0;
        while at < self.pending.len() {
            if let Some(paste) = self.paste.as_mut() {
                const END: &[u8] = b"\x1b[201~";
                let rest = &self.pending[at..];
                match find(rest, END) {
                    Some(end) => {
                        paste.extend_from_slice(&rest[..end]);
                        let text = String::from_utf8_lossy(paste).into_owned();
                        self.paste = None;
                        out.push(Input::Paste(text));
                        at += end + END.len();
                    }
                    None => {
                        // Keep a tail that may begin the end marker.
                        let keep = (1..END.len()).rev().find(|&n| rest.len() >= n && END.starts_with(&rest[rest.len() - n..])).unwrap_or(0);
                        paste.extend_from_slice(&rest[..rest.len() - keep]);
                        at = self.pending.len() - keep;
                        break;
                    }
                }
                continue;
            }
            match parse(&self.pending[at..], flush) {
                Parsed::Done(input, used) => {
                    at += used;
                    match input {
                        Some(Input::Paste(_)) => self.paste = Some(vec![]),
                        Some(input) => out.push(input),
                        None => {}
                    }
                }
                Parsed::Reply(used) => {
                    out.extend(self.pending[at..at + used].iter().map(|&b| Input::Key(CommandEvent::Character(i64::from(b)))));
                    at += used;
                }
                Parsed::Partial => break,
            }
        }
        self.pending.drain(..at);
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn key(code: i64) -> Option<Input> {
    Some(Input::Key(CommandEvent::Character(code)))
}

fn named(mods: Mods, name: &str) -> Option<Input> {
    Some(Input::Key(CommandEvent::Named(format!("{}{name}", mods.prefix()))))
}

/// The first input of BYTES, which are not empty. FLUSH takes a sequence
/// cut short as what it has so far.
fn parse(bytes: &[u8], flush: bool) -> Parsed {
    let b = bytes[0];
    if b != 0x1b {
        return match utf8_char(bytes) {
            Some((ch, used)) => Parsed::Done(key(plain_key(ch)), used),
            None if flush || bytes.len() >= 4 => Parsed::Done(key(i64::from(b)), 1),
            None => Parsed::Partial,
        };
    }
    let Some(&next) = bytes.get(1) else {
        return if flush { Parsed::Done(key(27), 1) } else { Parsed::Partial };
    };
    match next {
        b'[' => csi(bytes, flush),
        // OSC (`ESC ] 11 ; rgb:... ST'), and DCS when a reply's
        // (XTVERSION's `ESC P > |', DECRQSS's `ESC P 1 $'): to their ST or BEL.
        b']' if bytes.get(2).is_some_and(u8::is_ascii_digit) => string_reply(bytes, flush),
        b'P' if matches!(bytes.get(2..4), Some(b">|" | b"1$" | b"0$")) => string_reply(bytes, flush),
        b'O' => match bytes.get(2) {
            None if flush => Parsed::Done(key(META | i64::from(b'O')), 2),
            None => Parsed::Partial,
            Some(&c) => Parsed::Done(ss3(c, Mods::default()), 3),
        },
        // ESC then a key: that key with Meta, as a terminal sends Alt.
        _ => match parse(&bytes[1..], flush) {
            Parsed::Partial => Parsed::Partial,
            // ESC, then a reply: the ESC alone, the reply next.
            Parsed::Reply(_) => Parsed::Done(key(27), 1),
            Parsed::Done(Some(Input::Key(CommandEvent::Character(c))), used) => Parsed::Done(key(c | META), used + 1),
            Parsed::Done(Some(Input::Key(CommandEvent::Named(name))), used) if !name.starts_with("M-") && !name.contains("M-") => {
                Parsed::Done(Some(Input::Key(CommandEvent::Named(meta_name(&name)))), used + 1)
            }
            Parsed::Done(other, used) => Parsed::Done(other, used + 1),
        },
    }
}

/// NAME with Meta added in GNU's order.
fn meta_name(name: &str) -> String {
    match name.strip_prefix("C-") {
        Some(rest) => format!("C-M-{rest}"),
        None => format!("M-{name}"),
    }
}

/// A typed character as Emacs reads it from a terminal: DEL is 127,
/// controls are themselves.
fn plain_key(ch: char) -> i64 {
    i64::from(u32::from(ch))
}

fn utf8_char(bytes: &[u8]) -> Option<(char, usize)> {
    let len = match bytes[0] { 0x00..=0x7f => 1, 0xc0..=0xdf => 2, 0xe0..=0xef => 3, 0xf0..=0xf7 => 4, _ => return None };
    let s = std::str::from_utf8(bytes.get(..len)?).ok()?;
    s.chars().next().map(|c| (c, len))
}

/// A control string the terminal sent, up to its terminator (ST or BEL).
/// FLUSH with none yet: its introducer as a typed Meta key.
fn string_reply(bytes: &[u8], flush: bool) -> Parsed {
    let end = bytes.iter().skip(2).position(|&b| b == 0x07).map(|i| i + 3)
        .into_iter().chain(find(&bytes[2..], b"\x1b\\").map(|i| i + 4)).min();
    match end {
        Some(used) => Parsed::Reply(used),
        None if flush => Parsed::Done(key(META | i64::from(bytes[1])), 2),
        None => Parsed::Partial,
    }
}

/// SS3 FINAL: keypad and F1-F4 in xterm's application mode.
fn ss3(c: u8, mods: Mods) -> Option<Input> {
    let name = match c {
        b'A' => "up", b'B' => "down", b'C' => "right", b'D' => "left", b'H' => "home", b'F' => "end",
        b'P' => "f1", b'Q' => "f2", b'R' => "f3", b'S' => "f4",
        b'M' => return key(13),
        _ => return None,
    };
    named(mods, name)
}

/// A CSI sequence: `ESC [` parameters, intermediates, a final byte.
fn csi(bytes: &[u8], flush: bool) -> Parsed {
    let mut end = 2;
    while let Some(&c) = bytes.get(end) {
        if (0x40..=0x7e).contains(&c) {
            break;
        }
        if !(0x20..=0x3f).contains(&c) {
            // Not a CSI after all: ESC [ typed, as Meta-[.
            return Parsed::Done(key(META | i64::from(b'[')), 2);
        }
        end += 1;
    }
    let Some(&fin) = bytes.get(end) else {
        return if flush { Parsed::Done(key(META | i64::from(b'[')), 2) } else { Parsed::Partial };
    };
    let used = end + 1;
    let body = &bytes[2..end];
    // SGR mouse: ESC [ < b ; x ; y M|m
    if let Some(rest) = body.strip_prefix(b"<") {
        return Parsed::Done(mouse(rest, fin == b'M'), used);
    }
    // A private-parameter reply: device attributes (`ESC [ ? 62 ; 22 c',
    // `ESC [ > 41 ; 3 ; 0 c'), the kitty keyboard's flags (`ESC [ ? 1 u').
    if matches!(body.first(), Some(b'?' | b'>' | b'=')) {
        return Parsed::Reply(used);
    }
    let params: Vec<Vec<u32>> = std::str::from_utf8(body).unwrap_or("").split(';')
        .map(|p| p.split(':').map(|n| n.parse().unwrap_or(0)).collect()).collect();
    let param = |i: usize| params.get(i).and_then(|p| p.first()).copied().unwrap_or(0);
    let mods = Mods::of_param(param(1));
    let input = match fin {
        b'I' if body.is_empty() => Some(Input::Focus(true)),
        b'O' if body.is_empty() => Some(Input::Focus(false)),
        b'Z' => named(Mods { shift: false, ..mods }, "backtab"),
        b'A' | b'B' | b'C' | b'D' | b'H' | b'F' | b'P' | b'Q' | b'S' => ss3(fin, mods),
        b'R' if param(0) == 1 => ss3(b'R', mods),
        b'~' => match param(0) {
            200 => Some(Input::Paste(String::new())),
            27 => modify_other(param(2), mods),
            n => tilde(n).and_then(|name| named(mods, name)),
        },
        b'u' => kitty(param(0), Mods::of_param(param(1))),
        _ => None,
    };
    Parsed::Done(input, used)
}

/// xterm's `CSI n ~` keys.
fn tilde(n: u32) -> Option<&'static str> {
    Some(match n {
        1 | 7 => "home", 2 => "insert", 3 => "delete", 4 | 8 => "end", 5 => "prior", 6 => "next",
        11 => "f1", 12 => "f2", 13 => "f3", 14 => "f4", 15 => "f5", 17 => "f6", 18 => "f7", 19 => "f8",
        20 => "f9", 21 => "f10", 23 => "f11", 24 => "f12",
        _ => return None,
    })
}

/// xterm's modifyOtherKeys `CSI 27 ; mods ; code ~`: as kitty's.
fn modify_other(code: u32, mods: Mods) -> Option<Input> {
    kitty(code, mods)
}

/// The kitty keyboard protocol's `CSI code ; mods u`: CODE a Unicode
/// codepoint or one of its function key codes.
fn kitty(code: u32, mods: Mods) -> Option<Input> {
    let name = match code {
        // The escape key, reported as itself: never the ESC character,
        // which Lisp takes for a Meta prefix when a key already follows.
        27 if mods == Mods::default() => "escape",
        27 => return modified(27, Mods { ctrl: false, ..mods }, mods.ctrl),
        // Return, Tab and Backspace with Control, Shift or Super are the
        // function keys a window system sends (`C-return', `C-tab',
        // `C-backspace'), which is what configurations bind.  With Meta
        // alone they stay the characters M-RET, M-TAB and M-DEL: a
        // terminal has no `function-key-map' entry to fall back through.
        13 if beyond_meta(mods) => "return",
        13 => return modified(13, mods, false),
        9 if mods == (Mods { shift: true, ..Mods::default() }) => return named(Mods::default(), "backtab"),
        9 if beyond_meta(mods) => "tab",
        9 => return modified(9, mods, false),
        127 if beyond_meta(mods) => "backspace",
        127 => return modified(127, mods, false),
        57399..=57408 => return modified(i64::from(b'0') + i64::from(code - 57399), mods, false),
        57414 => return modified(13, mods, false),
        57417 => "left", 57418 => "right", 57419 => "up", 57420 => "down", 57421 => "prior", 57422 => "next",
        57423 => "home", 57424 => "end", 57425 => "insert", 57426 => "delete",
        57441..=57454 => return None, // a lone modifier
        _ => {
            let ch = char::from_u32(code)?;
            return modified(i64::from(code), mods, false).filter(|_| !ch.is_control() || code < 32);
        }
    };
    named(mods, name)
}

/// Whether MODS holds a modifier other than Meta.
fn beyond_meta(mods: Mods) -> bool {
    mods.ctrl || mods.shift || mods.sup
}

/// The character CODE with MODS as GNU folds them: Control of a letter or
/// `@[\]^_?` is its ASCII control code, other Control is the bit; Shift
/// of a letter is its capital; Meta and Super are bits.
fn modified(code: i64, mods: Mods, keep_ctrl: bool) -> Option<Input> {
    let mut c = code;
    let mut bits = 0;
    if mods.shift {
        match u8::try_from(c).ok().filter(u8::is_ascii_lowercase) {
            Some(lower) => c = i64::from(lower.to_ascii_uppercase()),
            None if c < 128 && !(c as u8).is_ascii_alphanumeric() && c > 32 => {}
            None => bits |= SHIFT,
        }
    }
    if mods.ctrl || keep_ctrl {
        match u8::try_from(c).ok() {
            Some(b) if b.is_ascii_alphabetic() => c = i64::from(b.to_ascii_lowercase() & 0x1f),
            Some(b @ (b'@' | b'[' | b'\\' | b']' | b'^' | b'_')) => c = i64::from(b & 0x1f),
            Some(b' ') => c = 0,
            Some(b'?') => c = 127,
            _ => bits |= CTRL,
        }
        // C-S-a: GNU's shifted control letter keeps Shift as a bit.
        if mods.shift && code < 128 && (code as u8).is_ascii_alphabetic() { bits |= SHIFT; }
    }
    if mods.meta { bits |= META; }
    if mods.sup { bits |= SUPER; }
    key(c | bits)
}

/// An SGR mouse report: button and modifier bits, then 1-based column and row.
fn mouse(body: &[u8], press: bool) -> Option<Input> {
    let text = std::str::from_utf8(body).ok()?;
    let mut parts = text.split(';').map(|n| n.parse::<i32>().ok());
    let (b, x, y) = (parts.next()??, parts.next()??, parts.next()??);
    let mods = Mods { shift: b & 4 != 0, meta: b & 8 != 0, ctrl: b & 16 != 0, sup: false };
    // Motion (a drag or a hover): not an event Emacs reads from a terminal here.
    if b & 32 != 0 { return None; }
    let action = if b & 64 != 0 {
        let direction = match b & 3 { 0 => "up", 1 => "down", 2 => "left", _ => "right" };
        if !press { return None; }
        PointerAction::Wheel { direction, lines: 1 }
    } else {
        let button = match b & 3 { 0 => 1, 1 => 2, 2 => 3, _ => return None };
        if press { PointerAction::Press(button) } else { PointerAction::Release(button) }
    };
    Some(Input::Key(CommandEvent::Pointer(PointerEvent { x: x - 1, y: y - 1, modifiers: mods.prefix(), action })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_all(bytes: &[u8]) -> Vec<Input> {
        let mut parser = Parser::default();
        let mut out = vec![];
        parser.feed(bytes, &mut out);
        parser.flush(&mut out);
        out
    }
    fn ch(c: i64) -> Input { Input::Key(CommandEvent::Character(c)) }
    fn sym(s: &str) -> Input { Input::Key(CommandEvent::Named(s.into())) }

    #[test]
    fn control_meta_and_text() {
        assert_eq!(parse_all(b"a\x01\x7f\r"), vec![ch(97), ch(1), ch(127), ch(13)]);
        assert_eq!(parse_all(b"\x1bx"), vec![ch(META | 120)]);
        assert_eq!(parse_all(b"\x1b\x18"), vec![ch(META | 24)]);
        assert_eq!(parse_all("漢é".as_bytes()), vec![ch(0x6f22), ch(0xe9)]);
        assert_eq!(parse_all(b"\x1b"), vec![ch(27)]);
    }

    #[test]
    fn a_lone_escape_waits_for_more() {
        let mut parser = Parser::default();
        let mut out = vec![];
        parser.feed(b"\x1b", &mut out);
        assert!(out.is_empty() && parser.has_partial());
        parser.feed(b"[A", &mut out);
        assert_eq!(out, vec![sym("up")]);
    }

    #[test]
    fn function_keys_with_modifiers() {
        assert_eq!(parse_all(b"\x1b[1;5A\x1b[3~\x1b[15;2~\x1bOP\x1b[Z\x1b[1;3D"),
                   vec![sym("C-up"), sym("delete"), sym("S-f5"), sym("f1"), sym("backtab"), sym("M-left")]);
        assert_eq!(parse_all(b"\x1b\x1b[A"), vec![sym("M-up")]);
    }

    #[test]
    fn kitty_modified_editing_keys_are_function_keys() {
        assert_eq!(parse_all(b"\x1b[13;5u\x1b[13;2u\x1b[13;3u\x1b[9;5u\x1b[9;2u\x1b[127;5u\x1b[127;3u\x1b[13u"),
                   vec![sym("C-return"), sym("S-return"), ch(META | 13), sym("C-tab"), sym("backtab"), sym("C-backspace"), ch(META | 127), ch(13)]);
    }

    #[test]
    fn kitty_keys() {
        assert_eq!(parse_all(b"\x1b[27u\x1b[97;5u\x1b[97;3u\x1b[59;5u\x1b[105;5u\x1b[97;6u"),
                   vec![sym("escape"), ch(1), ch(META | 97), ch(CTRL | 59), ch(9), ch(SHIFT | 1)]);
    }

    #[test]
    fn query_replies_reach_lisp_as_bytes() {
        let bytes = |s: &[u8]| s.iter().map(|&b| ch(i64::from(b))).collect::<Vec<_>>();
        assert_eq!(parse_all(b"\x1b[>41;3;0c"), bytes(b"\x1b[>41;3;0c"));
        assert_eq!(parse_all(b"\x1b[?62;22cx"), [bytes(b"\x1b[?62;22c"), vec![ch(120)]].concat());
        assert_eq!(parse_all(b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\"), bytes(b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\"));
        assert_eq!(parse_all(b"\x1b]10;rgb:0/0/0\x07"), bytes(b"\x1b]10;rgb:0/0/0\x07"));
        assert_eq!(parse_all(b"\x1bP>|xterm(390)\x1b\\"), bytes(b"\x1bP>|xterm(390)\x1b\\"));
        // Typed Meta keys stay keys.
        assert_eq!(parse_all(b"\x1b]"), vec![ch(META | 93)]);
        assert_eq!(parse_all(b"\x1bP"), vec![ch(META | 80)]);
    }

    #[test]
    fn paste_focus_and_mouse() {
        assert_eq!(parse_all(b"\x1b[200~a\x1b[b\nc\x1b[201~x"), vec![Input::Paste("a\x1b[b\nc".into()), ch(120)]);
        let mut parser = Parser::default();
        let mut out = vec![];
        parser.feed(b"\x1b[200~ab\x1b[20", &mut out);
        parser.feed(b"1~", &mut out);
        assert_eq!(out, vec![Input::Paste("ab".into())]);
        assert_eq!(parse_all(b"\x1b[I\x1b[O"), vec![Input::Focus(true), Input::Focus(false)]);
        assert_eq!(parse_all(b"\x1b[<0;5;3M\x1b[<65;1;1M"), vec![
            Input::Key(CommandEvent::Pointer(PointerEvent { x: 4, y: 2, modifiers: String::new(), action: PointerAction::Press(1) })),
            Input::Key(CommandEvent::Pointer(PointerEvent { x: 0, y: 0, modifiers: String::new(), action: PointerAction::Wheel { direction: "down", lines: 1 } })),
        ]);
    }
}
