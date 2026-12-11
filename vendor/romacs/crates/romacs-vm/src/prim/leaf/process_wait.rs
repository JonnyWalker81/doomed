//! What prims/process_wait.rs reads of the VM by slot: the variables and
//! symbols of its `WAIT_NAMES', and a process's bytes read.
use super::*;

impl Leaf<'_> {
    /// The value of the wait's variable K (prims/process_wait.rs), nil
    /// while void.
    pub(crate) fn wait_value(&mut self, k: crate::Known) -> std::result::Result<Value, Fault> {
        let value = self.vm.variable_value(self.vm.known_captured(k)).map_err(Fault::Error)?;
        Ok(if value == Value::UNBOUND { Value::NIL } else { value })
    }
    /// The wait's symbol K (prims/process_wait.rs).
    pub(crate) fn wait_symbol(&self, k: crate::Known) -> Value {
        Value::reference(self.vm.known_captured(k) + 1, 7)
    }
    /// PROC's `nbytes-read'.
    pub(crate) fn process_nbytes(&self, proc: Value) -> std::result::Result<i64, Fault> {
        Ok(i64::try_from(self.process(proc)?.nbytes_read).unwrap_or(i64::MAX))
    }
}
