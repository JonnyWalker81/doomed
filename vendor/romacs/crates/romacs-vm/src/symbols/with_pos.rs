//! GNU's symbols with position (lisp.h `Lisp_Symbol_With_Pos`): a bare
//! symbol and the fixnum position the reader found it at
//! (`read-positioning-symbols`), which the byte compiler and elisp-scope
//! read their source with.
//!
//! While `symbols-with-pos-enabled` is non-nil one behaves as its bare
//! symbol: in `eq` and what is built on it, and wherever a symbol is looked
//! up. With it nil, the common case, one is an ordinary object, and the hot
//! paths pay nothing for it: `eq` still compares bits, and only a miss with
//! an object on one side reads the flag (`may_be_positioned`).
use crate::{Form, Primitive, Value, Vm, data::Object, known::Known, repr::VariableRedirect, variable_runtime::LocalEntry};
use crate::forwarded::{C_VARIABLES, Fwd, Kind};

const NAME: &str = "symbols-with-pos-enabled";

/// The index of `symbols-with-pos-enabled` among the boolean variables, as
/// `Forwarded::lookup` numbers them, counted when this compiles: its read
/// is then one load, which `eq`'s and `memq`'s kernels can afford.
const ENABLED: u16 = {
    let (mut i, mut bools) = (0, 0);
    loop {
        let var = &C_VARIABLES[i];
        if let Kind::Bool(_) = var.kind {
            if same_name(var.name, NAME) {
                break bools;
            }
            bools += 1;
        }
        i += 1;
    }
};

const fn same_name(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() && a[i] == b[i] {
        i += 1;
    }
    i == a.len()
}

/// Whether V is a heap object (tag 0 but nil), which a symbol with
/// position is. Bits alone, so a symbol, fixnum or cons pair never reads
/// the flag.
#[inline]
pub(crate) fn heap_object(v: Value) -> bool {
    v.0.trailing_zeros() >= 3 && v != Value::NIL
}

/// Whether X and Y, two different Values, may still be GNU `EQ`: one of
/// them is a heap object.
#[inline]
pub(crate) fn may_be_positioned(x: Value, y: Value) -> bool {
    heap_object(x) || heap_object(y)
}

impl Vm {
    /// The value of `symbols-with-pos-enabled` in the current buffer: the
    /// C storage, unless some buffer made the variable local.
    #[inline]
    pub(crate) fn symbols_with_pos_enabled(&self) -> bool {
        let global = self.forwarded.stored(Fwd::Bool(ENABLED)) == Some(Value::TRUE);
        let slot = self.known_captured(Known::SymbolsWithPosEnabled);
        if let Some(Some(VariableRedirect::LocalizedForwarded(_))) = self.variable_redirects.get(slot) {
            return self.local_flag(slot).unwrap_or(global);
        }
        global
    }
    /// The current buffer's local value of the flag at SLOT, if it has one.
    #[cold]
    #[inline(never)]
    fn local_flag(&self, slot: usize) -> Option<bool> {
        let buffer = self.buffer_cell().object_index_if()?;
        let at = self.local_at(buffer, slot)?.ok()?;
        Some(self.local_value(LocalEntry { buffer, at }) != Value::NIL)
    }
    /// V's bare symbol and position when V is a symbol with position,
    /// whatever the flag.
    pub(crate) fn symbol_with_pos(&self, v: Value) -> Option<(Value, Value)> {
        match self.object_if(v)? {
            Object::SymbolWithPos(symbol, pos) => Some((*symbol, *pos)),
            _ => None,
        }
    }
    /// GNU `maybe_remove_pos_from_symbol`: V's bare symbol when V is a
    /// symbol with position and the flag is set, else V itself. Inline bits
    /// first, so a symbol, fixnum or cons pair costs a test.
    #[inline]
    pub(crate) fn sympos_bare(&self, v: Value) -> Value {
        if heap_object(v) { self.object_bare(v) } else { v }
    }
    #[inline(never)]
    fn object_bare(&self, v: Value) -> Value {
        if !self.symbols_with_pos_enabled() {
            return v;
        }
        self.symbol_with_pos(v).map_or(v, |(symbol, _)| symbol)
    }
    /// Whether V is a symbol with position that `symbolp` accepts: one
    /// while the flag is set (lisp.h SYMBOLP).
    #[cold]
    #[inline(never)]
    pub(crate) fn positioned_symbolp(&self, v: Value) -> bool {
        self.symbols_with_pos_enabled() && self.symbol_with_pos(v).is_some()
    }
    /// GNU `slow_eq`: whether X and Y, whose bits differ, are `eq` all the
    /// same, a symbol with position standing for its bare symbol.
    #[cold]
    #[inline(never)]
    pub(crate) fn sympos_eq(&self, x: Value, y: Value) -> bool {
        self.symbols_with_pos_enabled() && self.sympos_bare(x) == self.sympos_bare(y)
    }
    /// GNU `EQ`: the same bits, or a symbol with position and its bare
    /// symbol while the flag is set.
    #[inline]
    pub(crate) fn lisp_eq(&self, x: Value, y: Value) -> bool {
        x == y || (may_be_positioned(x, y) && self.sympos_eq(x, y))
    }
    /// VALUE as code when it is a symbol with position the reader's
    /// conversion kept an object, the flag being off then: eval.c eval_sub
    /// asks SYMBOLP as it runs, so `(if symbols-with-pos-enabled SYMBOL 'VALUE)`,
    /// for a `let' of the flag inside the form.
    pub(crate) fn positioned_form(&self, value: Value) -> crate::Result<Option<Form>> {
        let Some((symbol, _)) = self.symbol_with_pos(value) else { return Ok(None) };
        let parts = [Form::Sym("if".into()), Form::Sym(NAME.into()), self.expansion_form(symbol, 0)?, self.eval_quoted_form(value)];
        Ok(Some(Form::List(parts.into())))
    }
    /// alloc.c `build_symbol_with_pos`: a new symbol with position, SYMBOL
    /// bare and POS a fixnum.
    pub(crate) fn make_symbol_with_pos(&mut self, symbol: Value, pos: Value) -> Value {
        debug_assert!(self.symbol_with_pos(symbol).is_none() && pos.integer_value().is_some());
        self.allocate_object(Object::SymbolWithPos(symbol, pos))
    }
    /// GNU's XSYMBOL of a legacy primitive's symbol argument: while the flag
    /// is set, a symbol with position in P's first argument (at START of
    /// the stack) stands for its symbol.
    #[inline]
    pub(crate) fn bare_symbol_argument(&mut self, p: Primitive, start: usize, n: usize) {
        if n > 0 && symbol_subject(p) {
            self.mutator.stack[start] = self.sympos_bare(self.mutator.stack[start]);
        }
    }
}

/// The legacy primitives whose first argument GNU checks with `CHECK_SYMBOL`.
fn symbol_subject(p: Primitive) -> bool {
    use Primitive as P;
    matches!(p, P::Boundp | P::Fboundp | P::Get | P::Put | P::Fset | P::Defalias | P::Featurep | P::SymbolValue
        | P::Set | P::Makunbound | P::SpecialVariableP | P::CustomVariableP | P::MakeVariableBufferLocal
        | P::MakeLocalVariable | P::MakeObsolete | P::MakeObsoleteVariable | P::DefvarBoundp
        | P::DefvarSetDefault | P::DefvarFileLocal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flag_index_is_the_forwarded_variables() {
        assert!(matches!(crate::forwarded::Forwarded::lookup(NAME), Some(Fwd::Bool(at)) if at == ENABLED));
    }
}
