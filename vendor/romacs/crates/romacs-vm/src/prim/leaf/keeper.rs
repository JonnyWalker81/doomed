//! The keeper from a leaf (`crate::keeper`).
use super::{Fault, Leaf, Value};
use romacs_keeper::proto::Row;
use romacs_keeper::spawn::{End, Spec, Status};
use romacs_keeper::client::WaitError;
use romacs_keeper::Client;
use romacs_record::Handle;

type Out = std::result::Result<Value, Fault>;

fn failed(message: String) -> Fault { Fault::Error(message) }

fn natural(value: Value) -> std::result::Result<u64, Fault> {
    value.integer_value().and_then(|n| u64::try_from(n).ok()).ok_or_else(|| Fault::Wrong("natnump", value))
}

/// A natural number that fits T: a slot, a signal, a size.
fn small<T: TryFrom<u64>>(value: Value) -> std::result::Result<T, Fault> {
    T::try_from(natural(value)?).map_err(|_| Fault::Wrong("natnump", value))
}

fn handle(value: Value) -> std::result::Result<Handle, Fault> {
    Handle::from_raw(natural(value)?).ok_or_else(|| Fault::Wrong("romacs-keeper-handle-p", value))
}

fn integer(value: impl TryInto<i64>) -> Value {
    Value::integer(value.try_into().unwrap_or(i64::MAX)).expect("fits a fixnum")
}

fn path(bytes: &[u8]) -> std::path::PathBuf { std::path::PathBuf::from(String::from_utf8_lossy(bytes).into_owned()) }

