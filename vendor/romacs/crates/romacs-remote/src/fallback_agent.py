# Zero-dependency Python 3 fallback remote agent speaking RMTR v1 (Codec::Json).
import base64, errno, fcntl, grp, hashlib, json, os, platform, pty, pwd
import shutil, signal, socket, stat, struct, subprocess, sys, termios, threading, time, zlib

MAGIC = b"RMTR"
PROTO_VER = 1
CODEC_JSON = 1
FLAG_DEFLATE = 1
MAX_FRAME = 16 * 1024 * 1024
COMPRESS_THRESH = 65536
VC_MARKERS = ((".git", "Git"), (".hg", "Hg"), (".svn", "SVN"), (".bzr", "Bzr"))

_write_lock = threading.Lock()
_procs = {}
_procs_lock = threading.Lock()
_next_proc_id = 1
_in_flight = {}
_in_flight_lock = threading.Lock()
_uid_cache = {}
_gid_cache = {}


def _uid_name(u):
    if u not in _uid_cache:
        try:
            _uid_cache[u] = pwd.getpwuid(u).pw_name
        except KeyError:
            _uid_cache[u] = None
    return _uid_cache[u]


def _gid_name(g):
    if g not in _gid_cache:
        try:
            _gid_cache[g] = grp.getgrgid(g).gr_name
        except KeyError:
            _gid_cache[g] = None
    return _gid_cache[g]


def _read_exact(stream, n):
    chunks = []
    rem = n
    while rem > 0:
        b = stream.read(rem)
        if not b:
            raise EOFError("short read")
        chunks.append(b)
        rem -= len(b)
    return b"".join(chunks)


def _send_frame(out, obj):
    raw = json.dumps(obj, separators=(",", ":")).encode("utf-8")
    flags = 0
    if len(raw) >= COMPRESS_THRESH:
        comp = zlib.compress(raw, 1)
        if len(comp) + 64 < len(raw):
            raw = comp
            flags = FLAG_DEFLATE
    hdr = struct.pack("<IB", len(raw), flags)
    with _write_lock:
        out.write(hdr)
        out.write(raw)
        out.flush()


def _recv_frame(inp):
    hdr = _read_exact(inp, 5)
    length, flags = struct.unpack("<IB", hdr)
    if length > MAX_FRAME:
        raise ValueError("frame too large")
    body = _read_exact(inp, length)
    if flags & FLAG_DEFLATE:
        body = zlib.decompress(body)
    return json.loads(body.decode("utf-8"))


def _err_from_os(exc):
    code_map = {
        errno.ENOENT: "NotFound",
        errno.EACCES: "PermissionDenied",
        errno.EPERM: "PermissionDenied",
        errno.EEXIST: "AlreadyExists",
        errno.EISDIR: "IsDirectory",
        errno.ENOTDIR: "NotDirectory",
        errno.EINVAL: "InvalidInput",
    }
    en = getattr(exc, "errno", None)
    return {"Error": {"code": code_map.get(en, "Io"), "errno": en, "message": str(exc)}}


def _file_kind(mode):
    if stat.S_ISLNK(mode): return "Symlink"
    if stat.S_ISDIR(mode): return "Directory"
    if stat.S_ISREG(mode): return "Regular"
    if stat.S_ISFIFO(mode): return "Fifo"
    if stat.S_ISSOCK(mode): return "Socket"
    if stat.S_ISCHR(mode): return "CharDevice"
    if stat.S_ISBLK(mode): return "BlockDevice"
    return "Other"


def _stat_attr(path, follow):
    try:
        st = os.stat(path) if follow else os.lstat(path)
    except OSError as e:
        if e.errno in (errno.ENOENT, errno.ENOTDIR):
            return None
        raise
    target = None
    if stat.S_ISLNK(st.st_mode):
        try:
            target = os.readlink(path)
        except OSError:
            target = None
    return {
        "kind": _file_kind(st.st_mode),
        "symlink_target": target,
        "nlinks": st.st_nlink,
        "uid": st.st_uid,
        "gid": st.st_gid,
        "atime_sec": int(st.st_atime),
        "atime_nsec": int(st.st_atime_ns % 1_000_000_000),
        "mtime_sec": int(st.st_mtime),
        "mtime_nsec": int(st.st_mtime_ns % 1_000_000_000),
        "ctime_sec": int(st.st_ctime),
        "ctime_nsec": int(st.st_ctime_ns % 1_000_000_000),
        "size": st.st_size,
        "mode": st.st_mode,
        "inode": st.st_ino,
        "dev": st.st_dev,
    }


