//! The SQLite library behind GNU sqlite.c's primitives. This module is the
//! only unsafe boundary: `prim/leaf/sqlite.rs` and `prims/sqlite.rs` use the
//! safe types below. SQLite is linked from the bundled amalgamation, so no
//! system library is required.
//!
//! Why raw libsqlite3-sys and not rusqlite (in Cargo.lock for romacs-mail):
//! a Lisp sqlite object lives in the shared arena, so `Connection` and
//! `Statement` must be `Send + Sync`, and a statement must own its
//! database (`Arc<Connection>`) to outlive the Lisp call that prepared it.
//! rusqlite's `Connection` is `Send` only (a `RefCell` inside), and its
//! `Statement<'conn>` borrows the connection, so holding one would take a
//! self-referential struct, which is more unsafe, not less. Nor does it
//! reach what the quit watch needs: the database's mutex held across a
//! batch (`sqlite3_db_mutex`) and the busy flag of the one statement the
//! progress handler watches (`sqlite3_stmt_busy`).
use crate::quit::{NativeStop, Stopped};
use libsqlite3_sys as ffi;
use std::ffi::{CStr, c_int, c_void};
use std::sync::Arc;

/// The database's virtual machine instructions between two asks of a quit
/// probe: a few microseconds.
const PROGRESS_STEPS: c_int = 1000;

#[cfg(test)]
thread_local! {
    /// The instructions between two asks, which a test sets to place an ask
    /// at a chosen instruction of a statement.
    pub(crate) static PROGRESS_PERIOD: std::cell::Cell<c_int> = const { std::cell::Cell::new(PROGRESS_STEPS) };
}
#[cfg(test)]
fn progress_period() -> c_int {
    PROGRESS_PERIOD.with(std::cell::Cell::get)
}
#[cfg(not(test))]
fn progress_period() -> c_int {
    PROGRESS_STEPS
}

/// What the progress handler asks: STOP, while STATEMENT runs (null: none
/// does, as while a batch prepares its next); and whether it said to stop.
struct Watch<'a> {
    stop: &'a crate::quit::NativeStop,
    // CELL(Plain): the active sqlite3_step, null between calls.
    statement: std::cell::Cell<*mut ffi::sqlite3_stmt>,
    // CELL(Plain): set by the handler when it asks SQLite to stop.
    stopped: std::cell::Cell<bool>,
}

impl Watch<'_> {
    /// A recovered nested interrupt belongs to this step only. An SQL
    /// function can return SQLITE_INTERRUPT itself in a later step.
    fn step(&self, statement: &mut Statement) -> Step {
        self.stopped.set(false);
        self.statement.set(statement.raw());
        let outcome = statement.step_unwatched();
        self.statement.set(std::ptr::null_mut());
        match outcome {
            Step::Error(code) if self.stopped.get() && interrupted(code) => Step::Stopped,
            step => step,
        }
    }
}

/// A database's mutex, held until dropped, as `sqlite3_exec` holds it for a
/// batch: each call inside only enters it again (the mutex is recursive).
/// Held too while an error is read: its message lives only until the
/// database's next call, which another thread could make.
struct Held(*mut ffi::sqlite3_mutex);
impl Held {
    fn enter(db: *mut ffi::sqlite3) -> Self {
        // UNSAFE(this module is libsqlite3-sys's one boundary: the mutex is the library's)
        // SAFETY: DB is open; a null mutex (no threading) is entered as a no-op.
        Self(unsafe {
            let mutex = ffi::sqlite3_db_mutex(db);
            ffi::sqlite3_mutex_enter(mutex);
            mutex
        })
    }

    fn enter_quittable(db: *mut ffi::sqlite3, stop: &NativeStop) -> Result<Self, Stopped> {
        if !stop.armed() {
            return Ok(Self::enter(db));
        }
        // UNSAFE(this module is libsqlite3-sys's one boundary: the mutex is SQLite's)
        // SAFETY: DB stays open; try enters the mutex only on success.
        unsafe {
            let mutex = ffi::sqlite3_db_mutex(db);
            loop {
                if stop.due() { return Err(Stopped); }
                if ffi::sqlite3_mutex_try(mutex) == ffi::SQLITE_OK {
                    return Ok(Self(mutex));
                }
                std::thread::sleep(crate::quit::QUIT_SLICE);
            }
        }
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        // UNSAFE(this module is libsqlite3-sys's one boundary: the mutex is the library's)
        // SAFETY: this guard holds an acquisition by this thread.
        unsafe { ffi::sqlite3_mutex_leave(self.0) };
    }
}

