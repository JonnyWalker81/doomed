//! GNU string leaves. Representation-preserving reads never borrow heap storage.
use super::*;
use crate::lstring::{char_string, BYTE8_OFFSET, MAX_CHAR};
use crate::prim::leaf::Kind;
use std::result::Result;

fn string_chars(cx: &Leaf<'_>, value: Value) -> Result<Vec<u32>, Fault> {
    Ok(cx.string_view(value)?.chars().collect())
}

/// VALUE's code when it is a character; builds no error.
fn char_code(value: Value) -> Option<u32> {
    value.integer_value()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n <= MAX_CHAR)
}

fn character(value: Value) -> Result<u32, Fault> {
    char_code(value).ok_or_else(|| Fault::Wrong("characterp", value))
}

fn encode_chars(chars: impl IntoIterator<Item = u32>, multibyte: bool) -> crate::data::StrBytes {
    let chars = chars.into_iter();
    let mut bytes = crate::data::StrBytes::with_capacity(chars.size_hint().0);
    for code in chars {
        if multibyte {
            let mut encoded = [0; 5];
            let width = char_string(code, &mut encoded);
            bytes.extend_from_slice(&encoded[..width]);
        } else {
            bytes.push(code as u8);
        }
    }
    bytes
}

fn append_widened(out: &mut Vec<u8>, src: &[u8]) {
    let extra = src.iter().filter(|&&b| b >= 128).count();
    out.reserve(src.len() + extra);
    for &b in src {
        if b < 128 {
            out.push(b);
        } else {
            out.push(0xc0 | ((b >> 6) & 1));
            out.push(0x80 | (b & 0x3f));
        }
    }
}

fn widen_bytes(src: &[u8]) -> (crate::data::StrBytes, bool) {
    if src.is_ascii() {
        return (crate::data::StrBytes::from_slice(src), true);
    }
    let extra = src.iter().filter(|&&b| b >= 128).count();
    let total = src.len() + extra;
    if total <= crate::data::INLINE_BYTES {
        let mut buf = [0u8; crate::data::INLINE_BYTES];
        let mut n = 0;
        for &b in src {
            if b < 128 {
                buf[n] = b;
                n += 1;
            } else {
                buf[n] = 0xc0 | ((b >> 6) & 1);
                buf[n + 1] = 0x80 | (b & 0x3f);
                n += 2;
            }
        }
        return (crate::data::StrBytes::from_slice(&buf[..n]), false);
    }
    let mut out = Vec::with_capacity(total);
    append_widened(&mut out, src);
    (crate::data::StrBytes::Heap(out), false)
}

fn widen_bytes_chunked(cx: &mut Leaf<'_>, value: Value, chars: usize, part: usize) -> Result<(crate::data::StrBytes, bool), Fault> {
    let mut out = Vec::with_capacity(chars);
    let mut ascii = true;
    let mut at = 0;
    cx.quittable(|cx| {
        while at < chars {
            let end = (at + part).min(chars);
            {
                let view = cx.string_ref(value).ok_or_else(|| Fault::Wrong("stringp", value))?;
                let chunk = &view.bytes()[at..end];
                if chunk.is_ascii() {
                    out.extend_from_slice(chunk);
                } else {
                    ascii = false;
                    append_widened(&mut out, chunk);
                }
            }
            at = end;
            if at < chars { cx.native_poll()?; }
        }
        Ok(())
    })?;
    Ok((crate::data::StrBytes::from_vec(out), ascii))
}

fn widen_string(cx: &mut Leaf<'_>, value: Value) -> Out {
    // Bytes converted between two polls; a string of one part never polls.
    const PART: usize = 1 << 14;
    let view = cx.string_ref(value).ok_or_else(|| Fault::Wrong("stringp", value))?;
    if view.is_multibyte() { return Ok(value); }
    let chars = view.bytes().len();
    if chars <= PART {
        let (bytes, utf8) = widen_bytes(view.bytes());
        return Ok(cx.make_multibyte_string(bytes, chars, utf8));
    }
    let (bytes, utf8) = widen_bytes_chunked(cx, value, chars, PART)?;
    Ok(cx.make_multibyte_string(bytes, chars, utf8))
}

