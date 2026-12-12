//! GNU Emacs dynamic modules: `module-load` and the `emacs_env` of
//! emacs-module.h, as GNU's emacs-module.c gives them. The env is Emacs 31's
//! (`emacs_env_31`, 38 functions), the newest the header defines; a module
//! built against any header from 25 on reads the prefix it knows.
//!
//! The data shape:
//!
//! - An `emacs_value` is a word naming a traced slot, never a Value: the
//!   collector may move objects, and C keeps the word. A local is `(I + 1)
//!   << 1`, I its index in `Mutator::external_roots`; a global is `(J + 1)
//!   << 1 | 1`, J its index in the globals vector (`GLOBALS`). 0 is never a
//!   value, as GNU's NULL is never one.
//! - Locals: a module call (or a `module-load`'s init) is a frame on
//!   `external_roots`. Its base is the length when it began; each value the
//!   module is handed, makes or gets from Lisp is pushed above it and stays
//!   rooted until the call returns, when the frame is truncated. Lisp a
//!   module calls back pushes and pops its own root frames above, so the
//!   stack discipline holds. A local below the frame's base or past the
//!   stack's top is refused (`invalid emacs_value`).
//! - Globals: a Lisp vector in the variable slot `#:neomacs-module-globals`
//!   (traced and forwarded as every slot is), beside a count per slot in
//!   `Vm::module_globals`. `make_global_ref` of an object already global
//!   counts it again and returns the same word, as GNU's hash table does;
//!   `free_global_ref` frees the slot at zero.
//! - A module function is an interpreted closure `(lambda (&rest args)
//!   (internal--module-call h args))` that captures H, an `Object::Module`
//!   holding the C function, its data, its arity and its finalizer, and the
//!   closure back (traced). So every call path of the engine reaches it
//!   unchanged; `module-function-p`, `type-of` and `func-arity` recognise
//!   the closure by its H, and `make_interactive` registers its spec as any
//!   closure's is.
//! - A user pointer is an `Object::Module` of its own. A finalizer, a user
//!   pointer's or a function's, runs when the collector drops the dead
//!   object on the collecting thread (`Native`'s Drop), as GNU's sweep runs
//!   it. A copy of one (an isolate's) never finalizes.
//! - Non-local exits: each frame holds GNU's pending exit (return, signal
//!   or throw) with its two values as locals. While one is pending every env
//!   function but the `non_local_exit_*` ones returns at once. A signal or
//!   throw out of Lisp a module calls (`funcall`) is caught at that call
//!   (`Vm::reader_call` stops it there) and becomes the pending exit, so no
//!   Lisp unwinding ever crosses a C frame; when the module function returns,
//!   a pending signal is signalled again and a pending throw thrown, from the
//!   module function.
//! - Threads and lifetimes: an env is valid on the Lisp thread while its
//!   call runs. Envs come from a pool and are never freed, so a module that
//!   keeps one past its call, or calls from another thread, finds a dead or
//!   foreign env: the process prints which and aborts, as GNU does with
//!   `--module-assertions`.
//! - Images: a world image holds no module object (`foreign_resource`
//!   refuses them), and the libraries are this process's: a session that
//!   loaded a module is never captured.
use crate::Vm;
use crate::data::Object;
use crate::prim::Fault;
use crate::repr::Value;
use num_bigint::{BigInt, Sign};
use std::ffi::{CStr, c_char, c_int, c_void};

/// emacs-module.h's types, by their C layout.
pub(crate) type EmacsValue = usize;
pub(crate) type Finalizer = unsafe extern "C" fn(*mut c_void);
pub(crate) type ModuleFn = unsafe extern "C" fn(*mut Env, isize, *mut EmacsValue, *mut c_void) -> EmacsValue;
type InitFn = unsafe extern "C" fn(*mut Runtime) -> c_int;

const EXIT_RETURN: c_int = 0;
const EXIT_SIGNAL: c_int = 1;
const EXIT_THROW: c_int = 2;
const VARIADIC: isize = -2;

/// The globals' vector, a traced variable slot.
const GLOBALS: &str = "#:neomacs-module-globals";
/// Each global's reference count, a vector of fixnums beside it.
const GLOBAL_COUNTS: &str = "#:neomacs-module-global-counts";

/// The file name suffix of a module on this system (lread.c MODULES_SUFFIX).
#[cfg(target_os = "macos")]
pub(crate) const SUFFIX: &str = ".dylib";
#[cfg(not(target_os = "macos"))]
pub(crate) const SUFFIX: &str = ".so";

/// The suffixes `load' tries for a module, in `load-suffixes' order.
#[cfg(target_os = "macos")]
pub(crate) const LOAD_SUFFIXES: &[&str] = &[".so", ".dylib"];
#[cfg(not(target_os = "macos"))]
pub(crate) const LOAD_SUFFIXES: &[&str] = &[".so"];

/// Whether `load' takes PATH for a module (lread.c's suffix test).
pub(crate) fn is_module_path(path: &std::path::Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| LOAD_SUFFIXES.iter().any(|s| s[1..] == *e))
}

impl Vm {
    /// `load' of the module PATH: `module-load', its value to OUT.
    pub(crate) fn load_module_file(&mut self, path: &std::path::Path, out: crate::loader::Out<'_>) -> crate::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let file = self.make_lisp_string(path.as_os_str().as_bytes().to_vec(), true);
        let frame = self.root_frame(&[file]);
        let loaded = load(self, file);
        self.drop_frame(frame);
        match loaded {
            Ok(value) => {
                self.set_rooted(out.0, out.1, value);
                Ok(())
            }
            Err(Fault::Escape) => Err(format!("module load failed: {}", path.display())),
            Err(fault) => {
                let (condition, data) = self.fault(fault);
                self.mutator.propagated_escape = Some(crate::threaded::Escape::Signal(condition, data));
                Err(format!("module load failed: {}", path.display()))
            }
        }
    }
}

/// The heap half of what a module makes (`Object::Module`).
pub(crate) enum Native {
    UserPtr { ptr: *mut c_void, finalizer: Option<Finalizer> },
    Function(Box<Function>),
}

pub(crate) struct Function {
    pub(crate) code: ModuleFn,
    pub(crate) data: *mut c_void,
    pub(crate) min: isize,
    pub(crate) max: isize,
    pub(crate) finalizer: Option<Finalizer>,
    /// The closure Lisp calls, which captures this object.
    pub(crate) closure: Value,
}

// SAFETY: the pointers are the module's, used only on the Lisp thread that
// made them (every env function checks); a mark thread reads only `closure`.
unsafe impl Send for Native {}
// SAFETY: as Send: nothing here is written outside the Lisp thread.
unsafe impl Sync for Native {}

