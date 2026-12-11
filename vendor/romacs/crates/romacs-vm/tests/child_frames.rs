//! Child frames against pinned GNU: the frame and window queries packages
//! such as posframe, keymap-popup and which-key observe (child_frames.el),
//! evaluated form by form in one session and compared, as printed, with
//! pinned GNU X11's answers (child_frames.gnu, child_frames_oracle.py).
use romacs_vm::Vm;
#[path = "support/cells.rs"]
mod cells;

fn forms(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter(|line| !line.is_empty() && !line.starts_with(';'))
}

#[test]
fn child_frame_queries_match_pinned_gnu() {
    let probe = include_str!("child_frames.el");
    let expected: Vec<&str> = forms(include_str!("child_frames.gnu")).collect();
    let mut vm = Vm::new();
    cells::attach(&mut vm);
    vm.install_lisp_prelude().unwrap();
    vm.eval_source("(set-buffer \"*scratch*\")").unwrap();
    let mut failures = Vec::new();
    let actual: Vec<String> = forms(probe).map(|form| {
        if form.starts_with("(setq ") {
            vm.eval_source(form).map(|_| "-".to_owned()).unwrap_or_else(|e| format!("setup failed: {e}"))
        } else {
            let source = format!("(prin1-to-string (condition-case e {form} (error (list 'signal e))))");
            // `display' prints the printed string as Lisp reads it.
            vm.eval_source(&source).and_then(|v| v.display()).map(|printed| {
                printed[1..printed.len() - 1].replace("\\\"", "\"").replace("\\\\", "\\")
            }).unwrap_or_else(|e| format!("eval failed: {e}"))
        }
    }).collect();
    assert_eq!(actual.len(), expected.len(), "child_frames.gnu is stale: rerun child_frames_oracle.py");
    for ((form, gnu), romacs) in forms(probe).zip(&expected).zip(&actual) {
        if gnu != romacs { failures.push(format!("{form}\n  GNU    {gnu}\n  Romacs {romacs}")); }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Showing, moving and hiding a child frame never changes the windows of
/// the frame it is painted over.
#[test]
fn a_child_frame_leaves_its_parents_windows_alone() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    let edges = "(mapcar (lambda (w) (list (window-pixel-left w) (window-pixel-top w) (window-pixel-width w) (window-pixel-height w))) (window-list nil t))";
    vm.eval_source("(let* ((a (selected-window)) (h (window-pixel-height a))) (set-window-new-pixel a (- h 300)) (split-window-internal a 300 nil 0.5))").unwrap();
    let before = vm.eval_source(edges).unwrap().display().unwrap();
    vm.eval_source("(setq c (romacs--create-frame `((parent-frame . ,(selected-frame)) (width . 30) (height . 8) (left . 10) (top . 500))))").unwrap();
    vm.eval_source("(set-frame-position c 40 20) (set-frame-size c 60 12) (make-frame-invisible c) (make-frame-visible c)").unwrap();
    assert_eq!(vm.eval_source(edges).unwrap().display().unwrap(), before);
    vm.eval_source("(delete-frame c)").unwrap();
    assert_eq!(vm.eval_source(edges).unwrap().display().unwrap(), before);
}

/// A child frame starts with a copy of each of its parent's faces, as a
/// frame `make-frame' makes gets them from `face-set-after-frame-default':
/// `copy-face' copies on every frame in `frame-list' (cc-mode's
/// `c-make-inverse-face' with a popup up), and the copies are the frame's own.
#[test]
fn a_child_frame_has_its_parents_faces() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm.eval_source("(progn (setq f (selected-frame)) (internal-make-lisp-face 'probe-face) (internal-make-lisp-face 'probe-face f) \
                    (internal-set-lisp-face-attribute 'probe-face :weight 'bold f) \
                    (setq c (romacs--create-frame `((parent-frame . ,f) (width . 10) (height . 2)))))").unwrap();
    let probe = "(list (internal-get-lisp-face-attribute 'probe-face :weight c) \
                 (progn (dolist (frame (frame-list)) (internal-copy-lisp-face 'probe-face 'probe-copy frame frame)) \
                        (internal-get-lisp-face-attribute 'probe-copy :weight c)) \
                 (progn (internal-set-lisp-face-attribute 'probe-face :weight 'light c) \
                        (internal-get-lisp-face-attribute 'probe-face :weight f)))";
    assert_eq!(vm.eval_source(probe).unwrap().display().unwrap(), "(bold bold bold)");
}

