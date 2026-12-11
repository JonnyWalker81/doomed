//! A world image through the whole launch protocol, in processes of this
//! test binary: a launcher builds its world, maps the image and takes the
//! VM back, with the executable and every library where the kernel chose
//! and the arena where its world chose. A damaged image is refused and
//! rebuilt; the arena refuses a file that is no whole image before mapping
//! any of it. Failed builds are recorded and retried with a backoff,
//! refusals kept until their inputs change or a reset, and concurrent
//! launches share one builder.
use romacs_vm::Vm;
use romacs_vm::world::arena::{self, Arena};
use romacs_vm::world::store::{Launch, World};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;


#[global_allocator]
static ALLOCATOR: Arena = Arena;

const ROLE: &str = "ROMACS_WORLD_IMAGE_TEST";
const NAME: &str = "a_world_restores_randomized_and_refuses_a_damaged_image";
const INTERRUPTED: &str = "an_interrupted_build_leaves_nothing_in_the_way";
const FAILED: &str = "a_failed_build_is_retried_after_a_backoff";
const PUBLISH: &str = "a_build_that_fails_to_publish_records_its_failure";
const UNCAPTURED: &str = "an_uncaptured_build_stays_so_until_its_inputs_change_or_a_reset";
const FOREIGN: &str = "a_launch_on_a_directory_that_is_no_store_boots_from_source_and_says_why";
const PAUSED: &str = "pruning_waits_for_a_launcher_between_opening_and_locking";
const PAUSED_BUILDER: &str = "pruning_waits_for_a_builder_between_opening_and_locking";
const CONCURRENT: &str = "concurrent_first_launches_share_one_builder_and_say_they_wait";
const PAGES: &str = "capture_reads_no_heap_byte_so_a_page_zeroed_by_a_store_is_data";
const ANCESTORS: &str = "a_store_is_refused_under_a_home_or_cache_others_could_replace";
const UMASK: &str = "a_store_made_under_umask_000_is_private_all_the_way_down";
const RESERVED: &str = "an_images_range_is_reserved_before_anything_else_maps_and_the_restore_succeeds";
const TAKEN: &str = "an_image_whose_range_was_taken_before_the_process_started_is_refused_and_says_why";
const HEAP: &str = "a_restored_process_allocates_from_the_system_and_an_arena_returns_a_freed_peak";

/// Before the runtime's first allocation, so before the arena reserves its
/// window: a page mapped at the address ROMACS_WORLD_IMAGE_TEST_PREMAP
/// names (hexadecimal), as a library's or the loader's own mapping would be.
/// libc only, allocating nothing: no Rust runtime or allocator exists yet.
#[used]
// UNSAFE(a constructor before main has no safe spelling: std runs nothing before main, and Cargo.lock has no ctor or linkme)
// SAFETY: the section holds only this pointer to a C-ABI function taking
// nothing, the loader's own constructor signature; it runs once, alone.
#[unsafe(link_section = ".init_array")]
static PREMAP: extern "C" fn() = premap;
extern "C" fn premap() {
    // UNSAFE(std::env allocates, and nothing may allocate before the arena exists)
    // SAFETY: the name is a NUL-terminated literal; no other thread exists yet
    // to change the environment while getenv reads it.
    let at = unsafe { libc::getenv(c"ROMACS_WORLD_IMAGE_TEST_PREMAP".as_ptr()) };
    if at.is_null() {
        return;
    }
    // UNSAFE(parsing as a str would need the C string's length first; strtoull reads it in place, allocating nothing)
    // SAFETY: AT is getenv's NUL-terminated value; a null end pointer is allowed.
    let at = unsafe { libc::strtoull(at, std::ptr::null_mut(), 16) } as usize;
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE;
    // UNSAFE(rustix's mmap_anonymous is itself unsafe, and a fixed address is the point of the probe)
    // SAFETY: MAP_FIXED_NOREPLACE never replaces a mapping: the page is new or
    // the call fails, which this test then sees. Nothing reads the page.
    unsafe { libc::mmap(at as *mut libc::c_void, 4096, libc::PROT_NONE, flags, -1, 0) };
}

/// COMMAND run under a stack limit of STACK bytes and an address-space
/// limit of ADDRESS_SPACE bytes. An unlimited stack makes the kernel lay
/// the child's mappings out bottom-up, from inside the window; an
/// address-space limit leaves the arena nothing to reserve the window with.
fn with_limits(mut command: Command, stack: u64, address_space: u64) -> Command {
    use std::os::unix::process::CommandExt;
    // UNSAFE(pre_exec is unsafe in std, and limits set before exec have no other spelling there)
    // SAFETY: the hook runs in the forked child before exec and makes only
    // setrlimit calls, async-signal-safe, on captured integers, and
    // allocates nothing (an OS error is only its number).
    unsafe {
        command.pre_exec(move || {
            for (resource, limit) in [(libc::RLIMIT_STACK, stack), (libc::RLIMIT_AS, address_space)] {
                let limit = libc::rlimit { rlim_cur: limit, rlim_max: limit };
                if libc::setrlimit(resource, &limit) != 0 { return Err(std::io::Error::last_os_error()); }
            }
            Ok(())
        })
    };
    command
}

/// Whether a child of this process may run without an address-space
/// limit: the hard limit is none. A runner that sets one on the test
/// process leaves a child no way to raise it.
fn address_space_unlimited() -> bool {
    rustix::process::getrlimit(rustix::process::Resource::As).maximum.is_none()
}

/// Test NAME in a process of its own, in ROLE, with STORE.
fn child_of(name: &str, role: &str, store: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(ROLE, role).env("ROMACS_WORLD_IMAGE_TEST_STORE", store);
    command
}

fn child(role: &str, store: &Path) -> Command {
    child_of(NAME, role, store)
}

/// Act in the role a parent gave this process, if any: true when it did.
fn act_in_role() -> bool {
    let store = std::env::var_os("ROMACS_WORLD_IMAGE_TEST_STORE").map(PathBuf::from);
    match std::env::var(ROLE).as_deref() {
        Ok("launch") => launch(&store.unwrap()),
        Ok("launch-other") => launch_world(&store.unwrap(), "consumer world-image-test, another world"),
        Ok("open-launch") => {
            // As a user whose umask lets everyone write: the builder this
            // spawns inherits it.
            rustix::process::umask(rustix::fs::Mode::empty());
            launch(&store.unwrap())
        }
        Ok("probe") => probe(),
        Ok("probe-race") => probe_race(),
        Ok("launch-reserved") => launch_reserved(&store.unwrap()),
        Ok("pages") => pages(&store.unwrap()),
        Ok("heap") => heap(&store.unwrap()),
        Ok("image-frees") => image_frees(&store.unwrap()),
        Ok("image-blocks") => image_blocks(&store.unwrap()),
        Ok("heap-file") => heap_file(&store.unwrap()),
        Ok("trim") => trim(),
        Ok("alone") => alone(),
        Ok("census") => census(&store.unwrap()),
        Ok("other-carry") => other_carry(&store.unwrap()),
        Ok("guard") => guard(&store.unwrap()),
        #[cfg(target_arch = "x86_64")]
        Ok("stray") => stray(&store.unwrap()),
        _ => return false,
    }
    true
}

/// A fresh scratch directory for test NAME.
fn scratch(name: &str) -> PathBuf {
    let scratch = std::env::temp_dir().join(format!("romacs-world-image-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    scratch
}

fn restored() -> String {
    json!({"mode": "restored", "carry": 42, "value": "(built 1)", "match": "(1 3 2 3)", "forked": false}).to_string()
}

/// What a child printed of its outcome.
fn outcome(command: &mut Command) -> String {
    let output = command.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}{}", String::from_utf8_lossy(&output.stderr));
    text.lines().find_map(|l| l.split_once("WORLD-IMAGE ").map(|(_, o)| o)).unwrap_or_else(|| panic!("no outcome: {text}")).to_owned()
}

fn image(store: &Path) -> PathBuf {
    std::fs::read_dir(store).unwrap().map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "rwi")).expect("an image")
}

/// Rewrite the image in STORE with EDIT, keeping its mode.
fn damage(store: &Path, edit: impl FnOnce(&mut std::fs::File, u64)) {
    let path = image(store);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    let len = file.metadata().unwrap().len();
    edit(&mut file, len);
    drop(file);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
}

