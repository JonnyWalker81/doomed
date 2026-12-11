//! World builds: the startup phase (`crate::world`).
use super::*;

impl Leaf<'_> {
    pub(crate) fn startup_phase(&mut self, on: bool) {
        self.vm.startup_phase(on);
    }

    /// `symbol-plist`: a read of every property of SYMBOL, which startup
    /// makes an input.
    pub(crate) fn observed_symbol_plist(&mut self, symbol: Value) -> crate::prim::Out {
        if self.vm.tracking.is_some() {
            self.vm.tracked_property(symbol, None, crate::world::Access::Read, None);
        }
        self.vm.observe_condition(symbol);
        self.symbol_plist(symbol)
    }

    /// The variable NAME's value read past the tracking, by a caller whose
    /// result this value does not decide; nil when void.
    pub(crate) fn untracked_variable(&mut self, name: &str) -> crate::prim::Out {
        let symbol = self.intern(name);
        let slot = self.symbol_slot(symbol)?;
        let value = self.vm.untracked(slot, |vm| vm.variable_value(slot)).map_err(Fault::Error)?;
        Ok(if value == Value::UNBOUND { Value::NIL } else { value })
    }

    /// The environment list NAME as its Rust owners read it: one named
    /// entry, which the host records, not a read of the tracked list.
    pub(crate) fn environment_list(&mut self, name: &str) -> crate::prim::Out {
        let symbol = self.intern(name);
        let slot = self.symbol_slot(symbol)?;
        let value = self.vm.untracked(slot, |vm| vm.variable_value(slot)).map_err(Fault::Error)?;
        if value == Value::UNBOUND { Err(Fault::VoidVariable(symbol)) } else { Ok(value) }
    }
}

/// A plist of ROWS, each key the keyword of its name.
fn plist(cx: &mut Leaf<'_>, rows: &[(&str, Value)]) -> Value {
    rows.iter().rev().fold(Value::NIL, |tail, &(key, value)| {
        let key = cx.intern(&format!(":{key}"));
        let tail = cx.cons(value, tail);
        cx.cons(key, tail)
    })
}

/// N as a fixnum, saturated.
fn count(n: u64) -> Value {
    Value::integer(i64::try_from(n).unwrap_or(i64::MAX).min(1 << 60)).unwrap_or(Value::NIL)
}

impl Leaf<'_> {
    /// Ask for live images in DIR of the world WORLD (`world::save`).
    pub(crate) fn live_image_start(&mut self, dir: std::path::PathBuf, world: [u8; 32]) {
        self.vm.live_image_ask(dir, world);
    }

    /// The last live image's generation, as `romacs--live-image-generation'
    /// says it: a number, or nil before the first.
    pub(crate) fn live_image_generation(&mut self) -> Value {
        self.vm.live_image_generation().map_or(Value::NIL, |generation| count(u64::from(generation)))
    }

    /// The live images' state, as `romacs--live-image-state' says it.
    pub(crate) fn live_image_state(&mut self) -> crate::prim::Out {
        self.vm.live_image_poll();
        let (asked, running, abandoned, why, last) = self.vm.live_image_state();
        let (why, last) = (why.map(str::to_owned), last.cloned());
        let why = why.map_or(Value::NIL, |why| self.string(&why));
        let last = match last {
            None => Value::NIL,
            Some(written) => self.written_plist(&written),
        };
        let flag = |on: bool| if on { Value::TRUE } else { Value::NIL };
        Ok(plist(self, &[("asked", flag(asked)), ("running", flag(running)), ("abandoned", count(abandoned)), ("why", why), ("last", last)]))
    }

    /// WRITTEN as a plist: its file, time, generation and pass.
    fn written_plist(&mut self, written: &crate::world::save::Written) -> Value {
        let pass = &written.pass;
        let [p50, p99, max] = pass.cpu.map(|us| count(u64::from(us)));
        let pass = plist(self, &[("steps", count(pass.steps as u64)), ("cpu-p50-us", p50), ("cpu-p99-us", p99), ("cpu-max-us", max)]);
        let file = self.string(&written.path.to_string_lossy());
        let at = written.at.duration_since(std::time::UNIX_EPOCH).map_or(0.0, |since| since.as_secs_f64());
        let at = self.float(at);
        plist(self, &[("file", file), ("at", at), ("generation", count(u64::from(written.generation))), ("pass", pass)])
    }
}