/// BODY with DB's progress handler asking STOP every [`PROGRESS_STEPS`]
/// virtual machine instructions, when its probe is armed. Once the probe
/// says to stop, the step running ends with `SQLITE_INTERRUPT`, which rolls
/// the statement back (and, for a write inside an explicit transaction, the
/// transaction), as `sqlite3_interrupt` does. Once the statement has halted,
/// its work is done, committed in autocommit mode, so the probe is not
/// asked: a stop there would report a quit with the write kept. The press
/// then waits for the caller's next poll.
fn watching<T>(db: *mut ffi::sqlite3, stop: &crate::quit::NativeStop, body: impl FnOnce(&Watch) -> T) -> T {
    /// Removes the handler, however BODY ends, before the watch's borrow does.
    struct Installed(*mut ffi::sqlite3);
    impl Drop for Installed {
        fn drop(&mut self) {
            // UNSAFE(this module is libsqlite3-sys's one boundary: rusqlite's safe handler needs its own Connection)
            // SAFETY: the database is open; removing the handler takes no argument.
            unsafe { ffi::sqlite3_progress_handler(self.0, 0, None, std::ptr::null_mut()) };
        }
    }
    extern "C" fn progress(watch: *mut c_void) -> c_int {
        // UNSAFE(SQLite hands the handler its argument back as a raw pointer)
        // SAFETY: the argument is the watch `watching` borrows for as long as
        // the handler is installed (`Installed` removes it first).
        let watch = unsafe { &*watch.cast::<Watch>() };
        let statement = watch.statement.get();
        // UNSAFE(this module is libsqlite3-sys's one boundary: the statement's state is SQLite's)
        // SAFETY: a watched statement is live: its watch is cleared before it
        // is finalized; sqlite3_stmt_busy only reads it.
        let running = !statement.is_null() && unsafe { ffi::sqlite3_stmt_busy(statement) } != 0;
        let stop = running && watch.stop.due();
        if stop { watch.stopped.set(true); }
        c_int::from(stop)
    }
    // The handler belongs to the connection. Its argument is borrowed on
    // this thread until removal; other threads can enter only afterward.
    let _held = Held::enter(db);
    let watch = Watch { stop, statement: std::cell::Cell::default(), stopped: std::cell::Cell::default() };
    if !stop.armed() { return body(&watch); }
    // UNSAFE(this module is libsqlite3-sys's one boundary: rusqlite's safe handler needs its own Connection)
    // SAFETY: the database is open; WATCH outlives the installation, which
    // `Installed` ends before this function returns or unwinds.
    unsafe { ffi::sqlite3_progress_handler(db, progress_period(), Some(progress), std::ptr::from_ref(&watch).cast_mut().cast()) };
    let installed = Installed(db);
    let out = body(&watch);
    drop(installed);
    out
}

/// An open database. Each statement holds it, so `sqlite3_close` runs once
/// the database object and every statement prepared on it have gone.
pub(crate) struct Connection {
    db: *mut ffi::sqlite3,
}
// UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
// SAFETY: databases are opened SQLITE_OPEN_FULLMUTEX (serialized mode), so
// the handle may be used, and closed, from any thread.
unsafe impl Send for Connection {}
// UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
// SAFETY: serialized mode: every SQLite call takes the database's mutex
// itself, so calls through `&Connection` from several threads are safe. The
// error state outlives the call that set it: the message lives only until
// the database's next call, and sqlite3_extended_errcode reads without the
// mutex. Every read of it (`errmsg`, `prepare_next`, `Statement::bind`)
// holds `Held` from the call that failed, or at least through the copy.
unsafe impl Sync for Connection {}
impl Drop for Connection {
    fn drop(&mut self) {
        // UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
        // SAFETY: `db` came from sqlite3_open_v2 (or is null, a no-op) and is
        // closed only here.
        unsafe { ffi::sqlite3_close(self.db) };
    }
}