/// The launcher's side: restore, build or boot from source, and say which.
fn world(store: &Path) -> World {
    World::new(store.to_owned(), vec!["consumer world-image-test".into()]).unwrap()
}

/// The census of the world in STORE, restored read only as it was
/// published: what the walk met, by kind and by note, beside the image's
/// own arena, as long as the file.
fn census(store: &Path) {
    let (_, vm, carry) = World::restore_read_only::<u64>(store, vec!["consumer world-image-test".into()]).unwrap();
    let census = romacs_vm::world::image::census(&vm, &carry);
    let count = |kind: &str| census["kinds"].as_array().unwrap().iter().find(|k| k["type"] == kind).map(|k| k["count"].clone());
    let published = std::fs::metadata(image(store)).unwrap().len();
    println!("WORLD-IMAGE {}", json!({
        "vm": count("romacs_vm::Vm"), "image": census["image"]["used"].as_u64() == Some(published),
        "primitives": census["notes"]["ordinal: a primitive, by its index in the primitive table"].as_u64() > Some(0),
        "executable": census["notes"].get(romacs_snapshot::EMPTY_HASH_TABLE).is_none(),
        "within": census["totals"]["owned_bytes"].as_u64() <= census["image"]["used"].as_u64(),
    }));
}

thread_local! {
    /// The forks this thread made since `launch` registered the handler.
    static FORKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
extern "C" fn count_fork() {
    FORKS.with(|forks| forks.set(forks.get() + 1));
}

/// A launch says whether it forked: it spawns its builder, never forks it,
/// as fork runs every library's atfork handlers while the launch's GPU
/// thread may be unloading a driver (`World::start_builder`).
fn launch(store: &Path) {
    launch_world(store, "consumer world-image-test");
}

/// `launch`, of the world of RECIPE.
fn launch_world(store: &Path, recipe: &str) {
    // UNSAFE(rustix lists pthread_atfork as not implemented; in Cargo.lock only libc binds it, unsafely)
    // SAFETY: COUNT_FORK, the prepare handler, takes nothing and only bumps a
    // thread-local counter; null parent and child handlers are allowed.
    unsafe { libc::pthread_atfork(Some(count_fork), None, None) };
    let world = match World::new(store.to_owned(), vec![recipe.into()]) {
        Ok(world) => world,
        Err(error) => {
            println!("WORLD-IMAGE {}", json!({"mode": "source", "reason": error.to_string()}));
            return;
        }
    };
    match world.launch::<u64>(|| std::env::args_os().skip(1).collect(), true, |_| println!("WAITING-FOR-BUILD")) {
        Launch::Restored { mut vm, carry, .. } => {
            vm.world_reinit();
            // Before any Lisp runs here: the builder's match data, which
            // the image carries with the mutator's context (`mutator.rs`).
            let matched = vm.eval_source("(match-data)").and_then(|v| v.display()).unwrap();
            let value = vm.eval_source("(world-image-probe)").and_then(|v| v.display()).unwrap();
            println!("WORLD-IMAGE {}", json!({"mode": "restored", "carry": carry, "value": value, "match": matched,
                                               "forked": FORKS.with(std::cell::Cell::get) > 0}));
        }
        Launch::Build => {
            // An input beside the store: the word "fail" in it fails the build.
            let input = store.parent().unwrap().join("input");
            world.begin_build().unwrap();
            // As the GUI and the runner build: steps given to World::build.
            let built = world.build(|| {
                let flag = romacs_vm::host::read_to_string(input.join("flag")).unwrap_or_default();
                if flag.trim() == "fail" {
                    return Err("the input says fail".into());
                }
                if flag.trim() == "slow" {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
                let mut vm = Vm::new();
                if flag.trim() == "sqlite" {
                    // A resource of this process, which a build does not
                    // open (`host::sqlite_open'): the build notes it as not captured.
                    vm.eval_source("(defvar world-image-db (sqlite-open))").unwrap();
                }
                vm.world_begin();
                // A hash table, a string literal's copy and a closure.
                vm.eval_source("(defalias 'world-image-probe (let ((table (make-hash-table :test 'equal))) \
                                (puthash \"key\" 'built table) (lambda () (list (gethash \"key\" table) (hash-table-count table)))))")
                    .unwrap();
                vm.eval_source(r#"(string-match "b\\(c\\)" "abcd")"#).unwrap();
                // An address of this executable, which no image should
                // hold: the stray test's carry.
                let carry = if flag.trim() == "stray" { std::ptr::addr_of!(STRAY_BYTE) as u64 } else { 42 };
                Ok((vm, carry, json!({})))
            });
            let len = match built {
                Ok(len) => len,
                Err(error) => {
                    println!("WORLD-IMAGE {}", json!({"mode": "failed", "error": error}));
                    std::process::exit(1);
                }
            };
            println!("WORLD-IMAGE {}", json!({"mode": "built", "bytes": len}));
            std::process::exit(0);
        }
        Launch::Chain { reason } => println!("WORLD-IMAGE {}", json!({"mode": "source", "reason": reason})),
    }
}

fn collector_threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap()
        .filter(|task| std::fs::read_to_string(task.as_ref().unwrap().path().join("comm")).is_ok_and(|name| name.starts_with("romacs-gc")))
        .count()
}

/// Adopt the file the parent named: what the arena made of it, and of a
/// second adoption.
fn probe() {
    let file = std::fs::File::open(std::env::var_os("ROMACS_WORLD_IMAGE_TEST_FILE").unwrap()).unwrap();
    let first = format!("{:?}", arena::adopt(&file));
    let again = format!("{:?}", arena::adopt(&file));
    println!("WORLD-IMAGE {}", json!({"restore": first, "again": again, "failure": arena::map_failure(),
                                       "kept": arena::mapped_image().is_some()}));
}

/// Adopt the file the parent named from two threads at once: one maps it,
/// the other finds it adopted, and the image stays the process's.
fn probe_race() {
    let path = std::env::var_os("ROMACS_WORLD_IMAGE_TEST_FILE").unwrap();
    let start = std::sync::Arc::new(std::sync::Barrier::new(2));
    let threads: Vec<_> = (0..2).map(|_| {
        let (path, start) = (path.clone(), start.clone());
        std::thread::spawn(move || {
            let file = std::fs::File::open(path).unwrap();
            start.wait();
            format!("{:?}", arena::adopt(&file))
        })
    }).collect();
    let mut outcomes: Vec<String> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    outcomes.sort();
    println!("WORLD-IMAGE {}", json!({"outcomes": outcomes, "restore": format!("{:?}", arena::restore_outcome()),
                                       "kept": arena::mapped_image().is_some()}));
}

/// Where the image in STORE was made: its arena's base, from its header.
fn image_base(store: &Path) -> usize {
    let bytes = std::fs::read(image(store)).unwrap();
    usize::from_le_bytes(bytes[8..16].try_into().unwrap())
}

/// Whether a page can be mapped at AT: the error that refuses it, if any.
fn mapping_at(at: usize) -> Option<i32> {
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE;
    // UNSAFE(rustix's mmap_anonymous is itself unsafe, and a fixed address is the point of the probe)
    // SAFETY: MAP_FIXED_NOREPLACE never replaces a mapping: the page is new or
    // the call fails. Nothing reads the page.
    let mapped = unsafe { libc::mmap(at as *mut libc::c_void, 4096, libc::PROT_NONE, flags, -1, 0) };
    if mapped == libc::MAP_FAILED {
        return std::io::Error::last_os_error().raw_os_error();
    }
    // UNSAFE(rustix's munmap is itself unsafe)
    // SAFETY: MAPPED is the one page just mapped above, and nothing refers to it.
    unsafe { libc::munmap(mapped, 4096) };
    None
}

/// Launch as `launch` does, after showing what the arena made of the
/// address space: the image's range reserved, disjoint from the first
/// arena's and taken by nothing, as the mapping something of the process
/// would make there finds it; and after, whether the image's base is still
/// taken: by the image, or by what refused it.
fn launch_reserved(store: &Path) {
    let base = image_base(store);
    let (first, reserve) = arena::current_range().unwrap();
    let disjoint = base + reserve <= first || first + reserve <= base;
    println!("WORLD-IMAGE {}", json!({"reserved": arena::reserved(base, reserve), "disjoint": disjoint,
                                       "taken": mapping_at(base) == Some(libc::EEXIST)}));
    launch(store);
    println!("WORLD-IMAGE {}", json!({"taken_after": mapping_at(base) == Some(libc::EEXIST)}));
}

/// Where the executable of the process that built the image in STORE
/// loaded, from the image's header: past the arena's own fields, the
/// image's length, root and counters.
fn image_executable(store: &Path) -> usize {
    const AT: usize = 8 * (6 + 3 * 84 + 40) + 8 * 6;
    let bytes = std::fs::read(image(store)).unwrap();
    usize::from_le_bytes(bytes[AT..AT + 8].try_into().unwrap())
}

/// The permissions of the mapping that holds AT, from /proc/self/maps.
fn permissions_at(at: usize) -> Option<String> {
    std::fs::read_to_string("/proc/self/maps").unwrap().lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let (start, end) = fields.next()?.split_once('-')?;
        let range = usize::from_str_radix(start, 16).ok()?..usize::from_str_radix(end, 16).ok()?;
        range.contains(&at).then(|| fields.next().map(str::to_owned)).flatten()
    })
}