/// Redisplay passes `pre-redisplay-function` the windows of shown frames
/// only, as GNU redisplays visible frames: a child frame kept hidden
/// between uses (a layer, a toast) runs no hooks at every redisplay.
#[test]
fn a_hidden_child_frame_runs_no_pre_redisplay_hooks() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm.eval_source("(progn (setq f (selected-frame) b (get-buffer-create \"shared\")) (switch-to-buffer b) \
                    (setq c (romacs--create-frame `((parent-frame . ,f) (width . 10) (height . 2)))) \
                    (set-window-buffer (frame-root-window c) b) \
                    (setq seen nil pre-redisplay-function (lambda (windows) (push windows seen))))").unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    let passed = |vm: &mut Vm| {
        vm.eval_source("(with-current-buffer b (insert \"x\"))").unwrap();
        vm.frame_snapshot(800, 600).unwrap();
        vm.eval_source("(let ((windows (car seen))) (and (listp windows) (memq (frame-root-window c) windows) t))").unwrap().display().unwrap()
    };
    assert_eq!(passed(&mut vm), "t", "a shown child frame's window is redisplayed");
    vm.eval_source("(make-frame-invisible c)").unwrap();
    assert_eq!(passed(&mut vm), "nil", "a hidden child frame's window is not");
}

/// A child frame shows its parent's faces until something sets one on it
/// alone (VM2-CHILD-FRAME): a face made or set everywhere, or set to what it
/// already shows, leaves it sharing; a change on it alone gives it its own
/// faces and leaves the parent's as they were. Sharing, it has the parent's
/// default colours.
#[test]
fn a_child_frame_shares_its_parents_faces_until_one_is_set_on_it() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm.eval_source("(progn (setq f (selected-frame)) (internal-make-lisp-face 'probe-face) (internal-make-lisp-face 'probe-face f) \
                    (modify-frame-parameters f '((background-color . \"#102030\"))) \
                    (setq c (romacs--create-frame `((parent-frame . ,f) (width . 10) (height . 2)))))").unwrap();
    let probe = "(list (romacs--frame-shares-faces-p c) \
                 (progn (internal-set-lisp-face-attribute 'probe-face :weight 'bold 0) \
                        (list (internal-get-lisp-face-attribute 'probe-face :weight c) (romacs--frame-shares-faces-p c))) \
                 (progn (dolist (frame (frame-list)) (internal-make-lisp-face 'fresh-face frame)) \
                        (list (and (internal-lisp-face-p 'fresh-face c) t) (romacs--frame-shares-faces-p c))) \
                 (progn (internal-set-lisp-face-attribute 'probe-face :weight 'bold c) (romacs--frame-shares-faces-p c)) \
                 (frame-parameter c 'background-color) \
                 (progn (internal-set-lisp-face-attribute 'probe-face :weight 'light c) \
                        (list (romacs--frame-shares-faces-p c) (internal-get-lisp-face-attribute 'probe-face :weight c) \
                              (internal-get-lisp-face-attribute 'probe-face :weight f) (frame-parameter c 'background-color))))";
    assert_eq!(vm.eval_source(probe).unwrap().display().unwrap(),
               r##"(t (bold t) (t t) t "#102030" (nil light bold "#102030"))"##);
}