impl Clone for Native {
    /// A copy never finalizes: the original owns its pointer.
    fn clone(&self) -> Self {
        match self {
            Native::UserPtr { ptr, .. } => Native::UserPtr { ptr: *ptr, finalizer: None },
            Native::Function(f) => Native::Function(Box::new(Function { finalizer: None, ..**f })),
        }
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        let (finalizer, ptr) = match self {
            Native::UserPtr { ptr, finalizer } => (finalizer.take(), *ptr),
            Native::Function(f) => (f.finalizer.take(), f.data),
        };
        if let Some(finalizer) = finalizer {
            // UNSAFE(a module's finalizer is C code it handed us)
            // SAFETY: GNU's contract: called once, with the pointer it was given.
            unsafe { finalizer(ptr) }
        }
    }
}

impl Native {
    pub(crate) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        if let Native::Function(f) = self {
            visit(&mut f.closure);
        }
    }
    /// print.c's text for one.
    pub(crate) fn describe(&self) -> String {
        match self {
            Native::UserPtr { ptr, finalizer } => {
                format!("#<user-ptr ptr={:p} finalizer={:p}>", *ptr, finalizer.map_or(std::ptr::null(), |f| f as *const c_void))
            }
            Native::Function(f) => describe_function(f.code as *const c_void),
        }
    }
}

/// print.c PVEC_MODULE_FUNCTION: the C symbol and file dladdr finds.
fn describe_function(address: *const c_void) -> String {
    // UNSAFE(dladdr reads the process's loaded-image tables)
    // SAFETY: INFO is written by dladdr alone; its strings live as long as the image.
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    let found = unsafe { libc::dladdr(address, &mut info) } != 0;
    let text = |p: *const c_char| (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned());
    let (file, symbol) = if found { (text(info.dli_fname), text(info.dli_sname)) } else { (None, None) };
    let mut out = String::from("#<module function ");
    match symbol {
        Some(symbol) => out.push_str(&symbol),
        None => out.push_str(&format!("at {address:p}")),
    }
    if let Some(file) = file {
        out.push_str(" from ");
        out.push_str(&file);
    }
    out.push('>');
    out
}

/// GNU's pending exit of one frame; its values are locals of the frame.
#[derive(Clone, Copy)]
enum Exit {
    Return,
    Signal(EmacsValue, EmacsValue),
    Throw(EmacsValue, EmacsValue),
}

/// One module call's state: what `private_members` points to.
pub(crate) struct Frame {
    vm: *mut Vm,
    base: usize,
    exit: Exit,
    thread: std::thread::ThreadId,
    live: bool,
}

/// `struct emacs_env_31`, in declared order.
#[repr(C)]
pub(crate) struct Env {
    size: isize,
    private: *mut Frame,
    make_global_ref: unsafe extern "C" fn(*mut Env, EmacsValue) -> EmacsValue,
    free_global_ref: unsafe extern "C" fn(*mut Env, EmacsValue),
    non_local_exit_check: unsafe extern "C" fn(*mut Env) -> c_int,
    non_local_exit_clear: unsafe extern "C" fn(*mut Env),
    non_local_exit_get: unsafe extern "C" fn(*mut Env, *mut EmacsValue, *mut EmacsValue) -> c_int,
    non_local_exit_signal: unsafe extern "C" fn(*mut Env, EmacsValue, EmacsValue),
    non_local_exit_throw: unsafe extern "C" fn(*mut Env, EmacsValue, EmacsValue),
    make_function: unsafe extern "C" fn(*mut Env, isize, isize, Option<ModuleFn>, *const c_char, *mut c_void) -> EmacsValue,
    funcall: unsafe extern "C" fn(*mut Env, EmacsValue, isize, *mut EmacsValue) -> EmacsValue,
    intern: unsafe extern "C" fn(*mut Env, *const c_char) -> EmacsValue,
    type_of: unsafe extern "C" fn(*mut Env, EmacsValue) -> EmacsValue,
    is_not_nil: unsafe extern "C" fn(*mut Env, EmacsValue) -> bool,
    eq: unsafe extern "C" fn(*mut Env, EmacsValue, EmacsValue) -> bool,
    extract_integer: unsafe extern "C" fn(*mut Env, EmacsValue) -> i64,
    make_integer: unsafe extern "C" fn(*mut Env, i64) -> EmacsValue,
    extract_float: unsafe extern "C" fn(*mut Env, EmacsValue) -> f64,
    make_float: unsafe extern "C" fn(*mut Env, f64) -> EmacsValue,
    copy_string_contents: unsafe extern "C" fn(*mut Env, EmacsValue, *mut c_char, *mut isize) -> bool,
    make_string: unsafe extern "C" fn(*mut Env, *const c_char, isize) -> EmacsValue,
    make_user_ptr: unsafe extern "C" fn(*mut Env, Option<Finalizer>, *mut c_void) -> EmacsValue,
    get_user_ptr: unsafe extern "C" fn(*mut Env, EmacsValue) -> *mut c_void,
    set_user_ptr: unsafe extern "C" fn(*mut Env, EmacsValue, *mut c_void),
    get_user_finalizer: unsafe extern "C" fn(*mut Env, EmacsValue) -> Option<Finalizer>,
    set_user_finalizer: unsafe extern "C" fn(*mut Env, EmacsValue, Option<Finalizer>),
    vec_get: unsafe extern "C" fn(*mut Env, EmacsValue, isize) -> EmacsValue,
    vec_set: unsafe extern "C" fn(*mut Env, EmacsValue, isize, EmacsValue),
    vec_size: unsafe extern "C" fn(*mut Env, EmacsValue) -> isize,
    should_quit: unsafe extern "C" fn(*mut Env) -> bool,
    process_input: unsafe extern "C" fn(*mut Env) -> c_int,
    extract_time: unsafe extern "C" fn(*mut Env, EmacsValue) -> libc::timespec,
    make_time: unsafe extern "C" fn(*mut Env, libc::timespec) -> EmacsValue,
    extract_big_integer: unsafe extern "C" fn(*mut Env, EmacsValue, *mut c_int, *mut isize, *mut usize) -> bool,
    make_big_integer: unsafe extern "C" fn(*mut Env, c_int, isize, *const usize) -> EmacsValue,
    get_function_finalizer: unsafe extern "C" fn(*mut Env, EmacsValue) -> Option<Finalizer>,
    set_function_finalizer: unsafe extern "C" fn(*mut Env, EmacsValue, Option<Finalizer>),
    open_channel: unsafe extern "C" fn(*mut Env, EmacsValue) -> c_int,
    make_interactive: unsafe extern "C" fn(*mut Env, EmacsValue, EmacsValue),
    make_unibyte_string: unsafe extern "C" fn(*mut Env, *const c_char, isize) -> EmacsValue,
}

/// `struct emacs_runtime`.
#[repr(C)]
struct Runtime {
    size: isize,
    private: *mut Block,
    get_environment: unsafe extern "C" fn(*mut Runtime) -> *mut Env,
}

/// An env and its frame, at a fixed address for as long as the process
/// runs (`POOL`).
pub(crate) struct Block {
    env: Env,
    frame: Frame,
}

