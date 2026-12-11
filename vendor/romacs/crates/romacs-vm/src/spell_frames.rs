//! Spell checking around frames. Before a frame, the answers that arrived
//! land on their texts (`Vm::land_spell`), and a text whose marks changed
//! paints again; after it, what each window shows unchecked goes to the
//! spell thread (`Vm::dispatch_spell`), whose answer wakes the loop. Paint
//! reads the marks over the shown bytes (`SpellPaint`). Nothing here waits:
//! a key never waits on a check.

use crate::coordinates::{ByteOffset, CharOffset};
use crate::{Result, Value, Vm};
use std::ops::Range;

/// How far past a window's text a check reads to see its edge chunks whole.
const MARGIN: usize = 256;

/// The most characters of a window's spans one dispatch checks: more than
/// any window shows, so a window over one long logical line costs what it
/// can show.
const MOST: usize = 1 << 16;

/// A window's misspellings for one conversion of its rows: the mark byte
/// ranges over the shown bytes, the face they show in, and which text
/// faces show them (INCLUDE, when not empty: only those; EXCLUDE: never).
pub(crate) struct SpellPaint {
    marks: Vec<Range<usize>>,
    face: Value,
    include: Vec<Value>,
    exclude: Vec<Value>,
}

impl SpellPaint {
    /// At byte AT, whose text face is FACES (its face symbols): whether it
    /// shows the spell face, and the next byte at which that can change.
    pub(crate) fn at(&self, at: usize, faces: &[Value]) -> (Option<Value>, usize) {
        let i = self.marks.partition_point(|r| r.end <= at);
        let Some(mark) = self.marks.get(i) else { return (None, usize::MAX) };
        if at < mark.start {
            return (None, mark.start);
        }
        let shown = (self.include.is_empty() || faces.iter().any(|f| self.include.contains(f)))
            && !faces.iter().any(|f| self.exclude.contains(f));
        (shown.then_some(self.face), mark.end)
    }
}

impl Vm {
    /// Land the answers that arrived for texts shown in windows: whether a
    /// window must paint again.
    pub fn land_spell(&mut self) -> bool {
        let mut changed = false;
        for window in self.displayed_windows() {
            let Ok(buffer) = self.window(window).map(|w| w.buffer) else { continue };
            let Some(text) = self.spell_text(buffer) else { continue };
            if !text.spell.borrow().on() { continue; }
            let landed = text.spell.borrow_mut().land();
            if landed {
                self.spell_marks_changed(buffer);
                changed = true;
            }
        }
        changed
    }

    /// BUFFER's text, whose `spell` is its checking; a unibyte buffer's
    /// text is never checked.
    pub(crate) fn spell_text(&self, buffer: Value) -> Option<&crate::annotations::AnnotatedBuffer> {
        match self.object_if(buffer)? {
            crate::data::Object::Buffer(b) => Some(b),
            _ => None,
        }
    }

    /// The characters R of BUFFER's text, a placeholder as one letter.
    pub(crate) fn spell_read(&self, buffer: Value, r: Range<usize>) -> Result<Vec<char>> {
        let text = self.spell_text(buffer).ok_or("multibyte buffer required")?;
        let bytes = text.byte_of_char(CharOffset(r.start))?..text.byte_of_char(CharOffset(r.end))?;
        Ok(text.slice_standing_in(bytes, &crate::text::LETTER_STAND_INS)?.chars().collect())
    }

    /// BUFFER's marks changed: the windows of every buffer sharing its
    /// text (its base and the base's indirect buffers) convert their rows
    /// again, as for an overlay change, which no modification tick counts
    /// either.
    pub(crate) fn spell_marks_changed(&mut self, buffer: Value) {
        let base = self.spell_base(buffer);
        let indirect = self.spell_text(base).map(|b| b.indirect.clone()).unwrap_or_default();
        for buffer in std::iter::once(base).chain(indirect) {
            self.overlay_buffer_changed(buffer);
        }
    }

    /// Send to the spell thread what each shown window shows unchecked. A
    /// window that cannot be read (its text edited under the span its last
    /// frame showed) is left to its next frame: checking never stops the
    /// loop.
    pub fn dispatch_spell(&mut self) {
        let Some(wake) = self.process_jobs.wake() else { return };
        // The word being typed is the selected window's, in whichever
        // window shows its text.
        let typing = self.selected_window_value().ok().and_then(|w| {
            let base = self.spell_base(self.window(w).ok()?.buffer);
            Some((base, self.window_point_value(w).ok()?.integer_value()?))
        });
        for window in self.displayed_windows() {
            let Ok((id, buffer, mini)) = self.window(window).map(|w| (w.id, w.buffer, w.mini)) else { continue };
            if mini { continue; }
            let shown = self.display_state.published_spans(id);
            let base = self.spell_base(buffer);
            let point = typing.filter(|(b, _)| *b == base).map(|(_, p)| p);
            let _ = self.dispatch_window(buffer, shown, point, &wake);
        }
    }