/// Launch as `launch` does, the range the builder's executable lay in first
/// taken by a readable page of this process's when the parent asks
/// (`ROMACS_WORLD_IMAGE_TEST_TAKE`): what the restore made of that range.
fn guard(store: &Path) {
    let old = image_executable(store);
    if std::env::var_os("ROMACS_WORLD_IMAGE_TEST_TAKE").is_some() {
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE;
        // UNSAFE(rustix's mmap_anonymous is itself unsafe, and a fixed address is the point of the probe)
        // SAFETY: a new anonymous page where nothing of this process is
        // (MAP_FIXED_NOREPLACE): it replaces nothing, and is never freed.
        unsafe { libc::mmap(old as *mut libc::c_void, 4096, libc::PROT_READ, flags, -1, 0) };
    }
    launch(store);
    println!("WORLD-IMAGE {}", json!({"guard": format!("{:?}", arena::executable_guard()),
                                       "inaccessible": permissions_at(old).as_deref() == Some("---p")}));
}

/// A byte of this executable's read-only data, whose address a stray
/// world carries.
static STRAY_BYTE: u8 = 7;

#[cfg(target_arch = "x86_64")]
/// Restore the world in STORE, whose carry is an address in its builder's
/// executable: what the restore made of that range is printed first, and,
/// where the range is reserved, a load from the address faults.
fn stray(store: &Path) {
    use std::io::Write;
    let Launch::Restored { carry, .. } = world(store).launch::<u64>(Vec::new, true, |_| {}) else {
        println!("WORLD-IMAGE {}", json!({"mode": "not restored"}));
        return;
    };
    let guard = arena::executable_guard();
    println!("WORLD-IMAGE {}", json!({"guard": format!("{guard:?}")}));
    std::io::stdout().flush().unwrap();
    if guard == arena::Guard::Reserved {
        // The fault is the test's: no core for it. Every run otherwise
        // hands the system's core dumper this process whole.
        rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable).unwrap();
        // UNSAFE(inline assembly: a fault no Rust load may make, as a load of an inaccessible page is undefined behaviour)
        // SAFETY: a load, in assembly, from a page this process reserved
        // inaccessible: it faults, which is what the parent expects. Rust
        // code never reads the address, and the instruction writes nothing.
        unsafe {
            std::arch::asm!("mov {0}, byte ptr [{1}]", out(reg_byte) _, in(reg) carry as usize, options(nostack, readonly));
        }
        println!("WORLD-IMAGE {}", json!({"read": true}));
    }
}

/// Adopt FILE as an image in a child: what its arena made of it.
fn probe_file(store: &Path, file: &Path) -> String {
    outcome(child("probe", store).env("ROMACS_WORLD_IMAGE_TEST_FILE", file))
}

const GUARD: &str = "a_restore_keeps_the_builders_executable_range_inaccessible_and_restores_when_it_is_taken";

/// An image holds no address of its builder's executable, so the range the
/// builder's executable lay in is no restore's to need. A restore keeps it
/// inaccessible when it is free, so an address left by mistake faults; and
/// restores all the same when something of the process lies there, where it
/// once refused the image.
#[test]
fn a_restore_keeps_the_builders_executable_range_inaccessible_and_restores_when_it_is_taken() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(GUARD);
    let store = scratch.join("store");
    assert_eq!(outcome(&mut child_of(GUARD, "launch", &store)), restored());
    // Free (but in the few restores whose own mappings lie there): reserved.
    let free = outcomes(&mut child_of(GUARD, "guard", &store));
    let reserved = json!({"guard": "Reserved", "inaccessible": true}).to_string();
    let taken = json!({"guard": "Taken", "inaccessible": false}).to_string();
    assert!(free[0] == restored() && (free[1] == reserved || free[1] == taken), "{free:?}");
    // Taken: the image restores, and the range is left as it was.
    let held = outcomes(child_of(GUARD, "guard", &store).env("ROMACS_WORLD_IMAGE_TEST_TAKE", "1"));
    assert_eq!(held, [restored(), taken]);
    let _ = std::fs::remove_dir_all(&scratch);
}

const STRAY: &str = "an_address_of_the_builders_executable_left_in_an_image_faults_when_followed";

