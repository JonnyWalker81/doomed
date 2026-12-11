//! The save arena: where a copy of the live VM is made (`world::save`), to
//! be written as a session image. It is reserved as a builder's arena is,
//! in BUILD, a shared mapping of a memory file, so its image is copied from
//! the file by the kernel (`write_save`). It is mapped once and kept for
//! the session; each pass holds it empty, and gives it back by dropping
//! the pages it touched from the file, on a thread of its own.
//!
//! Only a thread that asks allocates there (`Routing`): the VM's thread
//! while a copy steps, the writer's while it settles the copy. Every other
//! thread, and those two the rest of the time, allocate as before. A
//! thread that panics allocates as before too: what its panic reports
//! outlives the arena. A block of the arena is freed into it whichever
//! thread frees it while a pass holds it, and nothing outside the copy
//! refers into it, so emptying it frees the copy whole.
use super::*;

/// The save arena's lock: its own, so a copy's steps, which allocate there
/// alone, never wait on a thread that took the allocator's and was
/// preempted (`LockedOn`).
static SAVE_LOCK: AtomicBool = AtomicBool::new(false);
/// The save arena, while one is open.
pub(super) static SAVE_ARENA: Slot = Slot::new();

/// The save arena's lock, as a type (`Lock`).
pub(super) struct Saving;

impl Lock for Saving {
    #[inline]
    fn lock() -> &'static AtomicBool {
        &SAVE_LOCK
    }
}
/// Its memory file, while it is open.
static SAVE_BACKING: std::sync::Mutex<Option<OwnedFd>> = std::sync::Mutex::new(None);

/// Who holds the save arena: one pass of the whole process at a time, of
/// any VM in it, from its open until the thread emptying it is done.
#[derive(Clone, Copy)]
enum Hold {
    /// No pass holds it; EMPTIED when the last pass's pages were all
    /// dropped (`drop_pages`), so the next may take them as zero.
    Free { emptied: bool },
    /// A pass holds it, or its pages are being dropped.
    Held,
}

static HOLD: std::sync::Mutex<Hold> = std::sync::Mutex::new(Hold::Free { emptied: false });

/// The hold, whatever a panic left it as: each write of it is whole.
fn hold() -> std::sync::MutexGuard<'static, Hold> {
    HOLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

