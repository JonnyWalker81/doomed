//! Main-thread bridge between [`crate::file_watch::FileWatch`] and Lisp:
//! synchronous watch registration/removal/validity, native modtime stale
//! filtering for buffer watches, and enqueueing surviving deliveries onto
//! `romacs--special-events`.
use super::{Fault, Leaf, Value, Vm};
use crate::file_watch::{Action, Client, Delivery, Spec, Target};
use crate::forwarded::VisitedModtime;
use std::ffi::OsStr;
use std::os::fd::RawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

type Out = std::result::Result<Value, Fault>;

impl Vm {
    /// Wakeup eventfd of the native file watcher, while any watch or
    /// delivery is live.
    pub(crate) fn file_watch_fd(&self) -> Option<RawFd> {
        self.file_watch.wake_fd()
    }

    /// Both file-notification descriptors keyboard waits poll: the raw
    /// `inotify-*` descriptor and the native file-watch wakeup eventfd.
    pub(crate) fn keyboard_notify_fds(&self) -> [Option<RawFd>; 2] {
        [self.file_notify_fd(), self.file_watch_fd()]
    }

    /// One atomic load: whether routed deliveries wait for main.
    pub(crate) fn file_watch_pending(&self) -> bool {
        self.file_watch.has_deliveries()
    }
}

impl Leaf<'_> {
    /// Register a watch for DIR (and optional basename NAME) with CHANGE /
    /// ATTRIBUTES flags; non-nil BUFFER marks it as a buffer watch.
    pub(crate) fn file_watch_add(
        &mut self,
        dir: Value,
        name: Value,
        change: bool,
        attributes: bool,
        buffer: Value,
    ) -> Out {
        let dir_bytes = self.file_name_bytes(dir)?;
        let target = if name == Value::NIL {
            Target::Directory(dir_bytes)
        } else {
            Target::File { dir: dir_bytes, name: self.file_name_bytes(name)? }
        };
        let client = if buffer == Value::NIL { Client::Callback } else { Client::Buffer };
        let spec = Spec { target, change, attributes, client };
        match self.vm.file_watch.add(spec) {
            Ok(id) => Value::integer(id.cast_signed()).map_err(Fault::Error),
            Err(e) => Err(self.file_notify_error("Could not add watch for file", &e, dir)),
        }
    }

    /// Remove watch ID and cancel any undelivered ordinary events for ID
    /// queued on the watcher thread or in `romacs--special-events`. Returns
    /// an already-read pending `moved-from` for ID as a `(ID deleted FILE)`
    /// event list, or nil.
    pub(crate) fn file_watch_rm(&mut self, id: i64) -> Value {
        let Ok(raw_id) = u64::try_from(id) else { return Value::NIL };
        if raw_id == 0 {
            return Value::NIL;
        }
        let pending = self.vm.file_watch.remove(raw_id);
        self.cancel_special_events_for_watch(id);
        match pending.and_then(|d| {
            let desc = Value::integer(d.id.cast_signed()).ok()?;
            Some(self.delivery_event_with_action(desc, d.action, &d.file, d.file1.as_deref()))
        }) {
            Some(ev) => ev,
            None => Value::NIL,
        }
    }

    /// Whether watch ID is currently registered.
    pub(crate) fn file_watch_valid(&self, id: i64) -> Value {
        if u64::try_from(id).is_ok_and(|id| id > 0 && self.vm.file_watch.valid(id)) {
            Value::TRUE
        } else {
            Value::NIL
        }
    }

    /// Whether any native watch or pending delivery is live.
    pub(crate) fn file_watch_watching(&self) -> Value {
        if self.vm.file_watch.is_watching() { Value::TRUE } else { Value::NIL }
    }

    /// Drain routed deliveries from the watcher thread, filter `Client::Buffer`
    /// deliveries natively against each buffer's visited modtime, and append
    /// surviving `(file-notify EVENT CALLBACK)` records to
    /// `romacs--special-events`. Returns true if any event was enqueued.
    pub(crate) fn file_watch_drain_to_special(&mut self) -> bool {
        let deliveries = self.vm.file_watch.take_deliveries();
        if deliveries.is_empty() {
            return false;
        }
        let ctx = DrainContext::new(self);
        let mut special = Vec::new();
        for delivery in deliveries {
            if let Some(ev) = self.build_special_event(&delivery, &ctx) {
                special.push(ev);
            }
        }
        if special.is_empty() {
            return false;
        }
        self.append_special_events(&special);
        true
    }

    fn build_special_event(&mut self, delivery: &Delivery, ctx: &DrainContext) -> Option<Value> {
        let desc = Value::integer(delivery.id.cast_signed()).ok()?;
        if self.lookup_hash(ctx.descriptors, desc) == Value::NIL {
            return None;
        }
        let action = match delivery.action {
            Action::Overflow if delivery.client == Client::Buffer => Action::Overflow,
            Action::Overflow => return None,
            Action::Stopped | Action::Deleted => delivery.action,
            other if delivery.client == Client::Buffer => {
                if !self.buffer_delivery_needed(desc, ctx) {
                    return None;
                }
                other
            }
            other => other,
        };
        let event = self.delivery_event_with_action(desc, action, &delivery.file, delivery.file1.as_deref());
        let fields = [ctx.file_notify_sym, event, ctx.dispatch_cb];
        Some(self.vm.list_value(&fields))
    }

    fn buffer_delivery_needed(&mut self, desc: Value, ctx: &DrainContext) -> bool {
        let buf = self.lookup_hash(ctx.buffers, desc);
        if buf == Value::NIL || !self.buffer_state(buf).is_some_and(|b| b.live) {
            return false;
        }
        if self.buffer_local_read(ctx.tail_mode_sym, buf).is_ok_and(|v| v != Value::NIL) {
            return true;
        }
        if let Ok(stale_fn) = self.buffer_local_read(ctx.stale_fn_sym, buf)
            && stale_fn != Value::NIL
            && stale_fn != ctx.default_stale_sym
        {
            return true;
        }
        let Ok((state, Some(name))) = self.fileio_modtime(buf) else {
            return false;
        };
        if state == VisitedModtime::Unknown {
            return false;
        }
        let Ok(raw_bytes) = self.file_name_bytes(name) else {
            return true;
        };
        let bytes = raw_bytes.strip_prefix(b"/:").unwrap_or(&raw_bytes);
        !super::fileio::visited_modtime_matches(state, Path::new(OsStr::from_bytes(bytes)))
    }

    fn lookup_hash(&mut self, table: Value, key: Value) -> Value {
        if table == Value::NIL || table == Value::UNBOUND {
            return Value::NIL;
        }
        self.vm.hash_get(table, key, Value::NIL).unwrap_or(Value::NIL)
    }

    fn cancel_special_events_for_watch(&mut self, id: i64) {
        let slot = self.vm.known_slot(crate::known::Known::RomacsSpecialEvents);
        let existing = self.vm.var(slot);
        if existing == Value::NIL {
            return;
        }
        let file_notify_sym = self.intern("file-notify");
        let mut kept = Vec::new();
        let mut cur = existing;
        let mut dropped = false;
        while let Some((car, cdr)) = self.pair(cur) {
            let matches_id = self.pair(car).is_some_and(|(tag, rest)| {
                tag == file_notify_sym
                    && self
                        .pair(rest)
                        .and_then(|(ev, _)| self.pair(ev))
                        .is_some_and(|(desc, _)| desc.integer_value() == Some(id))
            });
            if matches_id {
                dropped = true;
            } else {
                kept.push(car);
            }
            cur = cdr;
        }
        if dropped {
            let list = self.vm.list_value(&kept);
            self.vm.set_var(slot, list);
        }
    }

    fn delivery_event_with_action(&mut self, desc: Value, action: Action, file: &[u8], file1: Option<&[u8]>) -> Value {
        let act_sym = self.intern(action_symbol(action));
        let file_val = decode_file_bytes(self, file);
        if let Some(f1) = file1 {
            let f1_val = decode_file_bytes(self, f1);
            self.vm.list_value(&[desc, act_sym, file_val, f1_val])
        } else {
            self.vm.list_value(&[desc, act_sym, file_val])
        }
    }

    fn append_special_events(&mut self, events: &[Value]) {
        let slot = self.vm.known_slot(crate::known::Known::RomacsSpecialEvents);
        let existing = self.vm.var(slot);
        let mut combined = Vec::new();
        let mut cur = existing;
        while let Some((car, cdr)) = self.pair(cur) {
            combined.push(car);
            cur = cdr;
        }
        combined.extend_from_slice(events);
        let list = self.vm.list_value(&combined);
        self.vm.set_var(slot, list);
    }
}