/// A prepared statement, finalized when dropped.
pub(crate) struct Statement {
    /// The prepared statement, null for SQL that prepared to nothing. Set
    /// once, at prepare; finalized only on drop, while `connection` keeps the
    /// database open. In an atomic pointer to be `Send` and `Sync` with no
    /// unsafe impl, which holds because a shared borrow reaches nothing of
    /// the statement but the pointer's value (`raw`, `address`): every call
    /// into SQLite with it takes `&mut self` (step, bind, reset, a row's or
    /// the column names' copy, the read-only flags, the step count), so
    /// SQLite's pointers into the statement live only while no other thread
    /// can touch it. The database itself is serialized (SQLITE_OPEN_FULLMUTEX).
    stmt: std::sync::atomic::AtomicPtr<ffi::sqlite3_stmt>,
    connection: Arc<Connection>,
}
// A handle in the arena is read through a shared borrow from other threads.
const _: fn() = || { fn shared<T: Send + Sync>() {} shared::<Statement>(); shared::<Handle>(); };
impl Drop for Statement {
    fn drop(&mut self) {
        // UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
        // SAFETY: `stmt` came from sqlite3_prepare_v2 and is finalized only here.
        unsafe { ffi::sqlite3_finalize(self.raw()) };
    }
}

/// A value bound to a `?` parameter.
pub(crate) enum Bind {
    Text(Vec<u8>),
    Blob(Vec<u8>),
    Integer(i64),
    Float(f64),
    Null,
}

/// A result column's value.
pub(crate) enum Column {
    Integer(i64),
    Float(f64),
    Text(Vec<u8>),
    Blob(Vec<u8>),
    Null,
}

/// What `sqlite3_step` reported.
pub(crate) enum Step {
    Row,
    Done,
    /// The progress handler asked to stop, and the library interrupted the
    /// statement, rolling it back: the quit's, and only this is.
    Stopped,
    /// Any other result code.
    Error(c_int),
}

/// sqlite_prepare_errdata: (ERRSTR ERRMSG CODE EXTENDED-CODE).
pub(crate) struct PrepareError {
    pub errstr: String,
    pub errmsg: Option<String>,
    pub code: i64,
    pub extended: i64,
}

fn text(pointer: *const std::ffi::c_char) -> Option<String> {
    // UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
    // SAFETY: SQLite returns NUL-terminated strings valid until the next call.
    (!pointer.is_null()).then(|| unsafe { CStr::from_ptr(pointer) }.to_string_lossy().into_owned())
}

pub(crate) const BUSY: c_int = ffi::SQLITE_BUSY;
/// `SQLITE_INTERRUPT`, as a stop the caller did not quit for is signaled.
pub(crate) const INTERRUPT: c_int = ffi::SQLITE_INTERRUPT;
/// Whether result CODE is `SQLITE_INTERRUPT`, which only the progress
/// handler's own stop makes a quit (`Watch::step`).
fn interrupted(code: c_int) -> bool {
    code & 0xff == ffi::SQLITE_INTERRUPT
}
/// The most memory the library has had in use since the last ask, which resets it
/// (`SQLITE_STATUS_MEMORY_USED`).
#[cfg(test)]
pub(crate) fn memory_highwater() -> i64 {
    let (mut current, mut highest) = (0, 0);
    // UNSAFE(this module is libsqlite3-sys's one boundary: the counter is SQLite's)
    // SAFETY: both pointers are to live locals; the call only writes them.
    unsafe { ffi::sqlite3_status64(ffi::SQLITE_STATUS_MEMORY_USED, &raw mut current, &raw mut highest, 1) };
    highest
}
pub(crate) const LOCKED: c_int = ffi::SQLITE_LOCKED;

pub(crate) fn version() -> String {
    // UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
    // SAFETY: sqlite3_libversion returns a static string.
    text(unsafe { ffi::sqlite3_libversion() }).unwrap_or_default()
}