thread_local! {
    /// Blocks no call is using. Never freed: an env a module kept past its
    /// call still points at a block, dead or another call's.
    static POOL: std::cell::RefCell<Vec<&'static mut Block>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn take_block(vm: &mut Vm) -> *mut Block {
    let block: &'static mut Block = POOL.with(|pool| pool.borrow_mut().pop()).unwrap_or_else(|| {
        Box::leak(Box::new(Block { env: new_env(), frame: Frame { vm: std::ptr::null_mut(), base: 0, exit: Exit::Return, thread: std::thread::current().id(), live: false } }))
    });
    block.frame = Frame {
        vm: std::ptr::from_mut(vm),
        base: vm.mutator.external_roots.len(),
        exit: Exit::Return,
        thread: std::thread::current().id(),
        live: true,
    };
    block.env.private = std::ptr::from_mut(&mut block.frame);
    std::ptr::from_mut(block)
}

fn give_block(block: *mut Block) {
    // SAFETY: BLOCK came from `take_block`, leaked, and its call is over.
    let block = unsafe { &mut *block };
    block.frame.live = false;
    block.frame.vm = std::ptr::null_mut();
    POOL.with(|pool| pool.borrow_mut().push(block));
}

fn new_env() -> Env {
    Env {
        size: size_of::<Env>() as isize,
        private: std::ptr::null_mut(),
        make_global_ref,
        free_global_ref,
        non_local_exit_check,
        non_local_exit_clear,
        non_local_exit_get,
        non_local_exit_signal,
        non_local_exit_throw,
        make_function,
        funcall,
        intern,
        type_of,
        is_not_nil,
        eq,
        extract_integer,
        make_integer,
        extract_float,
        make_float,
        copy_string_contents,
        make_string,
        make_user_ptr,
        get_user_ptr,
        set_user_ptr,
        get_user_finalizer,
        set_user_finalizer,
        vec_get,
        vec_set,
        vec_size,
        should_quit,
        process_input,
        extract_time,
        make_time,
        extract_big_integer,
        make_big_integer,
        get_function_finalizer,
        set_function_finalizer,
        open_channel,
        make_interactive,
        make_unibyte_string,
    }
}

/// ENV's frame, refusing (and aborting the process, as GNU's module
/// assertions do) an env whose call is over or a call from another thread.
fn frame<'a>(env: *mut Env) -> &'a mut Frame {
    // SAFETY: ENV is a pool block's (never freed); a module passing anything
    // else breaks the ABI, as it would GNU's.
    let frame = unsafe { &mut *(*env).private };
    if frame.thread != std::thread::current().id() {
        fatal("a module called an emacs_env function from a thread other than the one running Lisp");
    }
    if !frame.live {
        fatal("a module used an emacs_env after the call it was given for returned");
    }
    frame
}

#[cold]
fn fatal(message: &str) -> ! {
    eprintln!("neomacs: {message}; aborting");
    std::process::abort()
}

/// What an env function's body may fail with: a Lisp signal or throw.
enum Raised {
    Signal(Value, Value),
    Throw(Value, Value),
}

impl From<(Value, Value)> for Raised {
    fn from((symbol, data): (Value, Value)) -> Self {
        Raised::Signal(symbol, data)
    }
}

type Done<T> = std::result::Result<T, Raised>;

/// Run BODY for ENV unless an exit is pending (MODULE_FUNCTION_BEGIN):
/// ERROR when one is or BODY raises, the raised exit becoming pending.
fn run<T>(env: *mut Env, error: T, body: impl FnOnce(&mut Cx<'_>) -> Done<T>) -> T {
    let frame = frame(env);
    if !matches!(frame.exit, Exit::Return) {
        return error;
    }
    // SAFETY: the VM is the one running the module's call, on this thread,
    // whose own frames do not touch it until the call returns.
    let vm = unsafe { &mut *frame.vm };
    let mut cx = Cx { vm, frame };
    // A panic must not unwind into the module's C frames.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&mut cx))) {
        Ok(Ok(value)) => value,
        Ok(Err(raised)) => {
            cx.raise(raised);
            error
        }
        Err(_) => fatal("an emacs_env function panicked"),
    }
}

/// An env function's view of the VM and the frame it runs in.
struct Cx<'a> {
    vm: &'a mut Vm,
    frame: &'a mut Frame,
}