defsubr! { name = "string-bytes", gnu = "fns.c:string-bytes", effect = Pure,
fn string_bytes(cx, string: Value) {
    Ok(Value::integer(cx.string_view(string)?.bytes().len() as i64).unwrap())
}}

defsubr! { name = "characterp", gnu = "character.c:characterp", effect = Pure,
fn characterp(_cx, object: Value; optional ignored: Value) {
    let _ = ignored;
    Ok(if char_code(object).is_some() { Value::TRUE } else { Value::NIL })
}}

defsubr! { name = "max-char", gnu = "character.c:max-char", effect = Pure,
fn max_char(_cx; optional unicode: Value) {
    Ok(Value::integer(if unicode == Value::NIL { i64::from(MAX_CHAR) } else { 0x10ffff }).unwrap())
}}

defsubr! { name = "char-to-string", gnu = "editfns.c:char-to-string", effect = Pure,
fn char_to_string(cx, char: Value) {
    let code=character(char)?;
    let multibyte=code>=128;
    let bytes = encode_chars([code], multibyte);
    Ok(cx.make_string(bytes, multibyte))
}}

defsubr! { name = "string-to-multibyte", gnu = "fns.c:string-to-multibyte", effect = Pure,
fn string_to_multibyte(cx, string: Value) {
    widen_string(cx, string)
}}

defsubr! { name = "string-make-multibyte", gnu = "fns.c:string-make-multibyte", effect = Pure,
fn string_make_multibyte(cx, string: Value) {
    if cx.string_ref(string).ok_or_else(|| Fault::Wrong("stringp", string))?.bytes().is_ascii() { return Ok(string); }
    widen_string(cx, string)
}}

defsubr! { name = "string-make-unibyte", gnu = "fns.c:string-make-unibyte", effect = Pure,
fn string_make_unibyte(cx, string: Value) {
    let view = cx.string_view(string)?;
    if !view.is_multibyte() { return Ok(string); }
    let bytes = encode_chars(view.chars(), false);
    Ok(cx.make_string(bytes, false))
}}

defsubr! { name = "unibyte-char-to-multibyte", gnu = "character.c:unibyte-char-to-multibyte", effect = Pure,
fn unibyte_char_to_multibyte(_cx, char: Value) {
    let code = character(char)?;
    if code > 255 { return Err(Fault::Error(format!("Not a unibyte character: {code}"))); }
    Ok(Value::integer(i64::from(if code >= 128 { code + BYTE8_OFFSET } else { code })).unwrap())
}}

defsubr! { name = "multibyte-char-to-unibyte", gnu = "character.c:multibyte-char-to-unibyte", effect = Pure,
fn multibyte_char_to_unibyte(_cx, char: Value) {
    let code = character(char)?;
    let byte = if code < 256 { i64::from(code) }
        else if code >= BYTE8_OFFSET + 128 { i64::from(code - BYTE8_OFFSET) }
        else { -1 };
    Ok(Value::integer(byte).unwrap())
}}

defsubr! { name = "string", gnu = "alloc.c:string", effect = Pure,
fn string(cx; rest args) {
    let mut multibyte = false;
    for &value in args { multibyte |= character(value)? >= 128; }
    let bytes = encode_chars(args.iter().map(|&value| character(value).unwrap_or_else(|_| unreachable!("checked above"))), multibyte);
    Ok(cx.make_string(bytes, multibyte))
}}