impl Connection {
    /// sqlite3_open_v2 of NAME (UTF-8 file name or `:memory:N`); None on failure.
    pub(crate) fn open(name: &[u8], readonly: bool, uri: bool, memory: bool) -> Option<Arc<Self>> {
        let mut flags = if readonly { ffi::SQLITE_OPEN_READONLY } else { ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_READWRITE };
        flags |= ffi::SQLITE_OPEN_FULLMUTEX;
        if uri { flags |= ffi::SQLITE_OPEN_URI; }
        if memory { flags |= ffi::SQLITE_OPEN_MEMORY; }
        let name = std::ffi::CString::new(name).ok()?;
        let mut db = std::ptr::null_mut();
        // UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
        // SAFETY: `name` is NUL-terminated and `db` receives the handle.
        let result = unsafe { ffi::sqlite3_open_v2(name.as_ptr(), &mut db, flags, std::ptr::null()) };
        // A failed open may still return a handle, which closing frees.
        let connection = Self { db };
        (result == ffi::SQLITE_OK).then(|| Arc::new(connection))
    }
    pub(crate) fn address(&self) -> usize {
        self.db as usize
    }
    /// The database's latest error message, copied under its mutex.
    pub(crate) fn errmsg(&self) -> String {
        let _held = Held::enter(self.db);
        // UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
        // SAFETY: `db` is open; `_held` keeps other threads' calls, which
        // could free the message, out until `text` has copied it.
        text(unsafe { ffi::sqlite3_errmsg(self.db) }).unwrap_or_default()
    }
    pub(crate) fn changes(&self) -> i64 {
        // UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
        // SAFETY: `db` is open.
        i64::from(unsafe { ffi::sqlite3_changes(self.db) })
    }
    /// The statements of SQL up to its first NUL in turn, each stepped to
    /// its end with STOP asked as it runs (`Statement::step`), as
    /// `sqlite3_exec` runs them without a callback: `Done`, or how the first
    /// that failed ended. The batch is one buffer ended by a NUL, each
    /// statement prepared from where the last one ended past the blanks
    /// `sqlite3_exec` skips, so the library copies none of it (a prepare
    /// given a length with no NUL copies the rest). Each statement commits
    /// as it ends, as in `sqlite3_exec`: a later one's failure or stop
    /// leaves the earlier ones done.
    pub(crate) fn exec(self: &Arc<Self>, sql: &[u8], stop: &crate::quit::NativeStop) -> Step {
        let mut batch = sql.split(|&b| b == 0).next().unwrap_or_default().to_vec();
        batch.push(0);
        watching(self.db, stop, |watch| {
            let mut rest = &batch[..];
            // Up to the NUL, which stays at the end of REST.
            while rest.len() > 1 {
                let (mut statement, used) = match self.prepare_next(rest, -1) {
                    Ok(prepared) => prepared,
                    Err(e) => return Step::Error(c_int::try_from(e.code).unwrap_or(ffi::SQLITE_ERROR)),
                };
                let used = used.min(rest.len() - 1);
                // A prepare that consumed nothing leaves nothing it could run.
                if used == 0 { break; }
                rest = &rest[used..];
                // Only blanks or a comment: nothing to run.
                if statement.raw().is_null() { continue; }
                let outcome = loop {
                    match watch.step(&mut statement) {
                        Step::Row => {}
                        outcome => break outcome,
                    }
                };
                drop(statement);
                if !matches!(outcome, Step::Done) { return outcome; }
                // sqlite3_exec's sqlite3Isspace, vertical tab included.
                let blanks = rest.iter().take_while(|b| b" \t\n\x0b\x0c\r".contains(b)).count();
                rest = &rest[blanks..];
            }
            Step::Done
        })
    }
    /// Defines the SQL function `interrupt_itself()`, which fails with
    /// `SQLITE_INTERRUPT` as a loaded function may, though no handler asked.
    #[cfg(test)]
    pub(crate) fn define_interrupt_itself(&self) {
        extern "C" fn interrupt_itself(context: *mut ffi::sqlite3_context, _: c_int, _: *mut *mut ffi::sqlite3_value) {
            // UNSAFE(this module is libsqlite3-sys's one boundary: a test's SQL function)
            // SAFETY: SQLite passes the live context of this call.
            unsafe { ffi::sqlite3_result_error_code(context, ffi::SQLITE_INTERRUPT) };
        }
        // UNSAFE(this module is libsqlite3-sys's one boundary: a test's SQL function)
        // SAFETY: `db` is open; the name is NUL-terminated; no user data.
        let code = unsafe {
            ffi::sqlite3_create_function_v2(self.db, c"interrupt_itself".as_ptr(), 0, ffi::SQLITE_UTF8, std::ptr::null_mut(),
                                            Some(interrupt_itself), None, None, None)
        };
        assert_eq!(code, ffi::SQLITE_OK);
    }
    /// Defines the SQL function `recover_nested()`, which runs a long query
    /// on its own connection and recovers from whatever ends it, as a loaded
    /// function may: a stop the progress handler asks for there ends only the
    /// nested query, and the function returns its result code.
    #[cfg(test)]
    pub(crate) fn define_recover_nested(&self) {
        extern "C" fn recover_nested(context: *mut ffi::sqlite3_context, _: c_int, _: *mut *mut ffi::sqlite3_value) {
            let sql = c"WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM c WHERE i<200000) SELECT count(*) FROM c";
            // UNSAFE(this module is libsqlite3-sys's one boundary: a test's SQL function)
            // SAFETY: SQLite passes the live context of this call; the nested
            // statement is prepared, stepped and finalized on its connection.
            unsafe {
                let db = ffi::sqlite3_context_db_handle(context);
                let mut nested = std::ptr::null_mut();
                ffi::sqlite3_prepare_v2(db, sql.as_ptr(), -1, std::ptr::from_mut(&mut nested), std::ptr::null_mut());
                let code = ffi::sqlite3_step(nested);
                ffi::sqlite3_finalize(nested);
                ffi::sqlite3_result_int(context, code);
            }
        }
        // UNSAFE(this module is libsqlite3-sys's one boundary: a test's SQL function)
        // SAFETY: `db` is open; the name is NUL-terminated; no user data.
        let code = unsafe {
            ffi::sqlite3_create_function_v2(self.db, c"recover_nested".as_ptr(), 0, ffi::SQLITE_UTF8, std::ptr::null_mut(),
                                            Some(recover_nested), None, None, None)
        };
        assert_eq!(code, ffi::SQLITE_OK);
    }
    /// `sqlite3_prepare_v2` of the first statement in SQL.
    pub(crate) fn prepare(self: &Arc<Self>, sql: &[u8]) -> Result<Statement, PrepareError> {
        let length = c_int::try_from(sql.len()).unwrap_or(c_int::MAX);
        self.prepare_next(sql, length).map(|(statement, _)| statement)
    }
    /// `sqlite3_prepare_v2` of the first statement in SQL, read for LENGTH
    /// bytes (or, with -1, to its NUL), and the bytes of SQL it used. An
    /// EXPLAIN writes nothing, whatever it explains.
    /// Prepare stays synchronous over the SQL and schema. SQLite's
    /// connection-wide progress callback cannot attribute a stop to the
    /// right operation when preparation reenters SQLite.
    fn prepare_next(self: &Arc<Self>, sql: &[u8], length: c_int) -> Result<(Statement, usize), PrepareError> {
        let mut stmt = std::ptr::null_mut();
        let mut tail = std::ptr::null();
        // From the prepare through the error's copy: the error is this prepare's.
        let _held = Held::enter(self.db);
        // UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
        // SAFETY: `db` is open; SQL is read for LENGTH bytes or, with -1, up
        // to the NUL it then ends with (`exec`), and TAIL is left within them.
        let code = unsafe { ffi::sqlite3_prepare_v2(self.db, sql.as_ptr().cast(), length, &mut stmt, std::ptr::from_mut(&mut tail)) };
        // On an error the library leaves STMT null: nothing to finalize.
        if code != ffi::SQLITE_OK {
            // UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
            // SAFETY: `db` is open; errstr takes any code and returns a static
            // string or null; errmsg's lives until the database's next call,
            // which `_held` keeps other threads from making before `text`
            // copies it, and extended_errcode reads under `_held` too.
            let (errstr, errmsg, extended) = unsafe {
                (ffi::sqlite3_errstr(code), ffi::sqlite3_errmsg(self.db), ffi::sqlite3_extended_errcode(self.db))
            };
            return Err(PrepareError {
                errstr: text(errstr).unwrap_or_default(),
                errmsg: text(errmsg),
                code: i64::from(code),
                extended: i64::from(extended),
            });
        }
        // SQLite left TAIL within SQL, at or past its start.
        let used = tail.addr().saturating_sub(sql.as_ptr().addr()).min(sql.len());
        Ok((Statement { stmt: std::sync::atomic::AtomicPtr::new(stmt), connection: self.clone() }, used))
    }
}