impl Cx<'_> {
    fn local(&mut self, value: Value) -> EmacsValue {
        local(self.vm, value)
    }
    fn value(&mut self, handle: EmacsValue) -> Done<Value> {
        resolve(self.vm, handle).ok_or_else(|| self.error("invalid emacs_value"))
    }
    fn error(&mut self, message: &str) -> Raised {
        let text = self.vm.make_lisp_string(message.as_bytes().to_vec(), false);
        let symbol = self.vm.intern("error");
        Raised::Signal(symbol, self.vm.list_value(&[text]))
    }
    fn fault(&mut self, fault: Fault) -> Raised {
        self.vm.fault(fault).into()
    }
    fn signal(&mut self, name: &str, data: &[Value]) -> Raised {
        let symbol = self.vm.intern(name);
        Raised::Signal(symbol, self.vm.list_value(data))
    }
    fn wrong_type(&mut self, predicate: &str, value: Value) -> Raised {
        let predicate = self.vm.intern(predicate);
        self.signal("wrong-type-argument", &[predicate, value])
    }
    fn integer(&mut self, n: impl Into<BigInt>) -> Value {
        self.vm.bigint(n.into())
    }
    fn raise(&mut self, raised: Raised) {
        let (kind, a, b) = match raised {
            Raised::Signal(a, b) => (EXIT_SIGNAL, a, b),
            Raised::Throw(a, b) => (EXIT_THROW, a, b),
        };
        set_exit(self.vm, self.frame, kind, a, b);
    }
    /// FUNCTION on ARGS, a signal or throw out of it caught here.
    fn call(&mut self, function: Value, args: &[Value]) -> Done<Value> {
        let outcome = self.vm.mutator.propagated_escape.take();
        // GNU's module funcall catches every signal and throw
        // (internal_catch_all): a boundary innermost on the handler stack
        // stops their search there, so no handler or catch outside sees
        // them before the module does.
        // REENTRY(reader_call, held): a module function is a leaf: its engine is not suspended, and every Value the module holds is a local in external_roots
        let result = self.vm.expanding_alone(|vm| vm.reader_call(function, args));
        let escape = std::mem::replace(&mut self.vm.mutator.propagated_escape, outcome);
        self.vm.mutator.propagated_escape_hooked = false;
        self.vm.mutator.propagated_eval_depth = None;
        match (result, escape) {
            (Ok(value), None) => Ok(value),
            (_, Some(crate::threaded::Escape::Throw(tag, value))) => Err(Raised::Throw(tag, value)),
            (_, Some(crate::threaded::Escape::Signal(symbol, data))) => Err(Raised::Signal(symbol, data)),
            (_, Some(crate::threaded::Escape::Error { object, .. })) => {
                let (symbol, data) = self.vm.cons_pair(object).unwrap_or((object, Value::NIL));
                // A throw the boundary kept from its catch became `no-catch'
                // (marked so): to the module it is the throw it was.
                if let Some(at) = self.vm.mutator.thrown_no_catch.iter().position(|&o| o == object) {
                    self.vm.mutator.thrown_no_catch.remove(at);
                    if let Ok((tag, rest)) = self.vm.cons_pair(data) && let Ok((value, _)) = self.vm.cons_pair(rest) {
                        return Err(Raised::Throw(tag, value));
                    }
                }
                Err(Raised::Signal(symbol, data))
            }
            (_, Some(crate::threaded::Escape::Normal(value))) => Ok(value),
            (Err(text), None) => Err(self.error(&text)),
        }
    }
    /// The globals' vectors: values, and their counts.
    fn globals(&mut self) -> (Value, Value) {
        let (g, c) = (self.vm.slot(GLOBALS), self.vm.slot(GLOBAL_COUNTS));
        let unbound = |v: Value| if v == Value::UNBOUND { Value::NIL } else { v };
        (unbound(self.vm.var(g)), unbound(self.vm.var(c)))
    }
    /// The globals' vectors grown from N slots; the first new slot's index.
    fn grow_globals(&mut self, n: usize) -> Done<usize> {
        let (globals, counts) = self.globals();
        let size = self.integer((n * 2).max(16) as i64);
        let zero = Value::fixnum(0).expect("0");
        let (fresh, fresh_counts) = (self.call_named("make-vector", &[size, Value::NIL])?, self.call_named("make-vector", &[size, zero])?);
        for i in 0..n {
            let at = self.integer(i as i64);
            let (g, c) = (self.call_named("aref", &[globals, at])?, self.call_named("aref", &[counts, at])?);
            self.call_named("aset", &[fresh, at, g])?;
            self.call_named("aset", &[fresh_counts, at, c])?;
        }
        let (g, c) = (self.vm.slot(GLOBALS), self.vm.slot(GLOBAL_COUNTS));
        self.vm.set_var(g, fresh);
        self.vm.set_var(c, fresh_counts);
        Ok(n)
    }
    fn call_named(&mut self, name: &str, args: &[Value]) -> Done<Value> {
        let function = self.vm.intern(name);
        self.call(function, args)
    }
    fn native(&self, value: Value) -> Option<&Native> {
        match self.vm.object_if(value) {
            Some(Object::Module(native)) => Some(native),
            _ => None,
        }
    }
    fn native_mut(&mut self, value: Value) -> Option<&mut Native> {
        self.native(value)?;
        match self.vm.objects.entry_mut(value.payload() as usize - 1) {
            Object::Module(native) => Some(native),
            _ => None,
        }
    }
    fn user_ptr(&mut self, handle: EmacsValue) -> Done<(Value, &mut Native)> {
        let value = self.value(handle)?;
        if !matches!(self.native(value), Some(Native::UserPtr { .. })) {
            return Err(self.wrong_type("user-ptrp", value));
        }
        Ok((value, self.native_mut(value).expect("checked")))
    }
    fn function(&mut self, handle: EmacsValue) -> Done<&mut Function> {
        let value = self.value(handle)?;
        let Some(h) = function_handle(self.vm, value) else {
            return Err(self.wrong_type("module-function-p", value));
        };
        match self.native_mut(h) {
            Some(Native::Function(f)) => Ok(f),
            _ => unreachable!("function_handle checked"),
        }
    }
    fn vector(&mut self, handle: EmacsValue) -> Done<(Value, usize)> {
        let value = self.value(handle)?;
        match self.vm.object_if(value) {
            Some(Object::Vector(slots)) => Ok((value, slots.len())),
            _ => Err(self.wrong_type("vectorp", value)),
        }
    }
    /// emacs-module.c check_vec_index: (args-out-of-range VECTOR INDEX).
    fn index(&mut self, vector: Value, index: isize, size: usize) -> Done<usize> {
        if 0 <= index && (index as usize) < size {
            return Ok(index as usize);
        }
        let index = self.integer(index as i64);
        Err(self.signal("args-out-of-range", &[vector, index]))
    }
    fn string(&mut self, handle: EmacsValue) -> Done<Value> {
        let value = self.value(handle)?;
        if matches!(self.vm.object_if(value), Some(Object::String(_) | Object::RawString(_) | Object::Bytes(_))) {
            return Ok(value);
        }
        Err(self.wrong_type("stringp", value))
    }
}

/// VALUE as a local of the frame on top.
fn local(vm: &mut Vm, value: Value) -> EmacsValue {
    let roots = &mut vm.mutator.external_roots;
    roots.push(value);
    roots.len() << 1
}

fn resolve(vm: &Vm, handle: EmacsValue) -> Option<Value> {
    let index = (handle >> 1).checked_sub(1)?;
    if handle & 1 == 0 {
        // A local of this call's frame, or of a caller's still running.
        return vm.mutator.external_roots.get(index).copied();
    }
    let slot = |name: &str| vm.names.get(name).map(|&slot| vm.var(slot));
    let (globals, counts) = (slot(GLOBALS)?, slot(GLOBAL_COUNTS)?);
    match (vm.object_if(globals), vm.object_if(counts)) {
        (Some(Object::Vector(slots)), Some(Object::Vector(counts))) if counts.get(index)?.integer_value()? > 0 => slots.get(index).copied(),
        _ => None,
    }
}

fn set_exit(vm: &mut Vm, frame: &mut Frame, kind: c_int, a: Value, b: Value) {
    let (a, b) = (local(vm, a), local(vm, b));
    frame.exit = match kind {
        EXIT_SIGNAL => Exit::Signal(a, b),
        _ => Exit::Throw(a, b),
    };
}

/// The module function handle the closure VALUE captures, if it is one.
pub(crate) fn function_handle(vm: &Vm, value: Value) -> Option<Value> {
    let index = value.index_if(4)?;
    let closure = vm.closures.get(index)?;
    // H, bound in the closure's environment: a capture, or a cell's value.
    let captured = |c: Value| if c.tag_is(5) { c.index_if(5).and_then(|i| vm.cells.get(i)).copied() } else { Some(c) };
    closure.captures.iter().filter_map(|&c| captured(c)).find(|&h| matches!(vm.object_if(h), Some(Object::Module(native)) if matches!(&**native, Native::Function(f) if f.closure == value)))
}

/// Whether VALUE is a module function (data.c Fmodule_function_p).
pub(crate) fn is_function(vm: &Vm, value: Value) -> bool {
    function_handle(vm, value).is_some()
}

/// The module function VALUE's arity and interactive form.
pub(crate) fn function_facts(vm: &Vm, value: Value) -> Option<(isize, isize)> {
    let h = function_handle(vm, value)?;
    match vm.object_if(h) {
        Some(Object::Module(native)) => match &**native {
            Native::Function(f) => Some((f.min, f.max)),
            Native::UserPtr { .. } => None,
        },
        _ => None,
    }
}

/// Whether VALUE is a user pointer.
pub(crate) fn is_user_ptr(vm: &Vm, value: Value) -> bool {
    matches!(vm.object_if(value), Some(Object::Module(native)) if matches!(&**native, Native::UserPtr { .. }))
}