/// An image that holds an address of its builder's executable, which a
/// capture should never leave, is caught loudly: following it in a restored
/// process faults where the range is reserved, instead of reading what lies
/// there. (Where something of the process took the range, one restore in
/// thousands, there is nothing to show.)
#[test]
#[cfg(target_arch = "x86_64")]
fn an_address_of_the_builders_executable_left_in_an_image_faults_when_followed() {
    use std::os::unix::process::ExitStatusExt;
    if act_in_role() {
        return;
    }
    let scratch = scratch(STRAY);
    let store = scratch.join("store");
    std::fs::create_dir_all(scratch.join("input")).unwrap();
    std::fs::write(scratch.join("input").join("flag"), "stray").unwrap();
    let built: serde_json::Value = serde_json::from_str(&outcome(&mut child_of(STRAY, "launch", &store))).unwrap();
    assert_eq!(built["mode"], "restored", "{built}");
    let output = child_of(STRAY, "stray", &store).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = text.lines().filter_map(|l| l.split_once("WORLD-IMAGE ").map(|(_, o)| o)).collect();
    if lines.first() == Some(&json!({"guard": "Reserved"}).to_string().as_str()) {
        assert_eq!((lines.len(), output.status.signal()), (1, Some(libc::SIGSEGV)), "{text}");
    } else {
        assert_eq!(lines, [json!({"guard": "Taken"}).to_string()], "{text}");
        assert!(output.status.success(), "{text}");
    }
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn a_world_restores_randomized_and_refuses_a_damaged_image() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(NAME);
    let store = scratch.join("store");
    let restored = restored();

    // A first launch builds its world, then boots from it.
    assert_eq!(outcome(&mut child("launch", &store)), restored);
    assert_eq!(outcome(&mut child("launch", &store)), restored);
    // The libraries were hashed as mapped at each launch: nothing of
    // theirs is kept in the store to stand in for that.
    let kept: Vec<String> = std::fs::read_dir(store.join("ids")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert!(kept.iter().all(|name| !name.starts_with("library-")), "{kept:?}");
    // Its census, read in a process that restores it read only: the VM met,
    // the image's arena alone counted, the primitives it names by this
    // build's table counted, no empty hash table pointing into the
    // executable (each got its own allocation at capture), and the walk's
    // owned bytes within the image.
    assert_eq!(outcome(&mut child("census", &store)), json!({"vm": 1, "image": true, "primitives": true, "executable": true, "within": true}).to_string());

    // A byte changed in place: the content is not the one the manifest
    // binds. The launch rebuilds the world, a new image, and boots from it.
    use std::os::unix::fs::MetadataExt;
    let inode = || std::fs::metadata(image(&store)).unwrap().ino();
    let damaged = inode();
    damage(&store, |file, len| {
        use std::io::{Read, Seek, SeekFrom, Write};
        let mut reader = std::fs::File::open(image(&store)).unwrap();
        let mut byte = [0u8];
        reader.seek(SeekFrom::Start(len / 2)).unwrap();
        reader.read_exact(&mut byte).unwrap();
        file.seek(SeekFrom::Start(len / 2)).unwrap();
        file.write_all(&[byte[0] ^ 1]).unwrap();
    });
    assert_eq!(outcome(&mut child("launch", &store)), restored);
    assert_ne!(inode(), damaged, "the damaged image was replaced");

    // Cut short: the same.
    let cut = inode();
    damage(&store, |file, len| file.set_len(len - 4096).unwrap());
    assert_eq!(outcome(&mut child("launch", &store)), restored);
    assert_ne!(inode(), cut);

    // The restoring process maps only a whole image of this format.
    let whole = image(&store);
    let bytes = std::fs::read(&whole).unwrap();
    let short = scratch.join("short.rwi");
    std::fs::write(&short, &bytes[..bytes.len() - 4096]).unwrap();
    let other = scratch.join("other.rwi");
    std::fs::write(&other, vec![7u8; 8192]).unwrap();
    assert_eq!(probe_file(&store, &short), r#"{"again":"Format","failure":null,"kept":false,"restore":"Format"}"#);
    assert_eq!(probe_file(&store, &other), r#"{"again":"Format","failure":null,"kept":false,"restore":"Format"}"#);
    // Adopted once per process: a second adoption is refused, says so, and
    // the first image stays the process's.
    assert_eq!(probe_file(&store, &whole), r#"{"again":"Map","failure":["adopted already",0,false],"kept":true,"restore":"Mapped"}"#);
    // Two threads adopting at once: one maps the image, the other is told
    // it is adopted, and what became of the first stays said.
    assert_eq!(outcome(child("probe-race", &store).env("ROMACS_WORLD_IMAGE_TEST_FILE", &whole)),
               r#"{"kept":true,"outcomes":["Map","Mapped"],"restore":"Mapped"}"#);
    let _ = std::fs::remove_dir_all(&scratch);
}

/// A worker's restore of the world in STORE (`World::restore_only`) as
/// another carry than the u64 it was made with: what it said. An i64, so a
/// restore that let it through reads a number, not an owner of nothing.
fn other_carry(store: &Path) {
    let refused = world(store).restore_only::<i64>().map(|(_, carry)| carry);
    println!("WORLD-IMAGE {}", refused.unwrap_err());
}

const OTHER_CARRY: &str = "a_world_restored_as_another_carry_is_refused";

/// A world restored as another carry than its builder's is refused, as one
/// for another key is: read as another type, the carry is garbage its
/// restorer would drop. A worker isolate restores its spawner's world as the
/// carry it knows; it once read a batch world's `()` as the GUI's carry.
#[test]
fn a_world_restored_as_another_carry_is_refused() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(OTHER_CARRY);
    let store = scratch.join("store");
    assert_eq!(outcome(&mut child_of(OTHER_CARRY, "launch", &store)), restored());
    assert_eq!(outcome(&mut child_of(OTHER_CARRY, "other-carry", &store)), json!({"image": "made for the carry u64; this process needs i64"}).to_string());
    let _ = std::fs::remove_dir_all(&scratch);
}

/// What a child printed of its outcomes: every outcome line.
fn outcomes(command: &mut Command) -> Vec<String> {
    let output = command.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}{}", String::from_utf8_lossy(&output.stderr));
    text.lines().filter_map(|l| l.split_once("WORLD-IMAGE ").map(|(_, o)| o.to_owned())).collect()
}

#[test]
fn an_images_range_is_reserved_before_anything_else_maps_and_the_restore_succeeds() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(RESERVED);
    let store = scratch.join("store");
    assert_eq!(outcome(&mut child_of(RESERVED, "launch", &store)), restored());
    // In a process started afterwards, with the image's range in its
    // reservation: nothing of the process can map there, and the image
    // maps over the reservation, which no mapping made since can refuse.
    // So in a process with an unlimited stack, whose kernel maps its
    // libraries bottom-up from a sixth of the address space, inside the
    // window: the image's range lies above them. Under an address-space
    // limit nothing is reserved: the image maps where nothing is, and
    // finds its range free.
    for stack in [8 << 20, libc::RLIM_INFINITY] {
        let limited = outcomes(&mut with_limits(child_of(RESERVED, "launch-reserved", &store), stack, 8 << 30));
        assert_eq!(limited, [json!({"reserved": false, "disjoint": true, "taken": false}).to_string(), restored(),
                             json!({"taken_after": true}).to_string()], "stack limit {stack}, address space limited");
        if !address_space_unlimited() {
            println!("under an address-space limit: the reservation is not exercised");
            continue;
        }
        let printed = outcomes(&mut with_limits(child_of(RESERVED, "launch-reserved", &store), stack, libc::RLIM_INFINITY));
        assert_eq!(printed, [json!({"reserved": true, "disjoint": true, "taken": true}).to_string(), restored(),
                             json!({"taken_after": true}).to_string()], "stack limit {stack}");
    }
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn an_image_whose_range_was_taken_before_the_process_started_is_refused_and_says_why() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(TAKEN);
    let store = scratch.join("store");
    assert_eq!(outcome(&mut child_of(TAKEN, "launch", &store)), restored());
    use std::os::unix::fs::MetadataExt;
    let inode = std::fs::metadata(image(&store)).unwrap().ino();
    // A page mapped at the image's base before the process's first
    // allocation: the window cannot be reserved, and the image's range is
    // mapped only where nothing is, which finds the page. The launch boots
    // from source, says at which step and why, leaves the page where it
    // was, and the image as it is: a later process restores it.
    let base = image_base(&store);
    let printed = outcomes(child_of(TAKEN, "launch-reserved", &store).env("ROMACS_WORLD_IMAGE_TEST_PREMAP", format!("{base:x}")));
    assert_eq!(printed, [json!({"reserved": false, "disjoint": true, "taken": true}).to_string(),
                         json!({"mode": "source", "reason": {"image": "Map", "step": "image", "error": "File exists (os error 17)", "reserved": false}}).to_string(),
                         json!({"taken_after": true}).to_string()]);
    assert_eq!(std::fs::metadata(image(&store)).unwrap().ino(), inode, "the image was kept");
    assert_eq!(outcome(&mut child_of(TAKEN, "launch", &store)), restored());
    let _ = std::fs::remove_dir_all(&scratch);
}

/// This process's resident bytes.
fn resident() -> usize {
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap();
    statm.split_whitespace().nth(1).unwrap().parse::<usize>().unwrap() * 4096
}

/// After a restore: whether a new block lies outside the arena, and
/// whether the arena's used span stayed as it was over a large block's
/// life and the VM's drop.
fn heap(store: &Path) {
    let Launch::Restored { vm, .. } = world(store).launch::<u64>(Vec::new, true, |_| {}) else {
        println!("WORLD-IMAGE {}", json!({"mode": "not restored"}));
        return;
    };
    let (base, reserve) = arena::current_range().unwrap();
    let used = arena::census().unwrap().used;
    let block = vec![1u8; 64 << 20];
    let outside = !(base..base + reserve).contains(&(block.as_ptr() as usize));
    drop(block);
    drop(vm);
    println!("WORLD-IMAGE {}", json!({"outside": outside, "used_kept": arena::census().unwrap().used == used}));
}

/// After a restore, the VM dropped: its blocks are the image's, and no
/// block of an adopted image is handed out again, so freeing them links
/// none into the image's free lists (`image_census`).
fn image_frees(store: &Path) {
    let Launch::Restored { vm, .. } = world(store).launch::<u64>(Vec::new, true, |_| {}) else {
        println!("WORLD-IMAGE {}", json!({"mode": "not restored"}));
        return;
    };
    let census = arena::image_census().unwrap();
    drop(vm);
    let after = arena::image_census().unwrap();
    println!("WORLD-IMAGE {}", json!({"linked": (after.small_free, after.runs_kept) != (census.small_free, census.runs_kept)}));
}

/// The kernel's page: what a discard drops whole, and what
/// `/proc/self/pagemap` has an entry for.
fn page() -> usize {
    rustix::param::page_size()
}

/// The bytes of each of the first two of an image's carried blocks, side by
/// side: three kernel pages and a bit. The third is five pages.
fn block() -> usize {
    3 * page() + 100
}

/// The whole kernel pages within the LEN bytes at AT, by number.
fn whole_pages(at: usize, len: usize) -> std::ops::Range<usize> {
    at.next_multiple_of(page()) / page()..(at + len) / page()
}

/// How many of the whole kernel pages within the LEN bytes at AT are this
/// process's private copies, from `/proc/self/pagemap`: present, and no
/// file's page (bit 61 clear).
fn private_pages(at: usize, len: usize) -> usize {
    use std::os::unix::fs::FileExt;
    let pagemap = std::fs::File::open("/proc/self/pagemap").unwrap();
    whole_pages(at, len).filter(|number| {
        let mut entry = [0u8; 8];
        pagemap.read_exact_at(&mut entry, (number * 8) as u64).unwrap();
        let entry = u64::from_le_bytes(entry);
        entry >> 63 == 1 && (entry >> 61) & 1 == 0
    }).count()
}

/// A world whose carry is three blocks of the image: built, or restored.
/// Restored, each block is written whole (a private copy of each page),
/// then the first is freed and the third shrunk to 100 bytes: the freed
/// block's whole pages and the shrunk one's tail go back to the file, its
/// neighbour and the shrunk one's head keep what was written, and the
/// image's free lists take nothing.
fn image_blocks(store: &Path) {
    let world = World::new(store.to_owned(), vec!["consumer world-image-blocks".into()]).unwrap();
    match world.launch::<Vec<Vec<u8>>>(|| std::env::args_os().skip(1).collect(), true, |_| {}) {
        Launch::Build => {
            world.begin_build().unwrap();
            let built = world.build(|| {
                let mut vm = Vm::new();
                vm.world_begin();
                Ok((vm, vec![vec![1u8; block()], vec![2u8; block()], vec![3u8; 5 * page()]], json!({})))
            });
            std::process::exit(i32::from(built.is_err()));
        }
        Launch::Restored { carry: mut blocks, .. } => {
            for block in &mut blocks { block.fill(0xab); }
            let census = arena::image_census().unwrap();
            let freed = std::mem::take(&mut blocks[0]);
            let (block, tail_len) = (block(), 5 * page() - 100);
            let (at, written) = (freed.as_ptr() as usize, private_pages(freed.as_ptr() as usize, block));
            drop(freed);
            let (head, tail) = (blocks[2].as_ptr() as usize, private_pages(blocks[2].as_ptr() as usize + 100, tail_len));
            blocks[2].truncate(100);
            blocks[2].shrink_to_fit();
            let after = arena::image_census().unwrap();
            println!("WORLD-IMAGE {}", json!({
                // Every whole page of each was copied by the writes, and
                // there are some.
                "written": written == whole_pages(at, block).len() && written >= 2
                    && tail == whole_pages(head + 100, tail_len).len() && tail >= 3,
                "freed_released": private_pages(at, block) == 0,
                "tail_released": blocks[2].as_ptr() as usize == head && private_pages(head + 100, tail_len) == 0,
                "kept": blocks[1].iter().all(|&b| b == 0xab) && blocks[2].iter().all(|&b| b == 0xab),
                "linked": (after.small_free, after.runs_kept) != (census.small_free, census.runs_kept),
            }));
        }
        _ => println!("WORLD-IMAGE {}", json!({"mode": "not restored"})),
    }
}

/// In a process whose heap is its first arena: a large block freed at the
/// top gives its pages back, but for a bounded slack above the top; short
/// free runs below the top keep theirs until an idle collection, even one
/// that finds everything live, and the census then counts them released.
fn trim() {
    let block = vec![1u8; 64 << 20];
    let touched = resident();
    drop(block);
    let census = arena::census().unwrap();
    let (returned, slack) = (touched - resident() >= 48 << 20, census.above_top <= 4 << 20);
    let mut vm = Vm::new();
    // On threads the trim follows the graves, later than the census below.
    vm.set_gc_threads(1);
    vm.collect_garbage();
    // 64 runs of 32 pages, each held apart by a live 10-page run.
    let (mut runs, mut apart) = (Vec::new(), Vec::new());
    for _ in 0..64 {
        runs.push(vec![1u8; 32 << 12]);
        apart.push(vec![1u8; 10 << 12]);
    }
    drop(runs);
    let (kept, before) = (arena::census().unwrap(), resident());
    assert!(vm.collect_garbage_until_key());
    let after = arena::census().unwrap();
    let released = after.runs_released - kept.runs_released;
    println!("WORLD-IMAGE {}", json!({"returned": returned, "slack": slack,
                                       "collected": before - resident() >= 6 << 20 && released >= 6 << 20}));
    drop(apart);
}

#[test]
fn a_restored_process_allocates_from_the_system_and_an_arena_returns_a_freed_peak() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(HEAP);
    let store = scratch.join("store");
    assert_eq!(outcome(&mut child_of(HEAP, "launch", &store)), restored());
    assert_eq!(outcome(&mut child_of(HEAP, "heap", &store)), json!({"outside": true, "used_kept": true}).to_string());
    assert_eq!(outcome(&mut child_of(HEAP, "trim", &store)), json!({"returned": true, "slack": true, "collected": true}).to_string());
    let _ = std::fs::remove_dir_all(&scratch);
}

const HEAP_FILE: &str = "a_restored_process_that_asks_for_the_file_heap_allocates_from_it_and_its_twins_map_it";

/// After a restore, on as many collector threads as the parent asks: whether
/// the file heap started, as asked or not, and the census says so; whether a
/// new block is the file heap's and none of the arena's; and, after rounds
/// that each make conses, strings and a vector, collect, drop them and
/// collect again, each collection forking a mark twin whose marks it checks
/// against its own (a difference ends the process), how the twins were
/// forked, whether the collector ran threads, and whether the heap is whole.
/// The threads free the dead strings' and vector's storage, the VM's own
/// blocks, while the next rounds run.
fn heap_file(store: &Path) {
    use romacs_allocator::file_heap;
    let Launch::Restored { mut vm, .. } = world(store).launch::<u64>(Vec::new, true, |_| {}) else {
        println!("WORLD-IMAGE {}", json!({"mode": "not restored"}));
        return;
    };
    vm.world_reinit();
    let threads: usize = std::env::var("ROMACS_WORLD_IMAGE_TEST_THREADS").unwrap().parse().unwrap();
    vm.set_gc_threads(threads);
    let started = arena::heap_file().map(|started| started.map(|_| ()).map_err(|refused| format!("{refused:?}")));
    let (base, reserve) = arena::current_range().unwrap();
    let block = vec![1u8; 64 << 20];
    let at = block.as_ptr() as usize;
    let (file, arena) = (file_heap::owns(at), (base..base + reserve).contains(&at));
    drop(block);
    vm.eval_source("(dotimes (_ 6) (let ((strings nil)) (dotimes (_ 20000) (setq strings (cons (make-string 100 ?x) strings))) \
                      (setq world-image-junk (list (make-list 200000 nil) strings (make-vector 100000 nil)))) \
                    (garbage-collect) (setq world-image-junk nil) (garbage-collect))").unwrap();
    // The pages a twin's fork folds straight after a fold, with three million conses held: its
    // record of held entries, a byte each, is made after the fork, or it would be among them.
    let in_fork = if file { vm.eval_source("(progn (setq world-image-junk (make-list 3000000 nil)) (garbage-collect) (romacs--heap-file-fold) \
        (let ((before (plist-get (plist-get (romacs--arena-census) :heap-file) :folded-pages))) (garbage-collect) \
          (- (plist-get (plist-get (romacs--arena-census) :heap-file) :folded-pages) before)))")
        .and_then(romacs_vm::Local::display).unwrap().parse::<u64>().unwrap() } else { 0 };
    let value = vm.eval_source("(world-image-probe)").and_then(romacs_vm::Local::display).unwrap();
    let census = vm.eval_source("(and (plist-member (romacs--arena-census) :heap-file) t)").and_then(romacs_vm::Local::display).unwrap();
    let stats = arena::heap_file().and_then(Result::ok).unwrap_or_default();
    println!("WORLD-IMAGE {}", json!({"started": started, "census": census, "file": file, "arena": arena, "value": value,
                                       "lazy": stats.lazy_forks, "plain": stats.plain_forks, "failed": stats.failed_folds,
                                       "threads": collector_threads(), "in_fork": in_fork}));
}

#[test]
fn a_restored_process_that_asks_for_the_file_heap_allocates_from_it_and_its_twins_map_it() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(HEAP_FILE);
    let store = scratch.join("store");
    assert_eq!(outcome(&mut child_of(HEAP_FILE, "launch", &store)), restored());
    let run = |asked: bool, threads: usize| -> serde_json::Value {
        let mut command = child_of(HEAP_FILE, "heap-file", &store);
        command.env("ROMACS_GC_TWIN", "1").env("ROMACS_WORLD_IMAGE_TEST_THREADS", threads.to_string());
        if asked { command.env("ROMACS_HEAP_FILE", "1") } else { command.env_remove("ROMACS_HEAP_FILE") };
        serde_json::from_str(&outcome(&mut command)).unwrap()
    };
    // Asked for, on one collector thread and on four: every twin is forked
    // lazily, each gone before the next collection, and agrees.
    for threads in [1, 4] {
        let ran = run(true, threads);
        assert_eq!((&ran["started"], &ran["census"], &ran["file"], &ran["arena"], &ran["value"]),
                   (&json!({"Ok": null}), &json!("t"), &json!(true), &json!(false), &json!("(built 1)")), "{threads} threads: {ran}");
        assert!(ran["lazy"].as_u64() >= Some(12) && ran["plain"] == 0 && ran["failed"] == 0, "{threads} threads: {ran}");
        assert!(ran["in_fork"].as_u64() < Some(3_000_000 / 4096 / 2), "{threads} threads: {ran}");
        assert_eq!(ran["threads"].as_u64() > Some(1), threads > 1, "{threads} threads: {ran}");
    }
    // Not asked for, none of it exists, the census's row included.
    let ran = run(false, 4);
    assert_eq!((&ran["started"], &ran["census"], &ran["file"], &ran["lazy"], &ran["plain"]),
               (&json!(null), &json!("nil"), &json!(false), &json!(0), &json!(0)), "{ran}");
    let _ = std::fs::remove_dir_all(&scratch);
}

