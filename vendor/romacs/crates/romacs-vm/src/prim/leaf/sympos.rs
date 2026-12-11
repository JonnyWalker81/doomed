//! Leaf access to symbols with position (`symbols/with_pos.rs`).
use super::{Leaf, Value};

impl Leaf<'_> {
    /// The value of `symbols-with-pos-enabled`.
    pub(crate) fn symbols_with_pos_enabled(&self) -> bool {
        self.vm.symbols_with_pos_enabled()
    }
    /// V's bare symbol and position when V is a symbol with position,
    /// whatever the flag.
    pub(crate) fn symbol_with_pos(&self, v: Value) -> Option<(Value, Value)> {
        self.vm.symbol_with_pos(v)
    }
    /// V's bare symbol when V is a symbol with position and the flag is
    /// set, else V (GNU `maybe_remove_pos_from_symbol`).
    pub(crate) fn sympos_bare(&self, v: Value) -> Value {
        self.vm.sympos_bare(v)
    }
    /// A new symbol with position: SYMBOL bare, POS a fixnum.
    pub(crate) fn make_symbol_with_pos(&mut self, symbol: Value, pos: Value) -> Value {
        self.vm.make_symbol_with_pos(symbol, pos)
    }
}