// The env's functions, in emacs-module.h's order.

unsafe extern "C" fn make_global_ref(env: *mut Env, handle: EmacsValue) -> EmacsValue {
    run(env, 0, |cx| {
        let value = cx.value(handle)?;
        let (globals, counts) = cx.globals();
        let read = |cx: &Cx<'_>, v: Value| match cx.vm.object_if(v) {
            Some(Object::Vector(slots)) => slots.clone(),
            _ => Vec::new(),
        };
        let (entries, counted) = (read(cx, globals), read(cx, counts));
        let count = |i: usize| counted.get(i).and_then(|v| v.integer_value()).unwrap_or(0);
        // GNU keys its global references on the object: one handle, counted.
        let (index, count) = match (0..counted.len()).find(|&i| count(i) > 0 && entries.get(i) == Some(&value)) {
            Some(i) => (i, count(i)),
            None => match (0..counted.len()).find(|&i| count(i) == 0) {
                Some(free) => (free, 0),
                // Growing replaces both vectors: the new slot is past the old.
                None => (cx.grow_globals(counted.len())?, 0),
            },
        };
        let (globals, counts) = cx.globals();
        let next = cx.integer(count + 1);
        let at = cx.integer(index as i64);
        cx.call_named("aset", &[globals, at, value])?;
        cx.call_named("aset", &[counts, at, next])?;
        Ok((index + 1) << 1 | 1)
    })
}

unsafe extern "C" fn free_global_ref(env: *mut Env, handle: EmacsValue) {
    run(env, (), |cx| {
        let Some(index) = (handle & 1 == 1).then(|| (handle >> 1).wrapping_sub(1)) else { return Ok(()) };
        let (globals, counts) = cx.globals();
        let count = match cx.vm.object_if(counts) {
            Some(Object::Vector(slots)) => slots.get(index).and_then(|n| n.integer_value()).unwrap_or(0),
            _ => 0,
        };
        if count == 0 {
            return Ok(());
        }
        let at = cx.integer(index as i64);
        let next = cx.integer(count - 1);
        cx.call_named("aset", &[counts, at, next])?;
        if count == 1 {
            cx.call_named("aset", &[globals, at, Value::NIL])?;
        }
        Ok(())
    })
}

unsafe extern "C" fn non_local_exit_check(env: *mut Env) -> c_int {
    match frame(env).exit {
        Exit::Return => EXIT_RETURN,
        Exit::Signal(..) => EXIT_SIGNAL,
        Exit::Throw(..) => EXIT_THROW,
    }
}

unsafe extern "C" fn non_local_exit_clear(env: *mut Env) {
    frame(env).exit = Exit::Return;
}

unsafe extern "C" fn non_local_exit_get(env: *mut Env, symbol: *mut EmacsValue, data: *mut EmacsValue) -> c_int {
    let frame = frame(env);
    let (kind, a, b) = match frame.exit {
        Exit::Return => return EXIT_RETURN,
        Exit::Signal(a, b) => (EXIT_SIGNAL, a, b),
        Exit::Throw(a, b) => (EXIT_THROW, a, b),
    };
    // SAFETY: the header declares both non-null.
    unsafe {
        *symbol = a;
        *data = b;
    }
    kind
}

unsafe extern "C" fn non_local_exit_signal(env: *mut Env, symbol: EmacsValue, data: EmacsValue) {
    exit_with(env, EXIT_SIGNAL, symbol, data);
}

unsafe extern "C" fn non_local_exit_throw(env: *mut Env, tag: EmacsValue, value: EmacsValue) {
    exit_with(env, EXIT_THROW, tag, value);
}

/// non_local_exit_signal and _throw: only when none is pending.
fn exit_with(env: *mut Env, kind: c_int, a: EmacsValue, b: EmacsValue) {
    let frame = frame(env);
    if !matches!(frame.exit, Exit::Return) {
        return;
    }
    // SAFETY: as in `run`.
    let vm = unsafe { &mut *frame.vm };
    let (Some(a), Some(b)) = (resolve(vm, a), resolve(vm, b)) else {
        let message = vm.make_lisp_string(b"invalid emacs_value".to_vec(), false);
        let error = vm.intern("error");
        let data = vm.list_value(&[message]);
        return set_exit(vm, frame, EXIT_SIGNAL, error, data);
    };
    set_exit(vm, frame, kind, a, b);
}

unsafe extern "C" fn make_function(env: *mut Env, min: isize, max: isize, code: Option<ModuleFn>, doc: *const c_char, data: *mut c_void) -> EmacsValue {
    run(env, 0, |cx| {
        let fixnum_max = (1i64 << 61) - 1;
        let ok = 0 <= min && if max < 0 { min as i64 <= fixnum_max && max == VARIADIC } else { min <= max && max as i64 <= fixnum_max };
        if !ok {
            let (a, b) = (cx.integer(min as i64), cx.integer(max as i64));
            return Err(cx.signal("invalid-arity", &[a, b]));
        }
        let Some(code) = code else { return Err(cx.error("make_function: null function")) };
        let doc = if doc.is_null() {
            Value::NIL
        } else {
            // SAFETY: a NUL-terminated string, the header's contract.
            let bytes = unsafe { CStr::from_ptr(doc) }.to_bytes().to_vec();
            decode_utf8(cx, &bytes)?
        };
        let native = Native::Function(Box::new(Function { code, data, min, max, finalizer: None, closure: Value::NIL }));
        let h = cx.vm.allocate_object(Object::Module(Box::new(native)));
        let hk = cx.local(h);
        let closure = make_closure(cx, h, doc)?;
        let h = cx.value(hk)?;
        if let Some(Native::Function(f)) = cx.native_mut(h) {
            f.closure = closure;
        }
        Ok(cx.local(closure))
    })
}

/// `(lambda (&rest args) (internal--module-call h args))` closed over H.
fn make_closure(cx: &mut Cx<'_>, h: Value, doc: Value) -> Done<Value> {
    let vm = &mut *cx.vm;
    let rest = vm.intern("&rest");
    let args = vm.intern("args");
    let params = vm.list_value(&[rest, args]);
    let call = vm.intern("internal--module-call");
    let hs = vm.intern("h");
    let form = vm.list_value(&[call, hs, args]);
    let body = vm.list_value(&[form]);
    let binding = vm.alloc_cons(hs, h);
    let environment = vm.list_value(&[binding]);
    let result = vm.interpreted_closure_values(crate::Primitive::MakeInterpretedClosure, vec![params, body, environment, doc]);
    result.map_err(|text| cx.error(&text))
}

unsafe extern "C" fn funcall(env: *mut Env, function: EmacsValue, nargs: isize, args: *mut EmacsValue) -> EmacsValue {
    run(env, 0, |cx| {
        let function = cx.value(function)?;
        let mut values = Vec::with_capacity(nargs.max(0) as usize);
        for i in 0..nargs.max(0) as usize {
            // SAFETY: NARGS values at ARGS, the header's contract.
            let handle = unsafe { *args.add(i) };
            values.push(cx.value(handle)?);
        }
        let result = cx.call(function, &values)?;
        Ok(cx.local(result))
    })
}

