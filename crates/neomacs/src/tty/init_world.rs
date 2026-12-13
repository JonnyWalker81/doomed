//! The init world: a terminal session's state once its init file has run
//! (Doom's whole startup, for one), as a world image (`romacs_vm::world`),
//! so a later session skips reading, compiling and running the init
//! file. It is GNU's dumped Emacs taken one step further, to the state the
//! init file leaves, and restored as a dumped Emacs is: what a process
//! makes for itself is made again after the restore (init-world.el
//! `neomacs--init-world-resume`), and the rest of startup, from
//! `after-init-hook` on, runs in the session as it would have.
//!
//! The world is keyed by this executable, the Lisp tree, the terminal's
//! type and colours, and the launch's whole environment but for the names
//! a process sets for itself (`VOLATILE`), all in its recipe; its
//! manifest records every file and directory the build read, each checked
//! again at launch, so an edited config file stales it. A session uses it
//! only when the command line names no option (only files and `+LINE`):
//! an option may change what startup does before the init file. A missing
//! or stale world: the session starts the normal way while a detached
//! builder, in the launch's environment and in `$HOME`, makes the next
//! one. `NEOMACS_INIT_WORLD=off` (or `ROMACS_WORLD=off`) turns it off;
//! `NEOMACS_WORLD_TRACE=1` says on stderr which way a session started.
//!
//! Not re-established: what init computed from the working directory
//! (the builder's is `$HOME`), from files it did not read itself (a login
//! shell's startup files, which `exec-path-from-shell` runs), or from the
//! clock; a process or file watch init left open makes the build refuse
//! to capture, and so does a dynamic module init loaded (its user
//! pointers and functions are this process's: `Object::Module`). Modules
//! that load lazily, after `after-init-hook` (Jinx on
//! `emacs-startup-hook`), leave the image as it was.

use romacs_vm::Vm;
use romacs_vm::world::store::{Launch, UNPINNED, World};
use std::path::{Path, PathBuf};

const LISP: &str = include_str!("init-world.el");

/// Environment names a process sets for itself, or a terminal, a
/// multiplexer, a prompt or an agent sets per window or per login: no
/// part of the key, and not what init should depend on. A restored
/// session takes each from its own environment (`resume_form`).
const VOLATILE: &[&str] = &[
    "REX_BLOCK", "OSC7577_TOKEN", "STARSHIP_SESSION_KEY", "SSH_AUTH_SOCK", "SSH_AGENT_PID", "SSH_CONNECTION", "SSH_CLIENT",
    "SSH_TTY", "GPG_TTY", "TMUX", "ZELLIJ_SESSION_NAME", "ZELLIJ_PANE_ID", "WEZTERM_UNIX_SOCKET", "KITTY_LISTEN_ON",
    "ATUIN_SESSION", "ATUIN_HISTORY_ID",
    "PWD", "OLDPWD", "SHLVL", "_", "COLUMNS", "LINES", "TERM_SESSION_ID", "ITERM_SESSION_ID", "WINDOWID",
    "SECURITYSESSIONID", "TMUX_PANE", "KITTY_WINDOW_ID", "KITTY_PID", "WEZTERM_PANE", "ALACRITTY_WINDOW_ID",
    "GHOSTTY_RESOURCES_DIR", "Apple_PubSub_Socket_Render", "__CF_USER_TEXT_ENCODING", "XPC_SERVICE_NAME",
    "XPC_FLAGS", "ROMACS_WORLD_BUILD", "ROMACS_WORLD_LOCK_FD", "NEOMACS_WORLD_TRACE", "NEOMACS_TTY_STATS",
    "NEOMACS_LOAD_PROFILE", "NEOMACS_STAGE_TRACE",
];

/// The terminal a session shows on, as the builder and the session see it.
pub struct Screen {
    pub cols: u16,
    pub rows: u16,
    pub tty_type: String,
    pub cells: i64,
}

/// Whether a session with ARGS may start from the init world.
pub fn eligible(args: &[String]) -> bool {
    !romacs_vm::world::store::disabled()
        && std::env::var_os("NEOMACS_INIT_WORLD").is_none_or(|v| v != "off")
        && args.iter().all(|arg| !arg.starts_with('-'))
}