impl Statement {
    /// The prepared statement's pointer.
    #[inline]
    fn raw(&self) -> *mut ffi::sqlite3_stmt {
        self.stmt.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Whether the statement writes nothing (`sqlite3_stmt_readonly`), or
    /// only explains one that would (`sqlite3_stmt_isexplain`). A writing
    /// statement (INSERT ... RETURNING) quits only through the library's own
    /// interrupt, which rolls it back, never between its rows, where
    /// finalizing it would commit its write.
    pub(crate) fn readonly(&mut self) -> bool {
        // UNSAFE(this module is libsqlite3-sys's one boundary: the statement's flags are SQLite's)
        // SAFETY: `stmt` is a live statement, or null for blank SQL, which
        // both calls answer for; they only read it.
        unsafe { ffi::sqlite3_stmt_readonly(self.raw()) != 0 || ffi::sqlite3_stmt_isexplain(self.raw()) != 0 }
    }
    pub(crate) fn address(&self) -> usize {
        self.raw() as usize
    }
    pub(crate) fn connection(&self) -> &Arc<Connection> {
        &self.connection
    }
    pub(crate) fn reset(&mut self) {
        // UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
        // SAFETY: `stmt` is a live statement.
        unsafe { ffi::sqlite3_reset(self.raw()) };
    }
    /// Bind VALUE to parameter INDEX (from 1); the database's message when
    /// SQLite refuses it.
    pub(crate) fn bind(&mut self, index: usize, value: &Bind) -> Result<(), String> {
        let index = c_int::try_from(index).unwrap_or(c_int::MAX);
        // Through the message's copy: the error is this bind's.
        let _held = Held::enter(self.connection.db);
        // UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
        // SAFETY: `stmt` is a live statement; text and blob buffers are read
        // for their exact 64-bit lengths and copied (SQLITE_TRANSIENT) before
        // the call returns.
        let result = unsafe {
            match value {
                Bind::Text(bytes) => ffi::sqlite3_bind_text64(self.raw(), index, bytes.as_ptr().cast(), bytes.len() as u64, ffi::SQLITE_TRANSIENT(), ffi::SQLITE_UTF8 as u8),
                Bind::Blob(bytes) => ffi::sqlite3_bind_blob64(self.raw(), index, bytes.as_ptr().cast(), bytes.len() as u64, ffi::SQLITE_TRANSIENT()),
                Bind::Integer(n) => ffi::sqlite3_bind_int64(self.raw(), index, *n),
                Bind::Float(x) => ffi::sqlite3_bind_double(self.raw(), index, *x),
                Bind::Null => ffi::sqlite3_bind_null(self.raw(), index),
            }
        };
        if result == ffi::SQLITE_OK { Ok(()) } else { Err(self.connection.errmsg()) }
    }
    /// `sqlite3_step`, with STOP asked as the statement runs (`watching`).
    pub(crate) fn step(&mut self, stop: &crate::quit::NativeStop) -> Step {
        watching(self.connection.db, stop, |watch| watch.step(self))
    }
    /// Visit every row with one progress handler. The visitor reads the row
    /// and builds VM values without calling Lisp or starting another query.
    /// SQLite may still mark the statement busy between rows, so the watch
    /// names it only during the step. A visitor error also ends the watch.
    pub(crate) fn visit_rows<E>(&mut self, stop: &crate::quit::NativeStop, mut visit: impl FnMut(&mut Self) -> Result<(), E>) -> Result<Step, E> {
        watching(self.connection.db, stop, |watch| loop {
            match watch.step(self) {
                Step::Row => visit(self)?,
                end => return Ok(end),
            }
        })
    }
    /// The statement's virtual machine instructions so far
    /// (`SQLITE_STMTSTATUS_VM_STEP`).
    #[cfg(test)]
    pub(crate) fn instructions(&mut self) -> i64 {
        // UNSAFE(this module is libsqlite3-sys's one boundary: the counter is SQLite's)
        // SAFETY: `stmt` is a live statement; the counter is only read.
        i64::from(unsafe { ffi::sqlite3_stmt_status(self.raw(), ffi::SQLITE_STMTSTATUS_VM_STEP, 0) })
    }
    fn step_unwatched(&mut self) -> Step {
        // UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
        // SAFETY: `stmt` is a live statement.
        match unsafe { ffi::sqlite3_step(self.raw()) } {
            ffi::SQLITE_ROW => Step::Row,
            ffi::SQLITE_DONE | ffi::SQLITE_OK => Step::Done,
            code => Step::Error(code),
        }
    }
    /// row_to_value's columns of the current row.
    pub(crate) fn row(&mut self) -> Vec<Column> {
        // UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
        // SAFETY: called after sqlite3_step returned SQLITE_ROW; column
        // buffers are copied before the next SQLite call.
        unsafe {
            let count = ffi::sqlite3_column_count(self.raw());
            (0..count).map(|i| {
                let bytes = |pointer: *const u8| {
                    let length = ffi::sqlite3_column_bytes(self.raw(), i) as usize;
                    if pointer.is_null() { Vec::new() } else { std::slice::from_raw_parts(pointer, length).to_vec() }
                };
                match ffi::sqlite3_column_type(self.raw(), i) {
                    ffi::SQLITE_INTEGER => Column::Integer(ffi::sqlite3_column_int64(self.raw(), i)),
                    ffi::SQLITE_FLOAT => Column::Float(ffi::sqlite3_column_double(self.raw(), i)),
                    ffi::SQLITE_BLOB => Column::Blob(bytes(ffi::sqlite3_column_blob(self.raw(), i).cast())),
                    ffi::SQLITE_TEXT => Column::Text(bytes(ffi::sqlite3_column_text(self.raw(), i))),
                    _ => Column::Null,
                }
            }).collect()
        }
    }
    pub(crate) fn column_names(&mut self) -> Vec<String> {
        // UNSAFE(this module is libsqlite3-sys's one boundary: see the module doc)
        // SAFETY: `stmt` is a live statement.
        unsafe {
            let count = ffi::sqlite3_column_count(self.raw());
            (0..count).map(|i| text(ffi::sqlite3_column_name(self.raw(), i)).unwrap_or_default()).collect()
        }
    }
}

struct ExtensionLoading<'a> {
    connection: &'a Connection,
    setting_on_drop: c_int,
}

