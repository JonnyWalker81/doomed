//! Subprocesses against pinned GNU (process.c, callproc.c): process objects
//! and their accessors, make-process with pipes and a pty, pipe processes as
//! stderr, filters, sentinels and their default insertion (decoded output into
//! a unibyte buffer as bytes, as a filter's own insert), call-process and
//! call-process-region destinations and statuses, signals, and loopback
//! network servers and clients (blocking and :nowait), decoding carried
//! across reads, waits for children that already exited, sleep-for's
//! deadline and reaping after the VM is gone. Every case starts its own
//! children and waits for them with accept-process-output; none sleeps to
//! synchronize. A child that must split its output across reads waits for a
//! line the test sends once the filter has seen the first part; a part has
//! a newline only at its end, since sh's printf may write before one.
#[path = "support/gnu_batch.rs"]
mod gnu_batch;
use romacs_vm::Vm;
use std::os::fd::OwnedFd;
use std::path::Path;
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;
use gnu_lisp::gnu_lisp;

/// One expression per line, each with `default-directory' set to a private
/// directory. Romacs runs them in order in one VM, so each leaves no process.
/// A pty's name is compared by its shape, /dev/pts/N: its number is whichever
/// pty the host had free when each side ran.
const CASES: &str = r###"
(list (processp 1) (process-list) (get-process "nope") (get-buffer-process "nope") (process-status "nope") (condition-case e (get-process 1) (error e)) (condition-case e (process-name 1) (error e)) (condition-case e (process-status nil) (error e)))
(list (make-process) (make-pipe-process) (make-network-process) (condition-case e (make-process :command (list "true")) (error e)) (condition-case e (make-process :name 1 :command (list "true")) (error e)) (condition-case e (make-process :name "x" :command (list "true") :stop t) (error e)) (condition-case e (make-process :name "x" :foo) (error e)) (condition-case e (make-process :name "x" :command (list "romacs-no-such-program")) (error e)) (process-list))
(let ((p (make-process :name "q" :command (list "sh" "-c" "exit 7") :connection-type 'pipe))) (romacs-test-wait p) (list (process-status p) (process-exit-status p) (integerp (process-id p)) (memq p (process-list)) (process-command p) (process-type p) (process-contact p) (process-contact p t) (process-tty-name p) (process-query-on-exit-flag p) (process-plist p) (process-sentinel p) (process-filter p) (process-buffer p) (format "%S|%s" p p) (type-of p)))
(let* ((out nil) (p (make-process :name "f" :command (list "printf" "a\nb") :connection-type 'pipe :filter (lambda (_p s) (garbage-collect) (setq out (cons s out))) :sentinel (lambda (p m) (setq out (cons (list 'sentinel m (process-status p)) out)))))) (romacs-test-wait p) (accept-process-output nil 0.05) (list (apply #'concat (mapcar (lambda (x) (if (stringp x) x "")) (reverse out))) (car out)))
(let* ((b (get-buffer-create "romacs-kbuf")) (p (make-process :name "k" :command (list "sleep" "10") :connection-type 'pipe :buffer b))) (kill-process p) (romacs-test-wait p) (list (process-status p) (process-exit-status p) (with-current-buffer b (buffer-string)) (marker-position (process-mark p))))
(let* ((b (get-buffer-create "romacs-dbuf")) (p (make-process :name "d" :command (list "sleep" "10") :connection-type 'pipe :buffer b))) (delete-process p) (list (process-status p) (process-exit-status p) (with-current-buffer b (buffer-string)) (memq p (process-list))))
(let* ((b (get-buffer-create "romacs-sbuf")) (p (make-process :name "s" :command (list "cat") :connection-type 'pipe :buffer b))) (with-current-buffer b (insert "pre") (goto-char 2)) (process-send-string p "hello\n") (process-send-eof p) (romacs-test-wait p) (with-current-buffer b (list (buffer-string) (point) (marker-position (process-mark p)))))
(let* ((b (get-buffer-create "romacs-ubuf")) (p (make-process :name "u" :command (list "cat") :connection-type 'pipe :buffer b :coding 'utf-8))) (process-send-string p "λ→😀\n") (process-send-eof p) (romacs-test-wait p) (list (with-current-buffer b (buffer-string)) (process-coding-system p)))
(romacs-test-chunks "printf 'a\\316'; read x; printf '\\273\\n'" 'utf-8 1)
(romacs-test-chunks "printf 'x\\r'; read x; printf '\\n'" 'utf-8-dos 1)
(romacs-test-chunks "printf 'x\\r'; read x; printf 'y\\r'; read x; printf 'z'" 'utf-8-dos 2)
(romacs-test-chunks "printf 'x\\r'; read x; printf '\\n'" 'undecided-dos 1)
(romacs-test-chunks "printf 'x\\r'; read x; printf '\\n'" 'utf-8-unix 1)
(let ((p (make-process :name "tty" :command (list "sh" "-c" "tty >/dev/null && echo tty || echo notty") :buffer (get-buffer-create "romacs-ttybuf")))) (romacs-test-wait p) (list (with-current-buffer "romacs-ttybuf" (buffer-string)) (stringp (process-tty-name p)) (string-match-p "\\`/dev/pts/[0-9]+\\'" (process-tty-name p 'stderr))))
(let ((p (make-process :name "sg" :command (list "sleep" "10") :connection-type 'pipe))) (list (signal-process p 'TERM) (progn (romacs-test-wait p) (process-status p)) (process-exit-status p) (condition-case e (signal-process 0 'NOSUCHSIG) (error e)) (signal-process "romacs-nope" 0)))
(let ((p (make-pipe-process :name "pp" :noquery t))) (list (process-status p) (process-id p) (process-contact p) (process-contact p t) (process-type p) (buffer-name (process-buffer p)) (process-query-on-exit-flag p) (progn (stop-process p) (process-status p)) (progn (continue-process p) (process-status p)) (progn (delete-process p) (process-status p)) (process-list)))
(let* ((buf (get-buffer-create "romacs-pipebuf")) (pipe (make-pipe-process :name "errpipe" :buffer buf :noquery t)) (p (make-process :name "w" :command (list "sh" "-c" "echo e1 >&2; echo o1") :connection-type 'pipe :stderr pipe :buffer (get-buffer-create "romacs-wbuf")))) (romacs-test-wait p) (romacs-test-wait pipe) (list (with-current-buffer buf (buffer-string)) (with-current-buffer "romacs-wbuf" (buffer-string)) (process-status pipe)))
(let ((p (make-process :name "st" :command (list "true") :connection-type 'pipe :stderr "romacs-stderr"))) (romacs-test-wait p) (list (mapcar #'process-name (process-list)) (process-name (get-buffer-process "romacs-stderr")) (progn (delete-process (get-buffer-process "romacs-stderr")) (process-list))))
(list (process-name (make-pipe-process :name "dup")) (process-name (make-pipe-process :name "dup")) (process-name (make-pipe-process :name "dup")) (progn (mapc #'delete-process (process-list)) (process-list)))
(let ((p (make-pipe-process :name "pl" :plist (list 'a 1)))) (prog1 (list (process-plist p) (set-process-plist p (list 3 4)) (condition-case e (set-process-plist p 5) (error e)) (set-process-query-on-exit-flag p nil) (process-query-on-exit-flag p)) (delete-process p)))
(with-temp-buffer (let* ((p (make-pipe-process :name "ml" :buffer (current-buffer))) (running (format-mode-line "%s")) (stopped (progn (stop-process p) (format-mode-line "%s")))) (delete-process p) (list running stopped (format-mode-line "%s"))))
(with-temp-buffer (let ((p (make-pipe-process :name "gbp" :buffer (current-buffer)))) (prog1 (list (eq (get-buffer-process (current-buffer)) p) (eq (process-type nil) 'pipe) (eq (get-process "gbp") p) (eq (get-process p) p)) (delete-process p))))
(let* ((b (get-buffer-create "romacs-zbuf")) (p (make-pipe-process :name "z" :buffer b))) (process-send-string p "abc") (prog1 (list (accept-process-output p 0.05) (with-current-buffer b (buffer-string)) (marker-position (process-mark p))) (delete-process p)))
(let* ((b (get-buffer-create "romacs-ffbuf")) (p (make-process :name "ff" :command (list "printf" "xy") :connection-type 'pipe :filter t :buffer b))) (romacs-test-wait p) (list (process-filter p) (with-current-buffer b (buffer-string)) (process-status p)))
(let* ((r nil) (p (make-process :name "md" :command (list "sh" "-c" "echo a; exit 1") :connection-type 'pipe :sentinel (lambda (_p m) (string-match "x" "xyz") (setq r m))))) (string-match "b" "abc") (romacs-test-wait p) (list r (match-data)))
(let ((p (make-process :name "z1" :command (list "sh" "-c" "echo hi") :connection-type 'pipe :buffer (get-buffer-create "romacs-z1")))) (while (not (romacs-test-exited p))) (let* ((t0 (float-time)) (got (accept-process-output p 2))) (list got (< (- (float-time) t0) 1) (progn (romacs-test-wait p) (process-status p)) (with-current-buffer "romacs-z1" (buffer-string)))))
(let ((p (make-process :name "slp" :command (list "sh" "-c" "echo hi") :connection-type 'pipe :buffer (get-buffer-create "romacs-slp"))) (t0 nil)) (while (not (romacs-test-exited p))) (setq t0 (float-time)) (sleep-for 0.3) (list (>= (- (float-time) t0) 0.3) (progn (romacs-test-wait p) (with-current-buffer "romacs-slp" (buffer-string)))))
(let ((p (make-process :name "late" :command (list "sh" "-c" "sleep 0.05; echo late; read x") :connection-type 'pipe :buffer (get-buffer-create "romacs-late")))) (list (accept-process-output p) (with-current-buffer "romacs-late" (buffer-string)) (progn (process-send-eof p) (romacs-test-wait p) (process-status p))))
(let* ((got nil) (p (make-process :name "held" :command (list "cat") :connection-type 'pipe :noquery t :filter (lambda (_p s) (push s got))))) (process-send-string p "ready\n") (call-process "sleep" nil nil nil "0.3") (run-at-time 0 nil (lambda () (setq quit-flag t))) (prog1 (list (condition-case nil (accept-process-output p 5) (quit 'quit)) got) (delete-process p)))
(list (accept-process-output) (accept-process-output nil 0) (accept-process-output nil 0.01) (condition-case e (accept-process-output 1) (error e)) (condition-case e (accept-process-output nil "x") (error e)))
(let ((p (make-process :name "e" :command (list "true") :connection-type 'pipe))) (romacs-test-wait p) (list (condition-case e (process-send-string p "x") (error e)) (condition-case e (process-send-eof p) (error e)) (condition-case e (process-send-string p 3) (error e))))
(with-temp-buffer (list (call-process "sh" nil t nil "-c" "echo out; echo err >&2; exit 3") (buffer-string)))
(with-temp-buffer (list (call-process "sh" nil (list t nil) nil "-c" "echo out; echo err >&2") (call-process "sh" nil (list (current-buffer) nil) nil "-c" "echo out2; echo err2 >&2") (buffer-string)))
(list (call-process "sh" nil nil nil "-c" "exit 4") (call-process "sh" nil 0 nil "-c" "exit 4") (call-process "sh" nil nil nil "-c" "kill -9 $$") (call-process "sh" nil nil nil "-c" "kill -15 $$"))
(progn (call-process "sh" nil (list :file "out.txt") nil "-c" "echo filed") (with-temp-buffer (list (call-process "cat" "out.txt" t) (buffer-string))))
(progn (call-process "sh" nil (list nil "err.txt") nil "-c" "echo hidden; echo shown >&2") (with-temp-buffer (call-process "cat" "err.txt" t) (buffer-string)))
(with-temp-buffer (insert "abc\ndef\n") (list (call-process-region (point-min) (point-max) "tr" t t nil "a-z" "A-Z") (buffer-string) (call-process-region "xyz" nil "cat" nil t) (buffer-string) (call-process-region nil nil "wc" t t nil "-c") (buffer-string)))
(list (condition-case e (call-process "romacs-no-such-program") (error e)) (condition-case e (call-process "true" "/romacs/no/such/infile") (error e)) (progn (setq default-directory "/romacs/no/such/dir/") (condition-case e (call-process "true") (error e))))
(with-temp-buffer (list (call-process "printf" nil t nil "λ") (buffer-string) (multibyte-string-p (buffer-string)) last-coding-system-used))
(with-temp-buffer (list (call-process "pwd" nil t) (equal (buffer-string) (concat (directory-file-name default-directory) "\n"))))
(let* ((log nil) (srv (make-network-process :name "srv" :server t :host "127.0.0.1" :service t :noquery t :family 'ipv4 :log (lambda (s c m) (setq log (cons (list (process-name s) (string-match "\\`srv <127.0.0.1:[0-9]+>\\'" (process-name c)) m) log))) :filter (lambda (p s) (setq log (cons (list 'got s) log)) (process-send-string p (upcase s))) :sentinel (lambda (p m) (setq log (cons (list 'sentinel (process-status p) m) log))))) (port (process-contact srv :service)) (got "") (c (make-network-process :name "cli" :host "127.0.0.1" :service port :noquery t :filter (lambda (_p s) (setq got (concat got s)))))) (process-send-string c "hello") (while (string= got "") (accept-process-output c 1)) (delete-process c) (accept-process-output nil 0.05) (prog1 (list got (reverse log) (process-status c) (process-status srv) (length (process-list)) (process-buffer srv) (integerp port) (process-contact srv :host)) (delete-process srv)))
(let* ((srv (make-network-process :name "s2" :server t :host "127.0.0.1" :service t :noquery t :family 'ipv4)) (c (make-network-process :name "c2" :host "127.0.0.1" :service (process-contact srv :service) :noquery t :buffer (get-buffer-create "romacs-c2")))) (while (< (length (process-list)) 3) (accept-process-output nil 1)) (let ((peer (car (process-list)))) (process-send-string peer "data") (process-send-eof peer) (romacs-test-wait c) (prog1 (list (process-status c) (with-current-buffer "romacs-c2" (buffer-string)) (string-match "\\`s2 <127.0.0.1:[0-9]+>\\'" (buffer-name (process-buffer peer))) (process-status peer) (process-type peer)) (delete-process srv))))
(let* ((events nil) (srv (make-network-process :name "s3" :server t :host "127.0.0.1" :service t :noquery t :family 'ipv4)) (c (make-network-process :name "c3" :host "127.0.0.1" :service (process-contact srv :service) :nowait t :noquery t :sentinel (lambda (p m) (setq events (cons (list (process-status p) m) events)))))) (let ((first (process-status c))) (while (null events) (accept-process-output nil 1)) (prog1 (list first events (process-status c)) (delete-process c) (delete-process srv))))
(let* ((events nil) (c (make-network-process :name "c4" :host "127.0.0.1" :service 1 :nowait t :noquery t :sentinel (lambda (p m) (setq events (cons (list (process-status p) m) events)))))) (let ((first (process-status c))) (while (null events) (accept-process-output nil 1)) (prog1 (list first events (process-status c) (process-exit-status c)) (delete-process c))))
(let* ((events nil) (srv (make-network-process :name "s6" :server t :host "127.0.0.1" :service t :noquery t :family 'ipv4)) (c (make-network-process :name "c6" :host "localhost" :service (process-contact srv :service) :nowait t :noquery t :sentinel (lambda (p m) (setq events (cons (list (process-status p) m) events)))))) (while (null events) (accept-process-output nil 1)) (prog1 (list events (butlast (append (process-contact c :remote) nil)) (equal (process-contact c :remote) (vconcat [127 0 0 1] (list (process-contact srv :service))))) (mapc #'delete-process (process-list))))
(list (condition-case e (make-network-process :name "bad" :host "127.0.0.1" :service 1 :noquery t) (error e)) (process-list))
(let ((srv (make-network-process :name "s5" :server t :host "127.0.0.1" :service t :noquery t :family 'ipv4 :buffer "romacs-s5"))) (prog1 (list (process-status srv) (buffer-name (process-buffer srv)) (process-id srv) (process-command srv) (process-type srv) (process-query-on-exit-flag srv) (car (process-contact srv)) (plist-get (process-contact srv t) :server)) (delete-process srv)))
(let ((p (make-pipe-process :name "kb" :buffer "romacs-kb" :noquery t))) (kill-buffer "romacs-kb") (list (process-status p) (process-list)))
(let ((p (make-process :name "kb2" :noquery t :buffer "romacs-kb2" :command (list "sleep" "10") :connection-type 'pipe))) (kill-buffer "romacs-kb2") (romacs-test-wait p) (list (process-status p) (process-exit-status p)))
(let* ((b (get-buffer-create "romacs-ub1")) (p (progn (with-current-buffer b (set-buffer-multibyte nil)) (make-process :name "ub1" :buffer b :coding 'utf-8 :sentinel #'ignore :connection-type 'pipe :command (list "printf" "a\\303\\251\\316\\261\\377z"))))) (romacs-test-wait p) (prog1 (with-current-buffer b (list (buffer-string) (point) (marker-position (process-mark p)))) (kill-buffer b)))
(let* ((b (get-buffer-create "romacs-ub2")) (p (progn (with-current-buffer b (set-buffer-multibyte nil)) (make-process :name "ub2" :buffer b :coding 'utf-8 :sentinel #'ignore :connection-type 'pipe :command (list "printf" "a\\303\\251\\316\\261\\377z") :filter (lambda (proc s) (with-current-buffer (process-buffer proc) (goto-char (point-max)) (insert s))))))) (romacs-test-wait p) (prog1 (with-current-buffer b (list (buffer-string) (point))) (kill-buffer b)))
"###;

/// The prologue both sides run: GNU's batch UTF-8 process coding, a wait
/// for a process to finish, whether its child has exited (Linux drops a
/// process's exe link once it is a zombie), and the chunks a filter sees
/// from a child that reads a line before each further part of its output.
const PROLOGUE: &str = r#"(progn
  (setq default-process-coding-system '(utf-8-unix . utf-8-unix))
  (defun romacs-test-wait (p)
    (while (memq (process-status p) '(run open listen connect stop))
      (accept-process-output p 1))
    (accept-process-output nil 0.01))
  (defun romacs-test-note (_p m) (setq romacs-test-events (cons m romacs-test-events)))
  (defun romacs-test-exited (p)
    (not (file-symlink-p (format "/proc/%d/exe" (process-id p)))))
  (defun romacs-test-chunks (command coding phases)
    (let* ((chunks nil)
           (p (make-process :name "chunks" :command (list "sh" "-c" command) :connection-type 'pipe
                            :coding coding :filter (lambda (_p s) (setq chunks (cons s chunks))))))
      (dotimes (i phases)
        (while (<= (length chunks) i) (accept-process-output p 1))
        (process-send-string p "go\n"))
      (romacs-test-wait p)
      (reverse chunks))))"#;

/// Run each of EXPRESSIONS in Romacs's VM and in pinned GNU, each in a
/// private `default-directory' under BASE; the mismatches.
fn mismatches(vm: &mut Vm, expressions: &[&str], base: &Path) -> Vec<String> {
    let directory = |index: usize, side: &str| {
        let directory = base.join(format!("{index}-{side}"));
        std::fs::create_dir_all(&directory).unwrap();
        format!("{}/", directory.display())
    };
    // As character codes, as tests/json.rs compares.
    let source = |index: usize, expression: &str, side: &str| format!(
        "(progn (setq default-directory {:?}) (append (prin1-to-string (condition-case e {expression} (error (list 'signal e)))) nil))",
        directory(index, side));
    let answers = gnu_batch::outputs(&expressions.iter().enumerate()
        .map(|(index, expression)| format!("(progn {PROLOGUE} (prin1 {}))", source(index, expression, "gnu"))).collect::<Vec<_>>());
    let mut failures = Vec::new();
    for ((index, expression), expected) in expressions.iter().enumerate().zip(answers) {
        let actual = vm.eval_source(&source(index, expression, "romacs")).and_then(|v| v.display());
        if actual.as_deref() != Ok(expected.as_str()) {
            let text = |codes: &str| codes.trim_matches(|c| c == '(' || c == ')').split_whitespace()
                .filter_map(|n| n.parse::<u32>().ok().and_then(char::from_u32)).collect::<String>();
            failures.push(format!("{expression}\n  GNU    {}\n  Romacs {:?}", text(&expected), actual.as_deref().map(text)));
        }
    }
    failures
}

fn scratch(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("romacs-process-{name}-{}", std::process::id()))
}

#[test]
fn processes_match_pinned_gnu() {
    let base = scratch("test");
    let mut vm = gnu_lisp(&[]);
    vm.eval_source(PROLOGUE).unwrap();
    let cases: Vec<&str> = CASES.lines().filter(|line| !line.is_empty()).collect();
    let failures = mismatches(&mut vm, &cases, &base);
    drop(vm);
    std::fs::remove_dir_all(&base).unwrap();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A loopback listener with a full accept queue: a further connection's SYN
/// is dropped, so it stays in progress. Returns the listener, the queued
/// connections and the port.
fn saturated_listener() -> (OwnedFd, Vec<std::net::TcpStream>, u16) {
    use rustix::net::{AddressFamily, SocketFlags, SocketType};
    let listener = rustix::net::socket_with(AddressFamily::INET, SocketType::STREAM, SocketFlags::CLOEXEC, None).unwrap();
    rustix::net::bind(&listener, &std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    // A backlog of none, which std's listener does not offer.
    rustix::net::listen(&listener, 0).unwrap();
    let bound = std::net::SocketAddrV4::try_from(rustix::net::getsockname(&listener).unwrap()).unwrap();
    let port = bound.port();
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    // Fill the queue until a connection is no longer answered.
    let mut queued = Vec::new();
    loop {
        match std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(300)) {
            Ok(stream) => queued.push(stream),
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => break,
            Err(error) => panic!("filling the accept queue: {error}"),
        }
        assert!(queued.len() < 64, "the accept queue never filled");
    }
    (listener, queued, port)
}

// GNU's :nowait connect is nonblocking: it returns in `connect' status even
// when the peer never answers, and stays there while the wait polls it.
#[test]
fn nowait_connect_does_not_block_like_gnu() {
    let base = scratch("nowait");
    let (_listener, _queued, port) = saturated_listener();
    let mut vm = gnu_lisp(&[]);
    vm.eval_source(PROLOGUE).unwrap();
    let case = format!("(let* ((t0 (float-time)) (c (make-network-process :name \"sat\" :host \"127.0.0.1\" :service {port} :nowait t :noquery t))) (prog1 (list (process-status c) (< (- (float-time) t0) 1) (progn (accept-process-output nil 0.05) (process-status c)) (process-contact c :remote)) (delete-process c)))");
    let failures = mismatches(&mut vm, &[&case], &base);
    drop(vm);
    std::fs::remove_dir_all(&base).unwrap();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Local (Unix domain) sockets against pinned GNU: a server's contact and
/// its socket file (which `delete-process' leaves, as GNU does), an echo
/// round trip with the accepted connection's name, contact and sentinels,
/// :nowait connections that open or fail, GNU's errors, and the :local and
/// :remote string address forms. @DIR@ is a short directory for the socket
/// files (sun_path holds 108 bytes).
const LOCAL_CASES: &str = r###"
(let* ((f "@DIR@/a") (p (make-network-process :name "srv" :server t :family 'local :service f :noquery t))) (unwind-protect (list (process-contact p) (process-contact p :local) (process-contact p :service) (process-contact p :host) (process-contact p t) (file-exists-p f) (process-status p) (process-type p) (progn (delete-process p) (list (process-status p) (file-exists-p f) (process-list)))) (delete-file f)))
(let* ((f "@DIR@/b") (log nil) (srv (make-network-process :name "srv" :server t :family 'local :service f :noquery t :log (lambda (s c m) (setq log (cons (list (process-name s) (string-match "\\`srv <[0-9]+>\\'" (process-name c)) m) log))) :filter (lambda (p s) (setq log (cons (list 'got s) log)) (process-send-string p (upcase s))) :sentinel (lambda (p m) (setq log (cons (list 'sentinel (process-status p) m) log))))) (got "") (c (make-network-process :name "cli" :family 'local :service f :noquery t :filter (lambda (_p s) (setq got (concat got s)))))) (unwind-protect (progn (process-send-string c "hello") (while (string= got "") (accept-process-output c 1)) (let ((peer (car (process-list)))) (delete-process c) (accept-process-output nil 0.05) (list got (reverse log) (process-status c) (process-status srv) (length (process-list)) (process-contact c) (process-contact c :remote) (process-contact c :local) (process-contact peer :host) (process-contact peer :service) (process-contact peer :remote) (process-contact peer :local) (process-contact peer :server) (process-buffer srv) (process-status peer)))) (mapc #'delete-process (process-list)) (delete-file f)))
(let* ((f "@DIR@/c") (events nil) (srv (make-network-process :name "s3" :server t :family 'local :service f :noquery t)) (c (make-network-process :name "c3" :family 'local :service f :nowait t :noquery t :sentinel (lambda (p m) (setq events (cons (list (process-status p) m) events)))))) (unwind-protect (let ((first (process-status c))) (while (null events) (accept-process-output nil 1)) (list first events (process-status c) (process-contact c :remote) (process-contact c :local))) (mapc #'delete-process (process-list)) (delete-file f)))
(let* ((c (progn (setq romacs-test-events nil) (make-network-process :name "c4" :family 'local :service "@DIR@/nope" :nowait t :noquery t :sentinel #'romacs-test-note)))) (let ((first (process-status c))) (accept-process-output nil 0.2) (prog1 (list first romacs-test-events (process-status c) (process-exit-status c) (process-contact c :remote) (process-contact c :local) (condition-case e (process-send-string c "x") (error e))) (delete-process c) (accept-process-output nil 0.05) romacs-test-events)))
(list (format-network-address [127 0 0 1 80]) (format-network-address [127 0 0 1 80] t) (format-network-address [256 0 0 1]) (format-network-address [0 0 0 0 0 0 0 1 8080]) (format-network-address [0 0 0 0 0 0 0 1 8080] t) (format-network-address [1 2 3]) (format-network-address '(42 . [1 2])) (format-network-address [1 2 3 70000 1]) (format-network-address "x") (format-network-address nil))
(let ((f "@DIR@/e")) (list (condition-case e (make-network-process :name "x" :family 'local :service f :noquery t) (error e)) (condition-case e (make-network-process :name "x" :family 'local :service 7) (error e)) (condition-case e (make-network-process :name "x" :family 'local :service (make-string 108 ?a)) (error e)) (condition-case e (make-network-process :name "x" :family 'local :service "@DIR@/nope" :server t :nowait t) (error e)) (let ((p (make-network-process :name "srv" :server t :family 'local :service f :noquery t))) (unwind-protect (list (condition-case e (make-network-process :name "x" :family 'local :service f :server t :noquery t) (error e)) (process-contact (make-network-process :name "h" :family 'local :host "h" :service f :noquery t) t) (process-contact (make-network-process :name "l" :family 'local :host 'local :service f :noquery t) t)) (mapc #'delete-process (process-list)) (delete-file f))) (process-list)))
(let* ((f "@DIR@/f") (srv (make-network-process :name "srv" :server t :local f :noquery t :host "ignored" :service 99)) (c (make-network-process :name "cli" :remote f :noquery t))) (unwind-protect (list (process-contact srv t) (process-contact c t) (featurep 'make-network-process '(:family local)) (process-status c) (process-status srv) (format-network-address f)) (mapc #'delete-process (process-list)) (delete-file f)))
"###;

#[test]
fn local_sockets_match_pinned_gnu() {
    let base = scratch("local");
    // Short paths: sun_path holds 108 bytes.
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    let sockets = runtime.join(format!("romacs-ls-{}", std::process::id()));
    std::fs::create_dir_all(&sockets).unwrap();
    let cases: Vec<String> = LOCAL_CASES.lines().filter(|line| !line.is_empty())
        .map(|line| line.replace("@DIR@", sockets.to_str().unwrap())).collect();
    let cases: Vec<&str> = cases.iter().map(String::as_str).collect();
    let mut vm = gnu_lisp(&[]);
    vm.eval_source(PROLOGUE).unwrap();
    let failures = mismatches(&mut vm, &cases, &base);
    drop(vm);
    std::fs::remove_dir_all(&base).unwrap();
    std::fs::remove_dir_all(&sockets).unwrap();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A busy VM with GNU's Lisp, the signal its host's input thread holds,
/// and a private scratch directory NAME.
fn busy_gnu_vm(name: &str) -> (Vm, std::sync::Arc<romacs_vm::QuitSignal>, std::path::PathBuf) {
    let mut vm = gnu_lisp(&[]);
    let base = scratch(name);
    std::fs::create_dir_all(&base).unwrap();
    let signal = std::sync::Arc::new(romacs_vm::QuitSignal::new());
    vm.share_quit_signal(signal.clone());
    vm.enter_busy();
    (vm, signal, base)
}

// The child observes its own pipe. The marker certifies the complete output
// was read, with no descriptor lookup or exec between that check and readiness.
const QUIT_OUTPUT_CHILD: &str = r#"
import array, fcntl, pathlib, signal, sys, termios, time

if len(sys.argv) == 4:
    count = pathlib.Path(sys.argv[3])
    runs = int(count.read_text()) + 1 if count.exists() else 1
    count.write_text(str(runs))
    if runs != 1:
        sys.exit(0)

signal.signal(signal.SIGINT, signal.SIG_DFL)
signal.alarm(30)
sys.stdout.buffer.write(b'a' * int(sys.argv[2]))
sys.stdout.buffer.flush()
unread = array.array('i', [0])
while True:
    fcntl.ioctl(sys.stdout.fileno(), termios.FIONREAD, unread, True)
    if unread[0] == 0:
        break
    time.sleep(0.001)
pathlib.Path(sys.argv[1]).touch()
time.sleep(30)
"#;

/// C-g on SIGNAL when the child has published MARKER after its last output
/// was read, from another thread. Return the moment of the press.
fn press_once_drained(signal: &std::sync::Arc<romacs_vm::QuitSignal>, marker: &Path) -> std::thread::JoinHandle<std::time::Instant> {
    use std::time::{Duration, Instant};
    let (signal, marker) = (signal.clone(), marker.to_path_buf());
    std::thread::spawn(move || {
        let start = Instant::now();
        while !marker.exists() {
            assert!(start.elapsed() < Duration::from_mins(1), "the child never wrote its marker");
            std::thread::sleep(Duration::from_millis(1));
        }
        let pressed_at = Instant::now();
        assert!(signal.interrupt(), "a busy evaluator takes the press");
        pressed_at
    })
}

/// C-g during call-process's wait, once its child has written 128 KiB, all
/// of it read, and gone to sleep: the output read is in the buffer, the
/// whole of it here (callproc.c inserts only each full block it read, a
/// partial one lost to the quit: ledger VM2-CALLPROC-QUIT-OUTPUT). The call
/// must end within 100 ms of the press in a restored session.
#[test]
fn a_quit_in_call_process_keeps_the_output_read() {
    use romacs_vm::world::{arena, store};
    use std::time::{Duration, Instant};
    let (mut vm, signal, base) = busy_gnu_vm("quit");
    let marker = base.join("drained");
    let presser = press_once_drained(&signal, &marker);
    let value = vm.eval_source(&format!(r#"(progn (setq default-directory "/")
        (with-temp-buffer (let ((coding-system-for-read 'no-conversion))
          (list (condition-case nil (call-process "python3" nil t nil "-c" {QUIT_OUTPUT_CHILD:?} {:?} "131072") (quit 'quit)) (buffer-size)))))"#,
        marker.display().to_string()));
    let ended = Instant::now();
    let value = value.and_then(romacs_vm::Local::display);
    let pressed_at = presser.join().unwrap();
    std::fs::remove_dir_all(&base).unwrap();
    assert_eq!(value.as_deref(), Ok("(quit 131072)"));
    let latency = ended.saturating_duration_since(pressed_at);
    let restored = arena::restore_outcome() == arena::Restore::Mapped;
    if romacs_vm::host::one_test_process() && arena::serves_heap() && !store::disabled() {
        assert!(restored, "the latency trial requires a restored test world");
    }
    eprintln!("call-process after C-g: {latency:?} (world restored: {restored})");
    if restored {
        assert!(latency < Duration::from_millis(100), "the call ended {latency:?} after C-g");
    }
}

/// C-g during a call-process a macro's expansion runs, as `eval` compiles
/// the form that calls it, with output read: the quit is raised again as
/// C-g's once the output is inserted (`romacs--call-process-quit`), so the
/// expansion defers it to the call's reach (`quit_watched`), which raises it
/// without expanding the macro, and running its child, a second time. Lisp
/// the insertion runs may catch what it likes meanwhile, here a change hook
/// that throws to its own catch, or run a call-process of its own, or try
/// to raise a quit of its own with a forged token (a number), each of which
/// leaves the outer quit's token alone. The child counts its runs in a
/// file; only the first writes and waits.
#[test]
fn a_quit_in_an_expansions_call_process_runs_its_child_once() {
    let (mut vm, signal, base) = busy_gnu_vm("expansion");
    let hooks = ["nil", "(lambda (&rest _) (catch 'a (throw 'a nil)))", "(lambda (&rest _) (call-process \"true\" nil nil nil))",
                 "(lambda (&rest _) (dotimes (i 100) (condition-case nil (romacs--call-process-quit (1+ i)) (quit nil))))"];
    for (case, hook) in hooks.into_iter().enumerate() {
        let dir = base.join(case.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let (marker, count) = (dir.join("drained"), dir.join("count"));
        let [marker_name, count_name] = [&marker, &count].map(|path| path.display().to_string());
        vm.eval_source(&format!(r#"(progn (setq default-directory "/")
            (defmacro quit-expansion-child ()
              (with-temp-buffer
                (when {hook} (add-hook 'after-change-functions {hook} nil t))
                (let ((coding-system-for-read 'no-conversion))
                  (call-process "python3" nil t nil "-c" {QUIT_OUTPUT_CHILD:?} {marker_name:?} "4096" {count_name:?})))
              ''expanded))"#)).unwrap();
        let presser = press_once_drained(&signal, &marker);
        let value = vm.eval_source("(condition-case nil (eval '(list (quit-expansion-child)) t) (quit 'quit))")
            .and_then(romacs_vm::Local::display);
        presser.join().unwrap();
        let runs = std::fs::read_to_string(&count).unwrap();
        assert_eq!((value.as_deref(), runs.trim()), (Ok("quit"), "1"), "hook {hook}: one C-g quits the call, its child run once");
    }
    std::fs::remove_dir_all(&base).unwrap();
}

/// C-g during call-process's wait whose output then cannot be inserted (a
/// read-only buffer), a hundred times: each insertion's error ends its call,
/// and its quit's token is retired as the call ends, so none is left. No
/// later caller takes a quit's place: a macro calling
/// `romacs--call-process-quit` with no token of its own signals a plain
/// quit, which its expansion treats as any error.
#[test]
fn a_quit_whose_output_is_not_inserted_leaves_no_c_g_quit_behind() {
    let (mut vm, signal, base) = busy_gnu_vm("read-only");
    for round in 0..100 {
        let dir = base.join(round.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("drained");
        let presser = press_once_drained(&signal, &marker);
        let value = vm.eval_source(&format!(r#"(progn (setq default-directory "/")
            (with-temp-buffer (setq buffer-read-only t) (let ((coding-system-for-read 'no-conversion))
              (condition-case nil (call-process "python3" nil t nil "-c" {QUIT_OUTPUT_CHILD:?} {:?} "4096") (buffer-read-only 'read-only) (quit 'quit)))))"#,
            marker.display().to_string())).and_then(romacs_vm::Local::display);
        presser.join().unwrap();
        assert_eq!(value.as_deref(), Ok("read-only"), "round {round}: the insertion's error ends the call");
    }
    std::fs::remove_dir_all(&base).unwrap();
    let left = vm.eval_source("(length (symbol-value (intern \"#:vm2-call-process-quits\")))").and_then(romacs_vm::Local::display);
    assert_eq!(left.as_deref(), Ok("0"), "a token outlived its call");
    vm.eval_source("(defmacro quit-stale () (romacs--call-process-quit))").unwrap();
    let value = vm.eval_source("(eval '(if nil (quit-stale) 'else) t)").and_then(romacs_vm::Local::display);
    assert_eq!(value.as_deref(), Ok("else"), "the unraised quit was taken by another caller");
}

/// A quit's token is the call's own before the wait can register it: an
/// advice on `romacs--call-process-run` that throws out of a quit's result,
/// past the rest of call-process, leaves no token behind, call after call.
#[test]
fn a_throw_out_of_call_process_s_run_leaves_no_token_behind() {
    let (mut vm, signal, base) = busy_gnu_vm("thrown");
    vm.eval_source("(progn (defun quit-test-throw (result)
                             (if (eq (car-safe (car-safe result)) 'quit) (throw 'quit-test-out 'thrown) result))
                           (advice-add 'romacs--call-process-run :filter-return #'quit-test-throw))").unwrap();
    for round in 0..20 {
        let dir = base.join(round.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("drained");
        let presser = press_once_drained(&signal, &marker);
        let value = vm.eval_source(&format!(r#"(progn (setq default-directory "/")
            (with-temp-buffer (let ((coding-system-for-read 'no-conversion))
              (catch 'quit-test-out (call-process "python3" nil t nil "-c" {QUIT_OUTPUT_CHILD:?} {:?} "4096")))))"#,
            marker.display().to_string())).and_then(romacs_vm::Local::display);
        presser.join().unwrap();
        assert_eq!(value.as_deref(), Ok("thrown"), "round {round}: the advice threw out of the quit's result");
    }
    std::fs::remove_dir_all(&base).unwrap();
    vm.eval_source("(advice-remove 'romacs--call-process-run #'quit-test-throw)").unwrap();
    let left = vm.eval_source("(length (symbol-value (intern \"#:vm2-call-process-quits\")))").and_then(romacs_vm::Local::display);
    assert_eq!(left.as_deref(), Ok("0"), "a token outlived its call");
}

// A host outlives its VM: children the VM leaves, running or deleted, are
// still reaped once they exit, not left as zombies.
#[test]
fn dropped_vm_children_are_reaped() {
    let mut vm = gnu_lisp(&[]);
    let pids = vm.eval_source(r#"(progn (setq default-directory "/") (list (process-id (make-process :name "live" :command (list "sleep" "10") :connection-type 'pipe :noquery t))
                                       (let ((p (make-process :name "dead" :command (list "sleep" "10") :connection-type 'pipe :noquery t))) (delete-process p) (process-id p))))"#)
        .and_then(|v| v.display()).unwrap();
    let pids: Vec<u32> = pids.trim_matches(|c| c == '(' || c == ')').split_whitespace().map(|n| n.parse().unwrap()).collect();
    assert_eq!(pids.len(), 2);
    drop(vm);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    for pid in pids {
        let entry = format!("/proc/{pid}");
        while Path::new(&entry).exists() {
            assert!(std::time::Instant::now() < deadline, "child {pid} was not reaped: {}",
                    std::fs::read_to_string(format!("{entry}/stat")).unwrap_or_default());
            std::thread::yield_now();
        }
    }
}

fn reaper_threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().flatten()
        .filter(|task| std::fs::read_to_string(task.path().join("comm")).is_ok_and(|comm| comm == "romacs-reaper\n"))
        .count()
}

// Children that outlive their VM's hangup share the host's one reaper
// thread, however many there are, and are each reaped once they exit.
#[test]
fn dropped_vm_children_share_one_reaper() {
    let base = scratch("reaper");
    std::fs::create_dir_all(&base).unwrap();
    let fifo = base.join("release");
    rustix::fs::mknodat(rustix::fs::CWD, &fifo, rustix::fs::FileType::Fifo, rustix::fs::Mode::from_raw_mode(0o600), 0).unwrap();
    // Held open for writing, so each child's open of the FIFO returns.
    let release = std::fs::OpenOptions::new().read(true).write(true).open(&fifo).unwrap();
    let mut vm = gnu_lisp(&[]);
    let script = format!("trap '' HUP; echo ready; read x < {}", fifo.display());
    let pids = vm.eval_source(&format!(r#"(progn (setq default-directory "/") (let* ((out "")
            (ps (mapcar (lambda (_) (make-process :name "hup" :command (list "sh" "-c" {script:?}) :connection-type 'pipe :noquery t
                                                  :filter (lambda (_p s) (setq out (concat out s)))))
                        (number-sequence 1 8))))
       (while (< (length out) (* 8 (length "ready\n"))) (accept-process-output nil 1))
       (mapcar #'process-id ps)))"#))
        .and_then(|v| v.display()).unwrap();
    let pids: Vec<u32> = pids.trim_matches(|c| c == '(' || c == ')').split_whitespace().map(|n| n.parse().unwrap()).collect();
    assert_eq!(pids.len(), 8);
    drop(vm);
    for pid in &pids {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        assert!(!stat.contains(") Z "), "child {pid} did not survive the hangup: {stat}");
    }
    assert_eq!(reaper_threads(), 1);
    use std::io::Write;
    (&release).write_all(&b"\n".repeat(pids.len())).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    for pid in &pids {
        let entry = format!("/proc/{pid}");
        while Path::new(&entry).exists() {
            assert!(std::time::Instant::now() < deadline, "child {pid} was not reaped: {}",
                    std::fs::read_to_string(format!("{entry}/stat")).unwrap_or_default());
            std::thread::yield_now();
        }
    }
    assert_eq!(reaper_threads(), 1);
    drop(release);
    std::fs::remove_dir_all(&base).unwrap();
}

/// A C-g pressed while a timer or a filter runs under `inhibit-quit' is
/// held in `quit-flag'; the wait it returns to quits at the top of its next
/// round, as GNU's does (process.c:5420), instead of waiting out its limit.
/// Each trial presses once, 200-400 ms into a 20 s wait, while a 25 ms
/// timer (or a stream's filter) spends most of the time in file primitives,
/// and the wait must end in a quit within 250 ms of the press. The main
/// VM's `isolate-await' must, with no timer, wake for the press itself.
/// Not in GNU: output the default filter puts in with no Lisp run spends one
/// of `romacs--process-dispatches', the bound an owner's loop sets, as the
/// Lisp filter call does (`fast-read-process-output' nil).
#[test]
fn default_filter_output_spends_a_dispatch() {
    let mut vm = gnu_lisp(&[]);
    let mut spent = |fast: &str| vm.eval_source(&format!(r#"(let* ((fast-read-process-output {fast}) (buf (generate-new-buffer "spent"))
             (p (make-process :name "spent" :buffer buf :command '("sh" "-c" "printf abc; sleep 30") :connection-type 'pipe :noquery t))
             (left (let ((romacs--process-dispatches 5))
                     (while (= romacs--process-dispatches 5) (accept-process-output p 5))
                     romacs--process-dispatches)))
        (prog1 (list left (with-current-buffer buf (buffer-string))) (delete-process p) (kill-buffer buf)))"#))
        .and_then(|v| v.display()).unwrap();
    assert_eq!(spent("t"), r#"(4 "abc")"#);
    assert_eq!(spent("nil"), r#"(4 "abc")"#);
}

#[test]
fn a_quit_held_by_a_timer_ends_the_wait() {
    use std::time::{Duration, Instant};
    let (mut vm, signal, base) = busy_gnu_vm("held-quit");
    let begun = base.join("begun");
    vm.eval_source(&format!(r#"(progn (setq default-directory "/")
        (defun held-quit-work () (let ((end (+ (float-time) 0.02))) (while (< (float-time) end) (file-exists-p "/held-quit/none") (file-attributes "/"))))
        (defun held-quit-begun () (write-region "" nil {:?} nil 'silent))
        (setq held-quit-child (make-process :name "held-quit" :command '("sleep" "600") :noquery t :connection-type 'pipe))
        (require 'isolate) (setq isolate-worker-program {:?}) (isolate-await (isolate-spawn 'identity 'warm) 30))"#,
        begun.display().to_string(), env!("CARGO_BIN_EXE_romacs-vm-isolate"))).unwrap();
    let waits = [
        ("isolate-await", "(isolate-await (isolate-spawn 'sleep-for 20) 25)"),
        ("accept-process-output", "(accept-process-output held-quit-child 20)"),
        ("a loop of short waits", "(dotimes (_ 200) (accept-process-output held-quit-child 0.1))"),
        ("accept-process-output, no process", "(accept-process-output nil 20)"),
        ("sleep-for", "(sleep-for 20)"),
    ];
    let busy_timer = "(run-at-time 0.025 0.025 #'held-quit-work)";
    let busy_filter = "(make-process :name \"held-quit-stream\" :command '(\"yes\") :noquery t :connection-type 'pipe :filter (lambda (&rest _) (held-quit-work)))";
    let mut failures = Vec::new();
    for (source, setup) in [("a timer", busy_timer), ("a filter", busy_filter), ("nothing", "nil")] {
        for (name, wait) in waits {
            // A stream's output ends a wait on no process, and sleep-for
            // runs no filter that GNU's would not hold to its own time.
            if source == "a filter" && (name == "sleep-for" || name.ends_with("no process") || name == "isolate-await") { continue; }
            // With no timer, the isolate wait alone: a press must wake it.
            if source == "nothing" && name != "isolate-await" { continue; }
            for trial in 0..8u64 {
                let _ = std::fs::remove_file(&begun);
                let presser = {
                    let (signal, begun) = (signal.clone(), begun.clone());
                    std::thread::spawn(move || {
                        let start = Instant::now();
                        while !begun.exists() {
                            assert!(start.elapsed() < Duration::from_secs(30), "the wait never began");
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        std::thread::sleep(Duration::from_millis(200 + 29 * trial));
                        let pressed = Instant::now();
                        assert!(signal.interrupt(), "a busy evaluator takes the press");
                        pressed
                    })
                };
                let value = vm.eval_source(&format!(
                    "(let ((timer-list nil) (timer-idle-list nil) (source {setup}))
                       (unwind-protect (condition-case nil (progn (held-quit-begun) {wait} 'finished) (quit 'quit))
                         (cond ((timerp source) (cancel-timer source)) ((processp source) (delete-process source)))))"));
                let ended = Instant::now();
                let pressed = presser.join().unwrap();
                let value = value.and_then(romacs_vm::Local::display);
                let latency = ended.saturating_duration_since(pressed);
                if value.as_deref() != Ok("quit") || latency > Duration::from_millis(250) {
                    failures.push(format!("{name} under {source}, trial {trial}: {value:?} {latency:?} after C-g"));
                }
            }
        }
    }
    let _ = vm.eval_source("(delete-process held-quit-child)");
    std::fs::remove_dir_all(&base).unwrap();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