fn world(store: Option<PathBuf>, tty_type: &str, cells: i64) -> Option<World> {
    let store = store.or_else(super::super::world::default_store)?;
    let lisp = super::super::lisp_dir().ok()?;
    let load_path = super::super::load_path::batch_load_path(&lisp).ok()?;
    let home = std::env::var("HOME").ok().filter(|h| Path::new(h).is_absolute())?;
    let exe = std::env::current_exe().map_or_else(|e| e.to_string(), |p| p.display().to_string());
    let path: Vec<String> = load_path.iter().map(|p| p.display().to_string()).collect();
    let mut env: Vec<String> = std::env::vars_os()
        .filter(|(name, _)| !VOLATILE.iter().any(|v| name == v))
        .map(|(name, value)| format!("env {}={}", name.to_string_lossy(), value.to_string_lossy()))
        .collect();
    env.sort();
    let mut recipe = vec!["consumer neomacs-init".into(), "launch tty".into(), format!("exe {exe}"),
                          format!("lisp {}", lisp.display()), format!("load-path {}", serde_json::to_string(&path).unwrap_or_default()),
                          format!("terminal {tty_type} {cells}"), format!("{UNPINNED}{home}")];
    recipe.extend(env);
    match World::new(store, recipe) {
        Ok(world) => Some(world),
        Err(error) => {
            trace(&serde_json::json!({"init-world": "none", "reason": error.to_string()}));
            None
        }
    }
}

/// The init world's VM, restored and reinitialized, before the session's
/// hosts and the rest of startup; None when there is none to use (a
/// builder may have been started for the next session).
pub fn restore(store: Option<PathBuf>, screen: &Screen) -> Option<Vm> {
    let t0 = std::time::Instant::now();
    let world = world(store.clone(), &screen.tty_type, screen.cells)?;
    let builder = || {
        let mut args: Vec<std::ffi::OsString> = Vec::new();
        args.extend(["--world-store".into(), world.store.clone().into_os_string()]);
        args.extend(["--init-world-build".into(), screen.cols.to_string().into(), screen.rows.to_string().into()]);
        args
    };
    match world.launch::<()>(builder, false, |_| {}) {
        Launch::Restored { mut vm, .. } => {
            let t1 = std::time::Instant::now();
            vm.world_reinit();
            trace(&serde_json::json!({"init-world": "restored", "launch_ms": (t1 - t0).as_secs_f64() * 1e3,
                                      "reinit_ms": t1.elapsed().as_secs_f64() * 1e3}));
            Some(*vm)
        }
        Launch::Chain { reason } => {
            trace(&serde_json::json!({"init-world": "not used", "reason": reason}));
            if tracing() {
                for stale in world.stale_records() {
                    trace(&serde_json::json!({"init-world": "stale record", "record": changed(&stale)}));
                }
            }
            None
        }
        Launch::Build => None,
    }
}

/// A stale record (`World::stale_records`) said briefly: its kind, path
/// and question, and what changed: names a listing gained or lost, else
/// each field of the answer that differs, as it was and as it is.
fn changed(stale: &serde_json::Value) -> serde_json::Value {
    use serde_json::{Value, json};
    let (was, now) = (&stale["stale"], &stale["now"]);
    let what = if was["kind"] == "dir-list" {
        let names = |v: &Value| -> std::collections::BTreeSet<String> {
            v["names"].as_array().into_iter().flatten().map(|n| n.as_str().map_or_else(|| n.to_string(), str::to_owned)).collect()
        };
        let (a, b) = (names(was), names(now));
        // A listing keyed by a pattern (`match') went stale by the names it matches.
        json!({"added": b.difference(&a).collect::<Vec<_>>(), "removed": a.difference(&b).collect::<Vec<_>>(), "match": was["match"]})
    } else if let (Some(a), Some(b)) = (was["result"].as_object(), now["result"].as_object()) {
        let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
        keys.into_iter().filter(|k| a.get(*k) != b.get(*k)).map(|k| (k.clone(), json!([a.get(k), b.get(k)]))).collect()
    } else {
        json!({"result": [was["result"], now["result"]]})
    };
    json!({"kind": was["kind"], "probe": was["probe"], "path": was["path"], "changed": what})
}

fn tracing() -> bool {
    std::env::var_os("NEOMACS_WORLD_TRACE").is_some()
}

/// `--init-world-refresh COLS ROWS`: start the init world's builder if
/// the image is missing or stale, as a launch on such a terminal would,
/// and exit. A session runs it when it changed what the builder reads.
pub fn refresh(store: Option<PathBuf>, cols: u16, rows: u16) {
    let screen = Screen { cols, rows, tty_type: std::env::var("TERM").unwrap_or_default(), cells: super::capabilities().depth.cells() };
    drop(restore(store, &screen));
}