defsubr! { name = "make-string", gnu = "alloc.c:make-string", effect = Pure,
fn make_string(cx, length: Value, initial: Value; optional multibyte: Value) {
    // Bytes filled between two polls; a string of one part never polls.
    const PART: usize = 1 << 14;
    let count = length.integer_value().and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| Fault::Wrong("wholenump", length))?;
    let code = character(initial)?;
    let multibyte = multibyte != Value::NIL || code >= 128;
    let unit = encode_chars([code], multibyte);
    let size = count.checked_mul(unit.len())
        .ok_or_else(|| Fault::Error("String overflow".into()))?;
    let mut bytes = if size <= crate::data::INLINE_BYTES { crate::data::StrBytes::new() } else {
        let mut heap = Vec::new();
        heap.try_reserve_exact(size).map_err(|_| Fault::Error("String overflow".into()))?;
        crate::data::StrBytes::Heap(heap)
    };
    let fill = |bytes: &mut crate::data::StrBytes, n: usize| match unit[..] {
        [byte] => bytes.resize(bytes.len() + n, byte),
        _ => for _ in 0..n { bytes.extend_from_slice(&unit); },
    };
    if count <= PART {
        fill(&mut bytes, count);
    } else {
        // Filled a part at a time, polled between: the string is made after.
        cx.quittable(|cx| {
            let mut left = count;
            while left > 0 {
                let part = left.min(PART);
                fill(&mut bytes, part);
                left -= part;
                if left > 0 { cx.native_poll()?; }
            }
            Ok(())
        })?;
    }
    Ok(cx.make_string(bytes, multibyte))
}}

defsubr! { name = "char-equal", gnu = "editfns.c:char-equal", effect = Reads,
fn char_equal(cx, first: Value, second: Value) {
    let first = character(first)?;
    let second = character(second)?;
    let fold = match cx.obarray_lookup("case-fold-search") {
        Some(symbol) => cx.effective_cell(symbol)? != Value::NIL,
        None => false,
    };
    let equal = if first == second { true } else if fold {
        let table = romacs_regex::CaseTranslation::standard();
        table.translate(first) == table.translate(second)
    } else { false };
    Ok(if equal { Value::TRUE } else { Value::NIL })
}}

defsubr! { name = "substring-no-properties", gnu = "fns.c:1619", effect = Pure,
fn substring_no_properties(cx, string: Value; optional from: Value, to: Value) {
    let (len, multibyte) = cx.string_shape(string)?;
    let size = len as i64;
    let index = |value: Value, default| -> Result<i64, Fault> {
        if value == Value::NIL { return Ok(default); }
        let n = value.integer_value().ok_or_else(|| Fault::Wrong("integerp", value))?;
        Ok(if n < 0 { n + size } else { n })
    };
    let start = index(from, 0)?;
    let end = index(to, size)?;
    if !(0 <= start && start <= end && end <= size) {
        return Err(Fault::Range3(string, from, to));
    }
    // GNU's zero-length string allocator canonicalizes empty strings.
    // Preserve that identity when the input is already empty.
    if len == 0 { return Ok(string); }
    // The characters START..END, found through the string's own cursor.
    let tail = cx.string_view_from(string, end as usize)?.bytes.len();
    let rest = cx.string_view_from(string, start as usize)?.bytes;
    let bytes = rest[..rest.len() - tail].to_vec();
    Ok(cx.make_string(bytes, multibyte))
}}

defsubr! { name = "string-equal", gnu = "fns.c:339", effect = Pure,
fn string_equal(cx, first: Value, second: Value) {
    Ok(if cx.string_equal(first, second)? { Value::TRUE } else { Value::NIL })
}}

defsubr! { name = "string-lessp", gnu = "fns.c:559", effect = Pure,
fn string_lessp(cx, first: Value, second: Value) {
    Ok(if cx.string_order(first, second)?.is_lt() { Value::TRUE } else { Value::NIL })
}}

defsubr! { name = "string-to-char", gnu = "editfns.c:176", effect = Pure,
fn string_to_char(cx, string: Value) {
    let chars = string_chars(cx, string)?;
    Ok(Value::integer(i64::from(chars.first().copied().unwrap_or(0))).unwrap())
}}

