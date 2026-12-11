//! Conditions as GNU keeps them: `error-conditions` and `error-message` on
//! the symbol's own plist (eval.c:1978, subr.el:554). A built-in's go there
//! the first time anything could see them, so a VM starts with no Lisp
//! objects. `signal` reads the list once; a search holds it.
use super::*;
#[path = "conditions_builtin.rs"]
mod builtins;

#[derive(Debug)]
pub(super) struct Fault {
    condition: &'static str,
    values: Vec<Value>,
}
impl Fault {
    fn wrong(predicate: Value, value: Value) -> Self {
        Self {
            condition: "wrong-type-argument",
            values: vec![predicate, value],
        }
    }
}
type Checked<T> = std::result::Result<T, Fault>;

/// Romacs's own built-in conditions, beside GNU's catalog (`builtins`):
/// name, ancestry and message.
const ROMACS_BUILTINS: &[(&str, &[&str], &str)] = &[
    ("not-unicode-string", &["not-unicode-string", "error"], "String is not Unicode text"),
];

/// Every built-in condition: Romacs's own, then GNU's.
fn all_builtins() -> impl Iterator<Item = &'static (&'static str, &'static [&'static str], &'static str)> {
    ROMACS_BUILTINS.iter().chain(builtins::BUILTINS)
}