const ALONE: &str = "only_a_builders_heap_is_an_image_and_only_it_collects_alone";

/// Whether this process's heap will be an image, and whether a collection
/// asked to use threads stayed on this one.
fn alone() {
    let mut vm = Vm::new();
    vm.set_gc_threads(4);
    vm.collect_garbage();
    println!("WORLD-IMAGE {}", json!({"image": arena::heap_is_image(), "alone": collector_threads() == 0}));
}

/// A pool's allocations would land in a builder's heap, which is the image.
/// Any other process on its first arena, one booted from source, is ordinary.
#[test]
fn only_a_builders_heap_is_an_image_and_only_it_collects_alone() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(ALONE);
    let mut builder = child_of(ALONE, "alone", &scratch);
    builder.env("ROMACS_WORLD_BUILD", &scratch);
    assert_eq!(outcome(&mut builder), json!({"image": true, "alone": true}).to_string());
    assert_eq!(outcome(&mut child_of(ALONE, "alone", &scratch)), json!({"image": false, "alone": false}).to_string());
    let _ = std::fs::remove_dir_all(&scratch);
}

/// A builder's capture of three pages of one block: the first stored to
/// with a zero, the second with bytes, the third never. Where each is in
/// the image, and whether it holds data there.
fn pages(scratch: &Path) {
    const PAGE: usize = 4096;
    // A page run, not a slab block: page-aligned.
    let mut block = vec![0u8; 16 * PAGE];
    // UNSAFE(std has no safe volatile store: a plain one may be elided as storing what is already there)
    // SAFETY: the pointer is to the first byte of BLOCK, live and exclusively borrowed.
    unsafe { std::ptr::write_volatile(block.as_mut_ptr(), 0) };
    block[PAGE..2 * PAGE].fill(0xab);
    let out = std::fs::File::create(scratch.join("pages.rwi")).unwrap();
    let fields = arena::ImageFields { len: 0, root: block.as_ptr() as usize, counters: [0; 4], executable: 0, key: [0; 32], carry: 0,
                                      carry_name: [0; arena::CARRY_NAME] };
    // UNSAFE(write_image is the arena's own unsafe fn under test: its root must be a live allocation)
    // SAFETY: ROOT is BLOCK's, live until the drop below; no reader ever
    // restores this image, so nothing else takes ownership of it.
    let len = unsafe { arena::write_image(&out, fields) }.unwrap();
    let bytes = std::fs::read(scratch.join("pages.rwi")).unwrap();
    assert_eq!(bytes.len(), len);
    let second = (0..len / PAGE).map(|p| p * PAGE).find(|&at| bytes[at..at + PAGE].iter().all(|&b| b == 0xab)).unwrap();
    // Where data starts at or past AT: ENXIO (none) or another offset is false.
    let data_at = |at: usize| rustix::fs::seek(&out, rustix::fs::SeekFrom::Data(at as u64)).ok() == Some(at as u64);
    println!("WORLD-IMAGE {}", json!({"first": data_at(second - PAGE), "second": data_at(second), "third": data_at(second + PAGE)}));
    drop(block);
}

