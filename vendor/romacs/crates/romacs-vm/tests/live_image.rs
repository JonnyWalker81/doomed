//! Live images (`romacs_vm::world::save`): a VM copied in steps into the
//! save arena and written as an image, which another process of this test
//! binary adopts. The copy holds what the VM held, kind by kind, and the
//! VM is the same after a pass, completed or abandoned. A worker of the
//! image runs none of the session's sentinels or exit hooks, and an image
//! is due again only once a feature is loaded.
use romacs_vm::Vm;
use romacs_vm::world::arena::{self, Arena};
use romacs_vm::world::save::Stepped;
use serde_json::{Value as Json, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[global_allocator]
static ALLOCATOR: Arena = Arena;

const ROLE: &str = "ROMACS_LIVE_IMAGE_TEST";
const NAME: &str = "a_live_image_holds_the_vm_and_a_worker_adopts_it";
/// The world a test image derives from: any key will do.
const WORLD: [u8; 32] = [7; 32];

fn hex(key: &[u8; 32]) -> String {
    key.iter().map(|b| format!("{b:02x}")).collect()
}

fn eval(vm: &mut Vm, source: &str) -> String {
    vm.eval_source(source).unwrap_or_else(|e| panic!("{source}: {e:?}")).display().unwrap()
}

/// Each kind's count in VM's census, which a copy keeps: every kind but
/// the scalars (numbers and flags), of which a restore adds its own (the
/// image's bitmaps, `make_image_permanent`) and a copy its tables' cards.
fn counts(vm: &Vm) -> Vec<(String, u64)> {
    let census = romacs_vm::world::image::census(vm, &());
    let scalar = |name: &str| !name.contains([':', '<', '[', '(']);
    let mut counts: Vec<_> = census["kinds"].as_array().unwrap().iter()
        .map(|kind| (kind["type"].as_str().unwrap().to_owned(), kind["count"].as_u64().unwrap()))
        .filter(|(name, _)| !scalar(name)).collect();
    counts.sort();
    counts
}

/// A VM with something of each kind a session holds: conses, strings, a
/// vector, a hash table, a closure, a buffer with text, and garbage, so its
/// tables have holes; and a process whose sentinel, as the exit hook, would
/// write MARKS: what a worker of its image must never run.
fn session(marks: &Path) -> Vm {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let sentinel = marks.join("sentinel");
    let exit = marks.join("exit");
    eval(&mut vm, &format!("(progn (setq exec-suffixes '(\"\") exec-path '(\"/usr/bin\" \"/bin\"))
                                   (setq live-sleeper (make-process :name \"live-sleeper\" :command '(\"sleep\" \"60\")
                                      :sentinel (lambda (_p _e) (write-region \"ran\" nil {sentinel:?}))))
                                   (setq kill-emacs-hook (list (lambda () (write-region \"ran\" nil {exit:?})))) t)"));
    eval(&mut vm, &format!("(with-current-buffer (get-buffer-create \"live\") (setq buffer-auto-save-file-name {:?}))",
                           marks.join("auto-save").to_str().unwrap()));
    eval(&mut vm, "(progn (setq live-list (list 1 2 \"three\") live-vector (make-vector 3 'x) live-table (make-hash-table :test 'equal))
                   (puthash \"key\" live-list live-table)
                   (fset 'live-function (let ((n 41)) (lambda () (setq n (1+ n)))))
                   (dotimes (i 2000) (list i i))
                   (set-buffer (get-buffer-create \"live\")) (insert \"some text in a buffer\")
                   (put-text-property 1 5 'face (list 'bold 'live))
                   (setq live-str-key (make-symbol \"live-str-k\")
                         live-str (propertize \"prop-str\" 'face (cons 'str 'live) live-str-key '(7 8))) t)");
    vm.collect_garbage_until_key();
    eval(&mut vm, "(dotimes (i 500) (setq live-garbage (list i)))");
    vm
}

/// Ask VM for a live image in DIR, and begin its pass, as the GUI's quiet
/// moment does.
fn ask(vm: &mut Vm, dir: &Path) {
    eval(vm, &format!("(romacs--live-image-start {:?} {:?})", dir.to_str().unwrap(), hex(&WORLD)));
    // The last pass's arena may still be being emptied: begin once it is.
    let start = Instant::now();
    loop {
        if vm.live_image_begin(Vm::live_image_clock()) {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "no pass began: {}", eval(vm, "(romacs--live-image-state)"));
        std::thread::sleep(Duration::from_millis(5));
        eval(vm, &format!("(romacs--live-image-start {:?} {:?})", dir.to_str().unwrap(), hex(&WORLD)));
    }
}

/// Step the pass VM was asked for until its image is written: the steps
/// it took, and the image. The state is read past Lisp, which would end
/// the pass.
fn pass(vm: &mut Vm, budget: Duration) -> (usize, Json) {
    let previous = vm.live_image_last().map(|last| last.generation);
    let mut steps = 0;
    let start = Instant::now();
    loop {
        let stepped = vm.live_image_step(budget);
        assert_ne!(stepped, Stepped::Abandoned, "{}", eval(vm, "(romacs--live-image-state)"));
        steps += usize::from(stepped != Stepped::Idle);
        if let Some(last) = vm.live_image_last().filter(|last| Some(last.generation) != previous) {
            return (steps, json!({"file": last.path, "generation": last.generation}));
        }
        assert!(start.elapsed() < Duration::from_secs(60), "no image: {}", eval(vm, "(romacs--live-image-state)"));
    }
}

/// A child of this test binary in ROLE.
fn child(role: &str, image: &Json) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", NAME, "--nocapture", "--test-threads=1"]).env(ROLE, role).env("ROMACS_LIVE_IMAGE", image.to_string());
    command
}

/// The worker's side: adopt the image, as a worker would, and say what it
/// holds.
fn adopt(image: &Json) {
    let file = std::fs::File::open(image["file"].as_str().unwrap()).unwrap();
    assert_eq!(arena::adopt(&file), arena::Restore::Mapped);
    let generation = u32::try_from(image["generation"].as_u64().unwrap()).unwrap();
    let key = romacs_vm::world::save::live_key(&WORLD, generation);
    let (mut vm, ()) = romacs_vm::world::image::restore::<()>(&key).unwrap();
    // As the image holds it, before this process makes its own state.
    let counts = counts(&vm);
    vm.live_reinit();
    // The session's processes are gone without a sentinel, and its exit
    // hooks with them: a worker's end runs none of the session's.
    let ended = eval(&mut vm, "(progn (romacs--live-image-adopted) (run-hooks 'kill-emacs-hook)
                               (list (process-list) (process-status live-sleeper) kill-emacs-hook
                                     (with-current-buffer \"live\" buffer-auto-save-file-name)))");
    let held = eval(&mut vm, "(list live-list (gethash \"key\" live-table) live-vector (funcall 'live-function)
                              (with-current-buffer \"live\" (buffer-substring-no-properties (point-min) (point-max)))
                              (with-current-buffer \"live\" (get-text-property 2 'face))
                              (get-text-property 0 'face live-str)
                              (get-text-property 0 live-str-key live-str)
                              (romacs--written-p 'live-list))");
    // And it runs: what it makes now is its own.
    let fresh = eval(&mut vm, "(progn (setq live-new (make-list 3 'y)) (garbage-collect) (list live-new (funcall 'live-function)))");
    println!("LIVE-IMAGE {}", json!({"counts": counts, "held": held, "fresh": fresh, "ended": ended}));
}

/// A worker adopting an image captured while memory profiling was on must
/// restore with profiling off and enter closures cleanly on the fast path.
fn adopt_profiled(image: &Json) {
    let file = std::fs::File::open(image["file"].as_str().unwrap()).unwrap();
    assert_eq!(arena::adopt(&file), arena::Restore::Mapped);
    let generation = u32::try_from(image["generation"].as_u64().unwrap()).unwrap();
    let key = romacs_vm::world::save::live_key(&WORLD, generation);
    let (mut vm, ()) = romacs_vm::world::image::restore::<()>(&key).unwrap();
    vm.live_reinit();
    let out = eval(
        &mut vm,
        "(progn (romacs--live-image-adopted)
                (list (profiler-memory-running-p)
                      (funcall (lambda (x) (+ x 1)) 41)
                      (funcall 'live-function)))",
    );
    println!("LIVE-IMAGE-PROFILED {out}");
}

fn act_in_role() -> bool {
    let image = std::env::var("ROMACS_LIVE_IMAGE").ok().map(|image| serde_json::from_str::<Json>(&image).unwrap());
    match std::env::var(ROLE).as_deref() {
        Ok("adopt") => adopt(&image.unwrap()),
        Ok("adopt_profiled") => adopt_profiled(&image.unwrap()),
        _ => return false,
    }
    true
}

fn scratch() -> PathBuf {
    let scratch = std::env::temp_dir().join(format!("romacs-live-image-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    scratch
}

#[test]
fn a_live_image_holds_the_vm_and_a_worker_adopts_it() {
    if act_in_role() {
        return;
    }
    let dir = scratch();
    let mut vm = session(&dir);
    ask(&mut vm, &dir);
    let before = counts(&vm);
    // A budget that ends each step at its first look at the clock: many steps.
    let (steps, image) = pass(&mut vm, Duration::ZERO);
    assert!(steps > 10, "a pass in steps: {steps}");
    assert_eq!(counts(&vm), before, "the VM is as it was after a pass");
    let output = child("adopt", &image).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}{}", String::from_utf8_lossy(&output.stderr));
    let outcome = text.lines().find_map(|l| l.split_once("LIVE-IMAGE ").map(|(_, outcome)| outcome)).unwrap_or_else(|| panic!("no outcome: {text}{}", String::from_utf8_lossy(&output.stderr)));
    let adopted: Json = serde_json::from_str(outcome).unwrap();
    assert_eq!(adopted["counts"], json!(before), "the image holds every kind as the VM did");
    assert_eq!(adopted["held"], "((1 2 \"three\") (1 2 \"three\") [x x x] 42 \"some text in a buffer\" (bold live) (str . live) (7 8) t)");
    assert_eq!(adopted["fresh"], "((y y y) 43)");
    assert_eq!(adopted["ended"], "(nil signal nil nil)", "no process, exit hook or auto-save file of the session's in its worker");
    assert!(!dir.join("sentinel").exists() && !dir.join("exit").exists(), "no sentinel or exit hook ran");
    assert_eq!(eval(&mut vm, "(process-status live-sleeper)"), "run", "the session's process lives on");
    // Something runs between two steps: the pass is abandoned, and the VM
    // is as the run left it.
    ask(&mut vm, &dir);
    assert_eq!(vm.live_image_step(Duration::ZERO), Stepped::Copying);
    eval(&mut vm, "(setq live-list (list 4))");
    let ran = counts(&vm);
    assert_eq!(vm.live_image_step(Duration::ZERO), Stepped::Abandoned);
    assert_eq!(counts(&vm), ran, "the VM is as it was after an abandoned pass");
    assert!(!vm.live_image_copying(), "no pass runs after an abandoned one");
    // Input abandons a pass at once, its arena emptied by a thread of its
    // own, which the next pass waits for. Meanwhile one save arena a
    // process: another VM's pass is refused while this one's holds it.
    ask(&mut vm, &dir);
    assert_eq!(vm.live_image_step(Duration::ZERO), Stepped::Copying);
    let mut other = Vm::new();
    eval(&mut other, &format!("(romacs--live-image-start {:?} {:?})", dir.to_str().unwrap(), hex(&WORLD)));
    assert!(!other.live_image_begin(Vm::live_image_clock()), "a second pass in one process is refused");
    assert!(eval(&mut other, "(plist-get (romacs--live-image-state) :why)").contains("another pass holds the save arena"));
    drop(other);
    assert_eq!(vm.live_image_step(Duration::ZERO), Stepped::Copying, "the first pass goes on");
    vm.live_image_abandon("input arrived");
    assert!(!vm.live_image_copying(), "an abandoned pass ends at once");
    // The next image holds the new value; the one before stays while a
    // worker may still be starting from it, until the image after.
    // Capture with memory profiling on: the restored worker gets a fresh
    // profiler (`at_rest`) and must resync `Vm::call_flags` before entering
    // a closure.
    eval(&mut vm, "(profiler-memory-start)");
    ask(&mut vm, &dir);
    let (_, next) = pass(&mut vm, Duration::from_millis(1));
    eval(&mut vm, "(profiler-memory-stop)");
    assert!(next["generation"].as_u64() > image["generation"].as_u64());
    assert!(Path::new(image["file"].as_str().unwrap()).exists(), "the image before the last is kept");
    let profiled = child("adopt_profiled", &next).output().unwrap();
    let profiled_text = String::from_utf8_lossy(&profiled.stdout);
    assert!(profiled.status.success(), "{profiled_text}{}", String::from_utf8_lossy(&profiled.stderr));
    let profiled_out = profiled_text
        .lines()
        .find_map(|l| l.split_once("LIVE-IMAGE-PROFILED ").map(|(_, out)| out))
        .unwrap_or_else(|| panic!("no profiled outcome: {profiled_text}{}", String::from_utf8_lossy(&profiled.stderr)));
    assert_eq!(profiled_out, "(nil 42 42)");
    ask(&mut vm, &dir);
    let (_, third) = pass(&mut vm, Duration::from_millis(1));
    assert!(!Path::new(image["file"].as_str().unwrap()).exists() && Path::new(next["file"].as_str().unwrap()).exists(),
            "two images are kept: {third}");
    eval(&mut vm, "(delete-process live-sleeper)");
    drop(vm);
    // One save arena a process: the next VM's passes after this one's.
    due(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An image is due once the session has been idle for its delay, restored
/// from a world, with a feature loaded since its last image; not again
/// until another is. Native: nothing of it runs Lisp.
fn due(dir: &Path) {
    let mut vm = Vm::new();
    eval(&mut vm, "(progn (setq romacs-live-image-idle-delay 0) (romacs--set-idle t) t)");
    assert_eq!(vm.live_image_due(), None, "not restored from a world");
    eval(&mut vm, "(progn (setq isolate-world '(\"store\" . \"key\")) (romacs--set-idle t) t)");
    assert_eq!(vm.live_image_due(), Some(Duration::ZERO), "the first is due");
    ask(&mut vm, dir);
    pass(&mut vm, Duration::from_millis(1));
    eval(&mut vm, "(romacs--set-idle t)");
    assert_eq!(vm.live_image_due(), None, "an image written is not due again");
    eval(&mut vm, "(progn (provide 'live-image-test-feature) (romacs--set-idle t) t)");
    assert_eq!(vm.live_image_due(), Some(Duration::ZERO), "a feature loaded makes the next due");
    eval(&mut vm, "(progn (setq romacs-live-image-idle-delay 30) (romacs--set-idle t) t)");
    assert!(vm.live_image_due().is_some_and(|left| left > Duration::from_secs(20)), "due once the delay has passed");
}
