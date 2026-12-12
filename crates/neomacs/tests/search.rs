//! Searches the typing path leans on: the backward-search bound
//! `looking-back' gets from a pattern, whether a pattern reads point, and
//! `thing-at-point-looking-at', whose loop runs natively
//! (`romacs--looking-at-scan'), against GNU's Lisp loop.

use romacs_regex::{pattern_reads_point, point_terminal_max_chars, regex_compile};
use std::process::Command;

const NEOMACS: &str = env!("CARGO_BIN_EXE_neomacs");

fn compiled(pattern: &str) -> romacs_regex::CompiledPattern {
    regex_compile(pattern, false, false).unwrap()
}

#[test]
fn point_terminal_bound_only_when_every_match_ends_at_point() {
    let bound = |pattern: &str| point_terminal_max_chars(&compiled(pattern));
    // looking-back's wrapping, as smartparens' Rust filter asks it.
    assert_eq!(bound("\\(?:->\\)\\="), Some(2));
    assert!(bound("\\(?:[[:space:]]<\\|[[:space:]]>\\|[[:space:]]<<\\|[[:space:]]>>\\)\\=").is_some_and(|n| n >= 3));
    assert_eq!(bound("\\="), Some(0));
    // A branch that skips the `\=`, a `\=` not last, unbounded text before it.
    assert_eq!(bound("a\\=\\|b"), None);
    assert_eq!(bound("a\\=b"), None);
    assert_eq!(bound("\\(?:a+\\)\\="), None);
    assert_eq!(bound("abc"), None);
}

#[test]
fn only_a_pattern_with_at_point_reads_point() {
    for pattern in ["\\(?:\\sw\\|\\s_\\)+", "[a-z]+", "\\(a\\)\\1", "^foo$", ""] {
        assert!(!pattern_reads_point(&compiled(pattern)), "{pattern}");
    }
    for pattern in ["\\=", "a\\=b", "x\\|\\=y", "\\(?:->\\)\\="] {
        assert!(pattern_reads_point(&compiled(pattern)), "{pattern}");
    }
}

/// GNU 31's thingatpt.el loop, verbatim, beside the native one, at many
/// positions of a buffer with words, symbols, non-ASCII text and blank
/// runs, for patterns with groups, empty matches, `\=' and bounds; under
/// narrowing too. Prints the case count and the first difference.
const COMPARE: &str = r#"
(progn
  (require 'thingatpt)
  (defun reference-looking-at (regexp &optional distance)
    (let* ((old (point))
           (beg (if distance (max (point-min) (- old distance)) (point-min)))
           (end (if distance (min (point-max) (+ old distance))))
           prev match)
      (save-excursion
        (goto-char beg)
        (while (and (setq prev (point) match (re-search-forward regexp end t))
                    (< (match-end 0) old))
          (goto-char (match-beginning 0))
          (unless (< prev (point)) (forward-char))))
      (and match (<= (match-beginning 0) old (match-end 0)))))
  (with-temp-buffer
    (dotimes (i 300)
      (insert (format "fn foo_%d(ctx: &mut Ctx) -> Vec<u8> { naïve_café → x%d }  \n\n" i (* i 7))))
    (modify-syntax-entry ?_ "_")
    (let ((cases 0) (first nil))
      (dolist (narrow '(nil (500 . 4000)))
        (save-restriction
          (when narrow (narrow-to-region (car narrow) (cdr narrow)))
          (dolist (re '("\\(?:\\sw\\|\\s_\\)+" "[a-z]+" "\\([a-z]+\\)_\\([0-9]*\\)" "x*" "" "\\=[a-z]+"
                        "[a-z]+\\=" "café\\|→" "-?[0-9]+" "^fn"))
            (dolist (distance '(nil 4 60))
              (let ((pos (point-min)))
                (while (<= pos (point-max))
                  (let (want got)
                    (goto-char pos) (set-match-data '(1 1))
                    (setq want (list (condition-case e (reference-looking-at re distance) (error e)) (match-data t) (point)))
                    (goto-char pos) (set-match-data '(1 1))
                    (setq got (list (condition-case e (thing-at-point-looking-at re distance) (error e)) (match-data t) (point)))
                    (setq cases (1+ cases))
                    (unless (or first (equal want got))
                      (setq first (list re distance pos want got))))
                  (setq pos (+ pos 1 (% pos 13)))))))))
      (princ (format "%d %S" cases first)))))
"#;

#[test]
fn thing_at_point_looking_at_matches_the_lisp_loop() {
    let home = std::env::temp_dir().join(format!("neomacs-search-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let out = Command::new(NEOMACS).env("HOME", &home).env("ROMACS_WORLD", "off")
        .args(["--batch", "--eval", COMPARE]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let (cases, first) = text.trim().split_once(' ').unwrap_or_else(|| panic!("no result: {text} {}", String::from_utf8_lossy(&out.stderr)));
    assert!(cases.parse::<usize>().unwrap() > 10_000, "{text}");
    assert_eq!(first, "nil", "first difference (pattern distance position want got)");
}