impl<'a> ExtensionLoading<'a> {
    /// The caller holds the connection mutex through restoration.
    fn enable(connection: &'a Connection) -> Option<Self> {
        let previous = connection.extension_loading(-1)?;
        connection.extension_loading(1)?;
        Some(Self { connection, setting_on_drop: previous })
    }
}

impl Drop for ExtensionLoading<'_> {
    fn drop(&mut self) {
        self.connection.extension_loading(self.setting_on_drop);
    }
}

impl Connection {
    #[cfg(test)]
    pub(crate) fn extension_loading_enabled(&self) -> bool {
        self.extension_loading(-1).expect("query the loading flag") != 0
    }

    #[cfg(test)]
    pub(crate) fn set_extension_loading_for_test(&self, enabled: bool) {
        self.extension_loading(c_int::from(enabled)).expect("set the loading flag");
    }

    fn extension_loading(&self, setting: c_int) -> Option<c_int> {
        let mut enabled = 0;
        // UNSAFE(this module is libsqlite3-sys's one boundary: configuration is SQLite's)
        // SAFETY: the connection is open and the output is a live local.
        let status = unsafe { ffi::sqlite3_db_config(self.db, ffi::SQLITE_DBCONFIG_ENABLE_LOAD_EXTENSION, setting, &raw mut enabled) };
        (status == ffi::SQLITE_OK).then_some(enabled)
    }