// GNU length_internal takes an int even though its callers hold EMACS_INT.
// Dotted list tails are deliberately not checked (fns.c:181-193).
fn length_internal(cx: &Leaf<'_>, mut tail: Value, bound: i64) -> Result<i64, Fault> {
    let mut remaining = bound as i32;
    let mut tortoise = tail;
    let mut traversed = 0u64;
    while let Some((_, cdr)) = cx.pair(tail) {
        remaining = remaining.wrapping_sub(1);
        if remaining <= 0 { return Ok(-1); }
        tail = cdr;
        if bound as i32 >= 0xffff {
            if tail == tortoise { return Err(Fault::Circular(tail)); }
            traversed += 1;
            if traversed & 4095 == 0 && traversed.is_power_of_two() { tortoise = tail; }
        }
    }
    Ok(i64::from(remaining))
}

fn sequence_length(cx: &Leaf<'_>, value: Value) -> Result<i64, Fault> {
    if value == Value::NIL { return Ok(0); }
    match cx.kind(value) {
        Kind::String | Kind::Bytes => Ok(cx.string_view(value)?.len() as i64),
        Kind::Vector => Ok(cx.vector_len(value)? as i64),
        _ => Err(Fault::Wrong("sequencep", value)),
    }
}

defsubr! { name = "length<", gnu = "fns.c:196", effect = Pure,
fn length_less(cx, sequence: Value, length: Value) {
    let len = length.integer_value().ok_or_else(|| Fault::Wrong("fixnump", length))?;
    let result = if cx.pair(sequence).is_some() { length_internal(cx, sequence, len)? != -1 }
        else { sequence_length(cx, sequence)? < len };
    Ok(if result { Value::TRUE } else { Value::NIL })
}}

defsubr! { name = "length>", gnu = "fns.c:211", effect = Pure,
fn length_greater(cx, sequence: Value, length: Value) {
    let len = length.integer_value().ok_or_else(|| Fault::Wrong("fixnump", length))?;
    let result = if cx.pair(sequence).is_some() { length_internal(cx, sequence, len + 1)? == -1 }
        else { sequence_length(cx, sequence)? > len };
    Ok(if result { Value::TRUE } else { Value::NIL })
}}

defsubr! { name = "length=", gnu = "fns.c:226", effect = Pure,
fn length_equal(cx, sequence: Value, length: Value) {
    let len = length.integer_value().ok_or_else(|| Fault::Wrong("fixnump", length))?;
    if len < 0 { return Ok(Value::NIL); }
    let result = if cx.pair(sequence).is_some() { length_internal(cx, sequence, len + 1)? == 1 }
        else { sequence_length(cx, sequence)? == len };
    Ok(if result { Value::TRUE } else { Value::NIL })
}}

#[cfg(test)]
mod tests {
    use super::*;
    fn printed(source: &str) -> String {
        let mut vm = Vm::new();
        vm.set_collection_floor(1);
        // GNU supplies ignore; the bare Vm test fixture does not preload subr.el.
        vm.eval_source_raw("(defun ignore (&rest ignored) nil)").unwrap();
        let value = vm.eval_source_raw(&format!("(prin1-to-string (condition-case e {source} (error e)))")).expect("evaluation");
        Leaf::new(&mut vm).string_text(value).unwrap_or_else(|_| panic!("printer string"))
    }
    // GNU lane_emacs: ((2 6 1114112 4194303) (t nil) (nil t 255) (t t)).

