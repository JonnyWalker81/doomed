//! Legacy `Primitive`-enum dispatcher (`Vm::primitive`).
//! New primitives are declared with `defsubr!` in `crates/romacs-vm/src/prims/`.
use crate::{Primitive, Result, Value, Vm, char_table, data, hash, prim, regexp, tails};

impl Vm {
    // SMELL(long-function): an arm for each Object variant, each kind one decision a reader checks in place.
    #[inline(never)]
    pub(crate) fn primitive(&mut self, p: Primitive, start: usize, n: usize) -> Result<Value> {
        use Primitive::*;
        if matches!(p, ClosureMetadata | ClosureDocument | MakeInterpretedClosure) { return self.interpreted_closure_primitive(p, start, n); }
        if p == TempBuffer { return self.eval_buffer_primitive(p, start, n); }
        if matches!(p, DeepEqual | Min | Append) { return self.eval_data_primitive(p, start, n); }
        if matches!(p, GetBuffer | SwitchToBuffer | EmacsLispMode | MenuBarMode | ForceModeLineUpdate | LocateLibrary | Daemonp | DaemonInitialized) { return self.eval_buffer_primitive(p, start, n); }
        if (p as usize) >= SymbolValue as usize {
            return self.variable_primitive(p, start, n);
        }
        if matches!(p, MakeObsolete | MakeObsoleteVariable | SetAdvertisedCallingConvention) {
            return self.metadata_primitive(p, start, n);
        }
        if (p as usize) >= DefineKey as usize {
            return self.keymap_primitive(p, start, n);
        }
        if matches!(p, Consp | CarSafe | Symbolp | Integerp | Fixnump | Bignump) {
            return self.surface_primitive(p, start, n);
        }
        if regexp::is_regexp_primitive(p) {
            return self.regexp_primitive_result(p, start, n);
        }
        if hash::is_hash_primitive(p) {
            return self.hash_primitive_result(p, start, n);
        }
        if matches!(
            p,
            KillNew
                | CurrentKill
                | YankPart
                | YankFinalize
                | YankPropertyRun
                | YankFontLockFace
                | YankCategory
                | InsertInherit
                | Get
                | Put
                | RawPropertiesAt
                | GetProperty
                | GetCharProperty
                | BufferSubstring
        ) {
            return self.annotation_primitive(p, start, n);
        }
        if matches!(
            p,
            Car | Cdr | Null | Eq | Memq | Assq | Nth | Setcar | Setcdr
        ) {
            return self.traversal_primitive(p, start, n);
        }
        if matches!(p, Add | Sub | Mul | Div | Abs | Less | Equal | Inc | Dec) {
            return self.numeric_primitive(p, start, n);
        }
        if matches!(p, CacheStats | CacheClear | CacheEntries) {
            return self.cache_primitive(p, n);
        }
        // The other loader primitives are lent from the engine (`loader_body`).
        if matches!(p, Provide | Featurep) {
            let args = self.mutator.stack[start..start + n].to_vec();
            return self.feature_primitive(p, &args);
        }
        if matches!(p, Load | Require | Eval | Macroexpand | AutoloadDoLoad | ReadHostEvent | FormatModeLine | EvalToplevel) {
            return Err("a loader primitive is lent from its engine (`loader_body`), never called here".into());
        }
        if p == Message {
            // The echo area holds the last message; (message nil) clears it.
            let echo = self.slot(prim::ECHO_AREA_MESSAGE);
            if n >= 1 && self.mutator.stack[start] == Value::NIL {
                self.set_var(echo, Value::NIL);
                return Ok(Value::NIL);
            }
            let value = self.format_string(start, n)?;
            self.set_var(echo, value);
            // GNU writes the bytes it formatted: a unibyte string's as they
            // are, a raw-byte character as its byte.
            let view = self.str_view(value).ok_or("message: format made no string")?;
            let mut line = Vec::with_capacity(view.bytes().len() + 1);
            if view.is_multibyte() {
                for code in view.chars() {
                    match char::from_u32(code) {
                        Some(c) => line.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
                        None => line.push(code as u8),
                    }
                }
            } else {
                line.extend_from_slice(view.bytes());
            }
            line.push(b'\n');
            // HOST(escape): stdout and stderr are sends another process reads
            let _ = std::io::Write::write_all(&mut std::io::stderr().lock(), &line);
            return Ok(value);
        }
        if p == Fset || (List as usize..=Memq as usize).contains(&(p as usize)) {
            return self.bootstrap_primitive(p, start, n);
        }
        if p == ProcessLines {
            return self.process_lines(start, n);
        }
        if p == Format {
            return self.format_polled(start, n);
        }
        if matches!(
            p,
            Vector | Aref | Aset | CopySequence | Assq | Setcar | Setcdr
        ) {
            return self.data_primitive(p, start, n);
        }
        if (p as usize) >= Primitive::DisplayDefineFace as usize {
            return self.display_primitive(p, start, n);
        }
        if (p as usize) >= Primitive::Insert as usize {
            return self.buffer_primitive(p, start, n);
        }
        let a = &self.mutator.stack[start..start + n];
        let arity = match p {
            Inc | Dec | Car | Cdr | Length | Nreverse => Some(1),
            Cons => Some(2),
            _ => None,
        };
        if arity.is_some_and(|arity| n != arity) || matches!(p, Sub | Less | Equal) && n == 0 {
            return Err("wrong primitive arity".into());
        }
        match p {
            Cons => {
                Ok(self.alloc_cons(a[0], a[1]))
            }
            Length if a[0].tag() == 4 => Value::integer(self.closure_length(a[0])? as i64),
            Length => {
                if a[0] != Value::NIL && a[0].tag() == 0 {
                    // Heap and frozen strings/vectors and byte strings. Text
                    // counts scalars; byte strings count octets. Buffers are
                    // not sequences.
                    return Value::integer(match self.object(a[0])? {
                        data::Object::String(s) | data::Object::RawString(s) => s.len(),
                        data::Object::Vector(v) | data::Object::Record(v) => v.len(),
                        data::Object::BoolVector(v) => v.len,
                        data::Object::CharTable(_) => char_table::CharTable::LEN,
                        data::Object::Bytes(v) => v.len(),
                        data::Object::SubCharTable(_)
                        | data::Object::Float(_)
                        | data::Object::Bignum(_)
                        | data::Object::Buffer(_)
                        | data::Object::ByteBuffer(_)
                        | data::Object::Marker(_)
                        | data::Object::Overlay(_)
                        | data::Object::SyntaxTable(_)
                        | data::Object::Window(_)
                        | data::Object::Obarray(_)
                        | data::Object::Free
                        | data::Object::Frame(_)
                        | data::Object::Terminal(_)
                        | data::Object::WindowConfiguration(_)
                        | data::Object::Sqlite(_)
                        | data::Object::Module(_)
                        | data::Object::Treesit(_)
                        | data::Object::Finalizer(_) | data::Object::SymbolWithPos(..)
                        | data::Object::Backing(_)
                        | data::Object::FileChunks(_)
                        | data::Object::Process(_)
                        | data::Object::HashTable(_) => {
                            return Err("sequence required".into());
                        }
                    } as i64);
                }
                // fns.c list_length: GNU's FOR_EACH_TAIL; data.rs maps the
                // failure to GNU's condition (tails.rs core_condition).
                match self.gnu_tails(a[0]) {
                    tails::TailEnd::Proper(len) => Value::integer(len as i64),
                    tails::TailEnd::Dotted(_) => Err("list required".into()),
                    tails::TailEnd::Circular(_) => Err("circular list".into()),
                }
            }
            Nreverse => self.core_nreverse::<false>(a[0]),
            _ => Err("primitive requires executor adapter".into()),
        }
    }
}