def _find_vc(path):
    cur = path if os.path.isdir(path) else os.path.dirname(path)
    while cur:
        for marker, kind in VC_MARKERS:
            if os.path.exists(os.path.join(cur, marker)):
                return cur, kind
        parent = os.path.dirname(cur)
        if parent == cur:
            break
        cur = parent
    return None, None


def _handle_read_dir(path, with_attrs):
    entries = []
    users = {}
    groups = {}
    if with_attrs:
        for sp in (".", ".."):
            a = _stat_attr(os.path.join(path, sp), False)
            if a:
                un = _uid_name(a["uid"])
                gn = _gid_name(a["gid"])
                if un is not None: users[a["uid"]] = un
                if gn is not None: groups[a["gid"]] = gn
            entries.append({"name": sp, "attr": a})
    with os.scandir(path) as it:
        for de in it:
            a = None
            if with_attrs:
                try:
                    a = _stat_attr(de.path, False)
                    if a:
                        un = _uid_name(a["uid"])
                        gn = _gid_name(a["gid"])
                        if un is not None: users[a["uid"]] = un
                        if gn is not None: groups[a["gid"]] = gn
                except OSError:
                    a = None
            entries.append({"name": de.name, "attr": a})
    entries.sort(key=lambda e: e["name"])
    return {
        "DirListing": {
            "entries": entries,
            "uid_names": list(users.items()),
            "gid_names": list(groups.items()),
            "watched": False,
        }
    }


def _handle_read_file(path, offset, max_bytes, if_hash):
    with open(path, "rb") as f:
        st = os.fstat(f.fileno())
        if offset:
            f.seek(offset)
        data = f.read() if max_bytes is None else f.read(max_bytes)
    digest = hashlib.sha256(data).digest()
    want = base64.b64decode(if_hash) if if_hash is not None else None
    unchanged = want is not None and want == digest
    return {
        "FileData": {
            "data": "" if unchanged else base64.b64encode(data).decode("ascii"),
            "total_size": st.st_size,
            "mtime_sec": int(st.st_mtime),
            "mtime_nsec": int(st.st_mtime_ns % 1_000_000_000),
            "sha256": base64.b64encode(digest).decode("ascii"),
            "unchanged": unchanged,
        }
    }


def _handle_write_file(path, data_b64, offset, append, atomic, mode):
    data = base64.b64decode(data_b64)
    if atomic and not append and offset is None:
        existing_mode = None
        try:
            existing_mode = stat.S_IMODE(os.stat(path).st_mode)
        except OSError:
            pass
        parent = os.path.dirname(path) or "."
        tmp = os.path.join(parent, f".{os.path.basename(path)}.romacs-tmp-{os.getpid()}-{time.time_ns()}")
        try:
            fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, mode if mode is not None else (existing_mode or 0o644))
            try:
                os.write(fd, data)
            finally:
                os.close(fd)
            os.replace(tmp, path)
        except Exception:
            try:
                os.unlink(tmp)
            except OSError:
                pass
            raise
    else:
        flags = os.O_WRONLY | os.O_CREAT | (os.O_APPEND if append else (0 if offset is not None else os.O_TRUNC))
        fd = os.open(path, flags, mode if mode is not None else 0o644)
        try:
            if offset is not None:
                os.lseek(fd, offset, os.SEEK_SET)
            os.write(fd, data)
        finally:
            os.close(fd)
    return {"WriteOk": {"written": len(data), "attr": _stat_attr(path, False)}}


def _handle_exec(p, cancel_ev):
    env = os.environ.copy()
    for k, v in p["env"]:
        env[k] = v
    stdin_bytes = base64.b64decode(p["stdin"]) if p["stdin"] is not None else None
    proc = subprocess.Popen(
        [p["program"]] + p["args"],
        cwd=p["cwd"],
        env=env,
        stdin=subprocess.PIPE if stdin_bytes is not None else subprocess.DEVNULL,
        stdout=subprocess.PIPE if p["capture_stdout"] else subprocess.DEVNULL,
        stderr=subprocess.PIPE if p["capture_stderr"] else subprocess.DEVNULL,
    )
    if stdin_bytes is not None and proc.stdin is not None:
        def _feed():
            try:
                proc.stdin.write(stdin_bytes)
                proc.stdin.close()
            except OSError:
                pass
        threading.Thread(target=_feed, daemon=True).start()
    out_chunks, err_chunks = [], []
    threads = []
    if proc.stdout is not None:
        t = threading.Thread(target=lambda: out_chunks.append(proc.stdout.read()), daemon=True)
        t.start()
        threads.append(t)
    if proc.stderr is not None:
        t = threading.Thread(target=lambda: err_chunks.append(proc.stderr.read()), daemon=True)
        t.start()
        threads.append(t)
    if cancel_ev.is_set():
        proc.kill()
        proc.wait()
        return {"Error": {"code": "Cancelled", "errno": None, "message": "Remote command cancelled"}}
    proc.wait()
    for t in threads:
        t.join()
    if cancel_ev.is_set():
        return {"Error": {"code": "Cancelled", "errno": None, "message": "Remote command cancelled"}}
    rc = proc.returncode
    return {
        "Exec": {
            "exit_code": rc if rc >= 0 else None,
            "signal": -rc if rc < 0 else None,
            "stdout": base64.b64encode(b"".join(out_chunks)).decode("ascii"),
            "stderr": base64.b64encode(b"".join(err_chunks)).decode("ascii"),
        }
    }


