//! A hash table's test and weakness (`hash.rs`).
use crate::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) enum Test {
    Eq,
    Eql,
    Equal,
    /// A `define-hash-table-test` NAME whose predicate VM2 has natively
    /// (`native_test`): that predicate, with a hash that agrees with it.
    User(Value, Native),
}
/// The predicates a user-defined test may name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) enum Native {
    /// profiler.el's `profiler-function-equal`: closures by their code.
    FunctionEqual,
    /// tab-bar.el's `equal-including-properties' test, hashed as `equal'
    /// hashes, which agrees with it.
    EqualIncludingProperties,
}
impl Test {
    /// The test as one byte, for content hashes.
    pub(crate) fn code(self) -> u8 {
        match self {
            Test::Eq => 0,
            Test::Eql => 1,
            Test::Equal => 2,
            Test::User(_, Native::EqualIncludingProperties) => 3,
            Test::User(_, Native::FunctionEqual) => 4,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) enum Weakness {
    None,
    Key,
    Value,
    KeyOrValue,
    KeyAndValue,
}
impl Weakness {
    /// GNU `keep_entry_p`.
    pub(crate) fn keep(self, key: bool, value: bool) -> bool {
        match self {
            Self::None => true,
            Self::Key => key,
            Self::Value => value,
            Self::KeyOrValue => key || value,
            Self::KeyAndValue => key && value,
        }
    }
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::None => "nil",
            Self::Key => "key",
            Self::Value => "value",
            Self::KeyOrValue => "key-or-value",
            Self::KeyAndValue => "key-and-value",
        }
    }
}
