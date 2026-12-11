//! Lisp input events as bytes for a terminal: xterm and Kitty keyboard
//! protocol encoding, plus SGR mouse reporting.

/// GNU's modifier bits on a character event (`lisp.h` CHAR_ALT .. CHAR_META).
const ALT: i64 = 0x0040_0000;
const SUPER: i64 = 0x0080_0000;
const HYPER: i64 = 0x0100_0000;
const SHIFT: i64 = 0x0200_0000;
const CONTROL: i64 = 0x0400_0000;
const META: i64 = 0x0800_0000;

/// Kitty keyboard protocol flag bits (matching `TermMode::KITTY_KEYBOARD_PROTOCOL`).
pub const KITTY_DISAMBIGUATE: u8 = 1 << 0;
pub const KITTY_REPORT_EVENTS: u8 = 1 << 1;
pub const KITTY_REPORT_ALTERNATE: u8 = 1 << 2;
pub const KITTY_REPORT_ALL_KEYS: u8 = 1 << 3;
pub const KITTY_REPORT_TEXT: u8 = 1 << 4;

/// Active terminal mouse reporting mode bits.
pub const MOUSE_REPORT_CLICK: u8 = 1 << 0;
pub const MOUSE_DRAG: u8 = 1 << 1;
pub const MOUSE_MOTION: u8 = 1 << 2;
pub const MOUSE_SGR: u8 = 1 << 3;

/// Active keyboard encoding flags of a terminal session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TerminalKeyMode {
    pub application_cursor: bool,
    pub kitty_flags: u8,
}

/// What an event names: a character, or a function key by its symbol name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Base<'a> {
    Char(char),
    Key(&'a str),
}

/// An event's base and its modifiers.
#[expect(clippy::struct_excessive_bools, reason = "distinct keyboard modifier flags")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KeyEvent<'a> {
    pub base: Base<'a>,
    pub shift: bool,
    pub control: bool,
    pub meta: bool,
    /// Super, hyper or alt: no terminal encoding.
    pub other: bool,
}

/// A character event: an integer with GNU modifier bits above the character.
pub(crate) fn character_event(code: i64) -> Option<KeyEvent<'static>> {
    let base = char::from_u32((code & 0x003f_ffff) as u32)?;
    Some(KeyEvent {
        base: Base::Char(base),
        shift: code & SHIFT != 0,
        control: code & CONTROL != 0,
        meta: code & META != 0,
        other: code & (ALT | SUPER | HYPER) != 0,
    })
}

/// A function-key event: a symbol name with GNU modifier prefixes (`C-M-up`).
pub(crate) fn symbol_event(name: &str) -> KeyEvent<'_> {
    let mut event = KeyEvent { base: Base::Key(name), shift: false, control: false, meta: false, other: false };
    let mut rest = name;
    while rest.len() > 2 && rest.as_bytes()[1] == b'-' {
        match rest.as_bytes()[0] {
            b'C' => event.control = true,
            b'M' => event.meta = true,
            b'S' => event.shift = true,
            b's' | b'H' | b'A' => event.other = true,
            _ => break,
        }
        rest = &rest[2..];
    }
    event.base = Base::Key(rest);
    event
}

fn modifier_param(event: KeyEvent<'_>) -> u8 {
    1 + u8::from(event.shift) + 2 * u8::from(event.meta) + 4 * u8::from(event.control)
}

fn csi_u(codepoint: u32, modifier: u8) -> Vec<u8> {
    if modifier == 1 {
        format!("\x1b[{codepoint}u").into_bytes()
    } else {
        format!("\x1b[{codepoint};{modifier}u").into_bytes()
    }
}

/// Kitty keyboard protocol encoding when `DISAMBIGUATE` or `REPORT_ALL_KEYS` is on.
fn encode_kitty(event: KeyEvent<'_>, flags: u8) -> Option<Vec<u8>> {
    let all = flags & KITTY_REPORT_ALL_KEYS != 0;
    let disambiguate = flags & KITTY_DISAMBIGUATE != 0;
    if !all && !disambiguate {
        return None;
    }
    let modifier = modifier_param(event);
    match event.base {
        Base::Key("escape") => Some(csi_u(27, modifier)),
        Base::Key("return") if all || modifier != 1 => Some(csi_u(13, modifier)),
        Base::Key("tab") if all || modifier != 1 => Some(csi_u(9, modifier)),
        Base::Key("backtab") => {
            let mut shifted = event;
            shifted.shift = true;
            Some(csi_u(9, modifier_param(shifted)))
        }
        Base::Key("backspace") if all || modifier != 1 => Some(csi_u(127, modifier)),
        Base::Key(name) => {
            let mut chars = name.chars();
            let c = chars.next().filter(|_| chars.next().is_none())?;
            Some(csi_u(u32::from(c), modifier))
        }
        Base::Char(c) => {
            let code = u32::from(c);
            let (base, control) = match code {
                0 => (' ', true),
                1..=26 => (char::from_u32(code + 0x60)?, true),
                27 => return Some(csi_u(27, modifier)),
                28..=31 => (char::from_u32(code + 0x40)?, true),
                127 if all || modifier != 1 => return Some(csi_u(127, modifier)),
                _ => (c, event.control),
            };
            let eff_mod = 1 + u8::from(event.shift) + 2 * u8::from(event.meta) + 4 * u8::from(control);
            if control || event.meta || all {
                Some(csi_u(u32::from(base), eff_mod))
            } else {
                None
            }
        }
    }
}

