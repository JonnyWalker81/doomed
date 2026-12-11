//! Remote process execution (`Exec`), multiplexed async process attachment onto
//! `subprocess.rs`, remote signal/resize/EOF hooks, and remote watch draining.
#![expect(clippy::too_many_arguments, reason = "mirrors Emacs process-file / make-process primitive arities")]
#![expect(clippy::unnecessary_wraps, reason = "Leaf process hooks return Result to match process.rs")]
#![expect(clippy::similar_names, reason = "POSIX pid/ppid bindings mirror Emacs process-attributes")]
#![expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "validated positive PTY dimensions and watch IDs")]
use std::os::fd::AsFd;

use romacs_remote_proto::msg::WatchEventKind;

use crate::subprocess::{self as sp, Channel, Slot};

use super::{Fault, Leaf, Value};

type Out = std::result::Result<Value, Fault>;

fn fixnum(n: i64) -> Value {
    Value::integer(n).unwrap_or(Value::NIL)
}

impl Leaf<'_> {
    pub(crate) fn remote_exec(
        &mut self,
        dir: Value,
        program: Value,
        args: Value,
        env: Value,
        stdin: Value,
        capture_stdout: bool,
        capture_stderr: bool,
    ) -> Out {
        let rp = self.parse_remote_arg(dir)?;
        let prog = self.string_text(program)?;
        let arg_vec = self.string_list_arg(args)?;
        let env_vec = self.env_pairs_arg(env)?;
        let stdin_bytes = if stdin == Value::NIL { None } else { Some(self.string_bytes(stdin)?) };
        let remote = self.vm.remote_manager();
        let res = remote
            .exec_sync(
                &rp,
                prog,
                arg_vec,
                env_vec,
                stdin_bytes,
                capture_stdout,
                capture_stderr,
                || self.native_poll().is_err(),
            )
            .map_err(|e| self.rpc_fault("Running remote process", &rp.format(), e))?;
        let status_v = if let Some(code) = res.exit_code {
            self.bigint(code.into())
        } else if let Some(sig) = res.signal {
            self.string(&format!("signal {sig}"))
        } else {
            fixnum(1)
        };
        let out_v = self.make_string(res.stdout, false);
        let err_v = self.make_string(res.stderr, false);
        Ok(self.list(&[status_v, out_v, err_v]))
    }

    pub(crate) fn remote_proc_spawn(
        &mut self,
        proc: Value,
        dir: Value,
        argv: Value,
        env: Value,
        pty_cols: Value,
        pty_rows: Value,
        stderrproc: Value,
    ) -> Out {
        let rp = self.parse_remote_arg(dir)?;
        let argv_vec = self.string_list_arg(argv)?;
        let Some((program, rest)) = argv_vec.split_first() else {
            return Err(Fault::Error("Empty command for remote process".into()));
        };
        let env_vec = self.env_pairs_arg(env)?;
        let pty = match (pty_cols.integer_value(), pty_rows.integer_value()) {
            (Some(c), Some(r)) if c > 0 && r > 0 => Some((c as u16, r as u16)),
            _ => None,
        };
        let separate_stderr = stderrproc != Value::NIL;
        let bridge = self
            .vm
            .remote
            .spawn_process(&rp, program.clone(), rest.to_vec(), env_vec, pty, separate_stderr)
            .map_err(|e| self.rpc_fault("Starting remote process", &rp.format(), e))?;
        self.attach_remote_bridge(proc, bridge, pty.is_some(), stderrproc)
    }

    fn attach_remote_bridge(
        &mut self,
        proc: Value,
        bridge: romacs_remote::client::RemoteProcBridge,
        is_pty: bool,
        stderrproc: Value,
    ) -> Out {
        sp::set_nonblocking(bridge.stdout_read.as_fd()).map_err(|e| Fault::Error(e.to_string()))?;
        sp::set_nonblocking(bridge.stdin_write.as_fd()).map_err(|e| Fault::Error(e.to_string()))?;
        if let Some(ref err_fd) = bridge.stderr_read {
            sp::set_nonblocking(err_fd.as_fd()).map_err(|e| Fault::Error(e.to_string()))?;
        }
        let filter = self.process(proc)?.get(Slot::Filter);
        let command = self.process(proc)?.get(Slot::Command);
        let channel = Channel {
            infd: Some(bridge.stdout_read),
            outfd: Some(bridge.stdin_write),
            pid: bridge.remote_pid.cast_signed(),
            remote_proc: Some((bridge.conn_key, bridge.proc_id)),
            reading: filter != Value::TRUE && command != Value::TRUE,
            ..Channel::default()
        };
        let run = self.sym("run");
        self.process_mut(proc).set(Slot::Status, run);
        if let Some(tty) = bridge.tty_name {
            let tty_v = self.string(&tty);
            self.process_mut(proc).set(Slot::TtyName, tty_v);
        }
        let p = self.process_mut(proc);
        p.pid = i64::from(bridge.remote_pid);
        p.alive = true;
        p.pty_in = is_pty;
        p.pty_out = is_pty;
        self.attach_channel(proc, channel);
        if let Some(err_fd) = bridge.stderr_read
            && let Some(c) = self.channel_mut(stderrproc)
        {
            c.infd = Some(err_fd);
            c.outfd = None;
            c.child_stdin = None;
            c.child_stdout = None;
            c.reading = true;
        }
        Ok(proc)
    }

    pub(crate) fn remote_finish_if_eof(&mut self, proc: Value) -> std::result::Result<(), Fault> {
        let remote_id = self.channel(proc).and_then(|c| c.remote_proc.clone());
        let Some((conn_key, proc_id)) = remote_id else { return Ok(()) };
        let status_info = self.vm.remote.take_proc_exit(&conn_key, proc_id);
        let (sym_name, code) = match status_info {
            Some((Some(ec), _)) => ("exit", i64::from(ec)),
            Some((None, Some(sig))) => ("signal", i64::from(sig)),
            _ => ("exit", 0),
        };
        let sym = self.sym(sym_name);
        let status = self.list(&[sym, fixnum(code)]);
        self.process_mut(proc).alive = false;
        self.process_mut(proc).set(Slot::Status, status);
        self.process_tick(proc);
        self.deactivate_process(proc);
        Ok(())
    }

    pub(crate) fn remote_try_signal(&mut self, proc: Value, signo: i32) -> std::result::Result<bool, Fault> {
        let remote_id = self.channel(proc).and_then(|c| c.remote_proc.clone());
        let Some((conn_key, proc_id)) = remote_id else { return Ok(false) };
        let _ = self.vm.remote.signal_process(&conn_key, proc_id, signo);
        Ok(true)
    }

    pub(crate) fn remote_try_window_size(
        &mut self,
        proc: Value,
        width: u16,
        height: u16,
    ) -> std::result::Result<Option<Value>, Fault> {
        let remote_id = self.channel(proc).and_then(|c| c.remote_proc.clone());
        let Some((conn_key, proc_id)) = remote_id else { return Ok(None) };
        let ok = self.vm.remote.resize_process(&conn_key, proc_id, width, height).is_ok();
        Ok(Some(if ok { Value::TRUE } else { Value::NIL }))
    }

    pub(crate) fn remote_watch_add(&mut self, filename: Value, watch_attributes: bool) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        let (key, id) = self
            .vm
            .remote
            .watch_add(&rp, watch_attributes)
            .map_err(|e| self.rpc_fault("Adding remote file watch", &rp.format(), e))?;
        let key_v = self.string(&key);
        let id_v = self.bigint(id.into());
        Ok(self.cons(key_v, id_v))
    }

    pub(crate) fn remote_watch_rm(&mut self, conn_key: Value, watch_id: i64) -> Out {
        let key = self.string_text(conn_key)?;
        let _ = self.vm.remote.watch_remove(&key, watch_id.max(0).cast_unsigned());
        Ok(Value::NIL)
    }

    pub(crate) fn remote_drain_watches(&mut self) -> Out {
        let events = self.vm.remote.drain_watch_events();
        let mut out = Vec::with_capacity(events.len());
        for ev in events {
            let key_v = self.string(&ev.conn_key);
            let id_v = self.bigint(ev.watch_id.into());
            let path_v = self.string(&ev.path);
            let kind_sym = match ev.kind {
                WatchEventKind::Created => "created",
                WatchEventKind::Deleted => "deleted",
                WatchEventKind::Changed => "changed",
                WatchEventKind::Renamed => "renamed",
                WatchEventKind::AttributeChanged => "attribute-changed",
                WatchEventKind::Stopped => "stopped",
            };
            let kind_v = self.intern(kind_sym);
            let to_v = ev.renamed_to.as_deref().map_or(Value::NIL, |t| self.string(t));
            out.push(self.list(&[key_v, id_v, path_v, kind_v, to_v]));
        }
        Ok(self.list(&out))
    }

    pub(crate) fn remote_system_processes(&mut self, dir: Value) -> Out {
        let rp = self.parse_remote_arg(dir)?;
        let procs = self
            .vm
            .remote
            .system_processes(&rp)
            .map_err(|e| self.rpc_fault("Listing remote processes", &rp.format(), e))?;
        let mut out = Vec::with_capacity(procs.len());
        for p in procs {
            let pid = self.bigint(p.pid.into());
            let ppid = self.bigint(p.ppid.into());
            let uid = self.bigint(p.uid.into());
            let user = self.string(&p.user);
            let comm = self.string(&p.comm);
            let args = self.string(&p.args);
            let state = self.string(&p.state);
            let k_ppid = self.intern("ppid");
            let k_euid = self.intern("euid");
            let k_user = self.intern("user");
            let k_comm = self.intern("comm");
            let k_args = self.intern("args");
            let k_state = self.intern("state");
            let a_ppid = self.cons(k_ppid, ppid);
            let a_euid = self.cons(k_euid, uid);
            let a_user = self.cons(k_user, user);
            let a_comm = self.cons(k_comm, comm);
            let a_args = self.cons(k_args, args);
            let a_state = self.cons(k_state, state);
            let alist = self.list(&[a_ppid, a_euid, a_user, a_comm, a_args, a_state]);
            out.push(self.cons(pid, alist));
        }
        Ok(self.list(&out))
    }

    fn env_pairs_arg(&mut self, env: Value) -> std::result::Result<Vec<(String, String)>, Fault> {
        let mut out = Vec::new();
        for entry in self.string_list_arg(env)? {
            if let Some((k, v)) = entry.split_once('=') {
                out.push((k.to_owned(), v.to_owned()));
            }
        }
        Ok(out)
    }
}
