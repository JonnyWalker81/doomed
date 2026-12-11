//! The typed NS modifier policy: GNU's `nsterm.m` modifier machinery as a
//! compile-time-checked value.
//!
//! GNU reads seven Lisp variables (`ns-command-modifier`,
//! `ns-right-command-modifier`, `ns-alternate-modifier`,
//! `ns-right-alternate-modifier`, `ns-control-modifier`,
//! `ns-right-control-modifier`, `ns-function-modifier`) at every key event
//! and converts the window server's raw modifier flags with `EV_MODIFIERS2`
//! (`src/nsterm.m:397-425`) and `ev_modifiers_helper` (`:371-395`).  A port
//! that renders through winit cannot read Lisp per event, so the values are
//! compiled once per change into a [`ModifierPolicy`] and shipped to the
//! render thread, which then cooks raw facts through the same arithmetic.
//!
//! Grammar and semantics reproduced here:
//!
//! * a variable value is a symbol (`control', `meta', `alt', `super',
//!   `hyper', `none') or a plist `(:ordinary SYM :function SYM :mouse SYM)'
//!   (`nsterm.m:11569-11575`);
//! * a right-side variable may also be `left', meaning "use the left
//!   variable's value" (`right_mod', `nsterm.m:2680-2684`);
//! * `none' and nil produce no modifier bit -- the key keeps its standard
//!   meaning, which is what makes Option chords fall through to the composed
//!   character path (`nil_or_none', `:2686-2690');
//! * when the window server cannot tell which side was pressed, the LEFT
//!   value applies (`:387-391`).

/// An Emacs modifier a physical key can be mapped onto.
///
/// `Shift` is absent because no NS-family variable maps to it, and `none` is
/// absent because it is the *absence* of a mapping
/// ([`Option::None`]), mirroring `parse_solitary_modifier'
/// returning 0 (`src/keyboard.c:7917`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum EmacsModifierKey {
    Alt,
    Ctrl,
    Hyper,
    Meta,
    Super,
}

/// Which flavour of event a modifier assignment applies to.
///
/// `src/nsterm.m:7322` picks `QCfunction' over `QCordinary' when the keysym
/// is a function key; `QCmouse' covers pointer events.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ModifierEventKind {
    Ordinary,
    Function,
    Mouse,
}

/// One variable's value, resolved per event kind.
///
/// Construction is struct-literal only, so adding a kind is a compile error
/// at every construction site rather than a silently-ignored slot.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ModifierAssignment {
    pub ordinary: Option<EmacsModifierKey>,
    pub function: Option<EmacsModifierKey>,
    pub mouse: Option<EmacsModifierKey>,
}

impl ModifierAssignment {
    /// GNU docstring: "Either SYMBOL, describing the behavior for any event,
    /// or (:ordinary SYMBOL :function SYMBOL :mouse SYmbol)" -- a plain
    /// symbol applies to every kind (`nsterm.m:11569-11571`).
    pub const fn uniform(value: Option<EmacsModifierKey>) -> Self {
        Self {
            ordinary: value,
            function: value,
            mouse: value,
        }
    }

    pub const fn for_kind(&self, kind: ModifierEventKind) -> Option<EmacsModifierKey> {
        match kind {
            ModifierEventKind::Ordinary => self.ordinary,
            ModifierEventKind::Function => self.function,
            ModifierEventKind::Mouse => self.mouse,
        }
    }
}

/// How one side of a modifier family was pressed.
///
/// `Unknown` reproduces GNU's fallback for window servers that do not
/// differentiate sides ("GNUstep (and possibly macOS in certain
/// circumstances) doesn't differentiate between the left and right keys, so
/// if we can't identify which key it is, we use the left key setting",
/// `nsterm.m:387-391`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum ModifierSideState {
    #[default]
    Unknown,
    LeftOnly,
    RightOnly,
    Both,
}

/// The raw physical facts a window server hands over, before any policy
/// applies.
///
/// This is deliberately a *neutral* type: the winit backend translates its
/// `ModifiersState` plus per-key `KeyLocation` facts into it, the TTY
/// backend derives it from escape sequences, and tests construct it
/// directly.  The fn (NS_FUNCTION_KEY_MASK) and help flags are not
/// representable in winit and are documented as not supported yet.
///
/// `None` for a family means "that family's either-mask is up"; GNU guards
/// each family with its own either-mask (`nsterm.m:378`).  `Some`
/// means the mask is down, with `ModifierSideState::Unknown` carrying the
/// "down but side not identified" case.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct RawModifiers {
    pub shift: bool,
    pub ctrl: Option<ModifierSideState>,
    pub command: Option<ModifierSideState>,
    pub option: Option<ModifierSideState>,
}