fn encode_character(mut c: char, event: KeyEvent<'_>) -> Result<Vec<u8>, String> {
    if c == '\t' && event.shift {
        return Ok(b"\x1b[Z".to_vec());
    }
    if event.control {
        c = match u32::from(c) {
            0..=31 | 127 => c,
            32 | 64 => '\0',
            63 => '\u{7f}',
            65..=95 | 97..=122 => char::from_u32(u32::from(c) & 31).ok_or("Invalid control character")?,
            _ => return Err("Unsupported terminal control character".into()),
        };
    }
    let mut bytes = Vec::with_capacity(5);
    if event.meta {
        bytes.push(27);
    }
    let mut utf8 = [0; 4];
    bytes.extend_from_slice(c.encode_utf8(&mut utf8).as_bytes());
    Ok(bytes)
}

fn encode_function_key(name: &str, modifier: u8, application_cursor: bool) -> Result<Vec<u8>, String> {
    let final_byte = match name {
        "left" => Some('D'), "up" => Some('A'), "right" => Some('C'), "down" => Some('B'),
        "home" => Some('H'), "end" => Some('F'),
        "f1" => Some('P'), "f2" => Some('Q'), "f3" => Some('R'), "f4" => Some('S'),
        _ => None,
    };
    if let Some(final_byte) = final_byte {
        let function = matches!(name, "f1" | "f2" | "f3" | "f4");
        let sequence = if modifier != 1 {
            format!("\x1b[1;{modifier}{final_byte}")
        } else if application_cursor || function {
            format!("\x1bO{final_byte}")
        } else {
            format!("\x1b[{final_byte}")
        };
        return Ok(sequence.into_bytes());
    }
    let number = match name {
        "insert" => 2, "delete" | "deletechar" => 3, "prior" => 5, "next" => 6,
        "f5" => 15, "f6" => 17, "f7" => 18, "f8" => 19,
        "f9" => 20, "f10" => 21, "f11" => 23, "f12" => 24,
        _ => return Err(format!("Unsupported terminal key {name}")),
    };
    Ok(if modifier == 1 {
        format!("\x1b[{number}~")
    } else {
        format!("\x1b[{number};{modifier}~")
    }
    .into_bytes())
}

/// The bytes EVENT sends in MODE.
pub(crate) fn encode(event: KeyEvent<'_>, mode: TerminalKeyMode) -> Result<Vec<u8>, String> {
    if event.other {
        return Err("Terminal encoding for Super/Hyper/Alt is not implemented".into());
    }
    if let Some(bytes) = encode_kitty(event, mode.kitty_flags) {
        return Ok(bytes);
    }
    let character = match event.base {
        Base::Char(c) => Some(c),
        Base::Key("return") => Some('\r'),
        Base::Key("tab") => Some('\t'),
        Base::Key("backspace") => Some('\u{7f}'),
        Base::Key("escape") => Some('\x1b'),
        Base::Key("backtab") => return Ok(b"\x1b[Z".to_vec()),
        Base::Key(name) => {
            let mut chars = name.chars();
            chars.next().filter(|_| event.control && chars.next().is_none())
        }
    };
    if let Some(c) = character {
        return encode_character(c, event);
    }
    let Base::Key(name) = event.base else { unreachable!("character encoded above") };
    encode_function_key(name, modifier_param(event), mode.application_cursor)
}