    // GNU lane_emacs: ((ignore) (yank-handler (ignore)) "é").
    #[test] fn review_fill_properties() {
        // GNU lane_emacs: (help-echo "tip" face bold); fill preserves plist ordering.
        assert_eq!(printed("(let ((s (copy-sequence \"éé\"))) (put-text-property 0 2 'face 'bold s) (put-text-property 0 2 'help-echo \"tip\" s) (fillarray s 233) (text-properties-at 1 s))"), "(help-echo \"tip\" face bold)");
        let mut uniform_vm = Vm::new();
        let uniform = uniform_vm.eval_source_raw("(let ((s (copy-sequence \"éé\"))) (put-text-property 0 2 'face 'bold s) (fillarray s 233))").unwrap();
        let data::Object::String(uniform) = uniform_vm.object(uniform).unwrap() else { panic!("UTF8 string"); };
        assert_eq!(uniform.properties.runs().count(), 1, "fillarray must preserve uniform property runs, not split stamps per character");
        // GNU lane_emacs: (4 nil nil). clear-string drops properties as it demotes.
        assert_eq!(printed("(let ((s (copy-sequence \"a€\"))) (put-text-property 1 2 'face 'bold s) (clear-string s) (list (length s) (text-properties-at 1 s) (text-properties-at 2 s)))"), "(4 nil nil)");
        let mut vm = Vm::new();
        let value = vm.eval_source_raw("(let ((s (concat \"a\" \"€\"))) (put-text-property 1 2 'yank-handler '(ignore) s) (fillarray s 233))").unwrap();
        let data::Object::String(s) = vm.object(value).unwrap() else { panic!("UTF8 string"); };
        assert!(s.properties.runs().at(1).is_none_or(|(set, _)| set.is_empty()), "fillarray property boundary must move from byte 1 to byte 2");
        assert_eq!(printed("(let ((s (concat \"a\" \"€\"))) (put-text-property 1 2 'yank-handler '(ignore) s) (fillarray s 233) (list (get-text-property 1 'yank-handler s) (text-properties-at 1 s)))"), "((ignore) (yank-handler (ignore)))");
        assert_eq!(printed("(let ((s (concat \"a\" \"€\"))) (put-text-property 1 2 'yank-handler '(ignore) s) (fillarray s 233) (with-temp-buffer (insert-for-yank s) (buffer-string)))"), "\"é\"");
    }
    // GNU lane_emacs: (nil t).
    #[test] fn review_local_case_fold() {
        assert_eq!(printed("(list (with-temp-buffer (make-local-variable 'case-fold-search) (setq case-fold-search nil) (char-equal 97 65)) (char-equal 97 65))"), "(nil t)");
    }
    // GNU lane_emacs: ((wrong-type-argument arrayp nil) (wrong-type-argument arrayp foo)).
    #[test] fn review_fill_predicate() {
        assert_eq!(printed("(list (condition-case e (fillarray nil 97) (error e)) (condition-case e (fillarray 'foo 'bar) (error e)))"), "((wrong-type-argument arrayp nil) (wrong-type-argument arrayp foo))");
    }
    // GNU lane_emacs: hash of a buffer remains equal after garbage-collect => t.
    #[test] fn review_public_hash_gc() {
        let mut vm = Vm::new();
        let b = vm.eval_source_raw("(progn (let ((i 0)) (while (< i 1000) (make-string 100 97) (setq i (1+ i)))) (with-temp-buffer (current-buffer)))").unwrap();
        vm.declare_special_raw("review-buffer", b);
        let shape = "(list (sxhash-equal review-buffer) (sxhash-equal (list review-buffer)) (sxhash-equal (vector review-buffer)))";
        let before = vm.eval_source_raw(shape).unwrap();
        vm.declare_special_raw("review-before", before);
        vm.set_collection_floor(1);
        vm.collect(&mut []);
        let result = vm.eval_source_raw(&format!("(equal review-before {shape})")).unwrap();
        assert_eq!(result, Value::TRUE, "public hash must survive compaction, including opaque leaves");
    }
    #[test] fn str_extended_substring() {
        assert_eq!(printed("(let ((s (substring-no-properties (string 97 1114112 4194303) 1))) (list (length s) (string-bytes s) (aref s 0) (aref s 1)))"), "(2 6 1114112 4194303)");
    }
    #[test] fn str_case_fold_search() {
        assert_eq!(printed("(list (char-equal 65 97) (let ((case-fold-search nil)) (char-equal 65 97)))"), "(t nil)");
    }
    #[test] fn str_make_string_kind() {
        assert_eq!(printed("(list (multibyte-string-p (make-string 1 97)) (multibyte-string-p (make-string 1 97 t)) (aref (make-string 1 255) 0))"), "(nil t 255)");
    }
    #[test] fn str_characterp_ignored_argument() {
        assert_eq!(printed("(list (characterp 256 t) (characterp 4194303 t))"), "(t t)");
    }
    #[test] fn str_substring() {
        assert_eq!(printed("(substring-no-properties \"aλ雪z\" -3 -1)"), "\"λ雪\"");
        assert_eq!(printed("(substring-no-properties \"abc\" -4 nil)"), "(args-out-of-range \"abc\" -4 nil)");
    }
    #[test] fn str_equal() {
        assert_eq!(printed("(string-equal 'hello \"hello\")"), "t");
        assert_eq!(printed("(string-equal nil \"nil\")"), "t");
        assert_eq!(printed("(string-equal \"λ\" \"雪\")"), "nil");
    }
    #[test] fn str_less() {
        assert_eq!(printed("(string-lessp 'abc \"abd\")"), "t");
        assert_eq!(printed("(string-lessp \"雪\" \"λ\")"), "nil");
    }
    #[test] fn str_first() {
        assert_eq!(printed("(string-to-char \"λx\")"), "955");
        assert_eq!(printed("(string-to-char \"\")"), "0");
    }
    #[test] fn str_length_less() {
        assert_eq!(printed("(length< '(1 2) 3)"), "t");
        assert_eq!(printed("(length< '(1 . tail) 2)"), "t");
    }
    #[test] fn str_length_greater() {
        assert_eq!(printed("(length> [1 2] 1)"), "t");
        assert_eq!(printed("(length> \"λ雪\" 2)"), "nil");
    }
    #[test] fn str_length_equal() {
        assert_eq!(printed("(length= \"λ雪\" 2)"), "t");
        assert_eq!(printed("(length= 'bad -1)"), "nil");
    }
}

