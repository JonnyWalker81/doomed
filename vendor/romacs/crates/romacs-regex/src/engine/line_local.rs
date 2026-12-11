//! Whether a compiled pattern matches within one line by characters
//! alone: the certification a host's line commands ask before they plan a
//! whole region's matches in one pass over unchanged text.

use crate::engine::class::posix_class_bits_may_match_newline;
use crate::engine::opcode::{RegexOp, opcode_len};
use crate::engine::pattern::CompiledPattern;

/// The ASCII newline, as a charset's bitmap holds it.
const NEWLINE: usize = b'\n' as usize;

/// Whether no match of PATTERN can hold a newline and none reads anything
/// but the text's characters: no syntax or category, no point (`\=`), no
/// backreference. `^`, `$`, `` \` `` and `\'` read only their neighbours
/// and the text's ends. An opcode this does not know is refused.
pub fn pattern_is_line_local(pattern: &CompiledPattern) -> bool {
    if pattern.reads_lookup() || pattern.posix {
        return false;
    }
    let code = &pattern.buffer;
    let mut pc = 0;
    while pc < code.len() {
        let (Some(op), Some(len)) = (RegexOp::from_byte(code[pc]), opcode_len(code, pc)) else {
            return false;
        };
        if !op_is_line_local(pattern, op, pc, len) {
            return false;
        }
        pc += len;
    }
    true
}

/// Whether OP, LEN bytes at PC of PATTERN's bytecode, keeps a match on
/// its line and reads only characters.
fn op_is_line_local(pattern: &CompiledPattern, op: RegexOp, pc: usize, len: usize) -> bool {
    use RegexOp::*;
    let code = &pattern.buffer;
    match op {
        NoOp | Succeed | AnyChar | BegLine | EndLine | BegBuf | EndBuf | StartMemory | StopMemory
        | Jump | OnFailureJump | OnFailureKeepStringJump | OnFailureJumpLoop
        | OnFailureJumpNastyloop | OnFailureJumpSmart | SucceedN | JumpN | SetNumberAt => true,
        Exactn => !code[pc + 2..pc + len].contains(&b'\n'),
        Charset | CharsetNot => {
            let bitmap = &code[pc + 2..pc + len];
            let newline = bitmap.get(NEWLINE / 8).is_some_and(|byte| byte >> (NEWLINE % 8) & 1 != 0);
            let classes = pattern.charset_class_bits.get(&pc).copied().unwrap_or(0);
            if op == Charset { !newline && !posix_class_bits_may_match_newline(classes) } else { newline }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::pattern_is_line_local;
    use crate::engine::compile::regex_compile;

    fn certified(source: &str, fold: bool) -> bool {
        pattern_is_line_local(&regex_compile(source, false, fold).unwrap())
    }

    #[test]
    fn characters_anchors_and_loops_are_line_local() {
        for source in ["[a-z]", "^[ \t]*$", "\\`a", "\\'", "^$", "x*", "a\\|B", "é", "[^x\n]", "\\(a\\)\\|b",
                       "[[:alpha:]]+", "[[:blank:]]*$", ".", "a\\{2,3\\}", "a+?"] {
            assert!(certified(source, false), "{source:?}");
            assert!(certified(source, true), "{source:?} folded");
        }
    }

    #[test]
    fn a_newline_syntax_point_or_backreference_is_not() {
        for source in ["x\n", "[^x]", "[\n]", "[\t-\r]", "[[:space:]]", "[[:cntrl:]]", "[[:ascii:]]",
                       "[^[:alpha:]]", "\\w", "\\sw", "\\<a", "\\_<a", "\\ba", "a\\=", "\\(a\\)\\1", "\\ca"] {
            assert!(!certified(source, false), "{source:?}");
        }
    }
}
