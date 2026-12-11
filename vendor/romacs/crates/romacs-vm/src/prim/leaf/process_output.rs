//! The buffer state prims/process_filter.rs reads and sets, held directly:
//! the default filter's switch, point and mark moves, with no primitive
//! call between them. The rare restores go through `buffer_kernel'.
use super::*;
use crate::prim::Out;

impl Leaf<'_> {
    /// The buffer primitive P (`narrow-to-region', `set') on ARGS, entered
    /// natively.
    pub(crate) fn buffer_kernel(&mut self, p: crate::Primitive, args: &[Value]) -> Out {
        self.vm.with_kernel_stack(args, |vm, n| vm.outside_quit_scope(|vm| vm.primitive(p, 0, n))).map_err(Fault::Error)
    }
    /// set_buffer_internal of live BUFFER.
    pub(crate) fn enter_live_buffer(&mut self, buffer: Value) {
        self.vm.set_buffer_cell(buffer);
    }
    /// `multibyte-string-p' of string TEXT.
    pub(crate) fn multibyte_text(&self, text: Value) -> bool {
        self.vm.str_view(text).is_some_and(|s| s.is_multibyte())
    }
    /// Whether string TEXT has no bytes.
    pub(crate) fn empty_text(&self, text: Value) -> bool {
        self.vm.str_view(text).is_some_and(|s| s.bytes().is_empty())
    }
    /// Whether no watcher hears the variable K, so a store runs no Lisp.
    pub(crate) fn known_unwatched(&mut self, k: crate::Known) -> bool {
        let slot = self.vm.known_slot(k);
        !self.vm.variable_trapped(self.vm.indirect_variable(slot))
    }
    /// `set' of the variable K to VALUE, which the caller found unwatched
    /// (`known_unwatched'): a store that runs no Lisp.
    pub(crate) fn assign_unwatched(&mut self, k: crate::Known, value: Value) -> std::result::Result<(), Fault> {
        let slot = self.vm.known_slot(k);
        self.vm.assign_variable(slot, value).map_err(Fault::Error)
    }
    /// set_marker_both of MARKER to character POSITION in BUFFER.
    pub(crate) fn place_marker(&mut self, marker: Value, position: i64, buffer: Value) -> std::result::Result<(), Fault> {
        let position = Value::integer(position).map_err(Fault::Error)?;
        self.vm.set_marker_object(marker, position, buffer).map_err(Fault::Error)?;
        Ok(())
    }
}