/// A background flip keeps what was modified on the frame it flips. An
/// edit on a child with its own faces shows there though the selected
/// frame still holds what the child's memo recorded.
#[test]
fn an_edit_on_a_child_outdates_its_memo() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm.eval_source("(progn (setq f (selected-frame)) (internal-make-lisp-face 'probe-face) (internal-make-lisp-face 'probe-face f) \
                    (put 'probe-face 'face-defface-spec '((t :foreground \"#112233\"))) \
                    (setq c (romacs--create-frame `((parent-frame . ,f) (width . 10) (height . 2)))) \
                    (internal-set-lisp-face-attribute 'probe-face :weight 'bold c) \
                    (romacs--face-spec-recalc 'probe-face f) (romacs--face-spec-recalc 'probe-face c))").unwrap();
    let probe = "(list (memq 'probe-face (romacs--faces-modified-on c)) \
                 (progn (internal-set-lisp-face-attribute 'probe-face :foreground \"#445566\" c) \
                        (and (memq 'probe-face (romacs--faces-modified-on c)) t)))";
    assert_eq!(vm.eval_source(probe).unwrap().display().unwrap(), "(nil t)");
}

/// Positions as frame.c reads them for a child frame: a negative integer
/// or `(- N)' from the parent's far edge, a float a fraction of the room.
#[test]
fn child_frame_positions_count_from_either_edge() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    let place = |vm: &mut Vm, left: &str, top: &str| vm.eval_source(&format!(
        "(let ((c (romacs--create-frame `((parent-frame . ,(selected-frame)) (width . 10) (height . 2) (child-frame-border-width . 1) (left . {left}) (top . {top}))))) (prog1 (frame-position c) (delete-frame c)))"))
        .unwrap().display().unwrap();
    // The frame is 102 by 42 pixels outside.
    assert_eq!(place(&mut vm, "-10", "(- 5)"), "(688 . 553)");
    assert_eq!(place(&mut vm, "(+ -4)", "0"), "(-4 . 0)");
    assert_eq!(place(&mut vm, "0.5", "1.0"), "(349 . 558)");
}

/// A child frame's window redisplay runs Lisp that may collect and move
/// frames: the frames after it still snapshot with their own parameters.
#[test]
fn child_frame_snapshots_survive_a_collecting_mode_line() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm.set_collection_floor(1);
    vm.eval_source("(progn \
        (set-buffer (get-buffer-create \"gc\")) (insert \"gc\") \
        (setq mode-line-format '((:eval (progn (garbage-collect) (make-string 3 ?m))))) \
        (set-buffer (get-buffer-create \"plain\")) (insert \"plain\") (setq mode-line-format nil) \
        (dotimes (i 3) \
          (let ((c (romacs--create-frame `((parent-frame . ,(selected-frame)) (width . 10) (height . 3) (left . ,(* 100 i)) \
                                           (background-color . ,(format \"#10203%d\" i)))))) \
            (set-window-buffer (frame-root-window c) (if (= i 0) \"gc\" \"plain\")))))").unwrap();
    // Stress moves every live object; a plain compaction leaves the frames,
    // with no garbage below them, where they are.
    vm.set_gc_stress(1);
    for _ in 0..3 {
        let children = vm.frame_snapshot(800, 600).unwrap().children;
        let seen: Vec<_> = children.iter().map(|c| (c.x, c.background)).collect();
        assert_eq!(seen, vec![(0, [0x10, 0x20, 0x30]), (100, [0x10, 0x20, 0x31]), (200, [0x10, 0x20, 0x32])]);
    }
}