thread_local! {
    /// Whether this thread asked for the save arena (`Routing`).
    static ROUTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The save arena, when it holds AT: what a free or a resize of a block no
/// other arena holds asks while one is open (`ROUTE`'s `SAVING`).
#[inline]
pub(super) fn holding(at: usize) -> Option<Published> {
    SAVE_ARENA.published().filter(|saved| saved.holds(at))
}

/// Whether this thread's new blocks come from the save arena, which is open
/// (`ROUTE`'s `SAVING`, which alone a process off a pass reads): it asked,
/// and it is not panicking.
#[inline]
pub(super) fn routed() -> bool {
    ROUTED.get() && !std::thread::panicking()
}

/// A block for LAYOUT from the save arena, zeroed when ZEROED: null when
/// it is spent.
pub(super) fn allocate_saved(layout: Layout, zeroed: bool) -> *mut u8 {
    let Some(arena) = SAVE_ARENA.published() else { return std::ptr::null_mut() };
    let (at, zero) = allocate_with(&mut LockedOn::<Saving>::take(), arena, layout);
    // Memory at or above the old zero mark was never handed out.
    if zeroed && at != 0 && at < zero {
        // UNSAFE(a new block is raw memory until it is returned; no type owns it)
        // SAFETY: AT is the block just taken for LAYOUT, LAYOUT.size() bytes
        // this call alone holds.
        unsafe { std::ptr::write_bytes(at as *mut u8, 0, layout.size().min(zero - at)) };
    }
    at as *mut u8
}

/// While this lives, this thread's new blocks come from the save arena.
pub(crate) struct Routing(());

impl Routing {
    /// Route this thread's blocks to the save arena, or None when no pass
    /// holds it (`ROUTE`'s `SAVING`).
    #[must_use]
    pub(crate) fn begin() -> Option<Self> {
        (ROUTE.load(Ordering::Acquire) & SAVING != 0).then(|| {
            ROUTED.set(true);
            Routing(())
        })
    }
}

impl Drop for Routing {
    fn drop(&mut self) {
        ROUTED.set(false);
    }
}

/// Open the save arena for a pass: mapped once, at the first, a memory file
/// shared at a random address in BUILD, as large as an arena reserves, and
/// kept mapped for the session; empty at every pass. Why not, when another
/// pass holds it or its pages are still being dropped (a wait the caller
/// never makes: it tries again later), the heap is no arena, or no range
/// could be had.
pub(crate) fn open_save() -> Result<(), String> {
    let emptied = {
        let mut hold = hold();
        let Hold::Free { emptied } = *hold else {
            return Err("another pass holds the save arena, or its pages are still being dropped".into());
        };
        *hold = Hold::Held;
        emptied
    };
    let opened = hold_open(emptied);
    if opened.is_err() {
        *hold() = Hold::Free { emptied };
    }
    opened
}

/// The rest of `open_save`, the hold taken: EMPTIED as it says.
fn hold_open(emptied: bool) -> Result<(), String> {
    if state() != ARENA {
        return Err("the heap is no arena".into());
    }
    if SAVE_ARENA.get().is_none() {
        map_save()?;
    }
    let mut locked = LockedOn::<Saving>::take();
    let Some(mut heap) = locked.heap(&SAVE_ARENA) else { return Err("no save arena".into()) };
    let (base, reserve, zero) = (heap.base, heap.reserve, heap.zero);
    *heap.header = bytemuck::Zeroable::zeroed();
    heap.magic = MAGIC;
    heap.base = base;
    heap.reserve = reserve;
    heap.top = base + HEADER_BYTES;
    // What the last pass touched reads as zero only once dropped.
    heap.zero = if emptied { heap.top } else { zero.max(heap.top) };
    heap.dirty = heap.zero;
    ROUTE.fetch_or(SAVING, Ordering::Release);
    Ok(())
}

/// Map the save arena, once a session: a memory file shared at a random
/// address in BUILD, published with its header's range.
#[cfg(not(target_os = "linux"))]
fn map_save() -> Result<(), String> {
    // The save arena drops pages by punching its memory file
    // (`drop_pages`), which macOS cannot do to a shared memory object.
    Err("save arena: world saving is Linux-only (a memfd with hole punching)".into())
}

/// Map the save arena (Linux).
#[cfg(target_os = "linux")]
fn map_save() -> Result<(), String> {
    let reserve = reserve().ok_or("no room under the address-space limit")?;
    let flags = rustix::fs::MemfdFlags::CLOEXEC;
    // HOST(rustix::file, pure): in-process memory: the save arena's memory file, which no other process
    // sees; no Lisp value depends on it
    let fd = rustix::fs::memfd_create(c"romacs-save-arena", flags).map_err(|e| format!("save arena: {e}"))?;
    // HOST(rustix::file, pure): in-process memory: sizing the save arena's memory file
    rustix::fs::ftruncate(&fd, reserve as u64).map_err(|e| format!("save arena: {e}"))?;
    let mut locked = LockedOn::<Saving>::take();
    for _ in 0..8 {
        let mut random = [0u8; size_of::<usize>()];
        // HOST(rustix::query, pure): a random address for the save arena; no Lisp value depends on it
        if crate::host::fill_random(&mut random).is_err() {
            break;
        }
        let base = map::base_in(BUILD.0, BUILD.1, reserve, usize::from_ne_bytes(random));
        if let Ok(mapping) = map::map(&map::place(base, reserve), base, reserve, &map::Of::File { fd: fd.as_fd(), shared: true }) {
            mapping.keep();
            SAVE_ARENA.publish(base, reserve);
            let Some(mut heap) = locked.heap(&SAVE_ARENA) else { break };
            heap.base = base;
            heap.reserve = reserve;
            drop(locked);
            *SAVE_BACKING.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(fd);
            return Ok(());
        }
    }
    Err("save arena: no range in the window".into())
}

/// End a pass's hold on the save arena, called once by the pass that
/// opened it: no thread routes to it from now on, and a thread of its own,
/// at idle priority, drops every page the pass touched, up to its zero
/// mark, from its memory file, a piece at a time (a page released above
/// the top kept its bytes there), and then frees the hold. The arena stays
/// mapped: mapping and unmapping it every pass held the address-space lock
/// the render thread's faults wait on. What it held is given up: nothing
/// outside the copy it held refers into it.
pub(crate) fn close_save() {
    let mut hold = hold();
    let mut locked = LockedOn::<Saving>::take();
    let used = locked.heap(&SAVE_ARENA).map(|heap| (heap.base, heap.zero));
    ROUTE.fetch_and(!SAVING, Ordering::Release);
    drop(locked);
    let Some((base, used)) = used else {
        *hold = Hold::Free { emptied: false };
        return;
    };
    // HOST(pure): starts a thread of this process, no outside resource (rule 5)
    let reset = std::thread::Builder::new().name("romacs-save-arena".into()).spawn(move || {
        // As the writer's: the session's threads first.
        crate::host::lower_priority(crate::host::Priority::Idle);
        let emptied = drop_pages(HEADER_BYTES, used - base);
        *self::hold() = Hold::Free { emptied };
    });
    if reset.is_err() {
        *hold = Hold::Free { emptied: false };
    }
}

/// How much of the memory file is dropped at once (`drop_pages`).
const PIECE: usize = 32 << 20;

/// Drop the save arena's memory file's pages from offset FROM to TO, a
/// piece at a time: each reads as zero again, and the file holds nothing
/// there. Whether every piece was dropped.
fn drop_pages(from: usize, to: usize) -> bool {
    let backing = SAVE_BACKING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(fd) = backing.as_ref() else { return false };
    #[cfg(target_os = "linux")]
    {
        let punch = rustix::fs::FallocateFlags::PUNCH_HOLE | rustix::fs::FallocateFlags::KEEP_SIZE;
        (from..to).step_by(PIECE).all(|at| {
            // HOST(pure): in-process memory: punches holes in the save arena's memory file, which no other process sees
            rustix::fs::fallocate(fd, punch, at as u64, PIECE.min(to - at) as u64).is_ok()
        })
    }
    // Never reached off Linux: `map_save` refuses there.
    #[cfg(not(target_os = "linux"))]
    { let _ = (fd, from, to); false }
}

/// Write the save arena to FILE as an image with FIELDS (its length is set
/// here), as `write_image` writes a builder's: free blocks zeroed, holes
/// where no page was touched. Nothing allocates in the arena meanwhile, its
/// copy being done, so the file is copied without the allocator's lock.
///
/// # Safety
/// FIELDS.root must be the address of a live allocation of the arena the
/// image's reader takes ownership of.
// UNSAFE(only the caller knows what FIELDS.root holds, which the reader takes)
pub(crate) unsafe fn write_save(file: &std::fs::File, mut fields: ImageFields) -> std::io::Result<usize> {
    let backing = SAVE_BACKING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(fd) = backing.as_ref() else { return Err(std::io::Error::other("no save arena is open")) };
    let mut locked = LockedOn::<Saving>::take();
    let Some(mut heap) = locked.heap(&SAVE_ARENA) else { return Err(std::io::Error::other("no save arena is open")) };
    super::write::scrub(&mut heap);
    fields.len = heap.top - heap.base;
    heap.image = fields;
    drop(locked);
    super::write::copy_extents(fd.as_fd(), file.as_fd(), fields.len).map(|()| fields.len)
}
