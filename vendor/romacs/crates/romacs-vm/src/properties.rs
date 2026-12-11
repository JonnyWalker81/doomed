//! Text property keys, plist view trait, and `syntax-table` change log.
//! Storage and run operations live in `romacs-store::Runs<PropSet<StoreVal>>`.
use crate::Value;
use std::ops::Range;

/// A property's key: its symbol, compared by identity as GNU's `EQ`
/// compares plist keys, so an uninterned symbol is its own key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) struct Key(Value);

impl Ord for Key {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.0.cmp(&other.0.0)
    }
}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Key {
    /// SYMBOL's key, or None when it is no symbol.
    pub(crate) fn of(symbol: Value) -> Option<Self> {
        (symbol == Value::NIL || symbol == Value::TRUE || (symbol.tag() == 7 && symbol != Value::UNBOUND)).then_some(Self(symbol))
    }

    /// The symbol this key is.
    pub(crate) fn symbol(self) -> Value {
        self.0
    }

    const fn builtin(index: usize) -> Self {
        Self(Value::reference(index + 1, 7))
    }

    /// Whether this is a built-in key, whose symbol has a fixed slot.
    pub(crate) fn is_builtin(self) -> bool {
        self.0.index_if(7).is_some_and(|slot| (1..=Self::BUILTIN.len()).contains(&slot))
    }

    /// A key for NAME where no `Vm` interns it: its built-in key, else the
    /// key of NAME's place among the names tests have asked for, past the
    /// built-ins, so that two names are always two keys.
    #[cfg(test)]
    pub(crate) fn test(name: &str) -> Self {
        static NAMES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        if let Some(index) = Self::BUILTIN.iter().position(|builtin| *builtin == name) {
            return Self::builtin(index);
        }
        let mut names = NAMES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let index = names.iter().position(|known| known == name).unwrap_or_else(|| {
            names.push(name.to_owned());
            names.len() - 1
        });
        Self::builtin(Self::BUILTIN.len() + index)
    }
}

/// The keys Rust names: `Vm::new` interns their symbols first and in this
/// order, so each is a constant, as GNU's `Qface` is.
macro_rules! builtin_keys {
    ($($constant:ident = $name:literal;)*) => {
        impl Key {
            /// The built-in keys' symbol names, each at its symbol's slot.
            pub(crate) const BUILTIN: &'static [&'static str] = &[$($name),*];
            builtin_keys!(@at 0; $($constant)*);
        }
    };
    (@at $index:expr; $constant:ident $($rest:ident)*) => {
        pub(crate) const $constant: Self = Self::builtin($index);
        builtin_keys!(@at $index + 1; $($rest)*);
    };
    (@at $index:expr;) => {};
}

builtin_keys! {
    FACE = "face";
    CATEGORY = "category";
    SYNTAX_TABLE = "syntax-table";
    READ_ONLY = "read-only";
    INHIBIT_READ_ONLY = "inhibit-read-only";
    MODIFICATION_HOOKS = "modification-hooks";
    INSERT_BEHIND_HOOKS = "insert-behind-hooks";
    INSERT_IN_FRONT_HOOKS = "insert-in-front-hooks";
    FRONT_STICKY = "front-sticky";
    REAR_NONSTICKY = "rear-nonsticky";
}

/// One character's properties, read by key.
pub(crate) trait Plist {
    fn property(&self, key: Key) -> Option<Value>;
}

impl Plist for [(Key, Value)] {
    fn property(&self, key: Key) -> Option<Value> {
        self.iter().find(|(k, _)| *k == key).map(|(_, value)| *value)
    }
}

impl Plist for Vec<(Key, Value)> {
    fn property(&self, key: Key) -> Option<Value> {
        self.as_slice().property(key)
    }
}

/// Byte ranges where the `syntax-table' property changed, as the text's
/// bytes lie until its next edit: apart while they are few, then as their
/// hull (lowest start to highest end), one range that each later change
/// widens. A count never makes it `all', which is every property replaced.
#[derive(Clone, Debug, Default, romacs_snapshot::Snapshot)]
pub(crate) struct SyntaxChanges {
    pub ranges: Vec<Range<usize>>,
    pub all: bool,
    /// Whether the ranges are one hull.
    pub hull: bool,
}

impl SyntaxChanges {
    /// The ranges kept apart.
    const KEPT: usize = 64;

    /// Note RANGE in SLOT, making the log there if it has none. A range
    /// that starts where the last one ends continues it.
    pub(crate) fn note(slot: &mut Option<Box<Self>>, range: Range<usize>) {
        let Self { ranges, all: false, hull } = &mut **slot.get_or_insert_default() else { return };
        let join = |a: &Range<usize>, b: &Range<usize>| a.start.min(b.start)..a.end.max(b.end);
        match ranges.last_mut() {
            Some(last) if *hull => *last = join(last, &range),
            Some(last) if last.end == range.start => last.end = range.end,
            _ => ranges.push(range),
        }
        if ranges.len() > Self::KEPT {
            *ranges = ranges.iter().cloned().reduce(|a, b| join(&a, &b)).into_iter().collect();
            *hull = true;
        }
    }
}