/// A right-side assignment, keeping GNU's `left' marker explicit.
///
/// GNU compares the raw right variable with `left' *per event*
/// (`nsterm.m:382`), so the marker must survive into the policy rather than
/// being resolved away.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum SideAssignment {
    /// GNU's `left' marker: use the family's left assignment.
    #[default]
    InheritLeft,
    Explicit(ModifierAssignment),
}

/// A modifier bit in the frontend transport.
///
/// Bit positions are wire values shared with `romacs-core`'s `RENDER_*` and
/// the display runtime's `ROMACS_*` masks; `Shift` through `Super` keep
/// their historical positions, `Alt` and `Hyper` appended in that order.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TransportModifierBit {
    Shift,
    Ctrl,
    Meta,
    Super,
    Alt,
    Hyper,
}

impl TransportModifierBit {
    /// The wire mask for this bit.
    pub const fn mask(self) -> u32 {
        match self {
            TransportModifierBit::Shift => 1 << 0,
            TransportModifierBit::Ctrl => 1 << 1,
            TransportModifierBit::Meta => 1 << 2,
            TransportModifierBit::Super => 1 << 3,
            TransportModifierBit::Alt => 1 << 4,
            TransportModifierBit::Hyper => 1 << 5,
        }
    }

    /// `parse_solitary_modifier' ("alt"/"meta" are different bits,
    /// `src/keyboard.c:7941-7951`): the transport carries both, so a policy
    /// mapping to `alt' and one mapping to `meta' must cook differently.
    const fn for_modifier_key(key: EmacsModifierKey) -> Self {
        match key {
            EmacsModifierKey::Alt => TransportModifierBit::Alt,
            EmacsModifierKey::Ctrl => TransportModifierBit::Ctrl,
            EmacsModifierKey::Hyper => TransportModifierBit::Hyper,
            EmacsModifierKey::Meta => TransportModifierBit::Meta,
            EmacsModifierKey::Super => TransportModifierBit::Super,
        }
    }
}

/// A cooked set of transport modifier bits.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct TransportModifierBits(u32);

impl TransportModifierBits {
    pub const fn get(&self, bit: TransportModifierBit) -> bool {
        self.0 & bit.mask() != 0
    }

    pub const fn set(&mut self, bit: TransportModifierBit) {
        self.0 |= bit.mask();
    }

    /// Merge an already-cooked mask in (`ev_modifiers_helper` ORs the
    /// families together, `nsterm.m:397-423`).
    pub const fn merge_mask(&mut self, mask: u32) {
        self.0 |= mask;
    }

    /// The raw wire value.
    pub const fn bits(self) -> u32 {
        self.0
    }
}

/// The side assignment for one modifier family.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct ModifierFamily {
    left: ModifierAssignment,
    right: SideAssignment,
}

impl ModifierFamily {
    const fn effective_right(self) -> ModifierAssignment {
        match self.right {
            SideAssignment::InheritLeft => self.left,
            SideAssignment::Explicit(assignment) => assignment,
        }
    }
}

/// The compiled NS modifier policy.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ModifierPolicy {
    command: ModifierFamily,
    option: ModifierFamily,
    ctrl: ModifierFamily,
}

impl Default for ModifierPolicy {
    /// The values GNU's `syms_of_nsterm` installs under NS_IMPL_COCOA
    /// (`src/nsterm.m:11576-11643`).
    fn default() -> Self {
        Self::gnu_ns_default()
    }
}

impl ModifierPolicy {
    /// GNU Cocoa defaults: Option -> meta, Command -> super, Control ->
    /// control, every right-side variable -> `left'.
    pub const fn gnu_ns_default() -> Self {
        Self {
            command: ModifierFamily {
                left: ModifierAssignment::uniform(Some(EmacsModifierKey::Super)),
                right: SideAssignment::InheritLeft,
            },
            option: ModifierFamily {
                left: ModifierAssignment::uniform(Some(EmacsModifierKey::Meta)),
                right: SideAssignment::InheritLeft,
            },
            ctrl: ModifierFamily {
                left: ModifierAssignment::uniform(Some(EmacsModifierKey::Ctrl)),
                right: SideAssignment::InheritLeft,
            },
        }
    }