defsubr! { name = "sxhash", gnu = "fns.c:4166", effect = Pure,
fn sxhash(cx, value: Value) { cx.sxhash_quittable(value) }}
defsubr! { name = "sxhash-equal", gnu = "fns.c:4166", effect = Pure,
fn sxhash_equal(cx, value: Value) { cx.sxhash_quittable(value) }}

defsubr! { name = "sxhash-eq", gnu = "fns.c:5617", effect = Reads,
fn sxhash_eq(cx, value: Value) { cx.sxhash_eq(cx.sympos_bare(value)) }}
// sxhash_eql: numbers `eql' compares by value hash by value, the rest by
// identity.
defsubr! { name = "sxhash-eql", gnu = "fns.c:5627", effect = Reads,
fn sxhash_eql(cx, value: Value) {
    if matches!(cx.kind(value), Kind::Float | Kind::Bignum) { cx.sxhash_quittable(value) } else { cx.sxhash_eq(cx.sympos_bare(value)) }
}}
// The contract is that `equal-including-properties' objects hash alike.
// GNU also mixes each string interval's plist into the hash, which breaks
// that contract for equal plists in another order or split; the `equal'
// hash keeps it, and hash values are never comparable across Emacsen.
defsubr! { name = "sxhash-equal-including-properties", gnu = "fns.c:5649", effect = Pure,
fn sxhash_equal_including_properties(cx, value: Value) { cx.sxhash_quittable(value) }}
defsubr! { name = "fillarray", gnu = "fns.c:3308", effect = MutatesArgs,
fn fillarray(cx, array: Value, item: Value) {
    if cx.kind(array) == Kind::Vector {
        let n=cx.vector_len(array)?;
        for i in 0..n { cx.vector_set(array,Value::integer(i as i64).unwrap(),item)?; }
        Ok(array)
    } else if cx.kind(array) == Kind::BoolVector {
        let mut bits = cx.bool_vector(array)?;
        bits.bytes.fill(if item == Value::NIL { 0 } else { u8::MAX });
        bits.mask_padding();
        cx.bool_vector_store(array, bits)?;
        Ok(array)
    } else if matches!(cx.kind(array), Kind::String | Kind::Bytes) {
        cx.fill_string(array,character(item)?)
    } else if cx.kind(array) == Kind::CharTable {
        // Every character and the default, as set-char-table-range's t and
        // nil ranges write them; GNU's own loop leaves its ASCII cache
        // stale (VM2-FILLARRAY1).
        cx.set_char_table_range(array, Value::TRUE, item)?;
        cx.set_char_table_range(array, Value::NIL, item)?;
        Ok(array)
    } else { Err(Fault::Wrong("arrayp", array)) }
}}

