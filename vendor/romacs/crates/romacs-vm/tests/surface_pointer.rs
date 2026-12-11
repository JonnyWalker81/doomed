//! A pointer over a `(surface :id ...)` glyph (a native model, a document
//! view, a browser page): the host's pointer event, read through
//! `romacs--pointer-event` as the GUI reads it, is a mouse event whose posn
//! names the surface spec as its object, at surface-local coordinates in
//! the frame's (logical) pixels, which is what `posn-object-x-y` means for
//! an image. The render thread divides device pixels by the window's scale
//! before the VM sees them (display-runtime's `pointer_events.rs`).
use romacs_vm::{CommandEvent, HostEvent, HostFrame, HostInput, PointerAction, PointerEvent, Vm};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
#[path = "support/gnu_ert_vm.rs"]
mod gnu_ert_vm;

/// A display with a live renderer, so a model surface is created.
struct Display;
impl romacs_vm::DisplayHost for Display {
    fn window_system(&self) -> &'static str { "pgtk" }
    fn display_name(&self) -> String { String::new() }
    fn list_fonts(&mut self, _: &romacs_vm::FontQuery) -> Vec<romacs_vm::FontEntity> { vec![] }
    fn font_families(&mut self) -> Vec<String> { vec![] }
    fn open_font(&mut self, _: &romacs_vm::FontEntity, _: i64) -> Option<romacs_vm::OpenedFont> { None }
    fn char_font(&mut self, _: &romacs_vm::FaceFont, _: char) -> Option<(romacs_vm::OpenedFont, u32)> { None }
    fn model_available(&self) -> bool { true }
    fn create_model(&mut self, _: u32, _: romacs_vm::ModelCreate) -> Result<(), String> { Ok(()) }
}

struct Engine(Rc<RefCell<romacs_layout::LayoutEngine>>);
impl romacs_vm::LayoutHost for Engine {
    fn measure(&mut self, input: &romacs_layout_input::MeasureInput, columns: &dyn romacs_layout_input::Columns) -> Result<romacs_layout_input::Measured, String> {
        self.0.borrow_mut().measure(input, columns)
    }
    fn lay_out(&mut self, frame: &romacs_layout_input::FrameSnapshot, columns: &dyn romacs_layout_input::Columns) -> Result<Vec<romacs_vm::WindowEnd>, String> {
        self.0.borrow_mut().lay_out(frame, columns)
    }
    fn query(&mut self, view: &dyn romacs_layout_input::TextView, ctx: &romacs_layout_input::WindowCtx<'_>, columns: &dyn romacs_layout_input::Columns, query: romacs_layout_input::Query) -> Result<romacs_layout_input::Reply, String> {
        self.0.borrow_mut().query(view, ctx, columns, query)
    }
}

/// The pointer events a read is answered with, in order.
struct Pointer(VecDeque<HostEvent>);
impl HostInput for Pointer {
    fn input_pending(&mut self) -> bool { !self.0.is_empty() }
    fn redisplay(&mut self, _: HostFrame) -> Result<Vec<romacs_vm::WindowEnd>, String> { Ok(vec![]) }
    fn next_event(&mut self, _: Option<std::time::Duration>) -> Result<HostEvent, String> {
        self.0.pop_front().ok_or_else(|| "no more pointer events".to_string())
    }
}

const SURFACE: &str = "(surface :id 1 :width 64 :height 48)";

/// GNU's Lisp on an 800x600 frame, laid out as the GUI lays it out, its
/// buffer "a", a 64x48 surface glyph, "b"; and the glyph's left edge in
/// frame pixels, where a pointer event's X counts from.
fn session() -> (Vm, i64) {
    let mut vm = gnu_ert_vm::bootstrapped();
    vm.eval_source("(setq noninteractive nil)").unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm.set_display_host(Some(Box::new(Display)));
    assert!(vm.open_display());
    let engine = Rc::new(RefCell::new(romacs_layout::LayoutEngine::new().unwrap()));
    vm.set_layout_host(Some(Box::new(Engine(engine.clone()))));
    let created = printed(&mut vm, r#"(romacs-model--create '(("/m/a.obj" nil)) '(0 0 1) '(0 0 1) 64 48)"#);
    assert_eq!(created, "1");
    printed(&mut vm, &format!("(with-current-buffer (window-buffer (selected-window))
                                (erase-buffer) (insert \"a\" (propertize \"M\" 'display '{SURFACE}) \"b\"))"));
    let snapshot = vm.frame_snapshot(800, 600).unwrap();
    let (_, ends) = engine.borrow_mut().layout_frame(&snapshot, 1, None).unwrap();
    vm.display_apply_layout(&ends).unwrap();
    let left = printed(&mut vm, "(+ (car (window-inside-pixel-edges)) (car (posn-x-y (posn-at-point 2))))").parse().expect("the glyph's x");
    (vm, left)
}

/// FORM's value as `prin1` prints it, or the error it signals.
fn printed(vm: &mut Vm, form: &str) -> String {
    let source = format!("(prin1-to-string (condition-case e {form} (error (list 'signal e))))");
    let value = vm.eval_source(&source).and_then(romacs_vm::Local::display).unwrap_or_else(|error| format!("eval failed: {error}"));
    // `display' shows the string as Lisp reads it, quoted and escaped.
    let inner = value.strip_prefix('"').and_then(|value| value.strip_suffix('"')).unwrap_or(&value);
    inner.replace("\\\"", "\"").replace("\\\\", "\\")
}

fn at(x: i64, y: i64, action: PointerAction) -> HostEvent {
    let (x, y) = (i32::try_from(x).unwrap(), i32::try_from(y).unwrap());
    HostEvent::Key(CommandEvent::Pointer(PointerEvent { x, y, modifiers: String::new(), action }))
}

/// The mouse events EVENTS read as: each one's name, and its start's and
/// end's object and object x/y.
fn read(vm: &mut Vm, events: Vec<HostEvent>) -> String {
    let count = events.len();
    vm.set_host_input(Some(Box::new(Pointer(events.into()))));
    printed(vm, &format!("(let (read) (dotimes (_ {count}) (let ((e (read-event)))
      (when (consp e)
        (push (list (event-basic-type e)
                    (posn-object (event-start e)) (posn-object-x-y (event-start e))
                    (posn-object (event-end e)) (posn-object-x-y (event-end e)))
              read))))
      ;; The last, beside the surface: only its object.
      (list (nreverse (cdr read)) (nth 1 (car read))))"))
}

/// A press, a click's release, a wheel, and a drag within the surface each
/// say where in it they were, from its top-left; a press beside it names
/// no surface.
#[test]
fn a_pointer_over_a_surface_glyph_says_where_in_the_surface() {
    let (mut vm, left) = session();
    let (x, y) = (left + 20, 10);
    let events = vec![
        at(x, y, PointerAction::Press(1)),
        at(x, y, PointerAction::Release(1)),
        at(x + 5, y + 7, PointerAction::Wheel { direction: "down", lines: 1 }),
        at(x, y, PointerAction::Press(1)),
        at(x + 30, y + 20, PointerAction::Release(1)),
        at(left + 64 + 15, y, PointerAction::Press(3)),
    ];
    let s = SURFACE;
    assert_eq!(read(&mut vm, events), format!(
        "(((mouse-1 {s} (20 . 10) {s} (20 . 10)) (mouse-1 {s} (20 . 10) {s} (20 . 10)) \
         (wheel-down {s} (25 . 17) {s} (25 . 17)) (mouse-1 {s} (20 . 10) {s} (20 . 10)) \
         (mouse-1 {s} (20 . 10) {s} (50 . 30))) nil)"));
}
