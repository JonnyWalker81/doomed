//! Leaf bridge between `Vm::remote` (`romacs-remote`) and Lisp primitives for
//! remote paths, cached filesystem operations, search, and discovery.
#![expect(clippy::similar_names, reason = "POSIX atime/mtime/ctime and Lisp key/value bindings mirror standard naming")]
#![expect(clippy::unnecessary_wraps, reason = "Leaf primitive handlers share Out return type")]
#![expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped POSIX access/nanosecond/u32 fields")]
#![expect(clippy::needless_pass_by_value, reason = "RpcError is consumed at the Fault boundary")]
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use romacs_remote::client::RemoteManager;
use romacs_remote::client::tailscale::{discover_ssh_config_hosts, discover_tailscale_peers};
use romacs_remote_proto::msg::{ErrorCode, FileAttr, FileKind, RpcError};
use romacs_remote_proto::path::{Hop, Method, RemotePath, expand_remote_file_name, parse_remote_path};

use super::{Fault, Leaf, Value, Vm};

type Out = std::result::Result<Value, Fault>;

impl Vm {
    /// Shared remote connection manager (also used by `romacs-vm-gui` for remote
    /// `romacs-term` PTYs over the same multiplexed connection).
    pub fn remote_manager(&self) -> Arc<RemoteManager> {
        Arc::clone(&self.remote)
    }
}

fn mode_string(mode: u32, kind: FileKind) -> String {
    let lead = match kind {
        FileKind::Directory => 'd',
        FileKind::Symlink => 'l',
        FileKind::Fifo => 'p',
        FileKind::Socket => 's',
        FileKind::CharDevice => 'c',
        FileKind::BlockDevice => 'b',
        FileKind::Regular | FileKind::Other => '-',
    };
    let mut s = String::with_capacity(10);
    s.push(lead);
    s.push(if mode & 0o400 != 0 { 'r' } else { '-' });
    s.push(if mode & 0o200 != 0 { 'w' } else { '-' });
    s.push(match (mode & 0o100 != 0, mode & 0o4000 != 0) {
        (true, true) => 's',
        (false, true) => 'S',
        (true, false) => 'x',
        (false, false) => '-',
    });
    s.push(if mode & 0o040 != 0 { 'r' } else { '-' });
    s.push(if mode & 0o020 != 0 { 'w' } else { '-' });
    s.push(match (mode & 0o010 != 0, mode & 0o2000 != 0) {
        (true, true) => 's',
        (false, true) => 'S',
        (true, false) => 'x',
        (false, false) => '-',
    });
    s.push(if mode & 0o004 != 0 { 'r' } else { '-' });
    s.push(if mode & 0o002 != 0 { 'w' } else { '-' });
    s.push(match (mode & 0o001 != 0, mode & 0o1000 != 0) {
        (true, true) => 't',
        (false, true) => 'T',
        (true, false) => 'x',
        (false, false) => '-',
    });
    s
}