/// Encode a mouse report for 1-based cell coordinates `(col, row)` using the
/// terminal's negotiated mouse reporting mode (SGR 1006 or legacy VT200/X10).
#[must_use]
pub(crate) fn encode_mouse(mode: u8, button: u8, col: u16, row: u16, pressed: bool) -> Option<Vec<u8>> {
    if mode & (MOUSE_REPORT_CLICK | MOUSE_DRAG | MOUSE_MOTION) == 0 {
        return None;
    }
    let col = col.max(1);
    let row = row.max(1);
    let is_wheel = (button & 0x40) != 0;
    if is_wheel && !pressed {
        return None;
    }
    if mode & MOUSE_SGR != 0 {
        let suffix = if pressed { 'M' } else { 'm' };
        return Some(format!("\x1b[<{button};{col};{row}{suffix}").into_bytes());
    }
    let col_b = u8::try_from(col).ok().filter(|&c| c <= 223)?;
    let row_b = u8::try_from(row).ok().filter(|&r| r <= 223)?;
    let cb = if pressed { button } else { 3 | (button & 0x1c) };
    Some(vec![0x1b, b'[', b'M', cb.saturating_add(32), col_b + 32, row_b + 32])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(application_cursor: bool) -> TerminalKeyMode {
        TerminalKeyMode { application_cursor, kitty_flags: 0 }
    }
    fn kitty() -> TerminalKeyMode {
        TerminalKeyMode { application_cursor: false, kitty_flags: KITTY_DISAMBIGUATE }
    }
    fn chars(code: i64, app: bool) -> Vec<u8> {
        encode(character_event(code).unwrap(), mode(app)).unwrap()
    }
    fn key(name: &str, app: bool) -> Vec<u8> {
        encode(symbol_event(name), mode(app)).unwrap()
    }

    #[test]
    fn characters_and_function_keys_encode_as_xterm() {
        assert_eq!(chars('a' as i64, false), b"a");
        assert_eq!(chars('λ' as i64, false), "λ".as_bytes());
        assert_eq!(chars(1, false), b"\x01");
        assert_eq!(chars(META | 'x' as i64, false), b"\x1bx");
        assert_eq!(chars(CONTROL | META | 'a' as i64, false), b"\x1b\x01");
        assert!(encode(character_event(CONTROL | '%' as i64).unwrap(), mode(false)).is_err());
        assert!(encode(character_event(SUPER | 'a' as i64).unwrap(), mode(false)).is_err());
        assert_eq!(key("up", false), b"\x1b[A");
        assert_eq!(key("up", true), b"\x1bOA");
        assert_eq!(key("C-up", true), b"\x1b[1;5A");
        assert_eq!(key("C-M-S-left", false), b"\x1b[1;8D");
        assert_eq!(key("f1", false), b"\x1bOP");
        assert_eq!(key("f5", false), b"\x1b[15~");
        assert_eq!(key("S-f12", false), b"\x1b[24;2~");
        assert_eq!(key("prior", false), b"\x1b[5~");
        assert_eq!(key("backtab", false), b"\x1b[Z");
        assert_eq!(key("return", false), b"\r");
        assert_eq!(key("M-backspace", false), b"\x1b\x7f");
        assert_eq!(key("C-m", false), b"\r");
        assert_eq!(key("C-i", false), b"\t");
        assert_eq!(key("C-[", false), b"\x1b");
        assert_eq!(key("C-M-m", false), b"\x1b\r");
        assert_eq!(key("C-S-m", false), b"\r");
        assert!(encode(symbol_event("C-s-m"), mode(false)).is_err());
        assert_eq!(key("tab", false), b"\t");
        assert_eq!(key("C-tab", false), b"\t");
    }

    #[test]
    fn kitty_keyboard_disambiguates_control_and_modified_enter() {
        assert_eq!(encode(symbol_event("escape"), kitty()).unwrap(), b"\x1b[27u");
        assert_eq!(encode(symbol_event("C-i"), kitty()).unwrap(), b"\x1b[105;5u");
        assert_eq!(encode(symbol_event("C-m"), kitty()).unwrap(), b"\x1b[109;5u");
        assert_eq!(encode(symbol_event("S-return"), kitty()).unwrap(), b"\x1b[13;2u");
        assert_eq!(encode(symbol_event("C-tab"), kitty()).unwrap(), b"\x1b[9;5u");
        assert_eq!(encode(symbol_event("backtab"), kitty()).unwrap(), b"\x1b[9;2u");
        assert_eq!(encode(symbol_event("C-backtab"), kitty()).unwrap(), b"\x1b[9;6u");
        assert_eq!(encode(character_event('a' as i64).unwrap(), kitty()).unwrap(), b"a");
        assert_eq!(encode(character_event(1).unwrap(), kitty()).unwrap(), b"\x1b[97;5u");
        assert_eq!(encode_mouse(MOUSE_REPORT_CLICK | MOUSE_SGR, 0, 12, 4, true).unwrap(), b"\x1b[<0;12;4M");
        assert_eq!(encode_mouse(MOUSE_REPORT_CLICK | MOUSE_SGR, 0, 12, 4, false).unwrap(), b"\x1b[<0;12;4m");
        assert_eq!(encode_mouse(MOUSE_REPORT_CLICK, 0, 12, 4, true).unwrap(), vec![0x1b, b'[', b'M', 32, 44, 36]);
        assert_eq!(encode_mouse(MOUSE_REPORT_CLICK, 0, 12, 4, false).unwrap(), vec![0x1b, b'[', b'M', 35, 44, 36]);
        assert!(encode_mouse(0, 0, 12, 4, true).is_none());
    }
}