impl Vm {
    fn intern_symbol(&mut self, name: &str) -> Value {
        match name {
            "nil" => Value::NIL,
            "t" => Value::TRUE,
            _ => Value::reference(self.slot(name) + 1, 7),
        }
    }
    fn symbolp(&mut self, v: Value) -> Checked<Value> {
        if v == Value::NIL || v == Value::TRUE || v.tag() == 7 && v != Value::UNBOUND { Ok(v) }
        else { Err(Fault::wrong(self.intern_symbol("symbolp"), v)) }
    }
    /// The built-in conditions, each pending on its symbol's slot until
    /// observed (`observe_condition`).
    pub(super) fn initialize_conditions(&mut self) {
        for &(name, ancestors, _) in all_builtins() {
            let symbol = self.intern_symbol(name);
            ancestors.iter().for_each(|name| { self.intern_symbol(name); });
            let slot = symbol.index(7).expect("a built-in condition is a symbol") - 1;
            self.slots.startup_slot_mut(slot).condition_pending = true;
        }
    }
    /// SYMBOL's plist as anything may see it: a pending built-in condition's
    /// properties put ahead of what it holds, as if put when the VM started.
    /// A plain slot write, as GNU's own startup puts are no Lisp write.
    pub(super) fn observe_condition(&mut self, symbol: Value) {
        let Some(slot) = self.plist_owner(symbol).ok().flatten().filter(|&slot| self.slots[slot].condition_pending) else { return };
        self.slots.startup_slot_mut(slot).condition_pending = false;
        let name = self.symbol_names[slot].clone();
        let Some(&(_, ancestors, text)) = all_builtins().find(|(builtin, _, _)| *builtin == name) else { return };
        let ancestors: Vec<Value> = ancestors.iter().map(|name| self.intern_symbol(name)).collect();
        let conditions = self.list_value(&ancestors);
        let message = self.allocate_object(data::Object::String(Box::new(data::LispString::new(text))));
        let (conditions_key, message_key) = (self.known_symbol(Known::ErrorConditions), self.known_symbol(Known::ErrorMessage));
        let rest = self.slots[slot].plist;
        let rest = self.alloc_cons(message, rest);
        let rest = self.alloc_cons(message_key, rest);
        let rest = self.alloc_cons(conditions, rest);
        let plist = self.alloc_cons(conditions_key, rest);
        self.slots.startup_slot_mut(slot).plist = plist;
    }
    /// SYMBOL's `error-conditions`, then its `error-message` unless None.
    fn put_condition(&mut self, symbol: Value, conditions: Value, message: Option<Value>) -> Checked<()> {
        let key = self.known_symbol(Known::ErrorConditions);
        self.put_plist(symbol, key, conditions)?;
        if let Some(message) = message {
            let key = self.known_symbol(Known::ErrorMessage);
            self.put_plist(symbol, key, message)?;
        }
        Ok(())
    }
    fn put_plist(&mut self, symbol: Value, key: Value, value: Value) -> Checked<Value> {
        self.put_symbol_property_checked(symbol, key, value).map_err(|fault| match fault {
            annotations::PlistFault::Symbol(v) => Fault::wrong(self.intern_symbol("symbolp"), v),
            annotations::PlistFault::Plistp(v) => Fault::wrong(self.intern_symbol("plistp"), v),
            annotations::PlistFault::Circular(v) => Fault { condition: "circular-list", values: vec![v] },
        })
    }
    /// CONDITION's property KEY, nil for a non-symbol.
    fn condition_property(&mut self, condition: Value, key: Known) -> Value {
        self.observe_condition(condition);
        let key = self.known_symbol(key);
        self.symbol_property(condition, key).unwrap_or(Value::NIL)
    }
    /// The list a handler search for CONDITION holds: its `error-conditions`,
    /// or `(error)` for a symbol with none, as GNU signals an undefined
    /// condition through `error`.
    pub(super) fn signal_conditions(&mut self, condition: Value) -> Value {
        if self.symbolp(condition).is_err() { return Value::NIL; }
        let conditions = self.condition_property(condition, Known::ErrorConditions);
        if conditions != Value::NIL { return conditions; }
        let error = self.known_symbol(Known::Error);
        self.list_value(&[error])
    }
    /// Whether a handler for CHOICE catches CONDITION.
    pub(super) fn condition_matches(&mut self, condition: Value, choice: Value) -> bool {
        if choice == Value::TRUE { return true; }
        if self.symbolp(condition).is_err() || self.symbolp(choice).is_err() { return false; }
        let conditions = self.condition_property(condition, Known::ErrorConditions);
        if conditions == Value::NIL { return choice == self.known_symbol(Known::Error); }
        threaded::conditions_member(self, choice, conditions)
    }
    pub(super) fn condition_call(
        &mut self,
        p: Primitive,
        start: usize,
        n: usize,
        error: &mut Option<String>,
        signal: &mut Option<(Value, Value)>,
    ) -> Option<Value> {
        match self.condition_primitive(p, start, n) {
            Ok(v) => Some(v),
            Err(fault) => {
                let condition = self.intern_symbol(fault.condition);
                let data = self.list_value(&fault.values);
                *signal = Some((condition, data));
                *error = Some(fault.condition.into());
                None
            }
        }
    }
    fn condition_primitive(&mut self, p: Primitive, start: usize, n: usize) -> Checked<Value> {
        use Primitive::*;
        let valid = match p {
            DefineError => (2..=3).contains(&n),
            Get => n == 2,
            Put => n == 3,
            ErrorMessage => n == 1,
            _ => unreachable!(),
        };
        if !valid {
            return Err(Fault {
                condition: "wrong-number-of-arguments",
                values: vec![
                    Value::reference(p as usize, 6),
                    Value::integer(n as i64).unwrap(),
                ],
            });
        }
        let x = self.mutator.stack[start];
        if p == ErrorMessage {
            return self.error_message(x);
        }
        self.symbolp(x)?;
        self.observe_condition(x);
        let y = self.mutator.stack[start + 1];
        if p == Get {
            if self.tracking.is_some() {
                self.tracked_property(x, Some(y), world::Access::Read, None);
            }
            return Ok(self.symbol_property(x, y).expect("checked symbol"));
        }
        if p == Put {
            let value = self.mutator.stack[start + 2];
            return self.put_plist(x, y, value);
        }
        let parents = if n == 2 || self.mutator.stack[start + 2] == Value::NIL {
            self.intern_symbol("error")
        } else {
            self.mutator.stack[start + 2]
        };
        self.define_condition(x, y, parents)
    }
    /// GNU `define-error` (subr.el:554): NAME's conditions, itself first and
    /// then each parent's, once each; its message unless nil.
    fn define_condition(&mut self, name: Value, message: Value, parents: Value) -> Checked<Value> {
        let mut ancestors = vec![name];
        let parent_list = parents.tag() == 3;
        let parents = if parent_list {
            self.list_values(parents)
                .map_err(|_| Fault::wrong(self.intern_symbol("listp"), parents))?
        } else {
            vec![parents]
        };
        for parent in parents {
            self.symbolp(parent)?;
            let inherited = self.condition_property(parent, Known::ErrorConditions);
            let inherited = if inherited == Value::NIL {
                if parent_list {
                    let name = self.display(parent).unwrap_or_default();
                    let message = self.allocate_object(data::Object::String(Box::new(
                        data::LispString::new(&format!("Unknown signal ‘{name}’")),
                    )));
                    return Err(Fault {
                        condition: "error",
                        values: vec![message],
                    });
                }
                vec![parent]
            } else {
                let mut inherited = self.list_values(inherited)
                    .map_err(|_| Fault::wrong(self.intern_symbol("listp"), inherited))?;
                inherited.insert(0, parent);
                inherited
            };
            for ancestor in inherited {
                if !ancestors.contains(&ancestor) {
                    ancestors.push(ancestor);
                }
            }
        }
        let conditions = self.list_value(&ancestors);
        self.put_condition(name, conditions, (message != Value::NIL).then_some(message))?;
        Ok(message)
    }
    fn message_string(&self, value: Value) -> Result<&str> {
        match self.object(value)? {
            data::Object::String(s) => Ok(s.as_str()),
            data::Object::Bytes(b) if b.is_ascii() => std::str::from_utf8(b).map_err(|_| "not-unicode-string".into()),
            data::Object::RawString(_) | data::Object::Bytes(_) => Err("not-unicode-string".into()),
            _ => Err("string required".into()),
        }
    }
    /// GNU Ferror_message_string and print_error_message.
    fn error_message(&mut self, error: Value) -> Checked<Value> {
        let listp = self.intern_symbol("listp");
        let (condition, data) = if error == Value::NIL { (Value::NIL, Value::NIL) }
            else { self.cons_pair(error).map_err(|_| Fault::wrong(listp, error))? };
        let error_symbol = self.intern_symbol("error");
        // (error STRING) is its own message.
        if condition == error_symbol && let Ok((message, Value::NIL)) = self.cons_pair(data)
            && self.str_view(message).is_some() {
            return Ok(message);
        }
        let (mut template, mut tail, file_error) = if condition == error_symbol {
            let data = if data.tag() == 3 { data } else { Value::NIL };
            let (template, tail) = self.cons_pair(data).unwrap_or((Value::NIL, Value::NIL));
            (template, tail, false)
        } else {
            self.symbolp(condition)?;
            let template = self.condition_property(condition, Known::ErrorMessage);
            // Only the condition's template is quote-substituted, as GNU
            // print_error_message passes it through `substitute-command-keys';
            // an explicit error/file-error message is user data and stays literal.
            let quoted = self.message_string(template).ok().filter(|t| t.contains(['`', '\''])).map(str::to_owned);
            // GNU's safe_call1 keeps the template when substitution fails.
            let style = quoted.as_ref().and_then(|_| crate::prim::text_quoting_style(self).ok());
            let template = match (quoted, style) {
                (Some(text), Some(style)) => {
                    let text: String = text.chars()
                        .map(|c| char::from_u32(crate::productivity::requoted(style, c as u32)).unwrap_or(c))
                        .collect();
                    self.allocate_object(data::Object::String(Box::new(data::LispString::new(&text))))
                }
                _ => template,
            };
            let file_error = self.intern_symbol("file-error");
            (template, data, self.condition_matches(condition, file_error))
        };
        if file_error && let Ok((first, rest)) = self.cons_pair(tail) {
            (template, tail) = (first, rest);
        }
        // user-error, end-of-file and file-error data print with princ.
        let princ = file_error || condition == self.intern_symbol("user-error") || condition == self.intern_symbol("end-of-file");
        let print = |vm: &mut Self, value: Value, quoted: bool| vm.print_render(value, quoted, Value::NIL, true)
            .map_err(|message| Fault { condition: "error", values: vec![vm.allocate_object(data::Object::String(Box::new(data::LispString::new(&message))))] });
        let mut message = String::new();
        let mut separator = Some(": ");
        match self.str_view(template).map(|s| s.bytes().is_empty()) {
            None => message.push_str("peculiar error"),
            Some(false) => message.push_str(&print(self, template, false)?),
            Some(true) => separator = None,
        }
        let mut seen = HashSet::default();
        while let Ok((item, rest)) = self.cons_pair(tail) {
            if !seen.insert(tail.0) { return Err(Fault { condition: "circular-list", values: vec![data] }); }
            message.push_str(separator.unwrap_or(""));
            separator = Some(", ");
            message.push_str(&print(self, item, !princ)?);
            tail = rest;
        }
        Ok(self.printed_value(&message))
    }
}