    /// The buffer whose text BUFFER shows: its base, or itself.
    fn spell_base(&self, buffer: Value) -> Value {
        self.spell_text(buffer).map_or(buffer, |t| if t.base == Value::NIL { buffer } else { t.base })
    }

    /// Send the unchecked chunks of BUFFER's bytes SHOWN (spans in order),
    /// less the word at POINT (a position) when given, as one check.
    fn dispatch_window(&self, buffer: Value, shown: Vec<Range<usize>>, point: Option<i64>, wake: &crate::spell::service::Wake) -> Result<()> {
        let Some(text) = self.spell_text(buffer) else { return Ok(()) };
        { let spell = text.spell.borrow(); if !spell.on() || spell.out() { return Ok(()); } }
        let chars = |byte: usize| text.char_of_byte(ByteOffset(byte.min(text.len_bytes()))).map(|c| c.0);
        let (len, point) = (text.len_chars(), point.and_then(|p| usize::try_from(p - 1).ok()));
        let (mut spans, mut texts, mut budget) = (Vec::<Range<usize>>::new(), Vec::new(), MOST);
        for shown in shown {
            let start = chars(shown.start)?;
            let end = chars(shown.end)?.min(start + budget);
            budget -= end - start;
            if text.spell.borrow().settled(start..end) { continue; }
            let (from, to) = (start.saturating_sub(MARGIN), (end + MARGIN).min(len));
            let read = self.spell_read(buffer, from..to)?;
            for span in text.spell.borrow().plan(start..end, from, &read, (from > 0, to < len), point) {
                // A chunk across a fold's edge is planned from both sides.
                if spans.last().is_some_and(|last| last.end > span.start) { continue; }
                texts.push(read[span.start - from..span.end - from].iter().collect());
                spans.push(span);
            }
            if budget == 0 { break; }
        }
        if !spans.is_empty() { text.spell.borrow_mut().send(&spans, texts, Some(wake.clone())); }
        Ok(())
    }

    /// What paint needs of BUFFER's marks over the bytes SPAN, if it is
    /// spell checked and has any there; none where SPAN cannot be read.
    pub(crate) fn spell_paint(&mut self, buffer: Value, span: Range<usize>) -> Option<SpellPaint> {
        let marks = {
            let text = self.spell_text(buffer)?;
            let spell = text.spell.borrow();
            if !spell.on() { return None; }
            let chars = |byte: usize| text.char_of_byte(ByteOffset(byte.min(text.len_bytes()))).map(|c| c.0).ok();
            let errors = spell.errors_in(chars(span.start)?..chars(span.end)?);
            let bytes = |c: usize| text.byte_of_char(CharOffset(c)).map(|b| b.0).ok();
            errors.iter().map(|r| Some(bytes(r.start)?..bytes(r.end)?)).collect::<Option<Vec<_>>>()?
        };
        if marks.is_empty() { return None; }
        let faces = |vm: &mut Vm, name: &str| vm.buffer_variable(buffer, name).and_then(|v| vm.list_values(v)).unwrap_or_default();
        let include = faces(self, "romacs-spell-include-faces");
        let exclude = faces(self, "romacs-spell-exclude-faces");
        Some(SpellPaint { marks, face: self.intern("flyspell-incorrect"), include, exclude })
    }

    /// The face symbols of FACE, a text's `face` value.
    pub(crate) fn face_symbols(&self, face: Value) -> Vec<Value> {
        if self.cons_pair(face).is_ok() { self.list_values(face).unwrap_or_default() } else { vec![face] }
    }
}

#[cfg(test)]
#[expect(clippy::single_range_in_vec_init, reason = "one mark is a case")]
mod tests {
    use super::*;
    #[test]
    fn paint_shows_marks_by_their_text_face() {
        let (code, comment) = (Value::integer(1).expect("small"), Value::integer(2).expect("small"));
        let face = Value::integer(9).expect("small");
        let paint = SpellPaint { marks: vec![4..8, 20..24], face, include: vec![comment], exclude: vec![] };
        assert_eq!(paint.at(0, &[comment]), (None, 4));
        assert_eq!(paint.at(5, &[comment]), (Some(face), 8));
        assert_eq!(paint.at(5, &[code]), (None, 8));
        assert_eq!(paint.at(30, &[comment]), (None, usize::MAX));
        let all = SpellPaint { marks: vec![4..8], face, include: vec![], exclude: vec![code] };
        assert_eq!(all.at(4, &[Value::NIL]), (Some(face), 8));
        assert_eq!(all.at(4, &[comment, code]), (None, 8));
    }

    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A session whose `spell` buffer, set up by SETUP, is checked against
    /// a dictionary of `hello`, with the loop's wake counted.
    struct Session { vm: Vm, woken: std::sync::Arc<AtomicUsize>, buffer: Value, dir: std::path::PathBuf }