impl Leaf<'_> {
    pub(crate) fn rpc_fault(&mut self, op: &str, path: &str, err: RpcError) -> Fault {
        if err.code == ErrorCode::Cancelled {
            return Fault::Signal(self.intern("quit"), Value::NIL);
        }
        let cond = match err.code {
            ErrorCode::NotFound => "file-missing",
            ErrorCode::AlreadyExists => "file-already-exists",
            _ => "file-error",
        };
        let op_v = self.string(op);
        let msg_v = self.string(&err.message);
        let path_v = self.string(path);
        let data = self.list(&[op_v, msg_v, path_v]);
        Fault::Signal(self.intern(cond), data)
    }

    pub(crate) fn parse_remote_arg(&mut self, value: Value) -> std::result::Result<RemotePath, Fault> {
        let s = self.string_text(value)?;
        parse_remote_path(&s).ok_or_else(|| Fault::Error(format!("Not a remote file name: {s}")))
    }

    fn time_value(&mut self, sec: i64, nsec: u32) -> Value {
        let hi = self.bigint(sec.div_euclid(65536).into());
        let lo = self.bigint(sec.rem_euclid(65536).into());
        let usec = self.bigint(i64::from(nsec / 1000).into());
        let psec = self.bigint(i64::from((nsec % 1000) * 1000).into());
        self.list(&[hi, lo, usec, psec])
    }

    pub(crate) fn file_attr_to_lisp(
        &mut self,
        attr: &FileAttr,
        id_format: Value,
        uid_names: &HashMap<u32, String>,
        gid_names: &HashMap<u32, String>,
    ) -> Value {
        let integer = self.intern("integer");
        let named = id_format != Value::NIL && id_format != integer;
        let ftype = match attr.kind {
            FileKind::Directory => Value::TRUE,
            FileKind::Symlink => attr
                .symlink_target
                .as_deref()
                .map_or(Value::NIL, |t| self.string(t)),
            _ => Value::NIL,
        };
        let links = self.bigint(attr.nlinks.into());
        let uid = if named {
            match uid_names.get(&attr.uid) {
                Some(n) => self.string(n),
                None => self.string(&attr.uid.to_string()),
            }
        } else {
            self.bigint(attr.uid.into())
        };
        let gid = if named {
            match gid_names.get(&attr.gid) {
                Some(n) => self.string(n),
                None => self.string(&attr.gid.to_string()),
            }
        } else {
            self.bigint(attr.gid.into())
        };
        let atime = self.time_value(attr.atime_sec, attr.atime_nsec);
        let mtime = self.time_value(attr.mtime_sec, attr.mtime_nsec);
        let ctime = self.time_value(attr.ctime_sec, attr.ctime_nsec);
        let size = self.bigint(attr.size.into());
        let modes = self.string(&mode_string(attr.mode, attr.kind));
        let inode = self.bigint(attr.inode.into());
        let dev = self.bigint(attr.dev.into());
        self.list(&[ftype, links, uid, gid, atime, mtime, ctime, size, modes, Value::TRUE, inode, dev])
    }

    /// True when HANDLER is our built-in `romacs-remote-file-name-handler' and
    /// `romacs-remote-mode' is enabled (allows zero-Lisp Rust fast-path dispatch).
    pub(crate) fn is_native_remote_handler(&mut self, handler: Value) -> std::result::Result<bool, Fault> {
        let sym = self.intern("romacs-remote-file-name-handler");
        if handler != sym {
            return Ok(false);
        }
        let mode_sym = self.intern("romacs-remote-mode");
        let mode_on = self.variable_value(mode_sym)?.is_none_or(|v| v != Value::NIL);
        Ok(mode_on)
    }

    pub(crate) fn remote_read_file_text(
        &mut self,
        filename: Value,
        offset: Value,
        max_bytes: Value,
        try_utf8: bool,
    ) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        let off = offset.integer_value().and_then(|n| u64::try_from(n).ok()).unwrap_or(0);
        let max = if max_bytes == Value::NIL {
            None
        } else {
            max_bytes.integer_value().and_then(|n| u64::try_from(n).ok())
        };
        let (bytes, total, msec, mnsec) = self
            .vm
            .remote
            .read_file(&rp, off, max)
            .map_err(|e| self.rpc_fault("Opening input file", &rp.format(), e))?;
        let is_utf8 = try_utf8 && std::str::from_utf8(&bytes).is_ok();
        let multibyte = is_utf8 && !bytes.is_ascii();
        let data_v = self.make_string(bytes, multibyte);
        let total_v = self.bigint(total.into());
        let mtime_v = self.time_value(msec, mnsec);
        let utf8_v = if is_utf8 { Value::TRUE } else { Value::NIL };
        Ok(self.list(&[data_v, total_v, mtime_v, utf8_v]))
    }

    pub(crate) fn remote_file_p(&mut self, filename: Value) -> Out {
        let s = self.string_text(filename)?;
        Ok(if parse_remote_path(&s).is_some() { Value::TRUE } else { Value::NIL })
    }

    pub(crate) fn remote_parse(&mut self, filename: Value) -> Out {
        let s = self.string_text(filename)?;
        let Some(rp) = parse_remote_path(&s) else { return Ok(Value::NIL) };
        let Some(target) = rp.target() else { return Ok(Value::NIL) };
        let method = self.string(&target.raw_method);
        let user = target.user.as_deref().map_or(Value::NIL, |u| self.string(u));
        let host = self.string(&target.host);
        let port = target.port.map_or(Value::NIL, |p| self.bigint(p.into()));
        let local = self.string(&rp.localname);
        let prefix = self.string(&rp.prefix());
        let conn_key = self.string(&rp.connection_key());
        Ok(self.list(&[method, user, host, port, local, prefix, conn_key]))
    }

    pub(crate) fn remote_make_name(
        &mut self,
        method: Value,
        user: Value,
        host: Value,
        port: Value,
        localname: Value,
    ) -> Out {
        let raw_method = if method == Value::NIL { "ssh".to_owned() } else { self.string_text(method)? };
        let parsed_method = Method::parse(&raw_method).unwrap_or_else(|| Method::Custom(raw_method.clone()));
        let user = if user == Value::NIL { None } else { Some(self.string_text(user)?) };
        let host = self.string_text(host)?;
        let port = if port == Value::NIL {
            None
        } else {
            port.integer_value().and_then(|n| u16::try_from(n).ok())
        };
        let local = if localname == Value::NIL { String::new() } else { self.string_text(localname)? };
        let rp = RemotePath {
            hops: vec![Hop { method: parsed_method, raw_method, user, host, port }],
            localname: local,
        };
        Ok(self.string(&rp.format()))
    }

    pub(crate) fn remote_expand_file_name(&mut self, name: Value, default_dir: Value) -> Out {
        let name_s = self.string_text(name)?;
        let dir_s = if default_dir == Value::NIL { None } else { Some(self.string_text(default_dir)?) };
        let remote = parse_remote_path(&name_s).or_else(|| dir_s.as_deref().and_then(parse_remote_path));
        let Some(rp) = remote else { return Ok(name) };
        let needs_home = name_s.contains('~') || rp.localname.is_empty() || !rp.localname.starts_with('/');
        let home = if needs_home {
            self.vm
                .remote
                .remote_home(&rp)
                .map_err(|e| self.rpc_fault("Expanding remote file name", &name_s, e))?
        } else {
            "/".to_owned()
        };
        match expand_remote_file_name(&name_s, dir_s.as_deref(), &home) {
            Some(expanded) => Ok(self.string(&expanded)),
            None => Ok(name),
        }
    }

    pub(crate) fn remote_connected_p(&mut self, filename: Value) -> Out {
        let s = self.string_text(filename)?;
        let Some(rp) = parse_remote_path(&s) else { return Ok(Value::NIL) };
        Ok(if self.vm.remote.is_connected(&rp) { Value::TRUE } else { Value::NIL })
    }

    pub(crate) fn remote_stat(&mut self, filename: Value, follow: bool, id_format: Value) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        let attr = self
            .vm
            .remote
            .stat(&rp, follow)
            .map_err(|e| self.rpc_fault("Getting attributes", &rp.format(), e))?;
        let Some(attr) = attr else { return Ok(Value::NIL) };
        let empty = HashMap::new();
        Ok(self.file_attr_to_lisp(&attr, id_format, &empty, &empty))
    }

    pub(crate) fn remote_access(&mut self, filename: Value, mode: i64) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        let ok = self
            .vm
            .remote
            .access(&rp, mode as u8)
            .map_err(|e| self.rpc_fault("Checking file access", &rp.format(), e))?;
        Ok(if ok { Value::TRUE } else { Value::NIL })
    }

    pub(crate) fn remote_truename(&mut self, filename: Value) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        let local = self
            .vm
            .remote
            .truename(&rp)
            .map_err(|e| self.rpc_fault("Resolving truename", &rp.format(), e))?;
        Ok(self.string(&rp.with_localname(local).format()))
    }

    pub(crate) fn remote_read_link(&mut self, filename: Value) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        let target = self
            .vm
            .remote
            // HOST(Path::read_link, pure): remote RPC symlink query via RemoteManager
            .read_link(&rp)
            .map_err(|e| self.rpc_fault("Reading symlink", &rp.format(), e))?;
        Ok(target.map_or(Value::NIL, |t| self.string(&t)))
    }

    pub(crate) fn remote_open_probe(&mut self, filename: Value, find_vc: bool) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        let probe = self
            .vm
            .remote
            .open_probe(&rp, find_vc)
            .map_err(|e| self.rpc_fault("Probing remote file", &rp.format(), e))?;
        let empty = HashMap::new();
        let attr_v = probe
            .attr
            .as_ref()
            .map_or(Value::NIL, |a| self.file_attr_to_lisp(a, Value::NIL, &empty, &empty));
        let true_v = self.string(&rp.with_localname(probe.truename).format());
        let vc_root_v = probe
            .vc_root
            .map_or(Value::NIL, |r| self.string(&rp.with_localname(r).format()));
        let vc_kind_v = probe.vc_kind.map_or(Value::NIL, |k| self.intern(&k));
        let k_attr = self.intern(":attr");
        let k_true = self.intern(":truename");
        let k_read = self.intern(":readable");
        let k_write = self.intern(":writable");
        let k_vcr = self.intern(":vc-root");
        let k_vck = self.intern(":vc-kind");
        let read_v = if probe.readable { Value::TRUE } else { Value::NIL };
        let write_v = if probe.writable { Value::TRUE } else { Value::NIL };
        Ok(self.list(&[k_attr, attr_v, k_true, true_v, k_read, read_v, k_write, write_v, k_vcr, vc_root_v, k_vck, vc_kind_v]))
    }

    pub(crate) fn remote_read_dir(&mut self, filename: Value, with_attrs: bool, id_format: Value) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        let listing = self
            .vm
            .remote
            // HOST(read_dir, pure): remote RPC directory listing via RemoteManager
            .read_dir(&rp, with_attrs)
            .map_err(|e| self.rpc_fault("Reading directory", &rp.format(), e))?;
        let uid_map: HashMap<u32, String> = listing.uid_names.into_iter().collect();
        let gid_map: HashMap<u32, String> = listing.gid_names.into_iter().collect();
        let mut items = Vec::with_capacity(listing.entries.len());
        for entry in listing.entries {
            let name_v = self.string(&entry.name);
            let item = if with_attrs {
                let attr_v = entry
                    .attr
                    .as_ref()
                    .map_or(Value::NIL, |a| self.file_attr_to_lisp(a, id_format, &uid_map, &gid_map));
                self.cons(name_v, attr_v)
            } else {
                name_v
            };
            items.push(item);
        }
        Ok(self.list(&items))
    }

    pub(crate) fn remote_read_file(&mut self, filename: Value, offset: Value, max_bytes: Value) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        let off = offset.integer_value().and_then(|n| u64::try_from(n).ok()).unwrap_or(0);
        let max = if max_bytes == Value::NIL {
            None
        } else {
            max_bytes.integer_value().and_then(|n| u64::try_from(n).ok())
        };
        let (bytes, total, msec, mnsec) = self
            .vm
            .remote
            .read_file(&rp, off, max)
            .map_err(|e| self.rpc_fault("Opening input file", &rp.format(), e))?;
        let data_v = self.make_string(bytes, false);
        let total_v = self.bigint(total.into());
        let mtime_v = self.time_value(msec, mnsec);
        Ok(self.list(&[data_v, total_v, mtime_v]))
    }

    pub(crate) fn remote_write_file(
        &mut self,
        filename: Value,
        bytes: Value,
        offset: Value,
        append: bool,
        atomic: bool,
        mode: Value,
    ) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        let raw = self.string_bytes(bytes)?;
        let off = if offset == Value::NIL {
            None
        } else {
            offset.integer_value().and_then(|n| u64::try_from(n).ok())
        };
        let mode_opt = if mode == Value::NIL {
            None
        } else {
            mode.integer_value().and_then(|n| u32::try_from(n).ok())
        };
        let (written, attr) = self
            .vm
            .remote
            .write_file(&rp, raw, off, append, atomic, mode_opt)
            .map_err(|e| self.rpc_fault("Writing file", &rp.format(), e))?;
        let written_v = self.bigint(written.into());
        let empty = HashMap::new();
        let attr_v = attr.as_ref().map_or(Value::NIL, |a| self.file_attr_to_lisp(a, Value::NIL, &empty, &empty));
        Ok(self.cons(written_v, attr_v))
    }

    pub(crate) fn remote_mutate_op(&mut self, op: &str, a: Value, b: Value, flag1: bool, flag2: bool, num: Value) -> Out {
        let rp = self.parse_remote_arg(a)?;
        let res = match op {
            "mkdir" => self.vm.remote.mkdir(&rp, flag1, num.integer_value().and_then(|n| u32::try_from(n).ok())),
            "delete" => self.vm.remote.remove(&rp, flag1, flag2),
            "rename" => {
                let to = self.parse_remote_arg(b)?;
                self.vm.remote.rename(&rp, &to, flag1)
            }
            "copy" => {
                let to = self.parse_remote_arg(b)?;
                self.vm.remote.copy(&rp, &to, flag1, flag2)
            }
            "symlink" => {
                let target = self.string_text(b)?;
                self.vm.remote.symlink(&target, &rp, flag1)
            }
            "hard-link" => {
                let target = self.string_text(b)?;
                self.vm.remote.hard_link(&target, &rp, flag1)
            }
            "set-modes" => {
                let m = num.integer_value().and_then(|n| u32::try_from(n).ok()).unwrap_or(0o644);
                self.vm.remote.set_modes(&rp, m)
            }
            _ => return Err(Fault::Error(format!("Unknown remote op {op}"))),
        };
        res.map_err(|e| self.rpc_fault(op, &rp.format(), e))?;
        Ok(Value::NIL)
    }

    pub(crate) fn remote_set_times(&mut self, filename: Value, asec: i64, ansec: i64, msec: i64, mnsec: i64) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        self.vm
            .remote
            // HOST(escape): remote RPC timestamp update via RemoteManager
            .set_times(&rp, asec, ansec.max(0) as u32, msec, mnsec.max(0) as u32)
            .map_err(|e| self.rpc_fault("Setting file times", &rp.format(), e))?;
        Ok(Value::NIL)
    }

    pub(crate) fn remote_statvfs(&mut self, filename: Value) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        let info = self
            .vm
            .remote
            .statvfs(&rp)
            .map_err(|e| self.rpc_fault("Getting file-system-info", &rp.format(), e))?;
        let total = self.bigint(info.total.into());
        let free = self.bigint(info.free.into());
        let avail = self.bigint(info.avail.into());
        Ok(self.list(&[total, free, avail]))
    }

    pub(crate) fn remote_exec_path(&mut self, filename: Value, extra: Value) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        let extras = self.string_list_arg(extra)?;
        let dirs = self
            .vm
            .remote
            .resolve_exec_path(&rp, extras)
            .map_err(|e| self.rpc_fault("Resolving remote exec-path", &rp.format(), e))?;
        let vals: Vec<_> = dirs.iter().map(|d| self.string(d)).collect();
        Ok(self.list(&vals))
    }

    pub(crate) fn remote_project_files(&mut self, dir: Value, ignores: Value, max_entries: Value) -> Out {
        let rp = self.parse_remote_arg(dir)?;
        let ig = self.string_list_arg(ignores)?;
        let lim = max_entries.integer_value().and_then(|n| u32::try_from(n).ok()).unwrap_or(100_000);
        let files = self
            .vm
            .remote
            .project_files(&rp, ig, lim)
            .map_err(|e| self.rpc_fault("Listing remote project files", &rp.format(), e))?;
        let vals: Vec<_> = files.iter().map(|f| self.string(f)).collect();
        Ok(self.list(&vals))
    }

    pub(crate) fn remote_grep(&mut self, dir: Value, pattern: Value, case_insensitive: bool, max_matches: Value) -> Out {
        let rp = self.parse_remote_arg(dir)?;
        let pat = self.string_text(pattern)?;
        let lim = max_matches.integer_value().and_then(|n| u32::try_from(n).ok()).unwrap_or(5_000);
        let matches = self
            .vm
            .remote
            .grep(&rp, pat, case_insensitive, lim)
            .map_err(|e| self.rpc_fault("Remote grep", &rp.format(), e))?;
        let mut rows = Vec::with_capacity(matches.len());
        for m in matches {
            let p = self.string(&m.path);
            let l = self.bigint(m.line.into());
            let c = self.bigint(m.column.into());
            let t = self.string(&m.text);
            rows.push(self.list(&[p, l, c, t]));
        }
        Ok(self.list(&rows))
    }

    pub(crate) fn remote_connections(&mut self) -> Out {
        let summaries = self.vm.remote.summaries();
        let mut out = Vec::with_capacity(summaries.len());
        for s in summaries {
            let pairs = [
                (":key", self.string(&s.key)),
                (":transport", self.string(&s.transport)),
                (":backend", self.string(&s.backend)),
                (":user", self.string(&s.user)),
                (":home", self.string(&s.home)),
                (":hostname", self.string(&s.hostname)),
                (":os", self.string(&s.os)),
                (":arch", self.string(&s.arch)),
                (":alive", if s.alive { Value::TRUE } else { Value::NIL }),
                (":rtt-us", self.bigint(s.rtt_us.into())),
                (":rpcs", self.bigint(s.rpcs_sent.into())),
                (":cache-hits", self.bigint(s.cache_hits.into())),
                (":cache-misses", self.bigint(s.cache_misses.into())),
            ];
            let mut flat = Vec::with_capacity(pairs.len() * 2);
            for (k, v) in pairs {
                flat.push(self.intern(k));
                flat.push(v);
            }
            out.push(self.list(&flat));
        }
        Ok(self.list(&out))
    }

    pub(crate) fn remote_tailscale_peers(&mut self) -> Out {
        let peers = discover_tailscale_peers();
        let mut out = Vec::with_capacity(peers.len());
        for p in peers {
            let k_name = self.intern(":name");
            let k_dns = self.intern(":dns");
            let k_ip = self.intern(":ip");
            let k_os = self.intern(":os");
            let k_on = self.intern(":online");
            let k_rel = self.intern(":relay");
            let v_name = self.string(&p.name);
            let v_dns = self.string(&p.dns_name);
            let v_ip = self.string(&p.ip);
            let v_os = self.string(&p.os);
            let v_on = if p.online { Value::TRUE } else { Value::NIL };
            let v_rel = self.string(&p.relay);
            out.push(self.list(&[k_name, v_name, k_dns, v_dns, k_ip, v_ip, k_os, v_os, k_on, v_on, k_rel, v_rel]));
        }
        Ok(self.list(&out))
    }

    pub(crate) fn remote_ssh_hosts(&mut self) -> Out {
        let hosts = discover_ssh_config_hosts();
        let vals: Vec<_> = hosts.iter().map(|h| self.string(h)).collect();
        Ok(self.list(&vals))
    }

    pub(crate) fn remote_deploy(&mut self, filename: Value, local_bin: Value) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        let bin_path = if local_bin == Value::NIL {
            crate::host::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.join("romacs-remote")))
                .ok_or_else(|| Fault::Error("Cannot locate local romacs-remote binary".into()))?
        } else {
            std::path::PathBuf::from(self.string_text(local_bin)?)
        };
        let info = self
            .vm
            .remote
            .deploy_native_binary(&rp, Path::new(&bin_path))
            .map_err(|e| self.rpc_fault("Deploying romacs-remote", &rp.format(), e))?;
        Ok(self.string(&info))
    }

    pub(crate) fn vm_remote_disconnect(&mut self, key: &str) -> bool {
        self.vm.remote.disconnect(key)
    }

    pub(crate) fn vm_remote_disconnect_all(&mut self) -> Value {
        let n = self.vm.remote.disconnect_all();
        self.bigint(n.into())
    }

    pub(crate) fn remote_ping(&mut self, filename: Value) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        let us = self
            .vm
            .remote
            .ping_us(&rp)
            .map_err(|e| self.rpc_fault("Pinging remote host", &rp.format(), e))?;
        Ok(self.bigint(us.into()))
    }

    pub(crate) fn remote_invalidate(&mut self, filename: Value) -> Out {
        let rp = self.parse_remote_arg(filename)?;
        self.vm.remote.invalidate(&rp);
        Ok(Value::NIL)
    }

    pub(crate) fn string_list_arg(&mut self, list: Value) -> std::result::Result<Vec<String>, Fault> {
        let mut out = Vec::new();
        let mut cur = list;
        while let Some((head, tail)) = self.pair(cur) {
            out.push(self.string_text(head)?);
            cur = tail;
        }
        Ok(out)
    }
}