unsafe extern "C" fn intern(env: *mut Env, name: *const c_char) -> EmacsValue {
    run(env, 0, |cx| {
        // SAFETY: NUL-terminated, the header's contract.
        let bytes = unsafe { CStr::from_ptr(name) }.to_bytes().to_vec();
        // GNU's intern (const char *) names the symbol by the bytes, a
        // unibyte name when they are not ASCII.
        let name = cx.vm.make_lisp_string(bytes, false);
        let symbol = cx.call_named("intern", &[name])?;
        Ok(cx.local(symbol))
    })
}

unsafe extern "C" fn type_of(env: *mut Env, value: EmacsValue) -> EmacsValue {
    run(env, 0, |cx| {
        let value = cx.value(value)?;
        let kind = cx.call_named("type-of", &[value])?;
        Ok(cx.local(kind))
    })
}

unsafe extern "C" fn is_not_nil(env: *mut Env, value: EmacsValue) -> bool {
    run(env, false, |cx| Ok(cx.value(value)? != Value::NIL))
}

unsafe extern "C" fn eq(env: *mut Env, a: EmacsValue, b: EmacsValue) -> bool {
    run(env, false, |cx| {
        let (a, b) = (cx.value(a)?, cx.value(b)?);
        Ok(crate::prim::Leaf::new(cx.vm).eq(a, b))
    })
}

unsafe extern "C" fn extract_integer(env: *mut Env, value: EmacsValue) -> i64 {
    run(env, 0, |cx| {
        let value = cx.value(value)?;
        let Some(n) = cx.vm.bigint_value(value) else { return Err(cx.wrong_type("integerp", value)) };
        i64::try_from(n).map_err(|_| cx.signal("overflow-error", &[value]))
    })
}

unsafe extern "C" fn make_integer(env: *mut Env, n: i64) -> EmacsValue {
    run(env, 0, |cx| {
        let value = cx.integer(n);
        Ok(cx.local(value))
    })
}

unsafe extern "C" fn extract_float(env: *mut Env, value: EmacsValue) -> f64 {
    run(env, 0.0, |cx| {
        let value = cx.value(value)?;
        match cx.vm.object_if(value) {
            Some(Object::Float(f)) => Ok(*f),
            _ => Err(cx.wrong_type("floatp", value)),
        }
    })
}

unsafe extern "C" fn make_float(env: *mut Env, f: f64) -> EmacsValue {
    run(env, 0, |cx| {
        let value = cx.vm.allocate_float(f);
        Ok(cx.local(value))
    })
}

unsafe extern "C" fn copy_string_contents(env: *mut Env, value: EmacsValue, buffer: *mut c_char, length: *mut isize) -> bool {
    run(env, false, |cx| {
        let value = cx.string(value)?;
        let bytes = encode_utf8(cx, value)?;
        let required = bytes.len() as isize + 1;
        if buffer.is_null() {
            // SAFETY: LENGTH is non-null, the header's contract.
            unsafe { *length = required };
            return Ok(true);
        }
        // SAFETY: as above.
        let actual = unsafe { *length };
        if actual < required {
            unsafe { *length = required };
            let (a, r) = (cx.integer(actual as i64), cx.integer(required as i64));
            return Err(cx.signal("memory-buffer-too-small", &[a, r]));
        }
        // SAFETY: BUFFER holds ACTUAL >= REQUIRED bytes, the caller's word.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.cast::<u8>(), bytes.len());
            *buffer.add(bytes.len()) = 0;
            *length = required;
        }
        Ok(true)
    })
}

unsafe extern "C" fn make_string(env: *mut Env, text: *const c_char, length: isize) -> EmacsValue {
    run(env, 0, |cx| {
        if length < 0 {
            return Err(cx.signal("overflow-error", &[]));
        }
        // SAFETY: LENGTH bytes at TEXT, the header's contract.
        let bytes = unsafe { std::slice::from_raw_parts(text.cast::<u8>(), length as usize) }.to_vec();
        let value = decode_utf8(cx, &bytes)?;
        Ok(cx.local(value))
    })
}

unsafe extern "C" fn make_user_ptr(env: *mut Env, finalizer: Option<Finalizer>, ptr: *mut c_void) -> EmacsValue {
    run(env, 0, |cx| {
        let value = cx.vm.allocate_object(Object::Module(Box::new(Native::UserPtr { ptr, finalizer })));
        Ok(cx.local(value))
    })
}

unsafe extern "C" fn get_user_ptr(env: *mut Env, value: EmacsValue) -> *mut c_void {
    run(env, std::ptr::null_mut(), |cx| match cx.user_ptr(value)?.1 {
        Native::UserPtr { ptr, .. } => Ok(*ptr),
        Native::Function(_) => unreachable!("a user pointer"),
    })
}

unsafe extern "C" fn set_user_ptr(env: *mut Env, value: EmacsValue, new: *mut c_void) {
    run(env, (), |cx| {
        if let Native::UserPtr { ptr, .. } = cx.user_ptr(value)?.1 {
            *ptr = new;
        }
        Ok(())
    })
}

unsafe extern "C" fn get_user_finalizer(env: *mut Env, value: EmacsValue) -> Option<Finalizer> {
    run(env, None, |cx| match cx.user_ptr(value)?.1 {
        Native::UserPtr { finalizer, .. } => Ok(*finalizer),
        Native::Function(_) => unreachable!("a user pointer"),
    })
}

unsafe extern "C" fn set_user_finalizer(env: *mut Env, value: EmacsValue, new: Option<Finalizer>) {
    run(env, (), |cx| {
        if let Native::UserPtr { finalizer, .. } = cx.user_ptr(value)?.1 {
            *finalizer = new;
        }
        Ok(())
    })
}

unsafe extern "C" fn vec_get(env: *mut Env, vector: EmacsValue, index: isize) -> EmacsValue {
    run(env, 0, |cx| {
        let (vector, size) = cx.vector(vector)?;
        let index = cx.index(vector, index, size)?;
        let item = match cx.vm.object_if(vector) {
            Some(Object::Vector(slots)) => slots[index],
            _ => unreachable!("a vector"),
        };
        Ok(cx.local(item))
    })
}

unsafe extern "C" fn vec_set(env: *mut Env, vector: EmacsValue, index: isize, value: EmacsValue) {
    run(env, (), |cx| {
        let (vector, size) = cx.vector(vector)?;
        let index = cx.index(vector, index, size)?;
        let value = cx.value(value)?;
        let index = cx.integer(index as i64);
        cx.call_named("aset", &[vector, index, value])?;
        Ok(())
    })
}

unsafe extern "C" fn vec_size(env: *mut Env, vector: EmacsValue) -> isize {
    run(env, 0, |cx| Ok(cx.vector(vector)?.1 as isize))
}

unsafe extern "C" fn should_quit(env: *mut Env) -> bool {
    let frame = frame(env);
    // SAFETY: as in `run`.
    let vm = unsafe { &*frame.vm };
    let [_, inhibit, _] = vm.quit_variables();
    vm.quit_poll_due() && inhibit == Value::NIL
}