#[test]
fn capture_reads_no_heap_byte_so_a_page_zeroed_by_a_store_is_data() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(PAGES);
    let mut command = child_of(PAGES, "pages", &scratch);
    command.env("ROMACS_WORLD_BUILD", &scratch);
    // The page a store touched is data although all of it is zero: capture
    // no longer looks at a page's bytes, which may be padding no value
    // initialized. The untouched page is a hole.
    assert_eq!(outcome(&mut command), json!({"first": true, "second": true, "third": false}).to_string());
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn an_interrupted_build_leaves_nothing_in_the_way() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(INTERRUPTED);
    let store = scratch.join("store");
    let key: String = world(&store).key.iter().map(|b| format!("{b:02x}")).collect();
    // What a builder interrupted between writing and publishing leaves:
    // its temporaries, read-only already.
    let left = ["rwi.new", "json.new", "rwi.Ab12Cd", "json.x9Y8z7"].map(|t| store.join(format!("{key}.{t}")));
    for path in &left {
        std::fs::write(path, b"partial").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o400)).unwrap();
    }
    assert_eq!(outcome(&mut child_of(INTERRUPTED, "launch", &store)), restored());
    for path in &left {
        assert!(!path.exists(), "{} is left", path.display());
    }
    let names: Vec<String> = std::fs::read_dir(&store).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with(&key)).collect();
    assert!(names.iter().all(|n| [".rwi", ".json", ".lock", ".log", ".use"].iter().any(|s| *n == format!("{key}{s}"))), "{names:?}");
    let _ = std::fs::remove_dir_all(&scratch);
}

/// The store's files, by name, with their modification times.
fn files(store: &Path) -> std::collections::BTreeMap<String, std::time::SystemTime> {
    std::fs::read_dir(store).unwrap().map(|e| e.unwrap())
        .filter(|e| e.file_type().unwrap().is_file())
        .map(|e| (e.file_name().into_string().unwrap(), e.metadata().unwrap().modified().unwrap())).collect()
}

/// The transient failure record of the world in STORE, if any.
fn failure(store: &Path) -> Option<serde_json::Value> {
    let path = std::fs::read_dir(store).unwrap().map(|e| e.unwrap().path()).find(|p| p.extension().is_some_and(|x| x == "failed"))?;
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).ok()
}

/// Pretend STORE's last transient failure was SECONDS ago.
fn age_failure(store: &Path, seconds: u64) {
    let path = std::fs::read_dir(store).unwrap().map(|e| e.unwrap().path()).find(|p| p.extension().is_some_and(|x| x == "failed")).unwrap();
    let mut record = failure(store).unwrap();
    record["at"] = json!(record["at"].as_u64().unwrap() - seconds);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&path, record.to_string()).unwrap();
}

