//! A redisplay converts a window's text from its buffer once: point
//! visibility, the scroll it chooses and the publication read the same
//! converted rows (`window-texts' and `window-text-bytes' in
//! `romacs--display-stats'). The window streams lines in above point, as
//! an agent chat does, plain and with hidden delimiters, over the layout
//! that paints.
use std::{cell::RefCell, rc::Rc};
#[path = "support/gui_probe.rs"]
mod gui_probe;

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

struct Session { vm: romacs_vm::Vm, engine: Rc<RefCell<romacs_layout::LayoutEngine>>, width: u32, height: u32, presentation: u64 }

/// A frame 100 columns by 24 lines of its real font, laid out as the GUI lays it out.
fn session() -> Session {
    session_of(24)
}
fn session_of(lines: u32) -> Session {
    session_on(lines, Box::new(gui_probe::Pgtk))
}
/// A session whose display is HOST.
fn session_on(lines: u32, host: Box<dyn romacs_vm::DisplayHost>) -> Session {
    let mut vm = gui_probe::gnu_ert_vm::bootstrapped();
    vm.eval_source("(setq noninteractive nil)").unwrap();
    let (line, column) = romacs_layout::frame_metrics(&vm.display_default_face().unwrap()).unwrap();
    let (width, height) = (102 * column, lines * line);
    vm.set_frame_geometry(width, height, line, column).unwrap();
    vm.set_display_host(Some(host));
    assert!(vm.open_display());
    let engine = Rc::new(RefCell::new(romacs_layout::LayoutEngine::new().unwrap()));
    vm.set_layout_host(Some(Box::new(Engine(engine.clone()))));
    Session { vm, engine, width, height, presentation: 0 }
}

impl Session {
    fn eval(&mut self, form: &str) -> String { gui_probe::printed(&mut self.vm, form) }
    fn discard(&mut self, buffer: &str) {
        assert_eq!(self.eval(&format!("(kill-buffer {buffer:?})")), "t", "discarded {buffer}");
    }
    /// Paint the frame as the GUI does.
    fn paint(&mut self) { self.paint_text(); }
    /// Paint, and the text the first window published.
    fn paint_text(&mut self) -> String { self.painted().0.swap_remove(0).text.utf8 }
    /// Paint: every window's publication, and each cursor's window and rectangle.
    fn painted(&mut self) -> (Vec<romacs_layout_input::WindowSnapshot>, Vec<(i64, [f32; 4])>) {
        let snapshot = self.vm.frame_snapshot(self.width, self.height).unwrap();
        self.presentation += 1;
        let (frame, ends) = self.engine.borrow_mut().layout_frame(&snapshot, self.presentation, None).unwrap();
        self.vm.display_apply_layout(&ends).unwrap();
        let cursors = frame.window_cursors.iter().map(|c| (c.window_id.get(), [c.x, c.y, c.width, c.height])).collect();
        (snapshot.windows.iter().map(|w| w.snapshot.clone()).collect(), cursors)
    }
    /// Paint, and everything the windows show and where: text, start, point,
    /// scrolls and cursors, for a twin to show the same.
    fn shown(&mut self) -> String {
        let (windows, cursors) = self.painted();
        let places = self.eval("(mapcar (lambda (w) (list (window-start w) (window-hscroll w) (window-vscroll w t) (window-point w))) (window-list nil t))");
        // Each run's realized face and each image's id, not only their handles
        // and geometry: a stale face or frame of the same size shows apart.
        let each: Vec<String> = windows.iter().map(|w| format!("{} start {} point {} hscroll {:?} vscroll {} text {:?} faces {:?} stretches {:?} images {:?} flips {:?} numbers {:?} chrome {:?}", w.id, w.start_byte, w.point_byte, w.hscroll, w.vscroll_px, w.text,
            w.text.face_runs.iter().map(|run| w.faces.get(run.face.0 as usize)).collect::<Vec<_>>(), w.stretches,
            w.images.iter().map(|i| (i.byte, i.image, i.width, i.ascent, i.descent, i.full)).collect::<Vec<_>>(), w.wrap_flips, w.line_numbers, w.chrome)).collect();
        format!("{places} cursors {cursors:?} {each:?}")
    }
    fn count(&mut self, name: &str) -> u64 {
        self.eval(&format!("(cdr (assq '{name} (romacs--display-stats)))")).parse().unwrap()
    }
}

