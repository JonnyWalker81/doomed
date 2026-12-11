//! The pane header's compiled segment spec and icons: the active pane's
//! `romacs-pane-header-segments', another's
//! `romacs-pane-header-inactive-segments' where bound, a floating one's
//! `romacs-pane-header-float-segments`, parsed once per spec revision into
//! `BarItem`s, built-in segments by name.
use super::render::BarState;
use crate::{Known, Result, Value, Vm, data::Object};
use romacs_layout_input::HeaderShape;

/// How a pane header renders: for the active pane or another, the active
/// one holding the input focus, whether it carries the frame-wide state
/// (`host': REC, the recursive edit, `global-mode-string'), and how it
/// is drawn: as its frame's style shapes it, or floating over its pane's
/// body (`HeaderShape::Float`, an unfocused `float` pane's corner pill).
/// None is a mode line's text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HeaderLook {
    pub(super) active: bool,
    pub(super) focused: bool,
    pub(super) host: bool,
    pub(super) shape: HeaderShape,
}

impl HeaderLook {
    /// Whether it floats over its pane's body.
    pub(super) fn floating(self) -> bool { self.shape == HeaderShape::Float }
}

/// What a compiled spec was compiled under: the spec epoch, its list's
/// content and whether it was a floating header's.
pub(super) type SpecKey = (u64, (u64, u64), bool);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Builtin {
    State, Position, Selection, Buffer, ModeIcon, BufferName, Narrow, Modified,
    Vc, MajorMode, Process, MinorModes, GlobalMode, CentreAlign, RightAlign, Tab, HeaderLine,
}
pub(super) const BUILTINS: [(&str, Builtin, Option<i64>); 17] = [
    ("state", Builtin::State, None), ("position", Builtin::Position, Some(80)), ("selection", Builtin::Selection, Some(75)),
    ("buffer", Builtin::Buffer, None), ("mode-icon", Builtin::ModeIcon, None), ("buffer-name", Builtin::BufferName, None),
    ("narrow", Builtin::Narrow, None), ("modified", Builtin::Modified, None), ("vc", Builtin::Vc, Some(60)),
    ("major-mode", Builtin::MajorMode, None), ("process", Builtin::Process, Some(55)), ("minor-modes", Builtin::MinorModes, Some(50)),
    ("global-mode", Builtin::GlobalMode, Some(40)), ("centre-align", Builtin::CentreAlign, None), ("right-align", Builtin::RightAlign, None),
    ("tab", Builtin::Tab, None), ("header-line", Builtin::HeaderLine, Some(85)),
];

/// A compiled segment: a built-in, with the priority its list gives it
/// over its own; literal text; or a variable's value (`:var`, `:function`).
/// The built-in segment NAME names, if any.
fn builtin(name: &str) -> Option<Builtin> {
    BUILTINS.iter().find(|(n, _, _)| *n == name).map(|(_, b, _)| *b)
}

pub(super) enum BarItem {
    Builtin(Builtin, Option<i64>), Literal(String),
    Var { name: String, slot: usize, face: Option<String>, pill: Option<String>, pill_text: Option<String>, priority: Option<i64> },
}

impl BarItem {
    /// Whether it shows the frame's state rather than its window's: only
    /// one pane header (the host) shows it.
    pub(super) fn frame_wide(&self) -> bool {
        matches!(self, BarItem::Builtin(Builtin::State | Builtin::GlobalMode, _))
    }
}

impl Vm {
    pub(super) fn sync_bar_spec(&mut self, state: &mut BarState) -> Result<()> {
        let list = self.bar_spec_list(state.look);
        let floating = state.look.is_some_and(HeaderLook::floating);
        let key = (self.known_var(Known::RomacsPaneHeaderSpecEpoch).0, self.content_key(list), floating);
        if state.spec_epoch == key { return Ok(()); }
        state.spec.clear();
        // A pane header no segment list names shows its tab and, on its
        // right, its header line, as the default lists do; a floating one
        // its tab alone.
        if floating && matches!(list, Value::NIL | Value::UNBOUND) {
            state.spec.push(BarItem::Builtin(Builtin::Tab, None));
        } else if state.look.is_some() && list == Value::UNBOUND {
            state.spec.extend([Builtin::Tab, Builtin::RightAlign, Builtin::HeaderLine].map(|b| BarItem::Builtin(b, None)));
        }
        let mut cur = list;
        while let Ok((head, tail)) = self.cons_pair(cur) {
            if let Some(item) = self.parse_bar_item(head)? { state.spec.push(item); }
            cur = tail;
        }
        state.spec_epoch = key;
        Ok(())
    }