unsafe extern "C" fn process_input(env: *mut Env) -> c_int {
    run(env, 1, |cx| {
        if cx.vm.poll_quit().is_err() {
            let escape = cx.vm.mutator.propagated_escape.take();
            let quit = cx.vm.intern("quit");
            return Err(match escape {
                Some(crate::threaded::Escape::Throw(tag, value)) => Raised::Throw(tag, value),
                Some(crate::threaded::Escape::Signal(symbol, data)) => Raised::Signal(symbol, data),
                _ => Raised::Signal(quit, Value::NIL),
            });
        }
        Ok(0)
    })
}

unsafe extern "C" fn extract_time(env: *mut Env, value: EmacsValue) -> libc::timespec {
    let zero = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    run(env, zero, |cx| {
        let value = cx.value(value)?;
        let hz = cx.integer(1_000_000_000i64);
        let ticks = cx.call_named("time-convert", &[value, hz])?;
        let ticks = cx.vm.cons_pair(ticks).ok().and_then(|(ticks, _)| cx.vm.bigint_value(ticks));
        let Some(ticks) = ticks else { return Err(cx.error("time-convert failed")) };
        let billion = BigInt::from(1_000_000_000i64);
        let (seconds, nanoseconds) = num_integer::Integer::div_mod_floor(&ticks, &billion);
        let Ok(seconds) = i64::try_from(seconds) else { return Err(cx.signal("overflow-error", &[value])) };
        Ok(libc::timespec { tv_sec: seconds, tv_nsec: i64::try_from(nanoseconds).expect("below a billion") as _ })
    })
}

unsafe extern "C" fn make_time(env: *mut Env, time: libc::timespec) -> EmacsValue {
    run(env, 0, |cx| {
        let ticks = BigInt::from(time.tv_sec) * 1_000_000_000i64 + BigInt::from(time.tv_nsec as i64);
        // timespec_to_lisp: (TICKS . 1000000000).
        let ticks = cx.integer(ticks);
        let hz = cx.integer(1_000_000_000i64);
        let pair = cx.vm.alloc_cons(ticks, hz);
        Ok(cx.local(pair))
    })
}

const LIMB_BITS: u64 = usize::BITS as u64;

unsafe extern "C" fn extract_big_integer(env: *mut Env, value: EmacsValue, sign: *mut c_int, count: *mut isize, magnitude: *mut usize) -> bool {
    run(env, false, |cx| {
        let value = cx.value(value)?;
        let Some(n) = cx.vm.bigint_value(value) else { return Err(cx.wrong_type("integerp", value)) };
        if !sign.is_null() {
            // SAFETY: a non-null out parameter.
            unsafe { *sign = match n.sign() { Sign::Minus => -1, Sign::NoSign => 0, Sign::Plus => 1 } };
        }
        if n.sign() == Sign::NoSign {
            // SAFETY: COUNT is non-null, the header's contract.
            unsafe { *count = 0 };
            return Ok(true);
        }
        let limbs: Vec<usize> = n.magnitude().iter_u64_digits().map(|d| d as usize).collect();
        debug_assert_eq!(LIMB_BITS, 64);
        let required = limbs.len() as isize;
        if magnitude.is_null() {
            unsafe { *count = required };
            return Ok(true);
        }
        let actual = unsafe { *count };
        if actual < required {
            unsafe { *count = required };
            let (a, r) = (cx.integer(actual as i64), cx.integer(required as i64));
            return Err(cx.signal("memory-buffer-too-small", &[a, r]));
        }
        // SAFETY: MAGNITUDE holds ACTUAL >= REQUIRED limbs, the caller's word.
        unsafe {
            std::ptr::copy_nonoverlapping(limbs.as_ptr(), magnitude, limbs.len());
            *count = required;
        }
        Ok(true)
    })
}

unsafe extern "C" fn make_big_integer(env: *mut Env, sign: c_int, count: isize, magnitude: *const usize) -> EmacsValue {
    run(env, 0, |cx| {
        if sign == 0 {
            return Ok(cx.local(Value::fixnum(0).expect("0")));
        }
        if count < 0 {
            return Err(cx.signal("overflow-error", &[]));
        }
        // SAFETY: COUNT limbs at MAGNITUDE, the header's contract.
        let limbs = unsafe { std::slice::from_raw_parts(magnitude, count as usize) };
        let digits: Vec<u64> = limbs.iter().map(|&l| l as u64).collect();
        let n = BigInt::from_biguint(if sign < 0 { Sign::Minus } else { Sign::Plus }, num_bigint::BigUint::from_slice(&digits.iter().flat_map(|d| [*d as u32, (*d >> 32) as u32]).collect::<Vec<_>>()));
        let value = cx.integer(n);
        Ok(cx.local(value))
    })
}

unsafe extern "C" fn get_function_finalizer(env: *mut Env, value: EmacsValue) -> Option<Finalizer> {
    run(env, None, |cx| Ok(cx.function(value)?.finalizer))
}

unsafe extern "C" fn set_function_finalizer(env: *mut Env, value: EmacsValue, finalizer: Option<Finalizer>) {
    run(env, (), |cx| {
        cx.function(value)?.finalizer = finalizer;
        Ok(())
    })
}

unsafe extern "C" fn open_channel(env: *mut Env, process: EmacsValue) -> c_int {
    run(env, -1, |cx| {
        let process = cx.value(process)?;
        if cx.vm.object_if(process).is_none_or(|o| !matches!(o, Object::Process(_))) {
            return Err(cx.wrong_type("processp", process));
        }
        let message = cx.vm.make_lisp_string(b"open_channel: pipe processes are not supported by neomacs modules".to_vec(), false);
        Err(cx.signal("error", &[message, process]))
    })
}

unsafe extern "C" fn make_interactive(env: *mut Env, function: EmacsValue, spec: EmacsValue) {
    run(env, (), |cx| {
        let spec = cx.value(spec)?;
        let closure = cx.function(function)?.closure;
        // A closure's interactive spec lives in the VM's table, which
        // `interactive-form', `commandp' and `call-interactively' read.
        cx.vm.register_interactive_spec(closure, spec, Value::NIL).map_err(|text| cx.error(&text))
    })
}

unsafe extern "C" fn make_unibyte_string(env: *mut Env, text: *const c_char, length: isize) -> EmacsValue {
    run(env, 0, |cx| {
        if length < 0 {
            return Err(cx.signal("overflow-error", &[]));
        }
        // SAFETY: LENGTH bytes at TEXT.
        let bytes = unsafe { std::slice::from_raw_parts(text.cast::<u8>(), length as usize) }.to_vec();
        let value = cx.vm.make_lisp_string(bytes, false);
        Ok(cx.local(value))
    })
}