struct DrainContext {
    descriptors: Value,
    buffers: Value,
    dispatch_cb: Value,
    file_notify_sym: Value,
    tail_mode_sym: Value,
    stale_fn_sym: Value,
    default_stale_sym: Value,
}

impl DrainContext {
    fn new(cx: &mut Leaf<'_>) -> Self {
        let desc_sym = cx.intern("file-notify-descriptors");
        let buf_sym = cx.intern("auto-revert--buffer-by-watch-descriptor");
        Self {
            descriptors: cx.variable_value(desc_sym).ok().flatten().unwrap_or(Value::NIL),
            buffers: cx.variable_value(buf_sym).ok().flatten().unwrap_or(Value::NIL),
            dispatch_cb: cx.intern("romacs--file-watch-event"),
            file_notify_sym: cx.intern("file-notify"),
            tail_mode_sym: cx.intern("auto-revert-tail-mode"),
            stale_fn_sym: cx.intern("buffer-stale-function"),
            default_stale_sym: cx.intern("buffer-stale--default-function"),
        }
    }
}

fn action_symbol(action: Action) -> &'static str {
    match action {
        Action::Created => "created",
        Action::Changed => "changed",
        Action::AttributeChanged => "attribute-changed",
        Action::Deleted => "deleted",
        Action::Renamed => "renamed",
        Action::Stopped => "stopped",
        Action::Overflow => "rescan",
    }
}

fn decode_file_bytes(cx: &mut Leaf<'_>, bytes: &[u8]) -> Value {
    if bytes.is_ascii() {
        cx.make_string(bytes.to_vec(), false)
    } else {
        cx.make_string(crate::text::octets_as_multibyte(bytes).0, true)
    }
}
