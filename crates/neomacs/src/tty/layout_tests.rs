//! The cell painting against the engine's own answers: for a VM after
//! the real loadup chain, a frame painted in cells (`layout_frame_in`)
//! ends its windows where laying it out without painting (`lay_out`, what
//! the VM measures and moves by) does, and each row's painted text starts
//! with the buffer text at the row's start.

use super::grid::Styles;
use super::host::Layout;
use super::paint::{Layer, paint};
use romacs_vm::Vm;
use std::cell::RefCell;
use std::rc::Rc;

const COLS: u32 = 40;
const ROWS: u32 = 12;

fn booted(text: &str) -> (Vm, Rc<RefCell<romacs_layout::LayoutEngine>>) {
    static RUNTIME: std::sync::Once = std::sync::Once::new();
    // A test binary sits where the VM finds no runtime tree of its own.
    RUNTIME.call_once(|| if std::env::var_os("ROMACS_RUNTIME_ROOT").is_none() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../vendor/romacs");
        // SAFETY: set once, before any VM of this process reads it.
        unsafe { std::env::set_var("ROMACS_RUNTIME_ROOT", root) };
    });
    let mut vm = Vm::new();
    vm.set_frame_geometry(COLS, ROWS, 1, 1).unwrap();
    let engine = Rc::new(RefCell::new(romacs_layout::LayoutEngine::cells(1, 1)));
    vm.set_layout_host(Some(Box::new(Layout { engine: engine.clone() })));
    let lisp = crate::lisp_dir().unwrap();
    crate::boot(&mut vm, &lisp, &crate::load_path::batch_load_path(&lisp).unwrap()).unwrap();
    if !text.is_empty() {
        let dir = std::env::temp_dir().join(format!("neomacs-layout-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("laid.txt");
        std::fs::write(&file, text).unwrap();
        vm.eval_source(&format!("(switch-to-buffer (find-file-noselect {}))", crate::lisp_string(&file.to_string_lossy()))).unwrap();
    }
    (vm, engine)
}

/// The painted frame's window ends and grid rows, and `lay_out`'s ends.
fn painted(vm: &mut Vm, engine: &Rc<RefCell<romacs_layout::LayoutEngine>>) -> (Vec<romacs_vm::WindowEnd>, Vec<romacs_vm::WindowEnd>, Vec<String>, String) {
    let snapshot = vm.frame_snapshot(COLS, ROWS).unwrap();
    let columns = vm.selected_width_rule().unwrap();
    let mut engine = engine.borrow_mut();
    let measured = engine.lay_out(&snapshot, &columns).unwrap();
    let (frame, ends) = engine.layout_frame_in(&snapshot, 1, None, &columns).unwrap();
    let mut styles = Styles::default();
    let (grid, _) = paint(&[Layer { frame: &frame, origin: (0, 0) }], COLS as u16, ROWS as u16, &mut styles);
    let rows = (0..grid.rows).map(|r| grid.row_text(r)).collect();
    (ends, measured, rows, snapshot.windows[0].snapshot.text.utf8.clone())
}

fn check(text: &str, setup: &str) {
    let (mut vm, engine) = booted(text);
    if !setup.is_empty() { vm.eval_source(setup).unwrap(); }
    let (ends, measured, rows, buffer) = painted(&mut vm, &engine);
    assert_eq!(ends, measured, "painting ends the windows where laying out does");
    let window = &ends[0];
    assert!(window.rows.len() > 2, "{window:?}");
    for row in &window.rows {
        let y = (window.origin_y + row.y) as usize;
        if y >= rows.len() - 2 { break; }
        // The row's first characters as the buffer has them, a TAB and
        // what the layout escapes aside.
        let expected: String = buffer[row.start..].chars().take_while(|&c| c != '\n' && c != '\t' && !c.is_control()).take(6).collect();
        assert!(rows[y].starts_with(&expected), "row at {y} starts at byte {}: painted {:?}, buffer {expected:?}\n{}", row.start, rows[y], rows.join("\n"));
    }
}

#[test]
fn scratch_rows_agree() {
    std::thread::Builder::new().stack_size(crate::EVALUATOR_STACK_SIZE).spawn(|| check("", "(progn (switch-to-buffer \"*scratch*\") (insert initial-scratch-message \";; scratch\\n(defun f ()\\n  \\\"漢字\\\")\\n\"))")).unwrap().join().unwrap();
}

#[test]
fn wrapped_wide_and_tabbed_rows_agree() {
    let text = "short\n".to_owned()
        + &"long line that continues past the forty column edge of the window ".repeat(2) + "\n"
        + "漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字 wide\n"
        + "a\tb\tc\n😀 emoji line\nlast\n";
    std::thread::Builder::new().stack_size(crate::EVALUATOR_STACK_SIZE).spawn(move || check(&text, "")).unwrap().join().unwrap();
}

#[test]
fn truncated_rows_agree() {
    let text = "x".repeat(100) + "\nnext line\n" + &"y".repeat(50) + "\nend\n";
    std::thread::Builder::new().stack_size(crate::EVALUATOR_STACK_SIZE)
        .spawn(move || check(&text, "(setq truncate-lines t)")).unwrap().join().unwrap();
}
