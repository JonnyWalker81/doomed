//! neomacs: a terminal Emacs over the romacs Emacs Lisp VM.
//!
//! `neomacs [ARGS...]` edits in the terminal it runs in (tty/): GNU's
//! `emacs -nw`. `neomacs --batch ARGS...` is GNU's batch session: a VM booted from
//! source through romacs's batch loadup chain
//! (`lisp/session/romacs-loadup-bootstrap.el`), then startup.el's
//! `command-line-1` over ARGS (`--eval`, `-l`, `-f`, `-L`, ...) and
//! `(kill-emacs t)`, as romacs's `romacs--batch-top-level` runs them. An
//! error reaching top level prints to stderr and exits 255, as GNU's does.
//! Modelled on romacs-vm-gui's batch.rs. The VM up to the chain's end
//! comes from a world image when one holds (world.rs).

mod load_path;
mod tty;
mod world;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use romacs_vm::Vm;

#[global_allocator]
static ALLOCATOR: romacs_vm::world::arena::Arena = romacs_vm::world::arena::Arena;

/// The evaluator's stack, romacs-vm-gui's: deep Lisp recursion runs on it.
const EVALUATOR_STACK_SIZE: usize = 64 * 1024 * 1024;


fn main() -> ExitCode {
    let mut args = std::env::args().skip(1).peekable();
    let mut quick = false;
    let mut store = None;
    while let Some(arg) = args.peek() {
        match arg.as_str() {
            "-Q" | "-quick" | "--quick" => quick = true,
            // world.rs: the world store, which a builder is told.
            "--world-store" => {
                args.next();
                store = args.next().map(PathBuf::from);
                continue;
            }
            // tty/init_world.rs: the init world's builder, which a launch starts.
            "--init-world-build" => {
                args.next();
                let size: Vec<u16> = args.by_ref().take(2).filter_map(|n| n.parse().ok()).collect();
                let (cols, rows) = (size.first().copied().unwrap_or(80), size.get(1).copied().unwrap_or(24));
                return tty::build_init_world(store, cols, rows);
            }
            // tty/init_world.rs: a session asks for its init world's rebuild.
            "--init-world-refresh" => {
                args.next();
                let size: Vec<u16> = args.by_ref().take(2).filter_map(|n| n.parse().ok()).collect();
                tty::refresh_init_world(store, size.first().copied().unwrap_or(80), size.get(1).copied().unwrap_or(24));
                return ExitCode::SUCCESS;
            }
            "--batch" | "-batch" => {
                args.next();
                return finish(batch(args.collect(), quick, store));
            }
            _ => break,
        }
        args.next();
    }
    // `command-line' reads -Q itself in a terminal session.
    tty::run(if quick { std::iter::once("-Q".to_owned()).chain(args).collect() } else { args.collect() }, store)
}

fn finish(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("neomacs: {error}");
            ExitCode::FAILURE
        }
    }
}

/// `emacs --batch ARGS`: on an evaluator thread with a deep stack, since
/// the main thread's is the system's 8 MB.
fn batch(args: Vec<String>, quick: bool, store: Option<PathBuf>) -> Result<(), String> {
    // startup.el `command-line' consumes these before `command-line-1'.
    let mut args = args.into_iter().peekable();
    let mut quick = quick;
    while let Some(arg) = args.peek() {
        match arg.as_str() {
            "-Q" | "-quick" | "--quick" => quick = true,
            "-q" | "-no-init-file" | "--no-init-file" | "-no-site-file" | "--no-site-file" => {}
            _ => break,
        }
        args.next();
    }
    let args: Vec<String> = args.collect();
    std::thread::Builder::new()
        .name("neomacs-evaluator".into())
        .stack_size(EVALUATOR_STACK_SIZE)
        .spawn(move || run(&args, quick, store))
        .map_err(|e| format!("spawn evaluator: {e}"))?
        .join()
        .map_err(|_| "the evaluator panicked".to_owned())?
}

fn run(args: &[String], quick: bool, store: Option<PathBuf>) -> Result<(), String> {
    let mut vm = world::boot(store)?;
    environment_load_path(&mut vm)?;
    vm.set_session_host(Some(Box::new(|code| {
        use std::io::Write;
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        std::process::exit(code)
    })));
    let args: Vec<String> = args.iter().map(|arg| lisp_string(arg)).collect();
    vm.eval_source(&format!("(romacs--batch-top-level {} '({}))", if quick { "t" } else { "nil" }, args.join(" ")))?;
    Err("kill-emacs returned".into())
}

/// VM through the batch loadup chain over LISP with LOAD_PATH, from
/// source, on the frame geometry its caller set (GNU batch's initial
/// terminal frame is 80 by 25 one-pixel characters): `noninteractive', the
/// VM's Lisp prelude, then the bootstrap file, which ends by taking the
/// batch session's startup steps (`romacs-batch-startup'), unless a world
/// build stops it at the dump point (world.rs). An interactive session
/// leaves batch after it (tty/session.el).
fn boot(vm: &mut Vm, lisp: &Path, load_path: &[PathBuf]) -> Result<(), String> {
    vm.set_load_path(load_path)?;
    vm.eval_source("(setq noninteractive t)")?;
    vm.install_lisp_prelude()?;
    let bootstrap = lisp.join("session/romacs-loadup-bootstrap.el");
    vm.eval_source(&format!("(load {} nil t t)", lisp_string(&bootstrap.to_string_lossy())))?;
    Ok(())
}

/// GNU's init_lread after a dump: `EMACSLOADPATH`, its empty elements
/// standing for the path the VM booted with. Read after boot, so a world
/// image does not depend on it.
fn environment_load_path(vm: &mut Vm) -> Result<(), String> {
    let Some(env) = std::env::var_os("EMACSLOADPATH") else { return Ok(()) };
    let elements: Vec<String> = std::env::split_paths(&env).map(|dir| lisp_string(&dir.to_string_lossy())).collect();
    vm.eval_source(&format!(
        "(setq load-path (let ((default load-path)) (apply #'append (mapcar (lambda (d) (if (equal d \"\") default (list d))) '({})))))",
        elements.join(" ")))?;
    Ok(())
}

/// The runtime tree's `lisp/`, canonical: the VM finds the tree (its build
/// directory's record, `ROMACS_RUNTIME_ROOT`, or one beside the executable).
fn lisp_dir() -> Result<PathBuf, String> {
    let lisp: PathBuf = romacs_vm::host::runtime_root().join("lisp");
    Path::new(&lisp).canonicalize().map_err(|e| format!("Lisp directory {}: {e}", lisp.display()))
}

/// TEXT as a Lisp string literal.
fn lisp_string(text: &str) -> String {
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t");
    format!("\"{escaped}\"")
}