/// The rest of startup in a restored session whose hosts are attached:
/// GNU's `command-line` from `after-init-hook` on, for ARGS.
pub fn resume_form(args: &[String], screen: &Screen) -> String {
    let args: Vec<String> = args.iter().map(|arg| super::super::lisp_string(arg)).collect();
    let session: Vec<String> = VOLATILE.iter().map(|name| super::super::lisp_string(name)).collect();
    format!("(condition-case err (neomacs--init-world-resume '({}) {} {} '({}))
               (error (funcall command-error-function err \"\" nil)))", args.join(" "), screen.cols, screen.rows, session.join(" "))
}

/// The builder (`--init-world-build COLS ROWS`): the batch chain from
/// source, the terminal session's setup, startup up to the end of the init
/// file, then the image. Exits.
pub fn build(store: Option<PathBuf>, cols: u16, rows: u16) -> ! {
    background();
    let caps = super::capabilities();
    let screen = Screen { cols, rows, tty_type: std::env::var("TERM").unwrap_or_default(), cells: caps.depth.cells() };
    let Some(world) = world(store, &screen.tty_type, screen.cells) else { std::process::exit(1) };
    let code = match world.launch::<()>(Vec::new, false, |_| {}) {
        Launch::Build => {
            // Room for this world and one other of its family (this
            // executable's init worlds): one for another environment or
            // config, say, as each is ~830 MiB.
            if let Err(error) = world.prune_family_keeping(2) {
                eprintln!("neomacs-init-world: prune failed: {error}");
            }
            match built(&world, &screen, caps) {
                Ok(bytes) => {
                    trace(&serde_json::json!({"event": "init-world-build", "image_bytes": bytes}));
                    0
                }
                Err(error) => {
                    eprintln!("neomacs-init-world: build failed: {error}");
                    1
                }
            }
        }
        _ => {
            eprintln!("neomacs-init-world: --init-world-build outside a builder");
            1
        }
    };
    std::process::exit(code)
}

/// This builder yields to the sessions it serves: the lowest CPU priority
/// short of idle, and its disk I/O throttled (on macOS), so a launch that
/// found the image stale starts as fast as one without a builder.
fn background() {
    // SAFETY: plain system calls on this process.
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 15) };
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn setiopolicy_np(iotype: libc::c_int, scope: libc::c_int, policy: libc::c_int) -> libc::c_int;
        }
        // IOPOL_TYPE_DISK, IOPOL_SCOPE_PROCESS, IOPOL_THROTTLE (<sys/resource.h>).
        // SAFETY: a system call on this process.
        unsafe { setiopolicy_np(0, 0, 3) };
    }
}

fn built(world: &World, screen: &Screen, caps: super::render::Caps) -> Result<usize, String> {
    world.begin_recorded_build().map_err(|e| e.to_string())?;
    let lisp = super::super::lisp_dir()?;
    let load_path = super::super::load_path::batch_load_path(&lisp)?;
    let mut vm = Vm::new();
    vm.world_begin();
    vm.set_frame_geometry(80, 25, 1, 1)?;
    super::super::boot(&mut vm, &lisp, &load_path)?;
    super::super::environment_load_path(&mut vm)?;
    super::setup(&mut vm, screen.cols, screen.rows, caps)?;
    vm.eval_source(LISP)?;
    if vm.eval_source("(neomacs--init-world-capture)")?.is_nil() {
        return Err("startup did not reach the end of the init file".into());
    }
    let state = vm.eval_source("(mapconcat #'identity (neomacs--init-world-state-files) \"\\n\")")?;
    let state: Vec<String> = state.as_str().unwrap_or("").lines().filter(|l| !l.is_empty()).map(str::to_owned).collect();
    vm.set_text_terminal(None);
    vm.set_layout_host(None);
    // The recipe keys the environment, but for the names a process sets
    // for itself, which the resume takes from its own; and the state files
    // sessions rewrite (`neomacs--init-world-state-files') key nothing.
    world.finish_recorded_build(vm, (), |record| {
        let path = record["path"].as_str().unwrap_or("");
        record["kind"] != "env" && !state.iter().any(|s| path == s || (s.ends_with('/') && path.starts_with(s.as_str())))
    })
}

fn trace(what: &serde_json::Value) {
    if tracing() {
        eprintln!("neomacs-world: {what}");
    }
}