/// A child frame hosting the minibuffer window (`romacs--host-minibuffer'):
/// the frame's windows take its line, the minibuffer window is laid out on
/// the host's top edge and drawn there, it grows the host downward, and
/// giving it back, or deleting the host, restores the line.
#[test]
fn a_hosted_minibuffer_takes_no_line_of_the_frame() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source("(set-buffer \"*scratch*\")").unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    let edges = |vm: &mut Vm, window: &str| vm.eval_source(&format!(
        "(let ((w {window})) (list (window-pixel-left w) (window-pixel-top w) (window-pixel-width w) (window-pixel-height w)))"))
        .unwrap().display().unwrap();
    assert_eq!(edges(&mut vm, "(frame-root-window)"), "(0 0 800 580)");
    vm.eval_source("(setq c (romacs--create-frame `((parent-frame . ,(selected-frame)) (minibuffer . ,(minibuffer-window)) \
                    (width . (text-pixels . 798)) (height . (text-pixels . 100)) (child-frame-border-width . 1) (left . 0) (top . 498))))").unwrap();
    assert_eq!(vm.eval_source("(eq (romacs--host-minibuffer c) c)").unwrap().display().unwrap(), "t");
    assert_eq!(vm.eval_source("(eq (romacs--minibuffer-host) c)").unwrap().display().unwrap(), "t");
    assert_eq!(edges(&mut vm, "(frame-root-window)"), "(0 0 800 600)");
    assert_eq!(edges(&mut vm, "(minibuffer-window)"), "(1 499 798 20)");
    assert_eq!(edges(&mut vm, "(frame-root-window c)"), "(1 21 798 80)");
    // The minibuffer window is the host frame's still, drawn in the child.
    assert_eq!(vm.eval_source("(list (eq (window-frame (minibuffer-window)) (selected-frame)) (eq (minibuffer-window c) (minibuffer-window)))")
        .unwrap().display().unwrap(), "(t t)");
    let snapshot = vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(snapshot.windows.len(), 1, "the root frame draws its own windows only");
    let child = &snapshot.children[0];
    let placed: Vec<_> = child.windows.iter().map(|w| (w.x, w.y, w.snapshot.height)).collect();
    assert_eq!(placed, vec![(1, 21, 80), (1, 1, 20)]);
    // Three lines of input grow the box downward; its top stays.
    vm.eval_source("(setq resize-mini-windows t)").unwrap();
    vm.eval_source("(with-current-buffer (window-buffer (minibuffer-window)) (insert \"a\\nb\\nc\"))").unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(edges(&mut vm, "(minibuffer-window)"), "(1 499 798 60)");
    assert_eq!(vm.eval_source("(list (frame-position c) (frame-text-height c))").unwrap().display().unwrap(), "((0 . 498) 140)");
    assert_eq!(edges(&mut vm, "(frame-root-window)"), "(0 0 800 600)");
    // Moved, the box's root window still follows the minibuffer.
    vm.eval_source("(with-current-buffer (window-buffer (minibuffer-window)) (erase-buffer))").unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    vm.eval_source("(set-frame-position c 100 50)").unwrap();
    assert_eq!(edges(&mut vm, "(minibuffer-window)"), "(101 51 798 20)");
    assert_eq!(edges(&mut vm, "(frame-root-window c)"), "(1 21 798 80)");
    // Only the minibuffer: the root window keeps no line and is not drawn.
    vm.eval_source("(set-frame-size c 798 20 t)").unwrap();
    assert_eq!(edges(&mut vm, "(frame-root-window c)"), "(1 21 798 0)");
    let child = &vm.frame_snapshot(800, 600).unwrap().children[0];
    assert_eq!(child.windows.len(), 1);
    vm.eval_source("(romacs--host-minibuffer nil)").unwrap();
    assert_eq!(edges(&mut vm, "(frame-root-window)"), "(0 0 800 580)");
    assert_eq!(edges(&mut vm, "(minibuffer-window)"), "(0 580 800 20)");
    vm.eval_source("(set-frame-size c 798 100 t) (romacs--host-minibuffer c)").unwrap();
    assert_eq!(edges(&mut vm, "(frame-root-window)"), "(0 0 800 600)");
    vm.eval_source("(delete-frame c)").unwrap();
    assert_eq!(vm.eval_source("(romacs--minibuffer-host)").unwrap().display().unwrap(), "nil");
    assert_eq!(edges(&mut vm, "(frame-root-window)"), "(0 0 800 580)");
    assert_eq!(edges(&mut vm, "(minibuffer-window)"), "(0 580 800 20)");
}