    /// The segment list a header of LOOK reads: a floating one's
    /// `romacs-pane-header-float-segments`; another pane's
    /// `romacs-pane-header-inactive-segments` where bound, else
    /// `romacs-pane-header-segments`, which a mode line's text reads too.
    pub(super) fn bar_spec_list(&mut self, look: Option<HeaderLook>) -> Value {
        if look.is_some_and(HeaderLook::floating) {
            return self.names.get("romacs-pane-header-float-segments").copied().map_or(Value::UNBOUND, |slot| self.var(slot));
        }
        let inactive = look.is_some_and(|l| !l.active).then(|| self.names.get("romacs-pane-header-inactive-segments").copied()).flatten();
        inactive.map(|slot| self.var(slot)).filter(|&v| v != Value::UNBOUND)
            .unwrap_or_else(|| self.known_var(Known::RomacsPaneHeaderSegments))
    }

    fn parse_bar_item(&mut self, val: Value) -> Result<Option<BarItem>> {
        if let Some(name) = self.sym_str(val) { return Ok(builtin(name).map(|b| BarItem::Builtin(b, None))); }
        if matches!(self.object_if(val), Some(Object::String(_))) { return Ok(Some(BarItem::Literal(String::from_utf8_lossy(&self.string_bytes(val)?).into_owned()))); }
        let Ok((head, mut rest)) = self.cons_pair(val) else { return Ok(None) };
        let Some(name) = self.sym_str(head).map(str::to_owned) else { return Ok(None) };
        let (mut var_slot, mut is_fn, mut face, mut pill, mut pill_text, mut priority) = (None, false, None, None, None, None);
        while let Ok((k, after_k)) = self.cons_pair(rest) && let Ok((v, next)) = self.cons_pair(after_k) {
            let sym = self.sym_str(v).filter(|&s| s != "nil").map(str::to_owned);
            match self.sym_str(k).map(str::to_owned).as_deref() {
                Some(":var") => if let Some(s) = sym { var_slot = Some(self.slot(&s)); },
                Some(":function") => is_fn = true, Some(":face") => face = sym, Some(":pill") => pill = sym,
                Some(":pill-text") => pill_text = sym, Some(":priority") => priority = v.integer_value(), _ => {}
            }
            rest = next;
        }
        let slot = var_slot.or_else(|| is_fn.then(|| self.slot(&format!("romacs-pane-header--seg-{name}"))));
        // A built-in's name with neither, as `(vc :priority 40)`: that built-in, ranked so.
        Ok(match slot {
            Some(slot) => Some(BarItem::Var { name, slot, face, pill, pill_text, priority }),
            None => builtin(&name).map(|b| BarItem::Builtin(b, priority)),
        })
    }

    pub(super) fn sync_bar_icons(&mut self, state: &mut BarState) -> Result<()> {
        let key = self.known_var(Known::RomacsPaneHeaderIconEpoch).0;
        if state.icon_epoch == key { return Ok(()); }
        state.icons = Default::default();
        let vec_v = self.known_var(Known::RomacsPaneHeaderIcons);
        if let Some(Object::Vector(v)) = self.object_if(vec_v) {
            let elems: Vec<Value> = v.iter().take(7).copied().collect();
            for (slot, val) in state.icons.iter_mut().zip(elems) { if let Some(s) = self.str_view(val) { *slot = String::from_utf8_lossy(s.bytes()).into_owned(); } }
        }
        state.icon_epoch = key;
        Ok(())
    }
}
