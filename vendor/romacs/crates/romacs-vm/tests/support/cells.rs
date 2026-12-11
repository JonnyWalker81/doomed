//! A batch session's layout host, as `crates/romacs-vm-gui/src/batch.rs`
//! attaches it: paint's layout in the frame's character cells, each
//! character the columns the VM's width rule gives it.
use romacs_layout_input::{Columns, FrameSnapshot, MeasureInput, Measured, Query, Reply, TextView, WindowCtx};

struct Cells(romacs_layout::LayoutEngine);

impl romacs_vm::LayoutHost for Cells {
    fn measure(&mut self, input: &MeasureInput, columns: &dyn Columns) -> Result<Measured, String> { self.0.measure(input, columns) }
    fn lay_out(&mut self, frame: &FrameSnapshot, columns: &dyn Columns) -> Result<Vec<romacs_vm::WindowEnd>, String> { self.0.lay_out(frame, columns) }
    fn query(&mut self, view: &dyn TextView, ctx: &WindowCtx<'_>, columns: &dyn Columns, query: Query) -> Result<Reply, String> { self.0.query(view, ctx, columns, query) }
}

/// Lay VM's windows out in its frame's character cells.
pub fn attach(vm: &mut romacs_vm::Vm) {
    let (line, column) = vm.canonical_cell();
    vm.set_layout_host(Some(Box::new(Cells(romacs_layout::LayoutEngine::cells(line, column)))));
}