/// Input wider than the minibuffer window wraps: the window takes a line
/// per row (a row holds one column less than the window, for the `\'
/// continuation glyph), so a narrow layer grows to show all of it.
#[test]
fn a_hosted_minibuffer_grows_for_its_wrapped_rows() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source("(set-buffer \"*scratch*\")").unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm.eval_source("(setq resize-mini-windows t truncate-partial-width-windows nil)").unwrap();
    vm.eval_source("(setq c (romacs--create-frame `((parent-frame . ,(selected-frame)) (minibuffer . ,(minibuffer-window)) \
                    (width . (text-pixels . 400)) (height . (text-pixels . 20)) (left . 100) (top . 100))))").unwrap();
    vm.eval_source("(romacs--host-minibuffer c)").unwrap();
    // 39 columns a row: 100 characters take 3 rows.
    vm.eval_source("(with-current-buffer (window-buffer (minibuffer-window)) (insert (make-string 100 ?x)))").unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(vm.eval_source("(list (window-pixel-height (minibuffer-window)) (frame-text-height c) (frame-position c))")
        .unwrap().display().unwrap(), "(60 60 (100 . 100))");
    // Truncated lines take one row each.
    vm.eval_source("(with-current-buffer (window-buffer (minibuffer-window)) (set (make-local-variable (quote truncate-lines)) t))").unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(vm.eval_source("(window-pixel-height (minibuffer-window))").unwrap().display().unwrap(), "20");
}

/// A wide glyph that does not fit at a row's end starts the next row:
/// 39 two-column glyphs in 39-column rows take 19, 19 and 1.
#[test]
fn a_hosted_minibuffer_wraps_wide_glyphs_whole() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source("(set-buffer \"*scratch*\")").unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm.eval_source("(setq resize-mini-windows t truncate-partial-width-windows nil)").unwrap();
    vm.eval_source("(setq c (romacs--create-frame `((parent-frame . ,(selected-frame)) (minibuffer . ,(minibuffer-window)) \
                    (width . (text-pixels . 400)) (height . (text-pixels . 20)) (left . 100) (top . 100))))").unwrap();
    vm.eval_source("(romacs--host-minibuffer c)").unwrap();
    vm.eval_source("(with-current-buffer (window-buffer (minibuffer-window)) (insert (make-string 39 ?中)))").unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(vm.eval_source("(window-pixel-height (minibuffer-window))").unwrap().display().unwrap(), "60");
}

/// A window system that records each `alpha' setter with its frame's id.
struct AlphaDisplay(std::rc::Rc<std::cell::RefCell<Vec<(u64, [f32; 2], f32)>>>);
impl romacs_vm::DisplayHost for AlphaDisplay {
    fn window_system(&self) -> &str { "pgtk" }
    fn display_name(&self) -> String { String::new() }
    fn list_fonts(&mut self, _: &romacs_vm::FontQuery) -> Vec<romacs_vm::FontEntity> { vec![] }
    fn font_families(&mut self) -> Vec<String> { vec![] }
    fn open_font(&mut self, _: &romacs_vm::FontEntity, _: i64) -> Option<romacs_vm::OpenedFont> { None }
    fn char_font(&mut self, _: &romacs_vm::FaceFont, _: char) -> Option<(romacs_vm::OpenedFont, u32)> { None }
    fn set_frame_alpha(&mut self, frame: u64, alpha: [f32; 2], limit: f32) { self.0.borrow_mut().push((frame, alpha, limit)); }
}