    /// `EV_MODIFIERS2` + `ev_modifiers_helper': cook raw facts for one event
    /// kind into transport bits.
    pub fn cook(&self, raw: RawModifiers, kind: ModifierEventKind) -> TransportModifierBits {
        let mut bits = TransportModifierBits::default();
        if raw.shift {
            bits.set(TransportModifierBit::Shift);
        }
        cook_family(
            &mut bits,
            raw.ctrl,
            self.ctrl.left.for_kind(kind),
            self.ctrl.effective_right().for_kind(kind),
        );
        cook_family(
            &mut bits,
            raw.command,
            self.command.left.for_kind(kind),
            self.command.effective_right().for_kind(kind),
        );
        cook_family(
            &mut bits,
            raw.option,
            self.option.left.for_kind(kind),
            self.option.effective_right().for_kind(kind),
        );
        bits
    }

    // -- builders (tests and the parser) -----------------------------------

    /// Replace BOTH sides of the Command family, the way a plain-symbol
    /// `ns-command-modifier' value does.
    pub fn with_command(self, value: EmacsModifierKey) -> Self {
        self.with_command_assignment(Some(value))
    }

    pub(crate) fn with_command_assignment(self, value: Option<EmacsModifierKey>) -> Self {
        Self {
            command: ModifierFamily {
                left: ModifierAssignment::uniform(value),
                right: self.command.right,
            },
            ..self
        }
    }

    /// Set the right Command side to its own mapping (GNU: a non-`left'
    /// right value).
    pub fn with_right_command(self, value: EmacsModifierKey) -> Self {
        Self {
            command: ModifierFamily {
                right: SideAssignment::Explicit(ModifierAssignment::uniform(Some(value))),
                ..self.command
            },
            ..self
        }
    }

    #[cfg(test)]
    pub(crate) fn with_option(self, value: EmacsModifierKey) -> Self {
        self.with_option_assignment(Some(value), Some(value), Some(value))
    }

    #[cfg(test)]
    pub(crate) fn with_option_none(self) -> Self {
        self.with_option_assignment(None, None, None)
    }

    #[cfg(test)]
    /// Replace BOTH sides of the Option family with per-kind assignments.
    pub(crate) fn with_option_assignment(
        self,
        ordinary: Option<EmacsModifierKey>,
        function: Option<EmacsModifierKey>,
        mouse: Option<EmacsModifierKey>,
    ) -> Self {
        Self {
            option: ModifierFamily {
                left: ModifierAssignment {
                    ordinary,
                    function,
                    mouse,
                },
                right: self.option.right,
            },
            ..self
        }
    }
}

/// `parse_solitary_modifier' applied to a resolved value.
const fn modifier_bit(value: Option<EmacsModifierKey>) -> u32 {
    match value {
        None => 0,
        Some(key) => TransportModifierBit::for_modifier_key(key).mask(),
    }
}

/// `ev_modifiers_helper' (`src/nsterm.m:371-395`).
fn cook_family(
    bits: &mut TransportModifierBits,
    side: Option<ModifierSideState>,
    left: Option<EmacsModifierKey>,
    right: Option<EmacsModifierKey>,
) {
    bits.merge_mask(family_bits(side, left, right));
}

/// The modifier mask one family cooks to, mirroring `ev_modifiers_helper`'s
/// left/right arithmetic.
///
/// * `None`: the family's either-mask is up, so nothing cooks
///   (`nsterm.m:378`).
/// * `Some(Unknown)`: the mask is down but the side was not identified, so
///   LEFT applies (`nsterm.m:387-391`).
/// * `Some(LeftOnly)` / `Some(RightOnly)`: the identified side's value
///   (`:384-391`); a right value of `left' resolves to the left value, so
///   both arithmetics agree.
/// * `Some(Both)`: GNU parses right first and then left (`:384-391`), so
///   the two cooked masks OR together.
const fn family_bits(
    side: Option<ModifierSideState>,
    left: Option<EmacsModifierKey>,
    right: Option<EmacsModifierKey>,
) -> u32 {
    let Some(side) = side else {
        return 0;
    };
    match side {
        ModifierSideState::Unknown => modifier_bit(left),
        ModifierSideState::LeftOnly => modifier_bit(left),
        ModifierSideState::RightOnly => modifier_bit(right),
        ModifierSideState::Both => modifier_bit(left) | modifier_bit(right),
    }
}

#[cfg(test)]
mod tests;
