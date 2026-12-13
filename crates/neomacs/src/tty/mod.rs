//! `neomacs [FILE...]`: an editing session in the terminal it runs in.
//!
//! The VM lays its frame out in the terminal's character cells, one pixel
//! a cell (`romacs_layout::LayoutEngine::cells`), and has no window system
//! (no `DisplayHost`): `window-system' is nil and the display record says
//! a text terminal (session.el). GNU's command loop runs in Lisp
//! (`romacs--run-command-loop`); each read redisplays through the host's
//! keyboard (`host::Terminal`), which lays the frame out, paints it into a
//! grid of cells and writes what changed, then waits for a key, a resize,
//! a process or the read's deadline, which Lisp computes from its timers.
//! A wait never parks: the one frame's loop blocks as GNU's read_char does.

mod grid;
mod host;
mod init_world;
mod input;
mod paint;
mod render;
mod splash;
mod term;
#[cfg(test)]
mod layout_tests;

use host::{Layout, Stats, Terminal};
use render::{Caps, Depth};
use romacs_vm::TextTerminal;
use std::cell::RefCell;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Instant;

const SESSION: &str = include_str!("session.el");
const ECHO: &str = include_str!("echo.el");

/// GNU's `emacs -nw ARGS`: ARGS as startup.el's `command-line' takes
/// them (`-q', `-Q', `--init-directory', `--debug-init'), then
/// `command-line-1' (files to visit, `-l', `-f', `--eval', `+LINE').
/// `-nw' is the C's in GNU: every neomacs session is a terminal's.
pub fn run(args: Vec<String>, store: Option<std::path::PathBuf>) -> ExitCode {
    let start = Instant::now();
    let args: Vec<String> = args.into_iter().filter(|a| !matches!(a.as_str(), "-nw" | "--no-window-system")).collect();
    let wake = match term::enter() {
        Ok(wake) => wake,
        Err(error) => {
            eprintln!("neomacs: {error}");
            return ExitCode::FAILURE;
        }
    };
    let caps = capabilities();
    let size = term::size();
    splash::start(start, size);
    let session = std::thread::Builder::new()
        .name("neomacs-evaluator".into())
        .stack_size(super::EVALUATOR_STACK_SIZE)
        .spawn(move || session(&args, store, wake, caps, size, start));
    let result = match session {
        Ok(thread) => thread.join().unwrap_or_else(|_| Err("the evaluator panicked".into())),
        Err(error) => Err(format!("spawn evaluator: {error}")),
    };
    splash::stop();
    term::leave();
    term::settle_log();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("neomacs: {error}");
            ExitCode::FAILURE
        }
    }
}

/// `neomacs --init-world-refresh COLS ROWS` (init_world.rs).
pub fn refresh_init_world(store: Option<std::path::PathBuf>, cols: u16, rows: u16) {
    let refresher = std::thread::Builder::new()
        .name("neomacs-evaluator".into())
        .stack_size(super::EVALUATOR_STACK_SIZE)
        .spawn(move || init_world::refresh(store, cols, rows));
    if let Ok(thread) = refresher {
        let _ = thread.join();
    }
}

/// `neomacs --world-store STORE --init-world-build COLS ROWS`: the init
/// world's builder (init_world.rs), started by a launch, on an evaluator
/// thread with the session's stack.
pub fn build_init_world(store: Option<std::path::PathBuf>, cols: u16, rows: u16) -> ExitCode {
    let builder = std::thread::Builder::new()
        .name("neomacs-evaluator".into())
        .stack_size(super::EVALUATOR_STACK_SIZE)
        .spawn(move || init_world::build(store, cols, rows));
    match builder {
        Ok(thread) => {
            let _ = thread.join();
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("neomacs: spawn evaluator: {error}");
            ExitCode::FAILURE
        }
    }
}

/// What the terminal shows, from the environment as GNU reads it: 24-bit
/// colour under `COLORTERM=truecolor` (or `24bit`), else the palette
/// `TERM` names.
pub(crate) fn capabilities() -> Caps {
    let term = std::env::var("TERM").unwrap_or_default();
    let colorterm = std::env::var("COLORTERM").unwrap_or_default();
    let depth = if matches!(colorterm.as_str(), "truecolor" | "24bit") || term.ends_with("-direct") {
        Depth::Direct
    } else if term.contains("256color") {
        Depth::Palette256
    } else {
        Depth::Ansi16
    };
    let program = std::env::var("TERM_PROGRAM").unwrap_or_default();
    let styled_underline = ["kitty", "ghostty", "wezterm", "foot", "alacritty"].iter()
        .any(|t| term.contains(t) || program.to_ascii_lowercase().contains(t));
    Caps { depth, styled_underline }
}