#[test]
fn a_failed_build_is_retried_after_a_backoff() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(FAILED);
    let store = scratch.join("store");
    std::fs::create_dir_all(scratch.join("input")).unwrap();
    std::fs::write(scratch.join("input/flag"), "fail").unwrap();
    // The launch waits for its builder, which fails: from source, and the
    // failure counted.
    let first = outcome(&mut child_of(FAILED, "launch", &store));
    assert!(first.contains(r#""mode":"source""#), "{first}");
    assert_eq!(failure(&store).unwrap()["attempts"], 1);
    // Within the minute: from source at once, starting no builder.
    let before = files(&store);
    let second = outcome(&mut child_of(FAILED, "launch", &store));
    assert!(second.contains(r#""mode":"source""#) && second.contains("retry_in"), "{second}");
    assert_eq!(files(&store), before, "no builder ran");
    // A minute on: tried again, failing again, and the next wait is ten.
    age_failure(&store, 61);
    outcome(&mut child_of(FAILED, "launch", &store));
    let record = failure(&store).unwrap();
    assert_eq!(record["attempts"], 2);
    let third = outcome(&mut child_of(FAILED, "launch", &store));
    let retry = serde_json::from_str::<serde_json::Value>(&third).unwrap()["reason"]["retry_in"].as_u64().unwrap();
    assert!((500..=600).contains(&retry), "{third}");
    // Fixed, and due: built, booted from, and the failures forgotten.
    std::fs::write(scratch.join("input/flag"), "ok").unwrap();
    age_failure(&store, 601);
    assert_eq!(outcome(&mut child_of(FAILED, "launch", &store)), restored());
    assert!(failure(&store).is_none());
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn a_build_that_fails_to_publish_records_its_failure() {
    if act_in_role() {
        return;
    }
    use std::os::unix::process::CommandExt;
    let scratch = scratch(PUBLISH);
    let store = scratch.join("store");
    std::fs::create_dir_all(scratch.join("input")).unwrap();
    // No file past a megabyte: the image cannot be written, as on a full
    // disk, but a failure record can.
    let full = || {
        let mut command = child_of(PUBLISH, "launch", &store);
        // UNSAFE(pre_exec is unsafe in std, and limits set before exec have no other spelling there)
        // SAFETY: the hook runs in the forked child before exec and makes only
        // signal and setrlimit calls, both async-signal-safe, on constants.
        unsafe { command.pre_exec(|| {
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            let limit = libc::rlimit { rlim_cur: 1 << 20, rlim_max: libc::RLIM_INFINITY };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
        }) };
        command
    };
    let first = outcome(&mut full());
    assert!(first.contains(r#""mode":"source""#), "{first}");
    let record = failure(&store).expect("the publication failure is recorded");
    assert_eq!(record["attempts"], 1);
    assert!(record["error"].as_str().unwrap().contains("world image"), "{record}");
    // So the next launch does not pay for the build again.
    let before = files(&store);
    let second = outcome(&mut full());
    assert!(second.contains("retry_in"), "{second}");
    assert_eq!(files(&store), before);
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn an_uncaptured_build_stays_so_until_its_inputs_change_or_a_reset() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(UNCAPTURED);
    let store = scratch.join("store");
    std::fs::create_dir_all(scratch.join("input")).unwrap();
    std::fs::write(scratch.join("input/flag"), "sqlite").unwrap();
    let first = outcome(&mut child_of(UNCAPTURED, "launch", &store));
    assert!(first.contains(r#""mode":"source""#), "{first}");
    assert!(failure(&store).is_none(), "what a build cannot capture is no transient failure");
    // However long since: no retry while the inputs hold.
    let before = files(&store);
    let second = outcome(&mut child_of(UNCAPTURED, "launch", &store));
    assert!(second.contains("uncaptured") && second.contains("open sqlite database") && !second.contains("retry_in"), "{second}");
    assert_eq!(files(&store), before, "no builder ran");
    // A reset forgets what was not captured: the next launch builds again.
    assert_eq!(romacs_vm::world::store::reset(&store, false).unwrap(), 1);
    let third = outcome(&mut child_of(UNCAPTURED, "launch", &store));
    assert!(third.contains("uncaptured"), "{third}");
    assert_ne!(files(&store), before, "a builder ran");
    // Another input: built and booted from.
    std::fs::write(scratch.join("input/flag"), "ok").unwrap();
    assert_eq!(outcome(&mut child_of(UNCAPTURED, "launch", &store)), restored());
    // Every world and cache goes with `all`, and only the store's own
    // files: the marker, the store's lock and directories, and a stranger stay.
    std::fs::write(store.join("unrelated"), "kept").unwrap();
    assert!(romacs_vm::world::store::reset(&store, true).unwrap() > 0);
    let mut left: Vec<String> = std::fs::read_dir(&store).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    left.sort();
    assert_eq!(left, [".romacs-world-store", "ids", "p", "store.lock", "unrelated"]);
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn concurrent_first_launches_share_one_builder_and_say_they_wait() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(CONCURRENT);
    let store = scratch.join("store");
    std::fs::create_dir_all(scratch.join("input")).unwrap();
    // A builder slow enough that the second launch meets it.
    std::fs::write(scratch.join("input/flag"), "slow").unwrap();
    let spawn = || child_of(CONCURRENT, "launch", &store).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let first = spawn();
    std::thread::sleep(std::time::Duration::from_millis(500));
    let second = spawn();
    for child in [first, second] {
        let output = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(text.contains(&format!("WORLD-IMAGE {}", restored())), "{text}");
        assert!(text.contains("WAITING-FOR-BUILD"), "it said it waits: {text}");
    }
    // One builder built: its log has one build in it, and no refusal.
    let log = std::fs::read_dir(&store).unwrap().map(|e| e.unwrap().path()).find(|p| p.extension().is_some_and(|x| x == "log")).unwrap();
    let log = std::fs::read_to_string(log).unwrap();
    assert_eq!(log.matches(r#""mode":"built""#).count(), 1, "{log}");
    // A later launch finds its world: no wait.
    let later = child_of(CONCURRENT, "launch", &store).output().unwrap();
    let text = String::from_utf8_lossy(&later.stdout);
    assert!(text.contains(&format!("WORLD-IMAGE {}", restored())) && !text.contains("WAITING-FOR-BUILD"), "{text}");
    let _ = std::fs::remove_dir_all(&scratch);
}

const IMAGE_FREES: &str = "a_restored_images_frees_link_nothing_and_dirty_no_image_page";

/// The restored VM's drop frees thousands of the image's blocks: none is
/// linked into the image arena's free lists. And a freed or shrunk block
/// of the image, written first, gives its whole pages back to the file
/// while its neighbour keeps what was written. A free that linked them
/// wrote an image page each, which every owner of the image then copied.
#[test]
fn a_restored_images_frees_link_nothing_and_dirty_no_image_page() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(IMAGE_FREES);
    let store = scratch.join("store");
    assert_eq!(outcome(&mut child_of(IMAGE_FREES, "launch", &store)), restored());
    assert_eq!(outcome(&mut child_of(IMAGE_FREES, "image-frees", &store)), json!({"linked": false}).to_string());
    assert_eq!(outcome(&mut child_of(IMAGE_FREES, "image-blocks", &store)),
               json!({"written": true, "freed_released": true, "tail_released": true, "kept": true, "linked": false}).to_string());
    let _ = std::fs::remove_dir_all(&scratch);
}

const TWO_WORLDS: &str = "two_worlds_first_launched_at_once_in_a_fresh_store_both_restore";

/// The first launches of two worlds in one fresh store, at once: each
/// starts a builder, and each builder makes the store's shared directories
/// (`World::pinned_dir`) or finds them made by the other. Both build and
/// restore; neither boots from source because the other made a directory
/// first, as one once did with "File exists". Rounds of fresh stores, as the
/// collision is a matter of timing.
#[test]
fn two_worlds_first_launched_at_once_in_a_fresh_store_both_restore() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(TWO_WORLDS);
    for round in 0..4 {
        let store = scratch.join(format!("store-{round}"));
        let spawn = |role| child_of(TWO_WORLDS, role, &store).stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()).spawn().unwrap();
        let pair = [spawn("launch"), spawn("launch-other")];
        for child in pair {
            let output = child.wait_with_output().unwrap();
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            assert!(text.contains(&format!("WORLD-IMAGE {}", restored())), "round {round}: {text}{}", String::from_utf8_lossy(&output.stderr));
        }
    }
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn pruning_waits_for_a_launcher_between_opening_and_locking() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(PAUSED);
    let store = scratch.join("store");
    std::fs::create_dir_all(scratch.join("input")).unwrap();
    // A world, built and restored once, then left a week unused, and its
    // image gone: the next launch takes its lock to build it again.
    assert_eq!(outcome(&mut child_of(PAUSED, "launch", &store)), restored());
    let key: String = world(&store).key.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::remove_file(store.join(format!("{key}.rwi"))).unwrap();
    let week_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86400);
    for (name, _) in files(&store) {
        if name.starts_with(&key) {
            let path = store.join(&name);
            let mode = std::fs::metadata(&path).unwrap().permissions();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(week_ago).unwrap();
            std::fs::set_permissions(&path, mode).unwrap();
        }
    }
    // That launch pauses between opening the world's lock and locking it.
    let pause = scratch.join("pause");
    std::fs::create_dir_all(&pause).unwrap();
    let launcher = child_of(PAUSED, "launch", &store).env("ROMACS_WORLD_TEST_PAUSE_LOCK", &pause)
        .stdout(std::process::Stdio::piped()).spawn().unwrap();
    let started = std::time::Instant::now();
    while !pause.join("paused").exists() {
        assert!(started.elapsed() < std::time::Duration::from_secs(30), "the launcher never paused");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // Another recipe's launch prunes the store meanwhile: the paused world
    // is old and not its own, so it would go, lock file and all.
    let other = World::new(store.clone(), vec!["consumer another".into()]).unwrap();
    let pruner = std::thread::spawn(move || other.prune().unwrap());
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!pruner.is_finished(), "pruning waits for the store lock the launcher holds");
    std::fs::write(pause.join("resume"), "").unwrap();
    let output = launcher.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains(&format!("WORLD-IMAGE {}", restored())), "{text}");
    // Once the launcher held the world's lock, pruning found it held.
    let pruned = pruner.join().unwrap();
    assert!(!pruned.contains(&key), "{pruned:?}");
    assert!(store.join(format!("{key}.lock")).exists() && store.join("store.lock").exists());
    let _ = std::fs::remove_dir_all(&scratch);
}

/// Leave the world of this test's recipe in STORE a week unused, its image
/// gone: whoever comes next takes its lock to build it again.
fn stale(store: &Path) -> String {
    let key: String = world(store).key.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::remove_file(store.join(format!("{key}.rwi"))).unwrap();
    let week_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86400);
    for (name, _) in files(store) {
        if name.starts_with(&key) {
            let path = store.join(&name);
            let mode = std::fs::metadata(&path).unwrap().permissions();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(week_ago).unwrap();
            std::fs::set_permissions(&path, mode).unwrap();
        }
    }
    key
}

#[test]
fn pruning_waits_for_a_builder_between_opening_and_locking() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(PAUSED_BUILDER);
    let store = scratch.join("store");
    std::fs::create_dir_all(scratch.join("input")).unwrap();
    assert_eq!(outcome(&mut child_of(PAUSED_BUILDER, "launch", &store)), restored());
    let key = stale(&store);
    // A builder started with no lock handed on opens the world's lock
    // itself, and pauses before locking it.
    let pause = scratch.join("pause");
    std::fs::create_dir_all(&pause).unwrap();
    let builder = child_of(PAUSED_BUILDER, "launch", &store).env("ROMACS_WORLD_BUILD", &store)
        .env("ROMACS_WORLD_TEST_PAUSE_LOCK", &pause).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let started = std::time::Instant::now();
    while !pause.join("paused").exists() {
        assert!(started.elapsed() < std::time::Duration::from_secs(30), "the builder never paused");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let other = World::new(store.clone(), vec!["consumer another".into()]).unwrap();
    let pruner = std::thread::spawn(move || other.prune().unwrap());
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!pruner.is_finished(), "pruning waits for the store lock the builder holds");
    std::fs::write(pause.join("resume"), "").unwrap();
    let output = builder.wait_with_output().unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains(r#""mode":"built""#), "{output:?}");
    assert!(!pruner.join().unwrap().contains(&key));
    // What it built is the world's: a launch boots from it.
    assert_eq!(outcome(&mut child_of(PAUSED_BUILDER, "launch", &store)), restored());
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn a_launch_on_a_directory_that_is_no_store_boots_from_source_and_says_why() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(FOREIGN);
    let store = scratch.join("store");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(store.join("letter.txt"), "mine").unwrap();
    let said = outcome(&mut child_of(FOREIGN, "launch", &store));
    assert!(said.contains(r#""mode":"source""#) && said.contains("is no world store"), "{said}");
    assert_eq!(std::fs::read_dir(&store).unwrap().count(), 1, "nothing written in it");
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn a_store_made_under_umask_000_is_private_all_the_way_down() {
    if act_in_role() {
        return;
    }
    let scratch = scratch(UMASK);
    std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o700)).unwrap();
    let store = scratch.join("cache/romacs/worlds");
    assert_eq!(outcome(&mut child_of(UMASK, "open-launch", &store)), restored());
    // Each directory made on the way, and the store's own, 0700; no file
    // in it readable or writable by anyone else.
    for dir in ["cache", "cache/romacs", "cache/romacs/worlds"] {
        let mode = std::fs::metadata(scratch.join(dir)).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o700, "{dir}: {mode:o}");
    }
    let mut pending = vec![store.clone()];
    let mut seen = 0;
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            assert_eq!(meta.permissions().mode() & 0o077, 0, "{}: {:o}", path.display(), meta.permissions().mode());
            if meta.is_dir() {
                pending.push(path);
            }
            seen += 1;
        }
    }
    assert!(seen > 3, "a built store: {seen} entries");
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn a_store_is_refused_under_a_home_or_cache_others_could_replace() {
    if act_in_role() {
        return;
    }
    use std::os::unix::fs::symlink;
    let scratch = scratch(ANCESTORS);
    let mode = |dir: &Path, mode: u32| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    let dirs = |dirs: &[&Path]| for dir in dirs {
        std::fs::create_dir_all(dir).unwrap();
        mode(dir, 0o700);
    };
    // A launch whose HOME and XDG_CACHE_HOME are HOME and CACHE, with its
    // store in CACHE: it boots from source, saying why, and makes nothing.
    let refused = |home: &Path, cache: &Path, why: &str| {
        let store = cache.join("romacs/worlds");
        let said = outcome(child_of(ANCESTORS, "launch", &store).env("HOME", home).env("XDG_CACHE_HOME", cache));
        assert!(said.contains(r#""mode":"source""#) && said.contains(why), "{said}");
        assert!(!store.exists() && !cache.join("romacs").exists(), "nothing made in {}", cache.display());
    };
    // A HOME others may write, under a private cache of its own.
    let home = scratch.join("open-home");
    let cache = home.join("cache");
    dirs(&[&home, &cache]);
    mode(&home, 0o770);
    refused(&home, &cache, "open-home is writable by others");
    // A symlinked HOME, and a symlinked cache under a real one.
    let real = scratch.join("real-home");
    dirs(&[&real, &real.join("cache")]);
    symlink(&real, scratch.join("linked-home")).unwrap();
    refused(&scratch.join("linked-home"), &scratch.join("linked-home/cache"), "a symlink");
    let elsewhere = scratch.join("elsewhere");
    dirs(&[&elsewhere]);
    symlink(&elsewhere, real.join("linked-cache")).unwrap();
    refused(&real, &real.join("linked-cache"), "a symlink");
    assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none());
    // A private HOME and cache under an ancestor others may write.
    let shared = scratch.join("shared");
    let home = shared.join("home");
    dirs(&[&shared, &home, &home.join("cache")]);
    mode(&shared, 0o777);
    refused(&home, &home.join("cache"), "shared is writable by others");
    // The same HOME and cache, once nothing above them is open: a store.
    mode(&shared, 0o700);
    let store = home.join("cache/romacs/worlds");
    assert_eq!(outcome(child_of(ANCESTORS, "launch", &store).env("HOME", &home).env("XDG_CACHE_HOME", home.join("cache"))), restored());
    let _ = std::fs::remove_dir_all(&scratch);
}

#[path = "support/o7m_written_image.rs"]
mod written_bits;