/// BYTES, UTF-8 from a module, as a multibyte string; bytes that are not
/// UTF-8 signal (wrong-type-argument utf-8-string-p DECODED), DECODED their
/// text with each stray byte raw (emacs-module.c module_decode_utf_8).
fn decode_utf8(cx: &mut Cx<'_>, bytes: &[u8]) -> Done<Value> {
    if std::str::from_utf8(bytes).is_ok() {
        return Ok(cx.vm.make_lisp_string(bytes.to_vec(), true));
    }
    let raw = cx.vm.make_lisp_string(bytes.to_vec(), false);
    let coding = cx.vm.intern("utf-8-unix");
    let decoded = cx.call_named("decode-coding-string", &[raw, coding])?;
    Err(cx.wrong_type("utf-8-string-p", decoded))
}

/// STRING's text as UTF-8 for a module.
fn encode_utf8(cx: &mut Cx<'_>, string: Value) -> Done<Vec<u8>> {
    let multibyte = match cx.vm.object_if(string) {
        Some(Object::String(_)) => true,
        Some(Object::RawString(s)) => s.is_multibyte(),
        _ => false,
    };
    let bytes = crate::prim::Leaf::new(cx.vm).string_bytes(string).map_err(|f| cx.fault(f))?;
    // A raw byte (unibyte past ASCII, or multibyte's internal C0/C1
    // sequence) is no Unicode text: GNU 31 refuses it.
    let raw = if multibyte { bytes.iter().any(|&b| b == 0xC0 || b == 0xC1) } else { !bytes.is_ascii() };
    if raw {
        return Err(cx.wrong_type("unicode-string-p", string));
    }
    Ok(bytes)
}

/// `internal--module-call`: the module function H, a closure's, on ARGS.
pub(crate) fn call(vm: &mut Vm, h: Value, args: Value) -> std::result::Result<Value, Fault> {
    let (code, data, min, max, closure) = match vm.object_if(h) {
        Some(Object::Module(native)) => match &**native {
            Native::Function(f) => (f.code, f.data, f.min, f.max, f.closure),
            Native::UserPtr { .. } => return Err(Fault::Wrong("module-function-p", h)),
        },
        _ => return Err(Fault::Wrong("module-function-p", h)),
    };
    let args = vm.list_values(args).map_err(Fault::Error)?;
    let n = args.len() as isize;
    if n < min || (max >= 0 && n > max) {
        return Err(Fault::WrongNumberOfArguments(closure, Value::fixnum(n as i64).expect("an argument count")));
    }
    let block = take_block(vm);
    let mut handles: Vec<EmacsValue> = args.iter().map(|&v| local(vm, v)).collect();
    // UNSAFE(calls a module's C function through the emacs-module.h ABI)
    // SAFETY: CODE came from make_function with this signature; the env and
    // the argument handles live for the call.
    let result = unsafe { code(&mut (*block).env, n, handles.as_mut_ptr(), data) };
    finish(vm, block, Some(result))
}

/// The end of a module call or init in BLOCK: its value, or its pending
/// exit raised (funcall_module / module_signal_or_throw). The quit flag
/// first, so a quit is not lost under another exit.
fn finish(vm: &mut Vm, block: *mut Block, result: Option<EmacsValue>) -> std::result::Result<Value, Fault> {
    // SAFETY: BLOCK is this call's, from `take_block`.
    let frame = unsafe { &mut (*block).frame };
    let base = frame.base;
    let outcome = if vm.poll_quit().is_err() {
        Err(Fault::Escape)
    } else {
        match frame.exit {
            Exit::Return => match result {
                None => Ok(Value::TRUE),
                Some(result) => resolve(vm, result).ok_or_else(|| Fault::Error("a module function returned an invalid emacs_value".into())),
            },
            Exit::Signal(a, b) => {
                let (a, b) = (resolve(vm, a).unwrap_or(Value::NIL), resolve(vm, b).unwrap_or(Value::NIL));
                Err(Fault::Signal(a, b))
            }
            Exit::Throw(a, b) => {
                let (a, b) = (resolve(vm, a).unwrap_or(Value::NIL), resolve(vm, b).unwrap_or(Value::NIL));
                vm.mutator.propagated_escape = Some(crate::threaded::Escape::Throw(a, b));
                vm.mutator.propagated_escape_hooked = false;
                Err(Fault::Escape)
            }
        }
    };
    vm.mutator.external_roots.truncate(base);
    give_block(block);
    outcome
}

unsafe extern "C" fn get_environment(runtime: *mut Runtime) -> *mut Env {
    // SAFETY: the runtime `load` made, valid during the init it is given to.
    unsafe { &mut (*(*runtime).private).env }
}

/// The libraries modules came from, kept open for the process's life, as
/// GNU never closes one.
fn open(path: &[u8]) -> std::result::Result<&'static libloading::os::unix::Library, String> {
    use std::os::unix::ffi::OsStrExt;
    // UNSAFE(dlopen runs the library's initializers)
    // SAFETY: Lisp asked for this module to be loaded.
    let library = unsafe { libloading::os::unix::Library::open(Some(std::ffi::OsStr::from_bytes(path)), libloading::os::unix::RTLD_LAZY | libloading::os::unix::RTLD_GLOBAL) };
    library.map(|l| &*Box::leak(Box::new(l))).map_err(|e| e.to_string())
}

/// `module-load` (emacs-module.c Fmodule_load).
pub(crate) fn load(vm: &mut Vm, file: Value) -> std::result::Result<Value, Fault> {
    let path = crate::prim::Leaf::new(vm).string_bytes(file)?;
    let condition = |vm: &mut Vm, name: &str, data: &[Value]| {
        let symbol = vm.intern(name);
        Fault::Signal(symbol, vm.list_value(data))
    };
    let library = match open(&path) {
        Ok(library) => library,
        Err(text) => {
            let text = vm.make_lisp_string(text.into_bytes(), true);
            return Err(condition(vm, "module-open-failed", &[file, text]));
        }
    };
    // UNSAFE(dlsym)
    // SAFETY: both are read as addresses only, then INIT called with GNU's signature.
    let gpl = unsafe { library.get::<*mut c_void>(b"plugin_is_GPL_compatible") };
    if gpl.is_err() {
        return Err(condition(vm, "module-not-gpl-compatible", &[file]));
    }
    let Ok(init) = (unsafe { library.get::<InitFn>(b"emacs_module_init") }) else {
        return Err(condition(vm, "missing-module-init-function", &[file]));
    };
    let init: InitFn = *init;
    let block = take_block(vm);
    let mut runtime = Runtime { size: size_of::<Runtime>() as isize, private: block, get_environment };
    // UNSAFE(runs the module's init)
    // SAFETY: GNU's ABI: the runtime and its env live for the call.
    let status = unsafe { init(&mut runtime) };
    // module_init's quit first, then its return value, then its exit.
    if vm.poll_quit().is_err() {
        let _ = finish(vm, block, None);
        return Err(Fault::Escape);
    }
    if status != 0 {
        let _ = finish(vm, block, None);
        let status = vm.bigint(BigInt::from(status));
        return Err(condition(vm, "module-init-failed", &[file, status]));
    }
    finish(vm, block, None)
}