impl Leaf<'_> {
    fn link(&mut self) -> std::result::Result<&mut crate::keeper::Link, Fault> {
        self.vm.keeper.as_mut().ok_or_else(|| failed("This session has no keeper attached".into()))
    }

    /// OP on the keeper's client, each of its waits ended by a quit
    /// (`crate::keeper::interruptible`).
    fn keeper<T>(&mut self, op: impl FnOnce(&mut Client) -> std::result::Result<T, String>) -> std::result::Result<T, Fault> {
        self.keeper_within(romacs_keeper::client::PATIENCE, op)
    }

    /// `Self::keeper`, every wait over WITHIN from now.
    fn keeper_within<T>(&mut self, within: std::time::Duration, op: impl FnOnce(&mut Client) -> std::result::Result<T, String>)
                         -> std::result::Result<T, Fault> {
        let probe = self.native_stop();
        let result = crate::keeper::interruptible(self.link()?, probe, within, op);
        result.map_err(|error| self.keeper_fault(error))
    }

    /// A failed keeper wait as the primitive's fault: a stopped one is the
    /// quit that stopped it.
    fn keeper_fault(&mut self, error: WaitError) -> Fault {
        match error {
            WaitError::Failed(message) => failed(message),
            WaitError::Interrupted => match self.native_poll() {
                Err(fault) => fault,
                Ok(()) => Fault::Signal(self.intern("quit"), Value::NIL),
            },
        }
    }

    fn byte_strings(&mut self, list: Value) -> std::result::Result<Vec<Vec<u8>>, Fault> {
        self.vm.list_values(list).map_err(Fault::Error)?.into_iter().map(|item| self.string_bytes(item)).collect()
    }

    pub(super) fn plist(&mut self, items: &[(&str, Value)]) -> Value {
        items.iter().rev().fold(Value::NIL, |tail, (key, value)| {
            let key = self.intern(key);
            let tail = self.cons(*value, tail);
            self.cons(key, tail)
        })
    }

    fn keeper_status(&mut self, status: Status) -> Value {
        let (name, value) = match status {
            Status::Running => ("running", None),
            Status::Exited(code) => ("exited", Some(code)),
            Status::Signaled(signal) => ("signaled", Some(signal)),
            Status::Stopped(signal) => ("stopped", Some(signal)),
            Status::Continued => ("continued", None),
        };
        let tail = value.map_or(Value::NIL, |value| { let value = integer(value); self.cons(value, Value::NIL) });
        let name = self.intern(name);
        self.cons(name, tail)
    }

    /// A handle's row as a property list.
    fn keeper_row(&mut self, row: &Row) -> Value {
        let boolean = |on: bool| if on { Value::TRUE } else { Value::NIL };
        let process = |pid: u32| if pid == 0 { Value::NIL } else { integer(pid) };
        let slots: Vec<Value> = (0..64i64).filter(|slot| row.open >> slot & 1 == 1).map(|slot: i64| integer(slot)).collect();
        let items = [
            (":handle", integer(row.handle.raw())),
            (":kind", self.string(&row.tag)),
            (":version", integer(row.version)),
            (":metadata", self.make_string(row.metadata.clone(), false)),
            (":kept", boolean(row.kept)),
            (":deadline", if row.deadline == 0 { Value::NIL } else { self.float(std::time::Duration::from_millis(row.deadline).as_secs_f64()) }),
            (":pid", process(row.pid)),
            (":status", self.keeper_status(row.status)),
            (":owner", process(row.owner)),
            (":owner-alive", boolean(row.owner_alive)),
            (":open", self.vm.list_value(&slots)),
        ];
        self.plist(&items)
    }

    /// The spec `spawn' reads from ARGS: ARGV ENV DIRECTORY UMASK SIGMASK
    /// SETSID FDS, where FDS is a list of (NUMBER . END) and END one of
    /// `null', `reads', `writes', `socket', `pty'.
    fn keeper_spec(&mut self, given: &[Value]) -> std::result::Result<Spec, Fault> {
        let [argv, env, directory, umask, sigmask, setsid, fds] = given else { return Err(failed("romacs--keeper-call spawn: wrong arguments".into())) };
        let mut slots = Vec::new();
        for slot in self.vm.list_values(*fds).map_err(Fault::Error)? {
            let (number, end) = self.pair(slot).ok_or_else(|| Fault::Wrong("consp", slot))?;
            let end = match self.symbol_name(end)?.as_str() {
                "null" => End::Null, "reads" => End::Reads, "writes" => End::Writes, "socket" => End::Socket, "pty" => End::Pty,
                _ => return Err(Fault::Wrong("romacs-keeper-end-p", end)),
            };
            slots.push((small(number)?, end));
        }
        Ok(Spec { argv: self.byte_strings(*argv)?, env: self.byte_strings(*env)?, cwd: self.string_bytes(*directory)?,
                  umask: small(*umask)?, limits: Vec::new(), sigmask: natural(*sigmask)?,
                  setsid: *setsid != Value::NIL, fds: slots, pty_size: (80, 24) })
    }

    fn keeper_handed(&mut self, handed: std::result::Result<(Row, Vec<std::os::fd::OwnedFd>), Fault>) -> Out {
        let (row, fds) = handed?;
        self.link()?.hold(&row, fds);
        Ok(self.keeper_row(&row))
    }

    /// Attach to the keeper listening at SOCKET, a quit ending the handshake.
    fn keeper_attach(&mut self, socket: Value) -> Out {
        // A second link would drop the descriptors this one holds.
        if let Some(link) = &self.vm.keeper {
            return Err(failed(format!("This session is attached to the keeper with pid {}; detach first", link.client.keeper.pid)));
        }
        let (socket, probe) = (path(&self.string_bytes(socket)?), self.native_stop());
        let client = crate::host::keeper_attach(&socket, &mut || probe.due()).map_err(|error| self.keeper_fault(error))?;
        let (pid, epoch) = (client.keeper.pid, client.keeper.epoch);
        self.vm.keeper = Some(crate::keeper::Link::new(client));
        let items = [(":pid", integer(pid)), (":incarnation", self.string(&format!("{epoch:016x}")))];
        Ok(self.plist(&items))
    }

    /// The operations on the link itself and on the keeper as a whole.
    fn keeper_session_op(&mut self, name: &str, args: &[Value]) -> Option<Out> {
        let arg = |index: usize| args.get(index).copied().unwrap_or(Value::NIL);
        let done = |result: std::result::Result<(), Fault>| result.map(|()| Value::NIL);
        Some((|| match name {
            "attach" => self.keeper_attach(arg(0)),
            "attached" => Ok(self.vm.keeper.as_ref().map_or(Value::NIL, |link| integer(link.client.keeper.pid))),
            "socket" => {
                // The session's own environment, `process-environment', as every
                // primitive that resolves a variable reads it (GNU egetenv).
                let runtime = crate::prim::prims::environment::egetenv(self, "XDG_RUNTIME_DIR")?
                    .map(|bytes| std::path::PathBuf::from(<std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(bytes)))
                    .ok_or_else(|| failed("XDG_RUNTIME_DIR is not set: no place for a keeper's socket".into()))?;
                let session = String::from_utf8_lossy(&self.string_bytes(arg(0))?).into_owned();
                let socket = romacs_keeper::run::socket_path(&runtime, &session);
                Ok(self.string(&socket.to_string_lossy()))
            }
            "detach" => {
                let result = self.keeper(|client| client.detach(arg(0) != Value::NIL));
                self.vm.keeper = None;
                done(result)
            }
            "list" => self.keeper_list(arg(0)),
            "configure" => { let idle = natural(arg(0))?; done(self.keeper(|client| client.configure(idle))) }
            "close-orphans" => Ok(integer(self.keeper(Client::close_orphans)?)),
            "exec" => { let program = path(&self.string_bytes(arg(0))?); done(self.keeper(|client| crate::host::keeper_exec(client, &program))) }
            "shutdown" => { let result = self.keeper(Client::shutdown); self.vm.keeper = None; done(result) }
            "info" => {
                let info = self.keeper(Client::info)?;
                let items = [(":pid", integer(info.pid)), (":executable", self.string(&format!("{:016x}", info.executable))),
                             (":idle-milliseconds", integer(info.idle_ms)), (":handles", integer(info.handles))];
                Ok(self.plist(&items))
            }
            "executable-hash" => {
                let program = path(&self.string_bytes(arg(0))?);
                let hash = crate::host::read_file(&program).map_or(0, |bytes| romacs_keeper::server::bytes_hash(&bytes));
                Ok(self.string(&format!("{hash:016x}")))
            }
            "events" => {
                // Timers drain events under `inhibit-quit', which no quit
                // ends: healing, draining and finding the keeper again after
                // its exec get one slice each, the next request the full time.
                let events = self.keeper_within(romacs_keeper::client::SLICE, crate::keeper::events)?;
                self.link()?.told(&events);
                let events: Vec<Value> = events.iter().map(|event| match event {
                    romacs_keeper::Event::Status(row) => { let row = self.keeper_row(row); let tag = self.intern("status"); self.cons(tag, row) }
                    romacs_keeper::Event::Exec => { let tag = self.intern("exec"); self.cons(tag, Value::NIL) }
                }).collect();
                Ok(self.vm.list_value(&events))
            }
            _ => Err(Fault::Wrong("", Value::NIL)),
        })()).filter(|out| !matches!(out, Err(Fault::Wrong("", _))))
    }

    /// The keeper's rows, the wait over within SECONDS when they are not nil.
    fn keeper_list(&mut self, seconds: Value) -> Out {
        let patience = romacs_keeper::client::PATIENCE;
        let within = if seconds == Value::NIL { patience } else { self.keeper_seconds(seconds)?.min(patience) };
        let rows = self.keeper_within(within, Client::list)?;
        let rows: Vec<Value> = rows.iter().map(|row| self.keeper_row(row)).collect();
        Ok(self.vm.list_value(&rows))
    }

    /// SECONDS, nil for none, as a wait.
    fn keeper_seconds(&self, seconds: Value) -> std::result::Result<std::time::Duration, Fault> {
        Ok(match seconds.integer_value() {
            _ if seconds == Value::NIL => std::time::Duration::ZERO,
            Some(whole) => std::time::Duration::from_secs(u64::try_from(whole).unwrap_or(0)),
            None => std::time::Duration::try_from_secs_f64(self.float_value(seconds)?).unwrap_or_default(),
        })
    }

    /// The operations on one handle.
    fn keeper_handle_op(&mut self, name: &str, args: &[Value]) -> Option<Out> {
        let arg = |index: usize| args.get(index).copied().unwrap_or(Value::NIL);
        let done = |result: std::result::Result<(), Fault>| result.map(|()| Value::NIL);
        Some((|| match name {
            "spawn" => {
                let (kind, metadata) = (String::from_utf8_lossy(&self.string_bytes(arg(0))?).into_owned(), self.string_bytes(arg(2))?);
                let spec = self.keeper_spec(args.get(4..).unwrap_or(&[]))?;
                let (version, kept) = (small(arg(1))?, arg(3) != Value::NIL);
                // HOST(acquisition): the keeper starts a child for this session
                let handed = self.keeper(|client| client.spawn(&kind, version, &metadata, kept, &spec));
                self.keeper_handed(handed)
            }
            "claim" => {
                let supersedes = if arg(1) == Value::NIL { 0 } else { small(arg(1))? };
                let kept = handle(arg(0))?;
                let handed = self.keeper(|client| client.claim(kept, supersedes));
                self.keeper_handed(handed)
            }
            "release" => self.keeper_release(arg(0)),
            "read" => {
                let timeout = self.keeper_seconds(arg(3))?;
                match self.link()?.read(natural(arg(0))?, small(arg(1))?, small(arg(2))?, timeout).map_err(failed)? {
                    None => Ok(Value::TRUE),
                    Some(bytes) if bytes.is_empty() => Ok(Value::NIL),
                    Some(bytes) => Ok(self.make_string(bytes, false)),
                }
            }
            "write" => {
                let (bytes, timeout) = (self.string_bytes(arg(2))?, self.keeper_seconds(arg(3))?);
                Ok(integer(self.link()?.write(natural(arg(0))?, small(arg(1))?, &bytes, timeout).map_err(failed)?))
            }
            "close-slot" => {
                let (kept, slot) = (handle(arg(0))?, small::<u32>(arg(1))?);
                // The keeper's copy first, the session's on its word: end
                // of file reaches the child when both are closed.
                self.keeper(|client| client.close_slot(kept, slot))?;
                self.link()?.drop_slot(kept.raw(), small(arg(1))?);
                Ok(Value::NIL)
            }
            "close" => self.keeper_close(arg(0), arg(1)),
            "signal" => { let (kept, signal) = (handle(arg(0))?, small(arg(1))?); done(self.keeper(|client| client.signal(kept, signal, arg(2) != Value::NIL))) }
            "set-kept" => { let kept = handle(arg(0))?; done(self.keeper(|client| client.set_kept(kept, arg(1) != Value::NIL))) }
            "set-metadata" => { let (kept, metadata) = (handle(arg(0))?, self.string_bytes(arg(1))?); done(self.keeper(|client| client.set_metadata(kept, &metadata))) }
            "set-deadline" => {
                let at = if arg(1) == Value::NIL { 0 } else {
                    let since = std::time::Duration::try_from_secs_f64(self.float_value(arg(1))?).map_err(|_| Fault::Wrong("natnump", arg(1)))?;
                    u64::try_from(since.as_millis()).unwrap_or(u64::MAX).max(1)
                };
                let kept = handle(arg(0))?;
                done(self.keeper(|client| client.set_deadline(kept, at)))
            }
            _ => Err(Fault::Wrong("", Value::NIL)),
        })()).filter(|out| !matches!(out, Err(Fault::Wrong("", _))))
    }

    fn keeper_release(&mut self, raw: Value) -> Out {
        let kept = handle(raw)?;
        self.keeper(|client| client.release(kept))?;
        self.link()?.release(kept.raw());
        Ok(Value::NIL)
    }

    fn keeper_close(&mut self, raw: Value, sig: Value) -> Out {
        let (kept, signal) = (handle(raw)?, if sig == Value::NIL { 0 } else { small(sig)? });
        self.keeper(|client| client.close(kept, signal))?;
        self.link()?.forget(kept.raw());
        Ok(Value::NIL)
    }

    pub(crate) fn keeper_call(&mut self, op: Value, args: &[Value]) -> Out {
        let name = self.symbol_name(op)?;
        if name == "protocol-version" {
            return Ok(self.vm.keeper.as_ref()
                .and_then(|link| link.client.version(romacs_keeper::proto::CLASS).ok())
                .map_or(Value::NIL, integer));
        }
        // Every wait on the keeper is one a quit may end (`Self::keeper`).
        self.quittable(|cx| cx.keeper_session_op(&name, args).or_else(|| cx.keeper_handle_op(&name, args))
            .unwrap_or_else(|| Err(Fault::Wrong("romacs-keeper-operation-p", op))))
    }
}