fn session(args: &[String], store: Option<std::path::PathBuf>, wake: std::os::fd::RawFd, caps: Caps, (cols, rows): (u16, u16),
           start: Instant) -> Result<(), String> {
    // The echo area is where messages show now, not stderr.
    romacs_vm::host::set_messages_to_stderr(false);
    // The session after its init file, from the init world when one holds
    // (init_world.rs); else the batch chain's VM, from its world when one
    // holds (world.rs), with no host attached: a world holds none. The
    // terminal's size and hosts come after, the same whichever way it booted.
    let screen = init_world::Screen { cols, rows, tty_type: std::env::var("TERM").unwrap_or_default(), cells: caps.depth.cells() };
    let restored = if init_world::eligible(args) { init_world::restore(store.clone(), &screen) } else { None };
    let resumed = restored.is_some();
    let mut vm = match restored {
        Some(vm) => vm,
        None => {
            let mut vm = super::world::boot(store)?;
            super::environment_load_path(&mut vm)?;
            vm
        }
    };
    let engine = if resumed {
        vm.set_frame_geometry(u32::from(cols), u32::from(rows), 1, 1)?;
        vm.set_text_terminal(Some(TextTerminal { tty_type: screen.tty_type.clone(), color_cells: screen.cells }));
        let (line, column) = vm.canonical_cell();
        let engine = Rc::new(RefCell::new(romacs_layout::LayoutEngine::cells(line, column)));
        vm.set_layout_host(Some(Box::new(Layout { engine: engine.clone() })));
        engine
    } else {
        setup(&mut vm, cols, rows, caps)?
    };
    let stats = Rc::new(RefCell::new(Stats::default()));
    let report = stats.clone();
    vm.set_session_host(Some(Box::new(move |code| {
        splash::stop();
        term::leave();
        term::settle_log();
        report_stats(&report.borrow(), start);
        std::process::exit(code)
    })));
    vm.set_host_input(Some(Box::new(Terminal::new(engine, wake, caps, (cols, rows), stats.clone()))));
    if std::env::var_os("NEOMACS_TTY_STATS").is_some() {
        let booted = start.elapsed();
        stats.borrow_mut().booted = Some(booted);
    }
    if resumed {
        vm.eval_source(&init_world::resume_form(args, &screen))?;
    } else {
        let args: Vec<String> = args.iter().map(|arg| super::lisp_string(arg)).collect();
        // emacs.c main then `top-level': startup.el's `normal-top-level' reads
        // early-init and init, runs the startup hooks and visits the files.
        // An error escaping it is reported as the command loop reports one
        // (keyboard.c top_level_1), and the session goes on.
        vm.eval_source(&format!(
            "(setq command-line-args (cons (expand-file-name invocation-name invocation-directory) '({0})))
             (condition-case err (normal-top-level)
               (error (funcall command-error-function err \"\" nil)))", args.join(" ")))?;
    }
    stats.borrow_mut().started = Some(start.elapsed());
    // keyboard.c command_loop: top level is a catch the loop starts again in.
    loop {
        if let Err(error) = vm.eval_source("(while t (catch 'top-level (romacs--run-command-loop)))") {
            // Nothing the loop's own error report took: say it, and go on.
            let _ = vm.eval_source(&format!("(message \"%s\" {})", super::lisp_string(&error)));
        }
    }
}

/// The terminal session's setup on a VM fresh from the batch chain, before
/// startup: what GNU's C does for `emacs -nw` before `top-level` (session.el),
/// on a COLS by ROWS terminal showing CAPS. The layout engine it attached.
pub(crate) fn setup(vm: &mut romacs_vm::Vm, cols: u16, rows: u16, caps: Caps) -> Result<Rc<RefCell<romacs_layout::LayoutEngine>>, String> {
    vm.set_frame_geometry(u32::from(cols), u32::from(rows), 1, 1)?;
    let (line, column) = vm.canonical_cell();
    let engine = Rc::new(RefCell::new(romacs_layout::LayoutEngine::cells(line, column)));
    vm.set_layout_host(Some(Box::new(Layout { engine: engine.clone() })));
    vm.set_text_terminal(Some(TextTerminal { tty_type: std::env::var("TERM").unwrap_or_default(), color_cells: caps.depth.cells() }));
    let planes = match caps.depth { Depth::Direct => 24, Depth::Palette256 => 8, Depth::Ansi16 => 4 };
    let session = SESSION.replace("%COLS%", &cols.to_string()).replace("%ROWS%", &rows.to_string())
        .replace("%CELLS%", &caps.depth.cells().to_string()).replace("%PLANES%", &planes.to_string());
    // Printing to `t' goes to the echo area, which the terminal shows (echo.el).
    vm.set_echo_area_host(true);
    vm.eval_source(ECHO)?;
    vm.eval_source(&session)?;
    Ok(engine)
}

/// With `NEOMACS_TTY_STATS` set, the session's timings to stderr on exit.
fn report_stats(stats: &Stats, start: Instant) {
    if std::env::var_os("NEOMACS_TTY_STATS").is_none() {
        return;
    }
    let first = stats.first_paint.map(|t| t.duration_since(start));
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
    let mut keys = stats.key_to_paint.clone();
    keys.sort();
    let at = |q: f64| keys.get(((keys.len() as f64 - 1.0) * q).round() as usize).map_or(f64::NAN, |d| ms(*d));
    eprintln!("neomacs-stats booted_ms={:.1} started_ms={:.1} first_paint_ms={:.1} paints={} layout_ms={:.3} render_ms={:.3} snapshot_ms={:.3} bytes={} keys={} key_to_paint_ms_p50={:.3} p90={:.3} max={:.3}",
        stats.booted.map_or(f64::NAN, ms), stats.started.map_or(f64::NAN, ms), first.map_or(f64::NAN, ms),
        stats.paints, ms(stats.layout), ms(stats.render), ms(stats.snapshot), stats.bytes, stats.keys, at(0.5), at(0.9), at(1.0));
    // The snapshot's parts, summed over the session (romacs_vm::phase_times).
    let mut phases: Vec<String> = romacs_vm::phase_times().iter().map(|(name, time)| format!("{name}_ms={:.3}", ms(*time))).collect();
    phases.extend(romacs_vm::tallies().iter().map(|(name, n)| format!("{name}={n}")));
    eprintln!("neomacs-phases {}", phases.join(" "));
}