defsubr! { name = "clear-string", gnu = "fns.c:3364", effect = MutatesArgs,
fn clear_string(cx, string: Value) { cx.clear_string(string) }}

defsubr! { name = "byte-to-string", gnu = "editfns.c:164", effect = Pure,
fn byte_to_string(cx, byte: Value) {
    let b = byte.integer_value().ok_or_else(|| Fault::Wrong("fixnump", byte))?;
    let b = u8::try_from(b).map_err(|_| Fault::Error("Invalid byte".into()))?;
    Ok(cx.make_string(vec![b], false))
}}

/// get-byte's value of C, a character of multibyte text: its byte if it
/// is ASCII or a raw byte, else GNU's error.
fn byte_of_char(c: i64) -> Out {
    let raw = i64::from(crate::lstring::BYTE8_OFFSET);
    if (0..0x80).contains(&c) { Ok(Value::integer(c).unwrap()) }
    else if (raw + 0x80..=raw + 0xff).contains(&c) { Ok(Value::integer(c - raw).unwrap()) }
    else { Err(Fault::Error(format!("Not an ASCII nor an 8-bit character: {c}"))) }
}

fn args_out_of_range(cx: &mut Leaf<'_>, items: &[Value]) -> Fault {
    let data = items.iter().rev().fold(Value::NIL, |list, &v| cx.cons(v, list));
    Fault::Signal(cx.intern("args-out-of-range"), data)
}

// character.c:898: the byte of the character at POSITION (point) of the
// current buffer, or at index POSITION (0) of STRING. Unibyte text gives
// its byte; multibyte text an ASCII or raw-byte character's.
defsubr! { name = "get-byte", gnu = "character.c:898", effect = Reads,
fn get_byte(cx; optional position: Value, string: Value) -> Step {
    if string != Value::NIL {
        let (len, multibyte) = cx.string_shape(string)?;
        let index = if position == Value::NIL { 0 } else {
            let n = position.integer_value().filter(|n| *n >= 0).ok_or_else(|| Fault::Wrong("wholenump", position))?;
            if n as usize >= len { return Err(args_out_of_range(cx, &[string, position])); }
            n as usize
        };
        // GNU reads the terminating NUL of an empty string.
        let Some(c) = cx.string_char(string, index)? else { return Ok(Step::Done(Value::integer(0).unwrap())) };
        if !multibyte { return Ok(Step::Done(Value::integer(i64::from(c)).unwrap())); }
        return byte_of_char(i64::from(c)).map(Step::Done);
    }
    let (point, begv, zv) = cx.point_extent()?;
    if position == Value::NIL && point == zv {
        // PT_ADDR past a narrowing reads the text after it, at the true end
        // the terminating NUL.
        let buffer = cx.current_buffer()?;
        let Ok(next) = cx.buffer_region_text(buffer, point, point + 1) else { return Ok(Step::Done(Value::integer(0).unwrap())) };
        let view = cx.string_view(next)?;
        let byte = match (view.is_multibyte(), view.chars().next()) {
            (_, None) => Ok(Value::integer(0).unwrap()),
            (false, Some(_)) => Ok(Value::integer(i64::from(view.bytes()[0])).unwrap()),
            (true, Some(c)) => byte_of_char(i64::from(c)),
        };
        return byte.map(Step::Done);
    }
    let at = if position == Value::NIL { point } else {
        let n = match (position.integer_value(), cx.marker_position(position)) {
            (Some(n), _) => n,
            (None, Some(Some(n))) => n,
            (None, Some(None)) => return Err(Fault::Error("Marker does not point anywhere".into())),
            (None, None) => match cx.bigint_value(position) {
                // fix_position clips a bignum to the fixnum range.
                Some(n) if n.sign() == num_bigint::Sign::Minus => i64::MIN,
                Some(_) => i64::MAX,
                None => return Err(Fault::Wrong("integer-or-marker-p", position)),
            },
        };
        if !(begv <= n && n < zv) { return Err(args_out_of_range(cx, &[position, Value::integer(begv).unwrap(), Value::integer(zv).unwrap()])); }
        n
    };
    let f = cx.intern("char-after");
    Ok(Step::Call { f, args: vec![Value::integer(at).unwrap()], then: got_byte, saved: vec![] })
}}

