;;; gnosis-answer.el --- Explicit typed answers -*- lexical-binding: t; -*-
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;; Copyright (C) 2026  Free Software Foundation, Inc.
;; Author: Thanos Apollo <public@thanosapollo.org>
;; Keywords: extensions
;; URL: https://thanosapollo.org/projects/gnosis

;; This program is free software; you can redistribute it and/or modify
;; it under the terms of the GNU General Public License as published by
;; the Free Software Foundation, either version 3 of the License, or
;; (at your option) any later version.

;; This program is distributed in the hope that it will be useful,
;; but WITHOUT ANY WARRANTY; without even the implied warranty of
;; MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
;; GNU General Public License for more details.

;; You should have received a copy of the GNU General Public License
;; along with this program.  If not, see <https://www.gnu.org/licenses/>.

;;; Commentary:
;; Pure typed-answer matching and native accepted-alias list sections.
;; Aliases are authored spellings, never inferred synonyms.  Section encoding
;; adds one "- " marker per item; decoding removes exactly that marker.

;;; Code:
(require 'cl-lib)
(require 'subr-x)
(require 'seq)
(require 'gnosis-utils)

(defun gnosis-answer-aliases-eligible-p (type answer)
  "Return non-nil if TYPE and canonical ANSWER support accepted aliases.
TYPE is case-insensitive.  ANSWER must be a proper list containing one
nonblank string.  This does not validate aliases or portable media."
  (and (member (downcase type) '("basic" "image-occlusion" "model-name"))
       (proper-list-p answer) (= (length answer) 1)
       (stringp (car answer))
       (not (string-empty-p (string-trim (car answer))))))

(defun gnosis-answer-validate-aliases (aliases)
  "Validate ALIASES and return the original value without modifying it.
Require a proper list of nonempty, single-line, non-whitespace strings."
  (unless (and (proper-list-p aliases)
               (seq-every-p (lambda (alias)
                              (and (stringp alias)
                                   (not (string-empty-p (string-trim alias)))
                                   (not (string-match-p "[\n\r]" alias))))
                            aliases))
    (user-error "Accepted aliases must be nonempty single-line strings"))
  aliases)

(defconst gnosis-answer--fraction-chars
  "¼½¾⅐⅑⅒⅓⅔⅕⅖⅗⅘⅙⅚⅛⅜⅝⅞"
  "Unicode vulgar fraction characters treated as exact numeric quantities.")

(defconst gnosis-answer--number-regexp
  (concat "\\(?:"
          "[0-9]+\\(?:[.,][0-9]+\\)*[" gnosis-answer--fraction-chars "]?"
          "\\|[.,][0-9]+"
          "\\|[" gnosis-answer--fraction-chars "]+"
          "\\|[⁺⁻]?[⁰¹²³⁴⁵⁶⁷⁸⁹]+"
          "\\|[₊₋]?[₀₁₂₃₄₅₆₇₈₉]+"
          "\\)")
  "A number in an answer: ASCII digits, fractions, superscripts or subscripts.")

(defconst gnosis-answer--unit-regexp
  (let ((atom "[[:alpha:]%°℃℉‰µμΩω][[:alnum:]°℃℉‰µμΩω^⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻₀₁₂₃₄₅₆₇₈₉₊₋]*"))
    (concat atom "\\(?:[ \t]*[/·][ \t]*" atom "\\)*"))
  "A unit token attached to or immediately following a numeric quantity.")

(defconst gnosis-answer--si-unit-regexp
  (concat
   "\\`\\(?:da\\|[QRYZEPTGMkhdcmunpfazyqrμµ]\\)?"
   "\\(?:mol\\|kat\\|cd\\|rad\\|sr\\|mmHg\\|cmH2O\\|Torr\\|atm\\|°C\\|°F"
   "\\|mEq\\|Eq\\|eq\\|Osm\\|osm\\|Da\\|Hz\\|Pa\\|Wb\\|lm\\|lx\\|Bq\\|Gy\\|Sv"
   "\\|eV\\|IU\\|bar\\|Cal\\|cal\\|Ci\\|rem\\|amu\\|au\\|ly\\|pc\\|dyn\\|erg"
   "\\|Gs\\|Oe\\|Mx\\|St\\|bit\\|bps\\|bp\\|nt\\|min\\|hr\\|wk\\|mo\\|yr"
   "\\|[gmMsAKNJWCVFΩSTHLlBbhUdR℃℉°]\\)"
   "\\(?:\\^?-?[0-9]+\\|[⁺⁻]?[⁰¹²³⁴⁵⁶⁷⁸⁹]+\\)?\\'")
  "An SI or scientific unit atom whose prefix case is significant.")

(defconst gnosis-answer--liter-atom-regexp
  "\\`\\(\\(?:da\\|[QRYZEPTGMkhdcmunpfazyqrμµ]\\)?\\)[Ll]\\'"
  "A liter unit atom, with its optional SI prefix in group 1.")

(defconst gnosis-answer--roman-upper-regexp
  "\\`M\\{0,3\\}\\(?:CM\\|CD\\|D?C\\{0,3\\}\\)\\(?:XC\\|XL\\|L?X\\{0,3\\}\\)\\(?:IX\\|IV\\|V?I\\{0,3\\}\\)\\'"
  "Standard uppercase Roman numerals from I to MMMCMXCIX.")

(defconst gnosis-answer--roman-small-regexp
  "\\`\\(?:x\\{1,3\\}\\(?:ix\\|iv\\|v?i\\{0,3\\}\\)\\|ix\\|iv\\|v?i\\{1,3\\}\\|v\\)\\'"
  "Lowercase Roman numerals I..XXXIX, avoiding ordinary words like \"mix\".")

(defun gnosis-answer--numbers (text)
  "Return the numbers in TEXT, in order, as strings.
A comma reads as a decimal point, so \"1,5\" is \"1.5\"."
  (let ((start 0) numbers)
    (while (string-match gnosis-answer--number-regexp text start)
      (push (string-replace "," "." (match-string 0 text)) numbers)
      (setq start (match-end 0)))
    (nreverse numbers)))

(defun gnosis-answer--letter-p (char)
  "Return non-nil if CHAR is a Unicode letter, independent of syntax tables."
  (memq (get-char-code-property char 'general-category) '(Lu Ll Lt Lm Lo)))

(defun gnosis-answer--roman-p (word)
  "Return non-nil if standalone WORD is a Roman numeral."
  (and (not (string-empty-p word))
       (let ((case-fold-search nil))
         (or (string-match-p gnosis-answer--roman-upper-regexp word)
             (string-match-p gnosis-answer--roman-small-regexp (downcase word))))))

(defun gnosis-answer--roman-tokens (text)
  "Return standalone Roman numerals in prose segment TEXT, downcased."
  (let ((start 0) (case-fold-search nil) tokens)
    (while (string-match "\\(?:^\\|[^[:alnum:]']\\)\\([[:alnum:]']+\\)" text start)
      (let ((word (match-string 1 text)))
        (when (gnosis-answer--roman-p word)
          (push (cons 'roman (downcase word)) tokens))
        (setq start (match-end 1))))
    (nreverse tokens)))

(defun gnosis-answer--quantity-sign (text num-start)
  "Return (SIGN . TOKEN-START) for a number at NUM-START in TEXT.
A leading +, - or U+2212 is a sign unless preceded by a letter other than
a scientific-notation exponent (such as \"1e-5\")."
  (let ((prev (1- num-start)))
    (if (and (>= prev 0)
             (memq (aref text prev) '(?+ ?- ?−))
             (or (zerop prev)
                 (not (gnosis-answer--letter-p (aref text (1- prev))))
                 (and (> prev 1)
                      (memq (aref text (1- prev)) '(?e ?E))
                      (<= ?0 (aref text (- prev 2)) ?9))))
        (cons (if (eq (aref text prev) ?+) "+" "-") prev)
      (cons "" num-start))))

(defun gnosis-answer--identifier-prefix-p (text token-start)
  "Return non-nil if a number at TOKEN-START is part of a lettered code.
Examples include \"B12\" and \"COVID-19\", where a following word is prose."
  (or (and (> token-start 0)
           (gnosis-answer--letter-p (aref text (1- token-start))))
      (and (> token-start 1)
           (eq (aref text (1- token-start)) ?-)
           (gnosis-answer--letter-p (aref text (- token-start 2))))))

(defun gnosis-answer--identifier-start (text token-start)
  "Return the start of an alphanumeric identifier containing TOKEN-START.
For codes like \"C5\", \"B12\" or \"COVID-19\", return the first letter
so letters glued to digits are never scanned as standalone Roman numerals."
  (let ((i token-start))
    (when (and (> i 1)
               (eq (aref text (1- i)) ?-)
               (gnosis-answer--letter-p (aref text (- i 2))))
      (setq i (1- i)))
    (while (and (> i 0) (gnosis-answer--letter-p (aref text (1- i))))
      (setq i (1- i)))
    i))

(defun gnosis-answer--normalize-unit-atom (atom)
  "Normalize unit ATOM: preserve SI/symbol case, fold liter and prose."
  (let ((case-fold-search nil))
    (cond
     ((string-match gnosis-answer--liter-atom-regexp atom)
      (concat (match-string 1 atom) "L"))
     ((or (string-match-p gnosis-answer--si-unit-regexp atom)
          (string-match-p "[a-zμµ][A-Z]" atom))
      atom)
     (t (downcase atom)))))

(defun gnosis-answer--normalize-unit (unit)
  "Normalize compound UNIT, collapsing slash spaces and preserving SI prefixes."
  (let ((case-fold-search nil)
        (compact (replace-regexp-in-string "[ \t]*\\([/·]\\)[ \t]*" "\\1" unit)))
    (replace-regexp-in-string
     "[^/·]+" #'gnosis-answer--normalize-unit-atom compact t t)))

(defun gnosis-answer--read-unit (text num-end embedded)
  "Return (UNIT . END) for a unit after NUM-END in TEXT.
When EMBEDDED is non-nil, only a directly attached suffix counts;
otherwise optional horizontal whitespace may precede the unit.
Preserves case-sensitive SI unit prefixes while normalizing liter `L'/`l'."
  (let ((unit-start num-end)
        (case-fold-search nil))
    (unless embedded
      (while (and (< unit-start (length text))
                  (memq (aref text unit-start) '(?\s ?\t)))
        (setq unit-start (1+ unit-start))))
    (if (and (< unit-start (length text))
             (string-match gnosis-answer--unit-regexp text unit-start)
             (= (match-beginning 0) unit-start))
        (cons (gnosis-answer--normalize-unit (match-string 0 text)) (match-end 0))
      (cons "" num-end))))

(defun gnosis-answer--exact-tokens (text)
  "Return exact-match tokens in TEXT, in order.
Extracts signed quantities (including leading decimals) with attached or
immediately following units, and standalone Roman numerals in prose."
  (let ((pos 0) (len (length text)) tokens)
    (while (and (< pos len)
                (string-match gnosis-answer--number-regexp text pos))
      (let* ((num-start (match-beginning 0))
             (num-end (match-end 0))
             (num (string-replace "," "." (match-string 0 text)))
             (signed (gnosis-answer--quantity-sign text num-start))
             (token-start (cdr signed))
             (embedded (gnosis-answer--identifier-prefix-p text token-start))
             (prose-end (if embedded
                            (gnosis-answer--identifier-start text token-start)
                          token-start))
             (unit (gnosis-answer--read-unit text num-end embedded)))
        (when (< pos prose-end)
          (dolist (roman (gnosis-answer--roman-tokens (substring text pos prose-end)))
            (push roman tokens)))
        (push (list 'quantity (concat (car signed) num) (car unit)) tokens)
        (setq pos (cdr unit))))
    (dolist (roman (gnosis-answer--roman-tokens (substring text pos)))
      (push roman tokens))
    (nreverse tokens)))

(defun gnosis-answer--normalize (text)
  "Normalize quote-trimmed TEXT by removing whitespace and downcasing."
  (downcase (replace-regexp-in-string "\\s-" "" text)))

(defun gnosis-answer--close-p (expected typed tolerance)
  "Return non-nil if quote-trimmed TYPED matches EXPECTED within TOLERANCE.
Strings no longer than TOLERANCE must be equal.  Exact tokens (signed
quantities, Unicode fractions, superscripts/subscripts, case-sensitive
units and standalone Roman numerals) must match before case-folded
equality or typo tolerance is accepted; typos are forgiven in alphabetic
prose only."
  (let ((norm-expected (gnosis-answer--normalize expected))
        (norm-typed (gnosis-answer--normalize typed)))
    (and (equal (gnosis-answer--exact-tokens expected)
                (gnosis-answer--exact-tokens typed))
         (or (string= norm-expected norm-typed)
             (and (> (max (length norm-expected) (length norm-typed)) tolerance)
                  (<= (string-distance norm-expected norm-typed) tolerance))))))

(defun gnosis-answer-match-p (canonical input aliases tolerance)
  "Match CANONICAL or explicit ALIASES against INPUT using TOLERANCE.
Apply the existing quote, whitespace, case and short-string rules to each
candidate independently, forgiving no difference in signed quantities,
leading decimals, units or standalone Roman numerals
\(`gnosis-answer--close-p').  Never change canonical reveal text or inputs."
  (gnosis-answer-validate-aliases aliases)
  (let ((typed (gnosis-utils-trim-quotes input)))
    (seq-some
     (lambda (candidate)
       (gnosis-answer--close-p (gnosis-utils-trim-quotes candidate) typed tolerance))
     (cons canonical aliases))))

(defun gnosis-answer-aliases-to-section (aliases)
  "Encode validated ALIASES as a native Org list section.
Add exactly one list marker per item, preserving spelling and order."
  (mapconcat (lambda (alias) (concat "- " alias))
             (gnosis-answer-validate-aliases aliases) "\n"))

(defun gnosis-answer-aliases-from-section (text)
  "Decode accepted-alias section TEXT, removing one list marker per line.
Blank sections mean nil.  Reject non-list and multiline list items."
  (gnosis-answer-validate-aliases
   (mapcar (lambda (line)
             (unless (string-prefix-p "- " line)
               (user-error "Accepted aliases require one list item per line"))
             (substring line 2))
           (unless (string-empty-p (string-trim text))
             (split-string (string-trim text "[\n\r]+" "[\n\r]+") "\n" t)))))

(provide 'gnosis-answer)
;;; gnosis-answer.el ends here