    impl Session {
        fn new(name: &str, setup: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("romacs-spell-frames-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("dictionary dir");
            std::fs::write(dir.join("t.aff"), "SET UTF-8\n").expect("aff");
            std::fs::write(dir.join("t.dic"), "1\nhello\n").expect("dic");
            let mut vm = Vm::new();
            vm.set_gc_stress(0);
            vm.set_frame_geometry(800, 600, 24, 12).expect("geometry");
            let woken = std::sync::Arc::new(AtomicUsize::new(0));
            let count = woken.clone();
            vm.process_jobs.set_wake(std::sync::Arc::new(move || { count.fetch_add(1, Ordering::SeqCst); }));
            let buffer = vm.eval_source_raw(&format!(r##"(progn (defface flyspell-incorrect '((t :foreground "#ff0000")) "")
                  (set-buffer (get-buffer-create "spell")) (set-window-buffer nil (current-buffer)) {setup}
                  (romacs-spell-set-languages (list (list "t" {:?} {:?} nil))) (current-buffer))"##,
                dir.join("t.aff").display().to_string(), dir.join("t.dic").display().to_string())).expect("setup");
            Self { vm, woken, buffer, dir }
        }

        /// The foreground at byte AT of the text the first window shows.
        fn shown(&mut self, at: usize) -> [u8; 3] {
            let snapshot = self.vm.frame_snapshot(800, 576).expect("frame").windows[0].snapshot.clone();
            let run = snapshot.text.face_runs.iter().find(|run| run.bytes.contains(&at)).expect("a run");
            snapshot.faces[run.face.0 as usize].foreground
        }

        /// Dispatch and land until no window has anything left to check:
        /// whether the marks changed.
        fn settle(&mut self) -> bool {
            let mut landed = false;
            for _ in 0..4 {
                let before = self.woken.load(Ordering::SeqCst);
                self.vm.dispatch_spell();
                if !self.vm.spell_text(self.buffer).expect("text").spell.borrow().out() { break; }
                let start = std::time::Instant::now();
                while self.woken.load(Ordering::SeqCst) == before {
                    assert!(start.elapsed().as_secs() < 10, "the check never answered");
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                landed |= self.vm.land_spell();
            }
            landed
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// A window's text goes to the thread after a frame, its answer wakes
    /// the loop and lands, and the next frame paints the misspelling, but
    /// for the word being typed, in any window showing it; an accepted
    /// word's mark goes at once.
    #[test]
    fn a_shown_window_is_checked_and_painted() {
        let mut s = Session::new("shown", r#"(insert "hello qwzx vbnq\n") (goto-char 11)
              (set-window-new-pixel (selected-window) 288)
              (set-window-point (split-window-internal (selected-window) 288 nil 0.5) 1)"#);
        let plain = s.shown(7);
        assert!(s.settle(), "the answers changed the marks");
        assert_eq!(s.shown(7), plain, "the word at point, typed in the other window");
        assert_eq!(s.shown(12), [255, 0, 0]);
        assert_eq!(s.shown(1), plain);
        s.vm.eval_source_raw(r#"(romacs-spell-accept "vbnq")"#).expect("accept");
        assert!(s.vm.land_spell(), "an accept drops the marks");
        assert_eq!(s.shown(12), plain);
    }

    /// Text a fold hides is not what a window shows: a long one leaves the
    /// lines after it checked.
    #[test]
    fn a_fold_is_skipped_for_the_text_after_it() {
        let mut s = Session::new("fold", r#"(insert "hello\n") (insert (make-string 70000 ?a))
              (put-text-property 7 (point) 'invisible t) (insert "\nqwzx\n") (goto-char 1)"#);
        // Shown: "hello\n\nqwzx\n".
        let at = 7;
        let plain = s.shown(0);
        assert!(s.settle(), "the answers changed the marks");
        assert_eq!(s.shown(at), [255, 0, 0]);
        assert_eq!(s.shown(0), plain);
    }

    /// A folded word beside shown lines is not checked: a span ending on
    /// a line's newline does not reach the line after it.
    #[test]
    fn a_folded_word_gets_no_mark() {
        let mut s = Session::new("folded", r#"(insert "hello\nqwzx\nvbnq\n") (put-text-property 7 11 'invisible t) (goto-char 1)"#);
        s.shown(0);
        assert!(s.settle(), "the answers changed the marks");
        let errors = s.vm.eval_source(r#"(with-current-buffer "spell" (romacs-spell-errors (point-min) (point-max)))"#)
            .and_then(crate::Local::display).expect("errors");
        assert_eq!(errors, "((12 . 16))");
    }

    /// A window with a fold whose next unshown line starts with a
    /// multibyte character is checked all the same.
    #[test]
    fn a_fold_before_multibyte_text_is_checked() {
        let mut s = Session::new("multibyte", r#"(insert "hello\naa") (put-text-property 7 9 'invisible t)
              (insert "\nqwzx\n") (dotimes (_ 80) (insert "\u00e9\u00e9\n")) (goto-char 1)"#);
        // Shown: "hello\n\nqwzx\n" and as many lines after as fit.
        s.shown(0);
        assert!(s.settle(), "the answers changed the marks");
        assert_eq!(s.shown(7), [255, 0, 0]);
    }
}