/// A child frame's `alpha' and `alpha-background', given at creation or
/// later, as pinned GNU's (x_create_frame's gui_default_parameter after the
/// frame is listed, so a refused one leaves the frame): its own background
/// opacity in its snapshot, its own `alpha' setters sent with its id, the
/// host frame's untouched. GNU X11 answers (50 0.6999999998835846
/// (args-out-of-range 0 100) (wrong-type-argument numberp a) 3 nil (40 . 60)
/// (args-out-of-range 0.0 1.0) 1.5 nil); its 0.69... is X11 reading the
/// window's opacity property back (xterm.c:19716), where pgtk keeps 70.
#[test]
fn child_frames_have_their_own_opacity() {
    let setters = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm.set_display_host(Some(Box::new(AlphaDisplay(setters.clone()))));
    assert!(vm.open_display());
    let answer = vm.eval_source("(let* ((n (length (frame-list)))
        (make (lambda (parms) (condition-case e (romacs--create-frame (cons (cons 'parent-frame (selected-frame)) parms)) (error e))))
        (c (funcall make '((width . 30) (height . 8) (alpha-background . 50) (alpha . 70))))
        (bad (funcall make '((alpha-background . 101))))
        (bad2 (funcall make '((alpha . (a . 50))))))
      (setq child c)
      (list (frame-parameter c 'alpha-background) (frame-parameter c 'alpha) bad bad2 (- (length (frame-list)) n)
            (condition-case e (modify-frame-parameters c '((alpha . (40 . 60)))) (error e)) (frame-parameter c 'alpha)
            (condition-case e (modify-frame-parameters c '((alpha-background . 1.5))) (error e))
            (frame-parameter c 'alpha-background) (frame-parameter nil 'alpha-background)))").unwrap();
    assert_eq!(answer.display().unwrap(),
               "(50 70 (args-out-of-range 0 100) (wrong-type-argument numberp a) 3 nil (40 . 60) (args-out-of-range 0.0 1.0) 1.5 nil)");
    let snapshot = vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(snapshot.background_alpha, 1.0, "the host frame keeps its own");
    assert_eq!(snapshot.children.iter().map(|c| c.background_alpha).collect::<Vec<_>>(), [0.5]);
    let id = snapshot.children[0].id;
    assert_eq!(*setters.borrow(), [(id, [0.7, 0.7], 0.2), (id, [0.4, 0.6], 0.2)]);
}

/// No floater numbers its lines (VM2-FLOATER-LNUM): a buffer whose
/// `display-line-numbers' is set has labels in a root window and none in a
/// child frame showing it at the same time, nor in the mini-window, and
/// `line-number-display-width' answers 0 in either.
#[test]
fn child_frames_and_the_mini_window_show_no_line_numbers() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm.eval_source("(progn (setq f (selected-frame) b (window-buffer)) (set-buffer b) \
                    (dotimes (i 30) (insert \"line\\n\")) (goto-char (point-min)) (set (make-local-variable 'display-line-numbers) 'relative) \
                    (setq c (romacs--create-frame `((parent-frame . ,f) (width . 30) (height . 8) (left . 10) (top . 10)))) \
                    (set-window-buffer (frame-root-window c) b) \
                    (with-current-buffer (window-buffer (minibuffer-window)) (set (make-local-variable 'display-line-numbers) t)))").unwrap();
    let width = "(list (line-number-display-width) (line-number-display-width 'columns))";
    for _ in 0..2 {
        let snapshot = vm.frame_snapshot(800, 600).unwrap();
        // The root frame draws its window, then the mini-window: one numbers.
        let root: Vec<_> = snapshot.windows.iter().map(|w| w.snapshot.line_numbers.is_some()).collect();
        assert_eq!(root, vec![true, false], "only the root window numbers its lines");
        let child: Vec<_> = snapshot.children.iter().flat_map(|c| &c.windows).map(|w| w.snapshot.line_numbers.is_some()).collect();
        assert_eq!(child, vec![false], "the child frame numbers none");
    }
    assert_eq!(vm.eval_source("(and (> (line-number-display-width) 0) (> (line-number-display-width 'columns) 0))").unwrap().display().unwrap(), "t");
    assert_eq!(vm.eval_source(&format!("(let ((old (selected-window))) (select-window (frame-root-window c) t) (prog1 {width} (select-window old t)))")).unwrap().display().unwrap(), "(0 0.0)");
    assert_eq!(vm.eval_source(&format!("(let ((old (selected-window))) (select-window (minibuffer-window) t) (prog1 {width} (select-window old t)))")).unwrap().display().unwrap(), "(0 0.0)");
}

/// A prelude VM with an 800x600 frame showing *scratch*.
fn hand_off_session() -> Vm {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source("(set-buffer \"*scratch*\")").unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm
}

fn printed(vm: &mut Vm, source: &str) -> String {
    match vm.eval_source(source) {
        Ok(value) => value.display().unwrap(),
        Err(e) => format!("VM-ERROR {e}"),
    }
}

/// Hiding the selected child frame, by `make-frame-invisible` or a
/// `visibility` parameter, passes the selection to its parent, as deleting
/// it does: no selection is left on a frame nothing shows.
#[test]
fn hiding_a_selected_child_frame_selects_its_parent() {
    let mut vm = hand_off_session();
    for hide in ["(make-frame-invisible c)", "(modify-frame-parameters c '((visibility . nil)))"] {
        vm.eval_source("(setq f (selected-frame) w (selected-window) \
                        c (romacs--create-frame `((parent-frame . ,f) (width . 10) (height . 3))))").unwrap();
        vm.eval_source("(select-frame c)").unwrap();
        assert_eq!(printed(&mut vm, "(eq (selected-frame) c)"), "t");
        vm.eval_source(hide).unwrap();
        assert_eq!(printed(&mut vm, "(list (frame-visible-p c) (eq (selected-frame) f) (eq (selected-window) w))"), "(nil t t)", "{hide}");
        vm.eval_source("(delete-frame c)").unwrap();
    }
}

/// A selection on a descendant of a hidden child frame passes to the
/// nearest ancestor still shown.
#[test]
fn hiding_a_child_frame_moves_a_descendants_selection_to_the_nearest_shown_ancestor() {
    let mut vm = hand_off_session();
    vm.eval_source("(setq f (selected-frame) w (selected-window) \
                    c (romacs--create-frame `((parent-frame . ,f) (width . 20) (height . 6))) \
                    d (romacs--create-frame `((parent-frame . ,c) (width . 5) (height . 2))))").unwrap();
    vm.eval_source("(select-frame d) (make-frame-invisible d)").unwrap();
    assert_eq!(printed(&mut vm, "(list (eq (selected-frame) c) (eq (selected-window) (frame-root-window c)))"), "(t t)");
    vm.eval_source("(make-frame-visible d) (select-frame d) (make-frame-invisible c)").unwrap();
    assert_eq!(printed(&mut vm, "(list (frame-visible-p d) (eq (selected-frame) f) (eq (selected-window) w))"), "(t t t)");
    // Nothing selected on it: hiding leaves the selection alone.
    vm.eval_source("(make-frame-visible c) (make-frame-invisible d)").unwrap();
    assert_eq!(printed(&mut vm, "(eq (selected-window) w)"), "t");
}

/// Hiding the child frame hosting the minibuffer window with no
/// minibuffer active moves a selection on that window to a window of the
/// root frame; inside a minibuffer (its `minibuffer-exit-hook`) the
/// selection stays for the read's unwind to give back.
#[test]
fn hiding_a_minibuffer_host_moves_an_idle_minibuffer_selection() {
    let mut vm = hand_off_session();
    vm.eval_source("(setq f (selected-frame) w (selected-window) \
                    h (romacs--create-frame `((parent-frame . ,f) (minibuffer . ,(minibuffer-window)) (width . 40) (height . 4))))").unwrap();
    vm.eval_source("(romacs--host-minibuffer h) (select-window (minibuffer-window)) (make-frame-invisible h)").unwrap();
    assert_eq!(printed(&mut vm, "(list romacs--minibuf-level (eq (selected-window) w) (window-minibuffer-p (selected-window)))"), "(0 t nil)");
    // Hiding another frame, or making one hidden, leaves a selection Lisp
    // put on the minibuffer window alone.
    vm.eval_source("(setq o (romacs--create-frame `((parent-frame . ,f) (width . 5) (height . 2)))) (select-window (minibuffer-window)) \
                    (romacs--create-frame `((parent-frame . ,f) (width . 5) (height . 2) (visibility . nil))) (make-frame-invisible o)").unwrap();
    assert_eq!(printed(&mut vm, "(window-minibuffer-p (selected-window))"), "t");
    vm.eval_source("(select-window w)").unwrap();
    // A host nested in a child frame hides with its parent.
    vm.eval_source("(setq p (romacs--create-frame `((parent-frame . ,f) (width . 50) (height . 8))) \
                    n (romacs--create-frame `((parent-frame . ,p) (minibuffer . ,(minibuffer-window)) (width . 40) (height . 4)))) \
                    (romacs--host-minibuffer n) (select-window (minibuffer-window)) (make-frame-invisible p)").unwrap();
    assert_eq!(printed(&mut vm, "(list (frame-visible-p n) (eq (selected-window) w) (window-minibuffer-p (selected-window)))"), "(t t nil)");
    vm.eval_source("(romacs--host-minibuffer h)").unwrap();
    let read = "(progn (make-frame-visible h) (setq seen nil) \
                (let ((minibuffer-exit-hook (list (lambda () (make-frame-invisible h) \
                                                    (push (list romacs--minibuf-level (window-minibuffer-p (selected-window))) seen)))) \
                      (executing-kbd-macro t) (unread-command-events (list 13))) \
                  (read-from-minibuffer \"P: \")) \
                (list seen (eq (selected-window) w)))";
    assert_eq!(printed(&mut vm, read), "(((1 t)) t)");
}

/// Leaving a minibuffer whose calling window was deleted, or whose calling
/// child frame was hidden, selects a live window of the root frame: never
/// the minibuffer window, nor a window on a frame nothing shows.
#[test]
fn leaving_a_minibuffer_without_its_shown_caller_selects_a_root_window() {
    let mut vm = hand_off_session();
    vm.eval_source("(progn (setq a (selected-window)) (set-window-new-pixel a 290) \
                    (setq b (split-window-internal a 290 nil 0.5)) \
                    (set-window-new-pixel (window-parent a) 580) (set-window-new-pixel b 580) \
                    (defun probe-del-caller () (interactive) (delete-window-internal a)) \
                    (defun probe-hide-caller () (interactive) (make-frame-invisible c)) \
                    (setq m (make-sparse-keymap)) (set-keymap-parent m minibuffer-local-map) \
                    (define-key m [f8] 'probe-del-caller) (define-key m [f9] 'probe-hide-caller))").unwrap();
    let read = |key: &str| format!("(let ((executing-kbd-macro t) (unread-command-events '({key} 13))) (read-from-minibuffer \"P: \" nil m))");
    vm.eval_source(&read("f8")).unwrap();
    assert_eq!(printed(&mut vm, "(list (window-live-p a) (eq (selected-window) b) (window-minibuffer-p (selected-window)))"), "(nil t nil)");
    vm.eval_source("(setq c (romacs--create-frame `((parent-frame . ,(selected-frame)) (width . 10) (height . 3)))) (select-frame c)").unwrap();
    vm.eval_source(&read("f9")).unwrap();
    assert_eq!(printed(&mut vm, "(list (frame-visible-p c) (eq (selected-window) b) (window-minibuffer-p (selected-window)))"), "(nil t nil)");
}
