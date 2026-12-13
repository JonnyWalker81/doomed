//! What the terminal shows while the session starts: the editor's name and
//! a running count of seconds, from shortly after launch until the first
//! frame is painted.  A warm start paints before the notice is due and
//! never shows it.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::term;

/// Whether the notice may still draw; cleared by the first paint.
static PENDING: AtomicBool = AtomicBool::new(false);
/// Whether the notice is on the screen.  Held while it draws, so the first
/// paint's clear never lands in the middle of one.
static SHOWN: Mutex<bool> = Mutex::new(false);

/// A start this quick shows no notice.
const DELAY: Duration = Duration::from_millis(300);
const TICK: Duration = Duration::from_millis(100);
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Show the notice on a COLS by ROWS terminal until `stop`, counting from START.
pub fn start(start: Instant, (cols, rows): (u16, u16)) {
    PENDING.store(true, Ordering::SeqCst);
    let _ = std::thread::Builder::new().name("neomacs-splash".into()).spawn(move || {
        std::thread::sleep(DELAY);
        let mut tick = 0usize;
        loop {
            {
                let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
                if !PENDING.load(Ordering::SeqCst) {
                    return;
                }
                let title = "neomacs";
                let status = format!("{} Loading… {:.1}s", SPINNER[tick % SPINNER.len()], start.elapsed().as_secs_f32());
                let row = (rows / 2).max(1);
                let column = |text: &str| (cols.saturating_sub(text.chars().count() as u16) / 2) + 1;
                // Bold title, dim status, each line cleared first; the cursor hidden.
                term::write_all(format!(
                    "\x1b[?25l\x1b[{};1H\x1b[2K\x1b[{}G\x1b[1m{title}\x1b[0m\x1b[{};1H\x1b[2K\x1b[{}G\x1b[2m{status}\x1b[0m",
                    row, column(title), row + 1, column(&status)).as_bytes());
                *shown = true;
            }
            tick += 1;
            std::thread::sleep(TICK);
        }
    });
}

/// End the notice before the first frame: the screen is blank again, as
/// the painter takes a fresh terminal to be.
pub fn stop() {
    if !PENDING.swap(false, Ordering::SeqCst) {
        return;
    }
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    if *shown {
        term::write_all(b"\x1b[2J\x1b[H\x1b[?25h");
        *shown = false;
    }
}
