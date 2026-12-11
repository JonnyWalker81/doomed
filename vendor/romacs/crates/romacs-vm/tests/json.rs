//! json.c's native JSON functions against pinned GNU: serialization,
//! parse results, every error with its position, argument errors and
//! json-parse-buffer's point.
#[path = "support/gnu_batch.rs"]
mod gnu_batch;
use romacs_vm::Vm;

/// One expression per line.
const CASES: &str = r###"
(json-serialize '((a . 1) (b . "x") (c . [1 2.5 t :null :false]) (d . nil)))
(json-serialize '(:a 1 :b (:c "d") : 3 e 4))
(json-serialize '((a . 1) (a . 2) (b . 3)))
(json-serialize "é\n\t\"\\\x01\x7f/ü😀")
(multibyte-string-p (json-serialize "é"))
(append (json-serialize "é😀") nil)
(json-serialize (list 1.0 -0.0 1e100 0.1 123456789012345678901234567890 -5))
(json-serialize [1.0 -0.0 1e100 0.1 123456789012345678901234567890 -5 1e-7])
(json-serialize 1.0e+INF)
(json-serialize 0.0e+NaN)
(json-serialize 'foo)
(json-serialize '((1 . 2)))
(json-serialize '(a 1 b))
(json-serialize '((a . 1) . 3))
(json-serialize '((a . 1) b))
(json-serialize (string-to-unibyte "\200"))
(json-serialize (string 4194303))
(let ((h (make-hash-table :test 'equal))) (puthash "k" 1 h) (puthash "j" [] h) (json-serialize h))
(let ((h (make-hash-table))) (puthash 'k 1 h) (json-serialize h))
(json-serialize nil)
(json-serialize :null)
(json-serialize [nil t :false] :false-object nil :null-object t)
(json-serialize [nil :false] :null-object nil :null-object 7)
(json-serialize 1 :object-type 'alist)
(json-serialize 1 :null-object)
(let ((v 1) (i 0)) (while (< i 50) (setq v (vector v) i (1+ i))) (json-serialize v))
(let ((v 1) (i 0)) (while (< i 51) (setq v (vector v) i (1+ i))) (json-serialize v))
(let ((l (list (cons 'a 1) (cons 'b 2)))) (setcdr (cdr l) l) (condition-case e (json-serialize l) (error (list (car e) (eq (car (cdr e)) l) (eq (car (cdr e)) (cdr l))))))
(let ((l (list 'a 1 'b 2))) (setcdr (cdr (cdr (cdr l))) l) (condition-case e (json-serialize l) (error (list (car e) (eq (car (cdr e)) l) (eq (car (cdr e)) (cdr (cdr l)))))))
(json-serialize (make-bool-vector 2 t))
(json-serialize '((t . 1) (nil . 2)))
(json-serialize '(:é 1 ::x 2))
(with-temp-buffer (insert "ab") (goto-char 2) (list (json-insert [1 "é"]) (buffer-string) (point)))
(with-temp-buffer (set-buffer-multibyte nil) (json-insert "é") (list (buffer-string) (multibyte-string-p (buffer-string)) (point)))
(with-temp-buffer (insert "ab") (setq buffer-read-only t) (json-insert 1))
(json-parse-string "{\"a\":1,\"b\":[1,2.5,true,false,null],\"c\":{}}" :object-type 'alist)
(json-parse-string "{\"a\":1,\"b\":[1,2.5,true,false,null],\"c\":{}}" :object-type 'plist :array-type 'list)
(json-parse-string "{\"a\":1,\"a\":2,\"b\":3}")
(json-parse-string "{\"a\":1,\"a\":2}" :object-type 'alist)
(json-parse-string "{}")
(json-parse-string "[]")
(json-parse-string "[]" :array-type 'list)
(json-parse-string "{}" :object-type 'plist)
(let* ((json "{\"items\":[{\"label\":\"first\",\"detail\":null},{\"l\\u0061bel\":\"second\",\"detail\":false}],\"isIncomplete\":true}") (value (json-parse-string json :object-type 'plist :null-object nil :false-object :json-false))) (list value (json-serialize value :null-object nil :false-object :json-false)))
(let ((value (json-parse-string "{\"é\":1,\"\\u00e9\":2,\"\\u0000\":3,\"\":4,\"a\":[[7],{},{}]}" :object-type 'plist))) (list value (json-serialize value)))
(json-parse-string "{\"key\":1,\"\\u006bey\":2,\"key\":3}" :object-type 'alist)
(let ((array (json-parse-string "[[],[],[[]]]"))) (list (eq (aref array 0) (aref array 1)) (eq (aref array 0) (aref (aref array 2) 0)) (progn (garbage-collect) (eq (aref array 0) (json-parse-string "[]")))))
(json-serialize '(:a 1 :b 2 :c 3 :d 4 :e 5 :f 6 :g 7 :h 8 :i 9 :j 10 :k 11 :l 12 :m 13 :n 14 :o 15 :p 16 :q 17 :a 99 :q 98 :r 18))
(let ((s (json-parse-string "\"a\""))) (list s (multibyte-string-p s)))
(let ((s (json-parse-string "\"\""))) (list s (multibyte-string-p s)))
(json-parse-string "\"\\u00e9\\ud83d\\ude00\\n\\/\\b\\f\\r\\t\\\"\\\\\"")
(json-parse-string "  -0 ")
(let ((v (json-parse-string "[-2305843009213693953,-2305843009213693952,-2305843009213693951,2305843009213693950,2305843009213693951,2305843009213693952,-9223372036854775809,9223372036854775808]"))) (let ((i (length v)) types) (while (> i 0) (setq i (1- i) types (cons (fixnump (aref v i)) types))) (list types (json-serialize v))))
(let ((v (json-parse-string "[0,-0,0.0,-0.0,0e-2,-0E+3,0.25,1.25e+2,-1E-7]"))) (let ((i (length v)) types) (while (> i 0) (setq i (1- i) types (cons (floatp (aref v i)) types))) (list types (json-serialize v))))
(json-parse-string "-01")
(json-parse-string "[-01]")
(json-parse-string "[-0e+,1]")
(json-parse-string "23058430092136939510000000e-3")
(let* ((src (propertize "{\"é\":[1,2],\"é\":[3]}" 'face 'bold)) (value (json-parse-string src))) (list (gethash "é" value) (json-serialize value) (get-text-property 0 'face src)))
(with-temp-buffer (insert "éprefix [-2305843009213693952,2305843009213693952] next") (narrow-to-region 8 (- (point-max) 5)) (goto-char (point-min)) (list (json-serialize (json-parse-buffer)) (point) (point-max)))
(json-parse-string "-0.0")
(json-parse-string "[1e5,1E+5,1.5e-3,-12,123456789012345678901234567890,-9223372036854775808,18446744073709551615,18446744073709551616,1e400,1e-400]")
(json-parse-string "1e400")
(json-parse-string "01")
(json-parse-string "[01]")
(json-parse-string "1.")
(json-parse-string "1.e5")
(json-parse-string "1e")
(json-parse-string "-")
(json-parse-string "-a")
(json-parse-string "tru")
(json-parse-string "truex")
(json-parse-string "true ")
(json-parse-string "true x")
(json-parse-string "nul")
(json-parse-string "fals")
(json-parse-string "")
(json-parse-string "   \n  ")
(json-parse-string "[1,\n2,\n]")
(json-parse-string "{\"a\" 1}")
(json-parse-string "{a:1}")
(json-parse-string "{\"a\":1,}")
(json-parse-string "[1 2]")
(json-parse-string "\"abc")
(json-parse-string "\"a\nb\"")
(json-parse-string "\"\\x\"")
(json-parse-string "\"\\u12G4\"")
(json-parse-string "\"\\ud800\"")
(json-parse-string "\"\\ud800\\u0041\"")
(json-parse-string "\"\\udc00\"")
(json-parse-string "\"é\" é")
(json-parse-string (string-to-unibyte "\"\303\251\""))
(json-parse-string (string-to-unibyte "\"\303\""))
(json-parse-string (string-to-unibyte "\"\355\240\200\""))
(json-parse-string (string-to-unibyte "\"\300\200\""))
(json-parse-string (string-to-unibyte "\"\370\200\200\200\200\""))
(json-parse-string (concat "\"" (string 4194303) "\""))
(json-parse-string "[1]" :array-type 'vector)
(json-parse-string "[1]" :object-type 'alist :object-type 'plist)
(json-parse-string "[1]" :bogus 1)
(json-parse-string "[1]" :null-object)
(json-parse-string 'a)
(json-parse-string "[null,false]" :null-object 'N :false-object 'F)
(let ((v (json-parse-string (concat (make-string 10000 ?\[) (make-string 10000 ?\]))))) (let ((n 0)) (while (and (vectorp v) (> (length v) 0)) (setq v (aref v 0) n (1+ n))) (list n v)))
(let ((v (json-parse-string (concat (make-string 10001 ?\[) (make-string 10001 ?\]))))) (let ((n 0)) (while (and (vectorp v) (> (length v) 0)) (setq v (aref v 0) n (1+ n))) (list n v)))
(json-parse-string (concat (make-string 10002 ?\[) (make-string 10002 ?\])) :array-type 'list)
(json-parse-string (concat (make-string 10002 ?\[) (make-string 10002 ?\])))
(json-parse-string "{\"é\":{\"k\":[]}}" :object-type 'plist)
(json-parse-string "{\"\":1}" :object-type 'alist)
(with-temp-buffer (insert "  [1, \"é\"]  {\"a\":2} x") (goto-char 1) (list (json-parse-buffer) (point) (json-parse-buffer :object-type 'alist) (point) (condition-case e (json-parse-buffer) (error e)) (point)))
(with-temp-buffer (insert "é\n[1,\n x]") (goto-char 2) (list (condition-case e (json-parse-buffer) (error e)) (point)))
(with-temp-buffer (list (condition-case e (json-parse-buffer) (error e)) (point)))
(with-temp-buffer (insert "1 2") (goto-char 1) (list (json-parse-buffer) (point)))
(with-temp-buffer (insert "true") (goto-char 1) (list (json-parse-buffer) (point)))
(with-temp-buffer (insert "[1] [2]") (narrow-to-region 1 4) (goto-char 1) (list (json-parse-buffer) (point) (condition-case e (json-parse-buffer) (error e))))
(with-temp-buffer (set-buffer-multibyte nil) (insert "\"\303\251\" 1") (goto-char 1) (list (json-parse-buffer) (point)))
(json-serialize (list (cons 'role (symbol-name 'pair))))
(json-serialize (vector (base64-encode-string "hi") (symbol-name 'a)))
(let ((h (make-hash-table :test 'equal))) (puthash (symbol-name 'k) (symbol-name 'v) h) (json-serialize h))
(json-parse-string (symbol-name 'true))
"###;

#[test]
fn json_matches_pinned_gnu() {
    let expressions: Vec<&str> = CASES.lines().filter(|line| !line.is_empty()).collect();
    compare_with_pinned_gnu(&expressions);
}

#[test]
fn json_defaults_survive_uninterning() {
    // Keep the obarray changes in a separate oracle process.
    compare_with_pinned_gnu(&[r#"
        (let ((old-null (intern ":null"))
              (old-false (intern ":false")))
          (unintern ":null" nil)
          (unintern ":false" nil)
          (let ((scalar (list (intern-soft ":null") (json-parse-string "0")
                              (intern-soft ":null") (intern-soft ":false"))))
            (unintern ":null" nil)
            (unintern ":false" nil)
            (let* ((null (json-parse-string "null"))
                   (false (json-parse-string "false"))
                   (parsed (list null false (eq null old-null) (eq false old-false)
                                 (eq (condition-case nil (symbol-value null) (void-variable nil)) null)
                                 (eq (condition-case nil (symbol-value false) (void-variable nil)) false)
                                 (intern-soft ":null") (intern-soft ":false"))))
              (unintern ":null" nil)
              (unintern ":false" nil)
              (let ((serialized (list (json-serialize 0) (intern-soft ":null")
                                      (intern-soft ":false")
                                      (condition-case err
                                          (json-serialize (vector old-null old-false))
                                        (wrong-type-argument err)))))
                (list scalar parsed serialized
                      (intern-soft ":null") (intern-soft ":false")
                      (eq (intern ":null") (json-parse-string "null"))
                      (eq (intern ":false") (json-parse-string "false")))))))
    "#]);
}

fn compare_with_pinned_gnu(expressions: &[&str]) {
    let mut failures = Vec::new();
    // As character codes: serialized text is unibyte UTF-8.
    let source = |expression: &str| format!("(append (prin1-to-string (condition-case e {expression} (error (list 'signal e)))) nil)");
    let answers = gnu_batch::outputs(&expressions.iter().map(|e| format!("(prin1 {})", source(e))).collect::<Vec<_>>());
    for (expression, expected) in expressions.iter().zip(answers) {
        let source = source(expression);
        let actual = Vm::new().eval_source(&source).and_then(|v| v.display());
        if actual.as_deref() != Ok(expected.as_str()) {
            let text = |codes: &str| codes.trim_matches(|c| c == '(' || c == ')').split_whitespace()
                .filter_map(|n| n.parse::<u32>().ok().and_then(char::from_u32)).collect::<String>();
            failures.push(format!("{expression}\n  GNU    {}\n  Romacs {:?}", text(&expected), actual.as_deref().map(text)));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