fn got_byte(cx: &mut Leaf<'_>, c: Value, _: &[Value]) -> Next {
    let Some(c) = c.integer_value() else { return Ok(Step::Done(Value::integer(0).unwrap())) };
    if !cx.buffer_multibyte()? { return Ok(Step::Done(Value::integer(c).unwrap())); }
    byte_of_char(c).map(Step::Done)
}

#[cfg(test)]
mod widen_tests {
    use crate::Vm;

    #[test]
    fn string_to_multibyte_covers_ascii_raw_bytes_and_chunk_edges() {
        let mut vm = Vm::new();
        let form = r#"(let* ((all (make-string 256 0))
                             (i 0)
                             (_ (while (< i 256) (aset all i i) (setq i (1+ i))))
                             (wide (string-to-multibyte all))
                             (short-raw (string-to-multibyte (unibyte-string ?a 128 191 192 255 ?z)))
                             (already (string-to-multibyte "abc"))
                             (chunk-ascii (string-to-multibyte (string-to-unibyte (make-string 20000 ?a))))
                             (u20k (let ((u (make-string 20000 0))) (fillarray u 200) u))
                             (chunk-raw (string-to-multibyte u20k))
                             (edge (string-to-multibyte (concat (string-to-unibyte (make-string 16384 ?x)) (unibyte-string 255)))))
                        (list
                         (multibyte-string-p (string-to-multibyte ""))
                         (eq already (string-to-multibyte already))
                         (multibyte-string-p wide)
                         (length wide)
                         (string-bytes wide)
                         (aref wide 0)
                         (aref wide 127)
                         (aref wide 128)
                         (aref wide 191)
                         (aref wide 192)
                         (aref wide 255)
                         (append short-raw nil)
                         (list (multibyte-string-p chunk-ascii) (length chunk-ascii) (string-bytes chunk-ascii))
                         (list (multibyte-string-p chunk-raw) (length chunk-raw) (string-bytes chunk-raw) (aref chunk-raw 19999))
                         (list (multibyte-string-p edge) (length edge) (string-bytes edge) (aref edge 16384))))"#;
        let out = vm.eval_source(form).unwrap().display().unwrap();
        assert_eq!(
            out,
            "(t t t 256 384 0 127 4194176 4194239 4194240 4194303 (97 4194176 4194239 4194240 4194303 122) (t 20000 20000) (t 20000 40000 4194248) (t 16385 16386 4194303))"
        );
    }

    #[test]
    fn string_make_multibyte_keeps_ascii_and_multibyte_unchanged() {
        let mut vm = Vm::new();
        let form = r#"(let* ((a (string-to-unibyte "hello"))
                             (m (string-to-multibyte "hello"))
                             (u (unibyte-string ?a 255)))
                        (list (eq a (string-make-multibyte a))
                              (eq m (string-make-multibyte m))
                              (multibyte-string-p (string-make-multibyte u))
                              (append (string-make-multibyte u) nil)))"#;
        assert_eq!(vm.eval_source(form).unwrap().display().unwrap(), "(t t t (97 4194303))");
    }
}
