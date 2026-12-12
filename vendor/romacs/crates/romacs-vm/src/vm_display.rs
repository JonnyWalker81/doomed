//! Human-readable formatting of VM values (`Vm::display`).
use crate::{Result, Value, Vm, data, numbers, prim};

impl Vm {
    /// Declare that this embedder renders the echo area: printing to `t`
    /// in an interactive session then goes there, as GNU's does on a
    /// terminal (print.c PRINTPREPARE), not to standard output.
    pub fn set_echo_area_host(&mut self, rendered: bool) {
        let slot = self.slot(prim::ECHO_AREA_HOST);
        self.set_var(slot, if rendered { Value::TRUE } else { Value::NIL });
    }

    /// The echo area's message for `current-message`, as an embedder that
    /// renders the echo area itself shows or clears it.
    pub fn set_echo_area_message(&mut self, text: Option<&str>) {
        let value = text.map_or(Value::NIL, |t| self.make_lisp_string(t.as_bytes().to_vec(), !t.is_ascii()));
        let slot = self.slot(prim::ECHO_AREA_MESSAGE);
        self.set_var(slot, value);
    }

    /// Whether the echo area shows a message for `current-message'.
    pub fn echo_area_message_shown(&mut self) -> bool {
        let slot = self.slot(prim::ECHO_AREA_MESSAGE);
        self.var(slot) != Value::NIL
    }

    pub(crate) fn display(&self, v: Value) -> Result<String> {
        self.display_depth(v, 0)
    }

    // SMELL(long-function): an arm for each Object variant, each kind one decision a reader checks in place.
    pub(crate) fn display_depth(&self, v: Value, depth: usize) -> Result<String> {
        if depth > 100 {
            return Err("display depth exceeded".into());
        }
        if v != Value::NIL && v.tag() == 0 {
            return match self.object(v)? {
                data::Object::Float(n) => Ok(numbers::print_float(*n)),
                data::Object::Bignum(n) => Ok(n.to_string()),
                data::Object::BoolVector(v) => Ok(v.printed()),
                data::Object::String(s) => serde_json::to_string(s.as_str()).map_err(|e| e.to_string()),
                data::Object::RawString(s) if !s.is_multibyte() => Ok(format!(
                    "#u8({})",
                    s.bytes().iter().map(u8::to_string).collect::<Vec<_>>().join(" ")
                )),
                data::Object::RawString(_) => Err("not-unicode-string: JSON display".into()),
                data::Object::Buffer(_) => Ok("#<buffer>".into()),
                data::Object::Window(w) => Ok(format!("#<window {}>", w.id)),
                data::Object::Frame(_) => Ok("#<frame initial>".into()),
                data::Object::Terminal(_) => Ok("#<terminal initial>".into()),
                data::Object::WindowConfiguration(_) => Ok("#<window-configuration>".into()),
                data::Object::Sqlite(h) => Ok(h.describe()),
                data::Object::Module(n) => Ok(n.describe()),
                data::Object::Treesit(t) => Ok(crate::treesit::describe(self, t)),
                // print.c PVEC_FINALIZER.
                data::Object::Finalizer(function) => Ok(if *function == Value::NIL { "#<finalizer used>" } else { "#<finalizer>" }.into()),
                data::Object::Backing(b) => Ok(format!("#<frozen-backing {} bytes>", b.len())),
                data::Object::SymbolWithPos(symbol, pos) => Ok(format!("#<symbol {} at {}>", self.display_depth(*symbol, depth + 1)?, self.display_depth(*pos, depth + 1)?)),
                data::Object::FileChunks(_) => Err("private file chunks".into()),
                data::Object::Process(p) => Ok(format!("#<process {}>", self.process_name_text(p))),
                data::Object::Marker(_) => Ok(self.marker_text(v, false).unwrap_or_else(|| "#<marker>".into())),
                data::Object::Overlay(_) => Ok("#<overlay>".into()),
                data::Object::ByteBuffer(_) => Ok("#<byte-buffer>".into()),
                data::Object::SyntaxTable(_) => Ok("#<syntax-table>".into()),
                data::Object::CharTable(_) => Ok("#<char-table>".into()),
                data::Object::SubCharTable(_) => Ok("#<sub-char-table>".into()),
                data::Object::HashTable(t) => self.display_table(t, depth),
                data::Object::Obarray(t) => Ok(format!("#<obarray n={}>", self.obarray_count(t))),
                data::Object::Free => Err("invalid object reference".into()),
                data::Object::Bytes(v) => Ok(format!(
                    "#u8({})",
                    v.iter().map(u8::to_string).collect::<Vec<_>>().join(" ")
                )),
                object @ (data::Object::Vector(values) | data::Object::Record(values)) => Ok(format!(
                    "{}{}{}",
                    if matches!(object, data::Object::Record(_)) { "#s(" } else { "[" },
                    values
                        .iter()
                        .map(|&v| self.display_depth(v, depth + 1))
                        .collect::<Result<Vec<_>>>()?
                        .join(" "),
                    if matches!(object, data::Object::Record(_)) { ")" } else { "]" }
                )),
            };
        }
        if v.tag() == 3 {
            let mut tail = v;
            let mut parts = Vec::new();
            while tail.tag() == 3 {
                // Mapped conses are not in self.conses, and the limit must count
                // the image too or a purely mapped list looks circular.
                let pair = if Self::image_value(tail) {
                    self.cons_pair(tail)?
                } else {
                    *self
                        .conses
                        .get(tail.index(3)?)
                        .ok_or("invalid cons reference")?
                };
                parts.push(self.display_depth(pair.0, depth + 1)?);
                tail = pair.1;
                if parts.len() > self.list_limit() {
                    return Err("circular list".into());
                }
            }
            if tail != Value::NIL {
                parts.push(format!(". {}", self.display_depth(tail, depth + 1)?));
            }
            return Ok(format!("({})", parts.join(" ")));
        }
        if v == Value::NIL {
            Ok("nil".into())
        } else if v == Value::TRUE {
            Ok("t".into())
        } else if v.tag() == 1 {
            Ok(v.as_integer()?.to_string())
        } else if v.tag() == 4 {
            self.closures.get(v.index(4)?).ok_or("invalid closure reference")?;
            Ok("#<interpreted-function>".into())
        } else if v.tag() == 6 {
            let name = prim::name(v).ok_or("invalid primitive")?;
            Ok(format!("#<subr {name}>"))
        } else if v.tag() == 7 && v != Value::UNBOUND {
            let slot = v.index(7)? - 1;
            self.symbol_names
                .get(slot)
                .cloned()
                .ok_or_else(|| "invalid symbol".into())
        } else {
            Err("S0 CLI prints only integer/boolean/symbol results".into())
        }
    }
}