    /// sqlite-load-extension: load PATH with extension loading enabled only
    /// for the call; true when it loaded.
    pub(crate) fn load_extension(&self, path: &[u8], stop: &NativeStop) -> Result<bool, Stopped> {
        let Ok(path) = std::ffi::CString::new(path) else { return Ok(false) };
        let _held = Held::enter_quittable(self.db, stop)?;
        let Some(mut loading) = ExtensionLoading::enable(self) else { return Ok(false) };
        // Enabling loading can walk the prepared statements. Check again
        // before the native initializer, where SQLite offers no stop hook.
        if stop.armed() && stop.due() { return Err(Stopped); }
        // After an ordinary load attempt, keep loading disabled as before.
        loading.setting_on_drop = 0;
        // UNSAFE(this module is libsqlite3-sys's one boundary: SQLite runs the extension initializer)
        // SAFETY: DB is open, PATH is NUL-terminated, and the loading guard restores the flag before unlocking.
        let result = unsafe { ffi::sqlite3_load_extension(self.db, path.as_ptr(), std::ptr::null(), std::ptr::null_mut()) };
        Ok(result == ffi::SQLITE_OK)
    }
}

/// The Lisp `sqlite` object: a database or a result set (`set` mode).
// GC_PUBLIC: sqlite handle accessors
pub(crate) struct Handle {
    /// The database's file or `:memory:N` name; a set shares its database's.
    pub(crate) name: String,
    pub(crate) state: State,
}