def _handle_proc_spawn(out, p):
    global _next_proc_id
    env = os.environ.copy()
    for k, v in p["env"]:
        env[k] = v
    pty_size = p.get("pty")
    tty_name = None
    master_fd = None
    if pty_size is not None:
        cols, rows = pty_size
        master_fd, slave_fd = pty.openpty()
        try:
            tty_name = os.ttyname(slave_fd)
        except OSError:
            tty_name = None
        try:
            fcntl.ioctl(slave_fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        except OSError:
            pass
        proc = subprocess.Popen(
            [p["program"]] + p["args"],
            cwd=p["cwd"],
            env=env,
            stdin=slave_fd,
            stdout=slave_fd,
            stderr=slave_fd,
            start_new_session=True,
            close_fds=True,
        )
        os.close(slave_fd)
    else:
        proc = subprocess.Popen(
            [p["program"]] + p["args"],
            cwd=p["cwd"],
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
    with _procs_lock:
        pid_id = _next_proc_id
        _next_proc_id += 1
        _procs[pid_id] = {"proc": proc, "master": master_fd}

    def _pump_fd(fd, is_err):
        try:
            while True:
                data = os.read(fd, 16384)
                if not data:
                    break
                _send_frame(out, {"Event": {"ProcOutput": {"proc_id": pid_id, "stderr": is_err, "data": base64.b64encode(data).decode("ascii")}}})
        except OSError:
            pass

    readers = []
    if master_fd is not None:
        t = threading.Thread(target=_pump_fd, args=(master_fd, False), daemon=True)
        t.start()
        readers.append(t)
    else:
        if proc.stdout:
            t = threading.Thread(target=_pump_fd, args=(proc.stdout.fileno(), False), daemon=True)
            t.start()
            readers.append(t)
        if proc.stderr:
            t = threading.Thread(target=_pump_fd, args=(proc.stderr.fileno(), bool(p.get("separate_stderr"))), daemon=True)
            t.start()
            readers.append(t)

    def _reaper():
        for t in readers:
            t.join()
        rc = proc.wait()
        with _procs_lock:
            entry = _procs.pop(pid_id, None)
        if entry and entry["master"] is not None:
            try:
                os.close(entry["master"])
            except OSError:
                pass
        _send_frame(out, {"Event": {"ProcExit": {"proc_id": pid_id, "exit_code": rc if rc >= 0 else None, "signal": -rc if rc < 0 else None}}})

    threading.Thread(target=_reaper, daemon=True).start()
    return {"ProcSpawned": {"proc_id": pid_id, "pid": proc.pid, "tty_name": tty_name}}


def _handle_project_files(root, ignores, max_entries):
    skip = {".git", "target", "node_modules"} | set(ignores)
    out = []
    for dp, dns, fns in os.walk(root):
        dns[:] = [d for d in dns if d not in skip]
        for fn in fns:
            rel = os.path.relpath(os.path.join(dp, fn), root)
            out.append(rel)
            if len(out) >= max_entries:
                out.sort()
                return {"TextList": out}
    out.sort()
    return {"TextList": out}


def _handle_grep(root, pattern, ci, max_matches):
    needle = pattern.lower() if ci else pattern
    matches = []
    for dp, dns, fns in os.walk(root):
        dns[:] = [d for d in dns if d not in (".git", "target", "node_modules")]
        for fn in fns:
            full = os.path.join(dp, fn)
            try:
                if os.path.getsize(full) > 4 * 1024 * 1024:
                    continue
                with open(full, "rb") as f:
                    raw = f.read()
                if b"\x00" in raw[:512]:
                    continue
                text = raw.decode("utf-8", errors="ignore")
            except OSError:
                continue
            rel = os.path.relpath(full, root)
            for idx, line in enumerate(text.splitlines(), 1):
                hay = line.lower() if ci else line
                col = hay.find(needle)
                if col >= 0:
                    matches.append({"path": rel, "line": idx, "column": col + 1, "text": line[:240]})
                    if len(matches) >= max_matches:
                        return {"GrepMatches": matches}
    return {"GrepMatches": matches}


def _dispatch(out, op, cancel_ev):
    try:
        if op == "Ping":
            return "Pong"
        if op == "SystemProcesses":
            return {"SysProcs": []}
        if not isinstance(op, dict) or len(op) != 1:
            return {"Error": {"code": "InvalidInput", "errno": None, "message": "bad request"}}
        kind, p = next(iter(op.items()))
        if kind == "Hello":
            u = os.getuid()
            g = os.getgid()
            return {"Hello": {
                "server_version": PROTO_VER, "uid": u, "gid": g,
                "user": _uid_name(u) or os.environ.get("USER", str(u)),
                "home": os.path.expanduser("~"), "hostname": socket.gethostname(),
                "os": sys.platform, "arch": platform.machine(), "pid": os.getpid(),
                "capabilities": 1 | 8 | 16, "daemon_epoch": 1, "backend": "python3-fallback",
            }}
        if kind == "Stat":
            return {"Stat": _stat_attr(p["path"], p["follow_links"])}
        if kind == "Access":
            m = p["mode"]
            flags = os.F_OK | (os.R_OK if m & 4 else 0) | (os.W_OK if m & 2 else 0) | (os.X_OK if m & 1 else 0)
            return {"Bool": os.access(p["path"], flags)}
        if kind == "Truename":
            return {"Text": os.path.realpath(p["path"])}
        if kind == "ReadLink":
            try:
                return {"OptText": os.readlink(p["path"])}
            except OSError:
                return {"OptText": None}
        if kind == "OpenProbe":
            path = p["path"]
            attr = _stat_attr(path, False)
            canon = os.path.realpath(path)
            readable = os.access(path, os.R_OK)
            writable = os.access(path, os.W_OK) if attr is not None else os.access(os.path.dirname(path) or "/", os.W_OK)
            vc_root, vc_kind = _find_vc(canon) if p["find_vc"] else (None, None)
            return {"OpenProbe": {"attr": attr, "truename": canon, "readable": readable, "writable": writable, "vc_root": vc_root, "vc_kind": vc_kind}}
        if kind == "ReadDir":
            return _handle_read_dir(p["path"], p["with_attrs"])
        if kind == "ReadFile":
            return _handle_read_file(p["path"], p["offset"], p["max_bytes"], p["if_hash_differs"])
        if kind == "WriteFile":
            return _handle_write_file(p["path"], p["data"], p["offset"], p["append"], p["atomic"], p["mode"])
        if kind == "Mkdir":
            if p["parents"]:
                os.makedirs(p["path"], exist_ok=True)
            else:
                os.mkdir(p["path"])
            if p["mode"] is not None:
                os.chmod(p["path"], p["mode"])
            return "Ok"
        if kind == "Remove":
            if p["recursive"]:
                shutil.rmtree(p["path"])
            elif p["is_dir"]:
                os.rmdir(p["path"])
            else:
                os.unlink(p["path"])
            return "Ok"
        if kind == "Rename":
            if not p["replace"] and os.path.exists(p["to"]):
                return {"Error": {"code": "AlreadyExists", "errno": errno.EEXIST, "message": "File already exists"}}
            os.replace(p["from"], p["to"])
            return "Ok"
        if kind == "Copy":
            if not p["replace"] and os.path.exists(p["to"]):
                return {"Error": {"code": "AlreadyExists", "errno": errno.EEXIST, "message": "File already exists"}}
            if p["preserve_time"]:
                shutil.copy2(p["from"], p["to"])
            else:
                shutil.copyfile(p["from"], p["to"])
            return "Ok"
        if kind == "Symlink":
            if p["replace"] and os.path.lexists(p["link_path"]):
                os.unlink(p["link_path"])
            os.symlink(p["target"], p["link_path"])
            return "Ok"
        if kind == "HardLink":
            if p["replace"] and os.path.lexists(p["link_path"]):
                os.unlink(p["link_path"])
            os.link(p["target"], p["link_path"])
            return "Ok"
        if kind == "SetModes":
            os.chmod(p["path"], p["mode"])
            return "Ok"
        if kind == "SetTimes":
            os.utime(p["path"], ns=(p["atime_sec"] * 1_000_000_000 + p["atime_nsec"], p["mtime_sec"] * 1_000_000_000 + p["mtime_nsec"]))
            return "Ok"
        if kind == "StatVfs":
            st = os.statvfs(p["path"])
            return {"FsInfo": {"total": st.f_blocks * st.f_frsize, "free": st.f_bfree * st.f_frsize, "avail": st.f_bavail * st.f_frsize}}
        if kind == "ResolveExecPath":
            dirs = [d for d in os.environ.get("PATH", "").split(os.pathsep) if d]
            for extra in p["extra_paths"]:
                if extra not in dirs and os.path.isdir(extra):
                    dirs.append(extra)
            return {"TextList": dirs}
        if kind == "Exec":
            return _handle_exec(p, cancel_ev)
        if kind == "ProcSpawn":
            return _handle_proc_spawn(out, p)
        if kind == "ProcInput":
            with _procs_lock:
                entry = _procs.get(p["proc_id"])
            if not entry:
                return {"Error": {"code": "NotFound", "errno": None, "message": "Unknown remote process"}}
            data = base64.b64decode(p["data"])
            if entry["master"] is not None:
                if data: os.write(entry["master"], data)
                if p["eof"]: os.write(entry["master"], b"\x04")
            elif entry["proc"].stdin:
                if data:
                    entry["proc"].stdin.write(data)
                    entry["proc"].stdin.flush()
                if p["eof"]:
                    entry["proc"].stdin.close()
            return "Ok"
        if kind == "ProcResize":
            with _procs_lock:
                entry = _procs.get(p["proc_id"])
            if entry and entry["master"] is not None:
                fcntl.ioctl(entry["master"], termios.TIOCSWINSZ, struct.pack("HHHH", p["rows"], p["cols"], 0, 0))
            return "Ok"
        if kind == "ProcSignal":
            with _procs_lock:
                entry = _procs.get(p["proc_id"])
            if entry:
                try:
                    os.killpg(entry["proc"].pid, p["signal"])
                except OSError:
                    pass
            return "Ok"
        if kind == "WatchAdd":
            return {"Error": {"code": "Unsupported", "errno": None, "message": "inotify requires native romacs-remote"}}
        if kind == "WatchRemove":
            return "Ok"
        if kind == "ProjectFiles":
            return _handle_project_files(p["root"], p["ignores"], p["max_entries"])
        if kind == "Grep":
            return _handle_grep(p["root"], p["pattern"], p["case_insensitive"], p["max_matches"])
        return {"Error": {"code": "Unsupported", "errno": None, "message": f"Unknown op {kind}"}}
    except OSError as e:
        return _err_from_os(e)
    except Exception as e:
        return {"Error": {"code": "Io", "errno": None, "message": str(e)}}


def main():
    inp = sys.stdin.buffer
    out = sys.stdout.buffer
    out.write(MAGIC + struct.pack("<HB", PROTO_VER, CODEC_JSON))
    out.flush()
    hdr = _read_exact(inp, 7)
    if hdr[:4] != MAGIC:
        return
    # Push unsolicited Hello (id 0) immediately for 0-RTT connect.
    _send_frame(out, {"Response": {"id": 0, "res": _dispatch(out, {"Hello": {}}, threading.Event())}})
    while True:
        try:
            frame = _recv_frame(inp)
        except EOFError:
            break
        if "Cancel" in frame:
            cid = frame["Cancel"]["id"]
            with _in_flight_lock:
                ev = _in_flight.get(cid)
            if ev:
                ev.set()
            continue
        req = frame.get("Request")
        if not req:
            continue
        rid = req["id"]
        op = req["op"]
        blocking = isinstance(op, dict) and next(iter(op.keys())) in ("Exec", "Grep", "ProjectFiles", "ReadFile", "WriteFile")
        if blocking:
            ev = threading.Event()
            with _in_flight_lock:
                _in_flight[rid] = ev
            def _worker(r=rid, o=op, e=ev):
                res = _dispatch(out, o, e)
                with _in_flight_lock:
                    _in_flight.pop(r, None)
                _send_frame(out, {"Response": {"id": r, "res": res}})
            threading.Thread(target=_worker, daemon=True).start()
        else:
            res = _dispatch(out, op, threading.Event())
            _send_frame(out, {"Response": {"id": rid, "res": res}})


if __name__ == "__main__":
    main()