/// A buffer of 300 lines and a composer line, point at its end and the
/// window showing it, each line's `**' delimiters hidden when HIDDEN.
fn chat(s: &mut Session, hidden: bool) {
    s.eval(r#"(progn (switch-to-buffer (get-buffer-create "chat")) (setq-local scroll-conservatively 101)
                (dotimes (i 300) (insert (format "line %03d with some **bold** words of a reply to read\n" i)))
                (insert "composer> a draft") (goto-char (point-max)))"#);
    if hidden { s.eval(r#"(save-excursion (goto-char 1) (while (search-forward "**" nil t) (put-text-property (- (point) 2) (point) 'invisible t)))"#); }
    for _ in 0..3 { s.paint(); }
}

/// One line streamed in above the composer, as a reply grows.
fn stream(s: &mut Session, hidden: bool) {
    s.eval(r#"(save-excursion (goto-char (line-beginning-position)) (insert "a streamed line of the reply with **more** words\n"))"#);
    if hidden { s.eval(r#"(save-excursion (forward-line -1) (while (search-forward "**" (line-end-position) t) (put-text-property (- (point) 2) (point) 'invisible t)))"#); }
}

/// Streams into a window whose mode line is BAND: the conversions each
/// redisplay makes.
fn converts(hidden: bool, band: &str, conversions: u64) {
    let mut s = session();
    s.eval(&format!("(setq-default mode-line-format {band})"));
    chat(&mut s, hidden);
    for step in 0..4 {
        stream(&mut s, hidden);
        s.eval("(romacs--display-stats t)");
        s.paint();
        let (texts, bytes) = (s.count("window-texts"), s.count("window-text-bytes"));
        // The rows shown, the row under the mode line a window's height
        // reaches, and the lines the scroll brought in.
        let shown: u64 = s.eval("(- (window-end nil t) (window-start))").parse().unwrap();
        assert_eq!(s.count("band-evals") > 0, conversions > 1, "step {step}: the band's Lisp is what costs the second");
        assert_eq!(texts, conversions, "step {step}: one conversion of the window, not one per question ({bytes} bytes for {shown} shown)");
        assert!(bytes <= conversions * (shown + 4 * 64), "step {step}: {bytes} bytes converted for {shown} shown");
        assert_eq!(s.eval("(pos-visible-in-window-p (point-max))"), "t", "step {step}: point stays visible");
    }
}

#[test]
fn streaming_above_point_converts_the_window_once() {
    converts(false, "\"band\"", 1);
}

#[test]
fn streaming_above_point_over_hidden_delimiters_converts_the_window_once() {
    converts(true, "\"band\"", 1);
}

/// A band's Lisp runs between point's visibility and the publication, and
/// may change what conversion reads: the publication converts again.
#[test]
fn a_band_running_lisp_converts_the_window_again() {
    converts(true, "'(:eval (format \"%d\" (point)))", 2);
}

/// What the rows a redisplay reuses publish is what converting the window
/// afresh publishes (`romacs-display-check' builds both and counts any
/// difference).
#[test]
fn reused_rows_publish_what_a_fresh_conversion_does() {
    for hidden in [false, true] {
        let mut s = session();
        s.eval("(setq romacs-display-check t)");
        chat(&mut s, hidden);
        for _ in 0..4 {
            stream(&mut s, hidden);
            s.paint();
        }
        s.eval("(goto-char 2000)");
        s.paint();
        s.eval("(goto-char (point-max))");
        s.paint();
        assert_eq!(s.count("check-mismatches"), 0, "hidden {hidden}: {:?}", s.vm.take_display_diagnostics());
    }
}

/// A redisplay after edits early in a large buffer, which leave its flat
/// copy behind, reads the rows it shows where they lie: point visibility,
/// the window's text and its mode line copy what the window shows, not
/// the buffer.
#[test]
fn a_redisplay_after_early_edits_copies_no_whole_text() {
    let mut s = session();
    s.eval(r#"(progn (switch-to-buffer (get-buffer-create "large"))
                (dotimes (i 20000) (insert (format "line %05d of a large buffer with **some** words\n" i)))
                (goto-char (point-max)))"#);
    for _ in 0..2 { s.paint(); }
    for step in 0..3 {
        s.eval("(save-excursion (goto-char 100) (delete-char 4) (insert \"edit\") (goto-char 200) (insert \"more\"))");
        let before = romacs_vm::text::copied_bytes();
        s.paint();
        let copied = romacs_vm::text::copied_bytes() - before;
        assert!(copied < 64 * 1024, "step {step}: a redisplay copied {copied} bytes of a {} byte buffer", s.eval("(buffer-size)"));
    }
}

/// Rows are kept for one redisplay: what conversion reads that no key
/// holds (here `ctl-arrow') shows at the next one, which scrolls and so
/// asks for rows the last converted.
#[test]
fn a_scroll_after_a_display_variable_changes_shows_the_change() {
    let mut s = session();
    s.eval(r#"(progn (switch-to-buffer (get-buffer-create "control")) (setq romacs-display-check t)
                (dotimes (i 200) (insert (format "line %03d with a %c control character\n" i 1))) (goto-char 1))"#);
    for _ in 0..2 { s.paint(); }
    s.eval("(setq ctl-arrow nil)");
    s.eval("(progn (set-window-start nil (progn (goto-char 1) (forward-line 5) (point))) (forward-line 3))");
    let text = s.paint_text();
    assert!(text.contains("\\001") && !text.contains("^A"), "the escapes follow `ctl-arrow': {:?}", &text[..text.len().min(80)]);
    assert_eq!(s.count("check-mismatches"), 0, "{:?}", s.vm.take_display_diagnostics());
}

/// Scrolling far converts what each window shows: no redisplay reads
/// rows the last one kept, however far it came.
#[test]
fn scrolling_far_converts_a_window_a_redisplay() {
    let mut s = session();
    chat(&mut s, true);
    s.eval("(goto-char 1)");
    s.paint();
    for page in 0..8 {
        s.eval("(romacs--display-stats t)");
        s.eval("(forward-line 30)");
        s.paint();
        let (texts, bytes) = (s.count("window-texts"), s.count("window-text-bytes"));
        assert!(texts >= 1 && bytes <= 4 * 24 * 64, "page {page}: {texts} conversions of {bytes} bytes");
    }
}

/// A buffer of 200 lines holding a z, its display table showing z as Q once
/// TABLE runs: a char-table changed in place moves no tick and no variable.
fn tabled(s: &mut Session, table: &str) {
    s.eval(r#"(progn (switch-to-buffer (get-buffer-create "table")) (setq romacs-display-check t)
                (setq-local buffer-display-table (make-display-table)) (aset buffer-display-table ?w [?W])
                (dotimes (i 200) (insert (format "line %03d: zzz www\n" i))) (goto-char 1))"#);
    for _ in 0..2 { s.paint(); }
    s.eval(table);
}

/// Changed in place between redisplays, a display table shows at the next,
/// which only scrolls.
#[test]
fn a_scroll_after_a_display_table_changes_in_place_shows_the_change() {
    let mut s = session();
    tabled(&mut s, "(aset buffer-display-table ?z [?Q])");
    s.eval("(progn (set-window-start nil (progn (goto-char 1) (forward-line 5) (point))) (forward-line 3))");
    let text = s.paint_text();
    assert!(text.contains("QQQ") && !text.contains("zzz"), "{:?}", &text[..text.len().min(80)]);
    assert_eq!(s.count("check-mismatches"), 0, "{:?}", s.vm.take_display_diagnostics());
}

/// The same from a band's Lisp.
#[test]
fn a_band_changing_a_display_table_in_place_shows_in_its_redisplay() {
    let mut s = session();
    s.eval("(setq-default mode-line-format '(:eval (progn (when (bound-and-true-p table-on) (aset buffer-display-table ?z [?Q])) \"band\")))");
    tabled(&mut s, "(setq table-on t)");
    s.eval("(progn (goto-char (point-min)) (insert \"new \"))");
    let text = s.paint_text();
    assert!(text.contains("QQQ") && !text.contains("zzz"), "{:?}", &text[..text.len().min(80)]);
    assert_eq!(s.count("check-mismatches"), 0, "{:?}", s.vm.take_display_diagnostics());
}

/// Changed in place by the redisplay's own fontification, after point's
/// visibility converted the rows and with no property put, a display table
/// shows in that redisplay's publication.
#[test]
fn fontification_changing_a_display_table_in_place_shows_in_its_redisplay() {
    let mut s = session();
    tabled(&mut s, "(setq-local fontification-functions (list (lambda (_) (aset buffer-display-table ?z [?Q]))))");
    s.eval("(progn (goto-char (point-min)) (insert \"new \"))");
    let text = s.paint_text();
    assert!(text.contains("QQQ") && !text.contains("zzz"), "{:?}", &text[..text.len().min(80)]);
    assert_eq!(s.count("check-mismatches"), 0, "{:?}", s.vm.take_display_diagnostics());
}

/// `glyphless-char-display' changed in place, as the display table is.
#[test]
fn a_scroll_after_glyphless_display_changes_in_place_shows_the_change() {
    let mut s = session();
    tabled(&mut s, "(aset glyphless-char-display ?z 'zero-width)");
    s.eval("(progn (set-window-start nil (progn (goto-char 1) (forward-line 5) (point))) (forward-line 3))");
    let text = s.paint_text();
    s.eval("(aset glyphless-char-display ?z nil)");
    assert!(!text.contains("zzz") && text.contains("WWW"), "{:?}", &text[..text.len().min(80)]);
    assert_eq!(s.count("check-mismatches"), 0, "{:?}", s.vm.take_display_diagnostics());
}

/// A redisplay after an edit converts the text of a window showing FACES
/// distinct faces once, REMAPPED or not.
fn faces_convert_once(faces: usize, remapped: bool) {
    let mut s = session();
    s.eval("(setq-default mode-line-format \"band\")");
    s.eval(&format!(r##"(progn (switch-to-buffer (get-buffer-create "faces"))
                (dotimes (i 5000) (insert (propertize "x" 'face (list :foreground (format "#%06x" (* 3 (1+ (% i {faces}))))))))
                (goto-char (point-min)))"##));
    if remapped { s.eval("(setq-local face-remapping-alist '((default :height 1.5)))"); }
    for _ in 0..3 { s.paint(); }
    for step in 1..4 {
        s.eval("(save-excursion (goto-char (point-max)) (insert \"x\"))");
        s.eval("(romacs--display-stats t)");
        s.paint();
        // In bytes: the empty mini-window is converted too where it shows
        // in the table this one filled.
        assert_eq!(s.count("window-text-bytes"), 5000 + step, "{faces} faces, remapped {remapped}, step {step}");
    }
}

/// A window showing more faces than a table is kept to (4096) converts as
/// one showing a few does: the table its rows filled serves the redisplay
/// under way.
#[test]
fn a_window_that_fills_its_face_table_converts_once() {
    faces_convert_once(100, false);
    faces_convert_once(5000, false);
}

#[test]
fn a_remapped_window_that_fills_its_face_table_converts_once() {
    faces_convert_once(100, true);
    faces_convert_once(5000, true);
}

/// A folded outline of 120 headings, the body under each hidden.
fn folded(s: &mut Session) {
    s.eval(r#"(progn (switch-to-buffer (get-buffer-create "folded"))
                (setq-local buffer-invisibility-spec '((outline . t)))
                (dotimes (i 120)
                  (insert (format "* Heading %03d of the outline\n" i))
                  (let ((start (point)))
                    (dotimes (_ 6) (insert "body text under the heading\n"))
                    (put-text-property (1- start) (1- (point)) 'invisible 'outline)))
                (goto-char (point-min)))"#);
    for _ in 0..3 { s.paint(); }
}
/// A chat with hidden delimiters, its window from the buffer's start.
fn read_chat(s: &mut Session) {
    chat(s, true);
    s.eval("(progn (goto-char 1) (set-window-start nil 1))");
    for _ in 0..3 { s.paint(); }
}

/// Line motion that scrolls no window reuses what it shows, converting
/// nothing, where the window shows display elements.
#[test]
fn line_motion_over_hidden_text_converts_nothing() {
    for (name, make) in [("chat", read_chat as fn(&mut Session)), ("folded", folded)] {
        for lines in [39, 95] {
            let mut s = session_of(lines);
            s.eval("(setq-default mode-line-format \"band\")");
            make(&mut s);
            s.eval("(goto-char (window-start))");
            for _ in 0..2 { s.paint(); }
            for step in 0..6 {
                let point = s.eval("(point)");
                s.eval("(let ((last-command 'next-line)) (call-interactively 'next-line))");
                assert_ne!(s.eval("(point)"), point, "{name} {lines}: step {step} moved");
                let start = s.eval("(window-start)");
                s.eval("(romacs--display-stats t)");
                s.paint();
                assert_eq!(s.eval("(window-start)"), start, "{name} {lines}: step {step} did not scroll");
                assert_eq!(s.count("window-text-bytes"), 0, "{name} {lines}: step {step}");
            }
        }
    }
}

/// Where the window's elements show point is where a fresh conversion shows
/// it, hidden text and all (`romacs-display-check' builds both).
#[test]
fn a_reused_window_shows_point_where_a_conversion_does() {
    for make in [read_chat as fn(&mut Session), folded] {
        let mut s = session();
        s.eval("(setq romacs-display-check t)");
        make(&mut s);
        for at in 0..60 {
            s.eval(&format!("(goto-char (+ (window-start) (* 7 {at})))"));
            s.paint();
            s.eval("(goto-char (window-start))");
            s.paint();
        }
        assert_eq!(s.count("check-mismatches"), 0, "{:?}", s.vm.take_display_diagnostics());
    }
}

/// Runs STEPS after MAKE and SETTINGS in two sessions, one of which lays
/// its window out in full each time (`force-window-update'): both show the
/// same at every step. Returns the steps the other reused the window at.
fn twins(name: &str, make: fn(&mut Session), settings: &str, steps: &[String]) -> usize {
    let (mut reuses, mut full) = (session(), session());
    walk_twins(&mut reuses, &mut full, name, make, settings, steps)
}

fn walk_twins(
    reuses: &mut Session, full: &mut Session, name: &str,
    make: fn(&mut Session), settings: &str, steps: &[String],
) -> usize {
    let mut reused = 0;
    for s in [&mut *reuses, &mut *full] {
        s.eval("(setq-default mode-line-format \"band\")");
        make(s);
        s.eval(settings);
        for _ in 0..2 { s.paint(); }
    }
    for (at, step) in steps.iter().enumerate() {
        let before = reuses.count("windows-reused");
        reuses.eval(step);
        let shown = reuses.shown();
        reused += usize::from(reuses.count("windows-reused") > before);
        full.eval(step);
        full.eval("(force-window-update)");
        assert_eq!(shown, full.shown(), "{name}, {settings}: step {at}, {step}");
    }
    eprintln!("{name}, {settings}: {reused} of {} steps reused", steps.len());
    reused
}

/// Every position of the window's first 120 characters, then the moves that
/// leave it: ends of lines and of the buffer, back and forward by lines.
fn walk_steps() -> Vec<String> {
    let mut steps: Vec<String> = (0..120).map(|_| "(ignore-errors (forward-char 1))".into()).collect();
    for step in ["(end-of-line)", "(beginning-of-line)", "(goto-char (point-max))", "(goto-char (point-min))",
                 "(let ((last-command 'next-line)) (call-interactively 'next-line))",
                 "(let ((last-command 'next-line)) (call-interactively 'next-line))",
                 "(let ((last-command 'previous-line)) (call-interactively 'previous-line))", "(forward-char 5)", "(backward-char 3)"] {
        steps.push(step.into());
    }
    steps
}

fn elements(s: &mut Session) {
    s.eval(r#"(progn (switch-to-buffer (get-buffer-create "elements"))
                (insert "value = some text and more words on this line\n"
                        "a hidden text before and after the middle run\n"
                        "the third line has a display string right here now\n"
                        "two overlays join at one position in this line\n")
                (dotimes (i 30) (insert (format "plain line %02d of text to pad the window out\n" i)))
                (insert "draft text")
                ;; A type inlay: a string at an ordinary character that asks for the cursor.
                (overlay-put (make-overlay 9 10) 'before-string (propertize ": Type" 'cursor t))
                ;; Hidden on both sides of a run.
                (put-text-property 48 55 'invisible t) (put-text-property 70 77 'invisible t)
                (put-text-property 120 130 'display "DISPLAYED")
                (overlay-put (make-overlay 165 175) 'after-string (propertize "[A]" 'cursor t))
                (overlay-put (make-overlay 175 185) 'before-string (propertize "[B]" 'face 'bold))
                ;; A draft ending in a string at the end of the buffer, as an image's.
                (overlay-put (make-overlay (point-max) (point-max)) 'after-string (propertize " <attached> " 'cursor t))
                (goto-char (point-min)))"#);
    for _ in 0..2 { s.paint(); }
}
/// Long truncated lines with hidden stretches and a string.
fn wide(s: &mut Session) {
    s.eval(r#"(progn (switch-to-buffer (get-buffer-create "wide")) (setq-local truncate-lines t)
                (dotimes (i 40) (insert (format "line %02d " i) (make-string 60 ?x) "hidden" (make-string 60 ?y) " end\n"))
                (goto-char (point-min)) (while (search-forward "hidden" nil t) (put-text-property (- (point) 6) (point) 'invisible t))
                (goto-char (point-min)))"#);
    for _ in 0..2 { s.paint(); }
}
/// An Org file of 30 headings with their bodies folded.
fn org(s: &mut Session) {
    s.eval(r#"(progn (require 'org) (switch-to-buffer (get-buffer-create "org"))
                (dotimes (i 30) (insert (format "* Heading %02d\n** Sub %02d\nbody text of the heading\nmore body *bold* text\n" i i)))
                (org-mode) (org-overview) (goto-char (point-min)))"#);
    for _ in 0..3 { s.paint(); }
}

fn walk_trial(
    reuses: &mut Session, full: &mut Session, name: &str,
    make: fn(&mut Session), settings: &str, steps: &[String],
) -> usize {
    let reused = walk_twins(reuses, full, name, make, settings, steps);
    for s in [reuses, full] {
        s.discard(name);
        // Switching buffers resets horizontal scroll. Vertical scroll belongs to the window.
        s.vm.eval_source("(set-window-vscroll nil 0 t)").unwrap();
    }
    reused
}

#[test]
fn reused_elements_place_point_as_a_full_redisplay_does() {
    let (mut reuses, mut full) = (session(), session());
    let steps = walk_steps();
    for (name, make) in [("chat", read_chat as fn(&mut Session)), ("folded", folded), ("elements", elements)] {
        assert!(walk_trial(&mut reuses, &mut full, name, make, "t", &steps) > 40, "{name}");
    }
}

#[test]
fn reuse_over_a_folded_org_file_shows_what_a_full_redisplay_does() {
    assert!(twins("org", org, "t", &walk_steps()) > 20);
}

/// The scrolls and margins that decide where a window shows point.
#[test]
fn reuse_under_margins_and_scrolls_shows_what_a_full_redisplay_does() {
    let (mut reuses, mut full) = (session(), session());
    let steps = walk_steps();
    for settings in ["(setq-local scroll-margin 3)", "(setq-local auto-hscroll-mode t)", "(setq-local auto-hscroll-mode 'current-line)",
                     "(progn (setq-local auto-hscroll-mode t) (set-window-hscroll nil 20))", "(set-window-vscroll nil 5 t)",
                     // The window's start inside hidden text.
                     "(set-window-start nil (+ 3 (next-single-property-change (point-min) 'invisible)))"] {
        for (name, make) in [("wide", wide as fn(&mut Session)), ("folded", folded)] {
            walk_trial(&mut reuses, &mut full, name, make, settings, &steps);
        }
    }
}

/// Where no element is point's own the window is converted again: text
/// hidden or replaced inside, and the end of the text.
#[test]
fn point_that_no_element_shows_is_converted_for() {
    let mut s = session();
    s.eval("(setq-default mode-line-format \"band\")");
    elements(&mut s);
    for (place, at) in [("inside hidden text", "50"), ("inside a display string", "125"), ("the end of the text", "(point-max)")] {
        s.eval("(goto-char 60)");
        s.paint();
        let before = s.count("windows-rebuilt");
        s.eval(&format!("(goto-char {at})"));
        s.paint();
        assert!(s.count("windows-rebuilt") > before, "{place} is no element's own");
    }
}

/// Lines long enough to wrap, hidden runs in them.
fn wrapped(s: &mut Session) {
    s.eval(r#"(progn (switch-to-buffer (get-buffer-create "wrapped"))
                (dotimes (i 12) (insert (format "line %02d " i) (make-string 70 ?x) "hidden" (make-string 70 ?y) " end\n"))
                (goto-char (point-min)) (while (search-forward "hidden" nil t) (put-text-property (- (point) 6) (point) 'invisible t))
                (goto-char (point-min)))"#);
    for _ in 0..2 { s.paint(); }
}

/// A row break and the last byte published, on both sides.
#[test]
fn reuse_across_row_breaks_and_ends_shows_what_a_full_redisplay_does() {
    let mut steps = walk_steps();
    for step in ["(goto-char (max (point-min) (1- (window-end nil t))))", "(goto-char (window-end nil t))", "(forward-char 1)", "(end-of-line)", "(forward-char 1)", "(backward-char 1)"] {
        steps.push(step.into());
    }
    for (name, make) in [("wrapped", wrapped as fn(&mut Session)), ("chat", read_chat)] {
        twins(name, make, "t", &steps);
    }
}

/// Two windows on one buffer, each with its own point, and a mini-window
/// that grows under them.
#[test]
fn reuse_beside_another_window_shows_what_a_full_redisplay_does() {
    let mut steps: Vec<String> = vec![];
    for _ in 0..20 { steps.push("(forward-char 1)".into()); }
    for step in ["(other-window 1)", "(forward-char 7)", "(let ((last-command 'next-line)) (call-interactively 'next-line))", "(other-window 1)", "(forward-char 3)",
                 "(message \"one\\ntwo\\nthree\")", "(forward-char 2)", "(message nil)", "(forward-char 2)"] {
        steps.push(step.into());
    }
    twins("chat", read_chat, "(split-window-below)", &steps);
    twins("elements", elements, "(split-window-below)", &steps);
}

/// A mode that moves an overlay with point: its redisplay's key holds the
/// overlay revision, so a step that moves one is not reused. Counted, and
/// the same as a full redisplay either way.
#[test]
fn overlays_that_follow_point_are_converted_for() {
    let step = "(progn (forward-char 1) (hl-line-highlight))";
    let walked: Vec<String> = (0..30).map(|_| step.into()).collect();
    twins("chat, hl-line", read_chat, "(progn (require 'hl-line) (hl-line-mode 1))", &walked);
    let paren: Vec<String> = (0..30).map(|_| "(progn (forward-char 1) (show-paren-function))".into()).collect();
    twins("chat, show-paren", read_chat, "(progn (setq show-paren-delay 0) (show-paren-mode 1))", &paren);
}

/// A display that decodes an image as its file's length by 20 pixels, so a
/// file rewritten to another length is another size.
struct Decoder { pgtk: gui_probe::Pgtk, next: u64 }
impl romacs_vm::DisplayHost for Decoder {
    fn window_system(&self) -> &str { self.pgtk.window_system() }
    fn display_name(&self) -> String { self.pgtk.display_name() }
    fn list_fonts(&mut self, query: &romacs_vm::FontQuery) -> Vec<romacs_vm::FontEntity> { self.pgtk.list_fonts(query) }
    fn font_families(&mut self) -> Vec<String> { self.pgtk.font_families() }
    fn open_font(&mut self, entity: &romacs_vm::FontEntity, size: i64) -> Option<romacs_vm::OpenedFont> { self.pgtk.open_font(entity, size) }
    fn char_font(&mut self, face: &romacs_vm::FaceFont, ch: char) -> Option<(romacs_vm::OpenedFont, u32)> { self.pgtk.char_font(face, ch) }
    fn decode_image(&mut self, query: romacs_vm::ImageQuery) -> Result<romacs_vm::ImageFacts, String> {
        let romacs_vm::ImageSource::File(path) = query.source else { return Err("no file".into()) };
        let width = std::fs::metadata(path).map_err(|e| e.to_string())?.len() as u32;
        self.next += 1;
        Ok(romacs_vm::ImageFacts { id: self.next, width, height: 20, mask: false, metadata: Default::default(), pending: false, background: None })
    }
}
fn imaged() -> Session {
    session_on(24, Box::new(Decoder { pgtk: gui_probe::Pgtk, next: 0 }))
}

const POINT_AT_CHANGE: [(&str, &str); 2] = [("moved", "(forward-char 1)"), ("still", "t")];

/// A change to what rows read must show at the next redisplay and allow reuse again.
/// The twin forces each redisplay to get its expected result.
fn compare_row_change(
    name: &str, reuses: &mut Session, full: &mut Session, make: fn(&mut Session),
    settings: &str, change: &str, (point, motion): (&str, &str),
) {
    for s in [&mut *reuses, &mut *full] {
        s.eval("(setq-default mode-line-format \"band\")");
        make(s);
        s.eval(settings);
        for _ in 0..3 { s.paint(); }
    }
    let step = |reuses: &mut Session, full: &mut Session, form: &str| {
        for s in [&mut *reuses, &mut *full] { s.eval(form); }
        full.eval("(force-window-update)");
        (reuses.shown(), full.shown())
    };
    let before = reuses.count("windows-reused");
    for at in 0..3 {
        let (reused, forced) = step(reuses, full, "(forward-char 1)");
        assert_eq!(reused, forced, "{name}: step {at}, before the change");
    }
    assert!(reuses.count("windows-reused") > before, "{name}: the window is reused before the change");
    let rebuilt = reuses.count("windows-rebuilt");
    for s in [&mut *reuses, &mut *full] { s.eval(change); }
    let (reused, forced) = step(reuses, full, motion);
    assert_eq!(reused, forced, "{name}: the change {change} shows, point {point}");
    assert!(reuses.count("windows-rebuilt") > rebuilt, "{name}: {change} is converted for, point {point}");
    let before = reuses.count("windows-reused");
    for at in 0..4 {
        let (reused, forced) = step(reuses, full, "(forward-char 1)");
        assert_eq!(reused, forced, "{name}: step {at}, after the change");
    }
    assert!(reuses.count("windows-reused") > before, "{name}: the window is reused again after {change}");
}

/// 60 lines of text with what display tables, control characters, raw bytes
/// and non-breaking spaces change, in characters or (ELEMENTS) in display
/// elements, over a hidden run.
fn tricky(s: &mut Session, elements: bool) {
    s.eval(r#"(progn (switch-to-buffer (get-buffer-create "tricky"))
                (dotimes (i 60) (insert (format "line %02d: zzz www \u00a0x %c and words here\n" i 1)))
                (goto-char (point-min)))"#);
    if elements { s.eval("(progn (goto-char 1) (while (re-search-forward \"words\" nil t) (put-text-property (- (point) 5) (- (point) 2) 'invisible t)) (goto-char (point-min)))"); }
    for _ in 0..3 { s.paint(); }
}
fn tricky_text(s: &mut Session) { tricky(s, false); }
fn tricky_elements(s: &mut Session) { tricky(s, true); }
const PATHS: [(&str, fn(&mut Session)); 2] = [("characters", tricky_text), ("elements", tricky_elements)];

/// Compare each display change over both conversion paths.
fn compare_tricky_changes(changes: &[(&str, &str)]) {
    let (mut reuses, mut full) = (row_variable_session(), row_variable_session());
    for &(change, settings) in changes {
        for (path, make) in PATHS {
            for point in POINT_AT_CHANGE {
                compare_row_change(path, &mut reuses, &mut full, make, settings, change, point);
                for s in [&mut reuses, &mut full] { reset_row_variable_trial(s); }
            }
        }
    }
}

#[test]
fn a_toggled_ctl_arrow_shows_where_the_window_is_reused() {
    compare_tricky_changes(&[("(setq ctl-arrow nil)", "t")]);
}
#[test]
fn a_set_standard_display_table_shows_where_the_window_is_reused() {
    compare_tricky_changes(&[(
        "(setq standard-display-table (let ((table (make-display-table))) (aset table ?z [?Q]) table))",
        "(progn (require 'disp-table) (unless standard-display-table (setq standard-display-table (make-display-table))))",
    )]);
}
#[test]
fn a_standard_display_table_changed_in_place_shows_where_the_window_is_reused() {
    let set = "(setq standard-display-table (make-display-table))";
    compare_tricky_changes(&[
        ("(aset standard-display-table ?z [?Q])", set),
        ("(set-char-table-range standard-display-table '(?z . ?z) [?Q])", set),
        ("(set-display-table-slot standard-display-table 'escape ?!)", set),
    ]);
}
#[test]
fn a_buffer_display_table_changed_in_place_shows_where_the_window_is_reused() {
    let set = "(setq-local buffer-display-table (make-display-table))";
    compare_tricky_changes(&[
        ("(aset buffer-display-table ?z [?Q])", set),
        ("(set-char-table-range buffer-display-table '(?z . ?z) [?Q])", set),
    ]);
}
/// A table's glyph vector changed in place: no table's write moves.
#[test]
fn a_glyph_vector_changed_in_place_shows_where_the_window_is_reused() {
    compare_tricky_changes(&[("(aset (aref buffer-display-table ?z) 0 ?R)",
        "(progn (setq-local buffer-display-table (make-display-table)) (aset buffer-display-table ?z (vector ?Q)))")]);
}
fn row_variable_session() -> Session {
    let mut s = session();
    s.vm.eval_source(r#"(setq redisplay-test-defaults
        (mapcar (lambda (variable)
                  (cons variable
                        (when (default-boundp variable)
                          (list (default-value variable)))))
                '(nobreak-char-display nobreak-char-ascii-display glyphless-char-display
                  r1-parent default-text-properties display-raw-bytes-as-hex
                  standard-display-table r1-face r1-invisible)))"#).unwrap();
    s
}

fn reset_row_variable_trial(s: &mut Session) {
    s.discard("tricky");
    s.vm.eval_source(r#"(dolist (binding redisplay-test-defaults)
        (if (cdr binding)
            (set-default (car binding) (cadr binding))
          (makunbound (car binding))))"#).unwrap();
}

#[test]
fn display_variables_rows_read_show_where_the_window_is_reused() {
    compare_tricky_changes(&[
        ("(setq nobreak-char-display nil)", "t"),
        ("(setq nobreak-char-ascii-display t)", "t"),
        ("(setq glyphless-char-display (let ((table (copy-sequence glyphless-char-display))) (aset table ?z 'zero-width) table))", "t"),
        // Keep the saved default's table intact while testing an in-place edit.
        ("(aset glyphless-char-display ?z 'zero-width)", "(setq glyphless-char-display (copy-sequence glyphless-char-display))"),
        ("(aset r1-parent ?z [?Q])", "(progn (setq r1-parent (make-char-table 'display-table)) (setq-local buffer-display-table (make-display-table)) (set-char-table-parent buffer-display-table r1-parent))"),
        ("(setq-local line-prefix \"> \")", "t"),
        // A window a host lays out refuses line and wrap prefixes (display_hosted.rs):
        // these pin only that a reused window agrees with a full conversion.
        ("(setq-local wrap-prefix \"| \")", "(setq-local line-prefix nil)"),
        ("(setq default-text-properties '(face bold))", "t"),
        ("(setq-local char-property-alias-alist '((invisible hidden-too)))", "(let ((inhibit-modification-hooks t)) (save-excursion (goto-char 1) (put-text-property 1 4 'hidden-too t)))"),
        ("(setq display-raw-bytes-as-hex t)", "(progn (goto-char (point-min)) (insert (string-to-multibyte (unibyte-string 200 201)) \" raw\n\") (goto-char (point-min)))"),
    ]);
}

/// An image whose file is rewritten and flushed, and one that did not exist.
fn shows_image(s: &mut Session, file: &str) {
    s.eval(&format!(r#"(progn (switch-to-buffer (get-buffer-create "imaged"))
                (dotimes (i 30) (insert (format "line %02d of text to read here\n" i)))
                (setq image-spec '(image :type png :file "{file}"))
                (put-text-property 15 18 'display image-spec) (goto-char (point-min)))"#));
    for _ in 0..3 { s.paint(); }
}
fn scratch(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!("redisplay-image-{}-{name}", std::process::id()));
    dir.display().to_string()
}
#[test]
fn a_flushed_image_shows_where_the_window_is_reused() {
    for (name, first, then) in [("rewritten", 12usize, 40usize)] {
        let file = scratch(name);
        std::fs::write(&file, vec![b'x'; first]).unwrap();
        let make_file = file.clone();
        for (moved, point) in [("moved", "(forward-char 1)"), ("still", "t")] {
            std::fs::write(&file, vec![b'x'; first]).unwrap();
            let (mut reuses, mut full) = (imaged(), imaged());
            for s in [&mut reuses, &mut full] {
                s.eval("(setq-default mode-line-format \"band\")");
                shows_image(s, &make_file);
            }
            for _ in 0..3 { for s in [&mut reuses, &mut full] { s.eval("(forward-char 1)"); s.paint(); } }
            assert_eq!(reuses.painted().0[0].images.len(), 1, "the image shows");
            let before = reuses.count("windows-reused");
            reuses.eval("(forward-char 1)"); reuses.paint();
            assert!(reuses.count("windows-reused") > before, "the window is reused");
            full.eval("(forward-char 1)"); full.paint();
            std::fs::write(&file, vec![b'x'; then]).unwrap();
            for s in [&mut reuses, &mut full] { s.eval("(image-flush image-spec t)"); s.eval(point); }
            full.eval("(force-window-update)");
            let (reused, forced) = (reuses.shown(), full.shown());
            assert_eq!(reused, forced, "{name}: the flushed image shows, point {moved}");
        }
        std::fs::remove_file(&file).unwrap();
    }
}
#[test]
fn an_image_whose_file_appears_is_shown_where_the_window_is_reused() {
    let file = scratch("appearing");
    let _ = std::fs::remove_file(&file);
    let (mut reuses, mut full) = (imaged(), imaged());
    for s in [&mut reuses, &mut full] {
        s.eval("(setq-default mode-line-format \"band\")");
        shows_image(s, &file);
    }
    for _ in 0..3 { for s in [&mut reuses, &mut full] { s.eval("(forward-char 1)"); s.paint(); } }
    std::fs::write(&file, vec![b'x'; 33]).unwrap();
    for s in [&mut reuses, &mut full] { s.eval("(image-flush image-spec t)"); s.eval("(forward-char 1)"); }
    full.eval("(force-window-update)");
    let (reused, forced) = (reuses.shown(), full.shown());
    std::fs::remove_file(&file).unwrap();
    assert_eq!(reused, forced, "the file that appeared shows");
}

/// One image descriptor shown in a buffer and in its indirect clone, as EWW's
/// `C-x 4 c' shows an animated GIF: image.el changes its `:index' in place and
/// forces only the buffer it animates (`image-show-frame'). Both frames are
/// cached and of one size, so only the frame's id tells them apart.
#[test]
fn an_animated_image_in_a_second_view_shows_its_frame() {
    let file = scratch("animated");
    std::fs::write(&file, vec![b'x'; 20]).unwrap();
    let (mut reuses, mut full) = (imaged(), imaged());
    let frame = |n: u32| format!("(progn (plist-put (cdr anim) :index {n}) (force-window-update (get-buffer \"anim\")))");
    for s in [&mut reuses, &mut full] {
        s.eval("(setq-default mode-line-format \"band\")");
        s.eval(&format!(r#"(progn (switch-to-buffer (get-buffer-create "anim"))
                    (dotimes (i 20) (insert (format "line %02d of text to read here\n" i)))
                    (setq anim (list 'image :type 'png :file "{file}" :animate-buffer (current-buffer)))
                    (put-text-property 40 43 'display anim) (goto-char (point-min))
                    (set-window-buffer (split-window-below) (make-indirect-buffer "anim" "anim-clone")))"#));
        for n in [0, 1, 0] { s.eval(&frame(n)); s.eval("(force-window-update)"); s.paint(); }
        for _ in 0..3 { s.eval("(forward-char 1)"); s.paint(); }
    }
    assert_eq!(reuses.painted().0.iter().map(|w| w.images.len()).sum::<usize>(), 2, "both views show the image");
    for (n, step) in [(1, "t"), (0, "(forward-char 1)"), (1, "(forward-char 1)")] {
        for s in [&mut reuses, &mut full] { s.eval(&frame(n)); s.eval(step); }
        full.eval("(force-window-update)");
        assert_eq!(reuses.shown(), full.shown(), "frame {n}, {step}");
    }
    std::fs::remove_file(&file).unwrap();
}

/// Strings a window's rows show, changed in place.
fn strings(s: &mut Session) {
    s.eval(r#"(progn (switch-to-buffer (get-buffer-create "strings"))
                (dotimes (i 30) (insert (format "line %02d of text to read here\n" i)))
                (setq before (copy-sequence "BEFORE") after (copy-sequence "AFTER") shown (copy-sequence "SHOWN")
                      spec (list 'space :width 4) prefix (copy-sequence "> "))
                (overlay-put (make-overlay 40 45) 'before-string before)
                (overlay-put (make-overlay 70 75) 'after-string after)
                (put-text-property 100 105 'display shown)
                (put-text-property 130 135 'display spec)
                (goto-char (point-min)))"#);
    for _ in 0..3 { s.paint(); }
}
fn compare_string_changes(changes: &[&str]) {
    let (mut reuses, mut full) = (session(), session());
    for &change in changes {
        for point in POINT_AT_CHANGE {
            compare_row_change("strings", &mut reuses, &mut full, strings, "t", change, point);
            for s in [&mut reuses, &mut full] { s.discard("strings"); }
        }
    }
}

#[test]
fn a_published_string_changed_in_place_shows_where_the_window_is_reused() {
    compare_string_changes(&["(aset before 0 ?X)", "(aset after 1 ?X)", "(aset shown 2 ?X)",
                   "(put-text-property 0 3 'face 'bold before)", "(add-face-text-property 0 2 'italic nil after)",
                   "(put-text-property 0 5 'face 'underline shown)", "(put-text-property 0 1 'cursor t before)",
                   "(put-text-property 0 1 'cursor t after)", "(store-substring before 0 \"ZZ\")", "(fillarray after ?Y)"]);
}
/// A string no row shows, written in place as an agent's stream does beside
/// the window: the window is reused still.
#[test]
fn a_string_no_row_shows_written_in_place_converts_no_window() {
    let mut s = session();
    s.eval("(setq-default mode-line-format \"band\")");
    tricky(&mut s, false);
    s.eval("(setq unshown (copy-sequence \"elsewhere\"))");
    for _ in 0..2 { s.eval("(forward-char 1)"); s.paint(); }
    let (rebuilt, reused) = (s.count("windows-rebuilt"), s.count("windows-reused"));
    for _ in 0..4 {
        s.eval("(progn (aset unshown 0 ?X) (put-text-property 0 3 'face 'bold unshown) (forward-char 1))");
        s.paint();
    }
    assert_eq!(s.count("windows-rebuilt"), rebuilt);
    assert!(s.count("windows-reused") >= reused + 4);
}
#[test]
fn a_display_spec_changed_in_place_shows_where_the_window_is_reused() {
    compare_string_changes(&["(setcar (cddr spec) 12)", "(setcdr (cdr spec) (list 9))"]);
}

/// A face list changed in place, as Gnus's summary highlighting does with
/// `setcdr', and `buffer-invisibility-spec' changed in place, as
/// `remove-from-invisibility-spec' deletes from it: nothing in the key moves.
#[test]
fn a_face_list_or_invisibility_spec_changed_in_place_shows_where_the_window_is_reused() {
    compare_tricky_changes(&[
        ("(setcdr r1-face (list 'warning))", "(progn (setq r1-face (list 'italic 'success)) (put-text-property 1 30 'face r1-face))"),
        ("(setcar r1-invisible 'other)", "(progn (setq r1-invisible (list 'hide)) (setq-local buffer-invisibility-spec (list r1-invisible)) (put-text-property 1 5 'invisible 'hide))"),
    ]);
}

/// A variable a `:width' names is read by no key: its window is converted
/// each time.
#[test]
fn a_spec_s_variable_shows_with_point_still() {
    let (mut reuses, mut full) = (session(), session());
    for s in [&mut reuses, &mut full] {
        s.eval("(setq-default mode-line-format \"band\")");
        tricky(s, true);
        s.eval("(progn (setq r1-width 4) (put-text-property 20 24 'display '(space :width r1-width)))");
        for _ in 0..3 { s.paint(); }
    }
    let before = reuses.shown();
    assert_eq!(before, full.shown(), "before the change");
    for s in [&mut reuses, &mut full] { s.eval("(setq r1-width 20)"); }
    full.eval("(force-window-update)");
    let (changed, forced) = (reuses.shown(), full.shown());
    assert_ne!(before, changed, "the change shows");
    assert_eq!(changed, forced, "as a full conversion shows it");
}

/// A line the window truncates, its `$' replaced by a wide glyph, fringes
/// off: at the edge it truncates at, point's line laid out alone places
/// point as the window's own layout does. A margin of one column lies between
/// where `$' and where the wide glyph cut the row, so the glyph decides
/// whether point at the cut scrolls it.
#[test]
fn automatic_hscroll_at_a_replaced_truncation_glyph_places_point_as_a_full_redisplay_does() {
    let make: fn(&mut Session) = |s| {
        s.eval(r#"(progn (switch-to-buffer (get-buffer-create "cut")) (setq-local truncate-lines t) (setq-local auto-hscroll-mode t)
                    (setq-local hscroll-margin 1) (setq-local hscroll-step 1)
                    (set-window-fringes nil 0 0)
                    (setq-local buffer-display-table (make-display-table))
                    (set-display-table-slot buffer-display-table 'truncation ?\u4e2d)
                    (dotimes (i 20) (insert (format "line %02d " i) (make-string 260 ?x) "hidden end\n"))
                    (goto-char 1) (while (search-forward "hidden" nil t) (put-text-property (- (point) 6) (point) 'invisible t))
                    (goto-char (point-min)))"#);
        for _ in 0..2 { s.paint(); }
    };
    let mut s = session();
    make(&mut s);
    assert_ne!(s.eval("(string-pixel-width \"\u{4e2d}\")"), s.eval("(string-pixel-width \"$\")"), "the replacement glyph is wider than `$'");
    let steps: Vec<String> = (0..280).map(|_| "(forward-char 1)".into()).collect();
    assert!(twins("cut", make, "t", &steps) > 200, "the windows are reused");
}