/// A copy owns nothing: `copy-sequence' refuses sqlite objects, so no Lisp
/// operation copies one, and a copy cannot share the statement.
impl Clone for Handle {
    fn clone(&self) -> Self {
        let state = match &self.state {
            State::Database(_) => State::Database(None),
            State::Set { eof, .. } => State::Set { statement: None, eof: *eof },
        };
        Handle { name: self.name.clone(), state }
    }
}

pub(crate) enum State {
    /// None once `sqlite-close` closed it.
    Database(Option<Arc<Connection>>),
    /// None once `sqlite-finalize` finalized it.
    Set { statement: Option<Statement>, eof: bool },
}

impl Handle {
    /// Whether it still holds SQLite's connection or statement.
    pub(crate) fn is_live(&self) -> bool {
        match &self.state {
            State::Database(db) => db.is_some(),
            State::Set { statement, .. } => statement.is_some(),
        }
    }
}

impl Handle {
    /// print.c: `#<sqlite db=PTR [stmt=PTR] name=NAME>`, a closed pointer as
    /// glibc's `(nil)`.
    pub(crate) fn describe(&self) -> String {
        let pointer = |p: usize| if p == 0 { "(nil)".to_string() } else { format!("{p:#x}") };
        match &self.state {
            State::Database(db) => format!("#<sqlite db={} name={}>", pointer(db.as_ref().map_or(0, |d| d.address())), self.name),
            State::Set { statement, .. } => format!(
                "#<sqlite db={} stmt={} name={}>",
                pointer(statement.as_ref().map_or(0, |s| s.connection().address())),
                pointer(statement.as_ref().map_or(0, |s| s.address())),
                self.name
            ),
        }
    }
    pub(crate) fn storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.name.capacity()
    }
}

#[cfg(test)]
mod extension_tests {
    use super::*;
    use crate::quit::{QuitSignal, query_polls};
    use std::{sync::mpsc, time::Duration};

    /// Each thread's failed prepare reports its own error, never the other's
    /// or a freed message, and a read under a held mutex does not deadlock.
    #[test]
    fn sqlite_errors_read_on_two_threads_are_each_their_own() {
        let db = Connection::open(b":memory:", false, false, true).expect("open SQLite");
        std::thread::scope(|scope| {
            for table in ["missing_a", "missing_b"] {
                let db = &db;
                scope.spawn(move || {
                    for _ in 0..2000 {
                        let sql = format!("select * from {table}");
                        let Err(error) = db.prepare(sql.as_bytes()) else { panic!("{table} exists") };
                        assert_eq!(error.errmsg.as_deref(), Some(format!("no such table: {table}").as_str()));
                        assert_eq!(error.extended, i64::from(ffi::SQLITE_ERROR));
                        assert!(db.errmsg().starts_with("no such table: missing_"));
                    }
                });
            }
        });
        let _held = Held::enter(db.db);
        assert!(db.errmsg().starts_with("no such table: missing_"));
    }

    #[test]
    fn sqlite_extension_quits_while_waiting_for_the_connection_mutex() {
        let db = Connection::open(b":memory:", false, false, true).expect("open SQLite");
        let held = Held::enter(db.db);
        let stop = NativeStop::with_test_signal(Arc::new(QuitSignal::new()));
        let (finished, received) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let result = query_polls::count_once(2, || db.load_extension(b"rot13.so", &stop));
                finished.send(result).expect("send the result");
            });
            let result = received.recv_timeout(Duration::from_secs(5));
            drop(held);
            assert!(matches!(result, Ok((Err(Stopped), 2))), "quit on the second probe while the holder still owns the mutex");
        });
    }
}
