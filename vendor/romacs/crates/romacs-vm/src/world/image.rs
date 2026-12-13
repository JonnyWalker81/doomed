//! A VM as a world image (`world::arena`): capture boxes the VM and writes
//! the arena, restore takes the box back from the mapped image, and
//! `world_reinit` rebuilds what a fresh process makes for itself (the
//! design's R fields, §3 and §4): the environment lists, the buffers'
//! default directories, the random state, the time-zone caches, the
//! embedder roots and the process-global counters. The startup steps then
//! run again in Lisp (`romacs-world-restart`).
//!
//! No image is captured, naming the field, unless the VM is at rest (Q) and
//! holds nothing of the process beyond its heap (X): no host attachment,
//! child, job, code image, lowered code, compiled pattern or local
//! time-zone rule, and no object holding a resource (`Object::
//! foreign_resource`). These are the fields and variants the VM's
//! `SnapshotSafe` listing names as at rest (`world::safe`).
use super::arena::{self, ImageFields};
use super::safe::Schema;
use crate::{LocalZone, Value, Vm};
use std::sync::atomic::Ordering;

/// A VM a capture may write. Only `Vm::at_rest_for_image` makes one, and the
/// image's root is built from nothing else, so a capture that skipped it
/// would not compile.
struct AtRest(Vm);

/// The boxed root an image is written for: VM and what the embedder carries.
fn image_root<T>(vm: AtRest, carry: T) -> usize {
    Box::into_raw(Box::new((vm.0, carry))) as usize
}

impl Vm {
    /// All a capture asks of the VM before it writes it: at rest
    /// (`world_quiescent`), and its heap one old generation with no log,
    /// whatever was allocated or stored since the last collection, since to
    /// the process that restores the image all of it is old. A world's
    /// slots start the image's write history clear; a live image's keep it
    /// (WORLD false): a symbol written since its world's restore stays so,
    /// which the typing path and `romacs--written-p' read.
    fn at_rest_for_image(mut self, world: bool) -> Result<AtRest, String> {
        // A live image's copy is at rest by its making (`world::save`).
        if world {
            self.world_quiescent()?;
        }
        // Also leaves the minors' books at rest (the holders unknown, no
        // cache or name logged), which `world_quiescent` need not ask.
        self.settle_generations();
        if world {
            self.slots.clear_written_since_restore();
        }
        // A leaf read kept for a list scan's rerun belongs to one live
        // stop for Lisp, whose id means nothing after a restore.
        self.forget_kept_reads();
        Ok(AtRest(self))
    }
    /// Why this VM cannot be captured, or Ok when it can.
    pub fn world_quiescent(&self) -> Result<(), String> {
        let checks: [(&str, bool); 40] = [
            ("stack", self.mutator.stack.is_empty()),
            ("site_leaf", self.mutator_rest.site_leaf == (0, 0)),
            ("images", self.images.is_empty()),
            ("dynamic", self.mutator.dynamic.is_empty()),
            // Each cursor is held by a binding, so none is open at rest.
            ("map_cursors", self.map_cursors.is_empty()),
            ("eval_depth", self.mutator.eval_depth == 0),
            ("entries", self.mutator.entries == 0),
            ("external_roots", self.mutator.external_roots.is_empty()),
            ("suspended", self.mutator_rest.suspended.is_empty()),
            ("frames", self.mutator_rest.frames.is_empty()),
            ("owner_turns", self.owner_turns.none_parked() && self.owner_turns.spare.is_empty()),
            ("signal_handlers", self.mutator.signal_handlers.is_empty()),
            ("propagated_escape", self.mutator.propagated_escape.is_none()),
            ("reads", self.reads.idle()), // no key read in progress (command_loop)
            ("ui_key", self.ui_key.is_none()),
            // Restored as the renderer's default, which the options in the
            // image must then also hold (lisp/ui/romacs-effects.el).
            ("visual", *self.visual == romacs_display_protocol::VisualConfig::default()),
            ("terminal_bindings", self.terminal_bindings.is_empty()),
            ("subprocesses", self.subprocesses.is_empty()),
            ("process_jobs", self.process_jobs.is_idle()),
            // A frozen region is a mapping or a descriptor of this process.
            ("regions", self.regions_empty()),
            ("isolates", self.isolates.is_empty()),
            ("keeper", self.keeper.is_none()),
            ("inotify", self.inotify.is_none()),
            ("file_watch", self.file_watch.is_empty()),
            ("local_zone", matches!(self.local_zone, LocalZone::Process)),
            ("tracking", self.tracking.is_none()),
            ("rooted", self.rooted.is_empty()),
            ("execution", self.mutator_rest.execution.holds_nothing()),
            ("spare_programs", self.mutator_rest.spare_programs.is_empty()),
            ("pane_headers", self.pane_headers.is_empty()),
            ("idle_since", self.idle_since.is_none()),
            ("profiler", self.profiler.is_idle()),
            // A thread of this process: the running parse of a visit.
            ("treesit_early", crate::treesit::early_idle() && !self.objects.iter().any(|o| matches!(o, crate::data::Object::Buffer(b) if b.treesit.early.is_some()))),
            // The collector's reentry state: no engine running or suspended,
            // no frame holding Values out of its sight.
            ("suspended_stacks", self.mutator.stack.depth() == 0),
            ("running_engines", self.mutator.running_engines == 0),
            ("gc_holds", self.mutator.gc_holds == 0),
            ("unwinding", self.mutator.unwinding == 0),
            ("rooted_write", !self.mutator.rooted_write),
            ("deferred_writes", self.mutator.deferred_writes.is_empty()),
            // What laying a window out found is this process's: derived,
            // never carried (`DisplayState::laid_empty`).
            ("laid", self.display_state.laid_empty()),
        ];
        if let Some((field, _)) = checks.iter().find(|(_, ok)| !ok) {
            let held = if *field == "subprocesses" { format!(" ({})", self.subprocesses.held()) } else { String::new() };
            return Err(format!("no world captured: {field} is not at rest{held}"));
        }
        self.caches_quiescent()?;
        self.no_foreign_resource()
    }
    /// Derived caches `world_normalize` clears before capture.
    fn caches_quiescent(&self) -> Result<(), String> {
        let checks = [
            ("regexp_cache", self.mutator_rest.regexp_cache.is_empty()),
            ("file_name_patterns", self.file_name_patterns.is_empty()),
            ("treesit_queries", self.treesit_queries.is_empty()),
            ("flat_tables", self.flat_tables.is_empty()),
            ("string_pool", self.string_pool_empty()),
            ("lambda_lists", self.lambda_lists.is_empty()),
        ];
        if let Some((field, _)) = checks.iter().find(|(_, ok)| !ok) {
            return Err(format!("no world captured: {field} is not at rest"));
        }
        Ok(())
    }
    /// Why an object of this VM cannot be captured: a resource of this
    /// process (`Object::foreign_resource`).
    fn no_foreign_resource(&self) -> Result<(), String> {
        match self.objects.iter().enumerate().find_map(|(at, object)| Some((at, object.foreign_resource()?))) {
            Some((at, what)) => Err(format!("no world captured: object {at} is {what}, a resource of this process")),
            None => Ok(()),
        }
    }

    /// What a fresh process builds for itself, rebuilt in a VM restored
    /// from an image. `Vm::new` builds the same from the same functions.
    pub fn world_reinit(&mut self) {
        // The environment lists, from this process's environment.
        self.environment_snapshot = Some(crate::environment::snapshot());
        // HOST(slot:process-environment): rebuilds the environment lists from this process
        // environment after restore, as Vm::new builds them
        self.initialize_environment_slot("process-environment");
        self.reseed_environment_variables();
        // GNU init_buffer: every buffer starts in the startup directory.
        let directory = self.startup_directory_value();
        for buffer in 0..self.objects.len() {
            if matches!(&self.objects[buffer], crate::data::Object::Buffer(b) if b.state.live) {
                self.set_directory_of(buffer, directory);
            }
        }
        self.process_reinit();
    }

    /// What a process makes for itself, rebuilt in a VM restored from a
    /// live image (`world::save`): as `world_reinit`, but the buffers keep
    /// their directories and the environment lists their values, which are
    /// the session's state, not its builder's. The session's processes,
    /// which the copy holds ended, leave the process list without a word,
    /// and read as killed with no sentinel or filter: none of the session's
    /// runs here, whatever a job does with a process it holds.
    pub fn live_reinit(&mut self) {
        self.environment_snapshot = Some(crate::environment::snapshot());
        let processes = self.slot(crate::subprocess::PROCESS_ALIST);
        self.set_var(processes, Value::NIL);
        let (killed, ignore) = (self.intern("signal"), self.intern("ignore"));
        let processes: Vec<usize> = (0..self.objects.len())
            .filter(|&at| matches!(self.objects[at], crate::data::Object::Process(_))).collect();
        for at in processes {
            if let crate::data::Object::Process(process) = self.objects.entry_mut(at) {
                process.set(crate::subprocess::Slot::Status, killed);
                process.set(crate::subprocess::Slot::Sentinel, ignore);
                process.set(crate::subprocess::Slot::Filter, ignore);
            }
        }
        self.process_reinit();
    }

    /// Made at rest as a copy must be for a live image, on its writer's
    /// thread: what the copy keeps of the session's own host is forgotten.
    /// The terminals' bindings, the embedder's handles, the windows'
    /// layouts and the processes' liveness the copy made fresh
    /// (`#[snapshot(fresh)]`): a live process is one that ended there. Its tables are coloured here, off the
    /// session's thread (`Table::color_copied`).
    pub(crate) fn rest_copy(&mut self) {
        self.local_zone = LocalZone::Process;
        self.closures.color_copied();
        self.cells.color_copied();
        self.conses.color_copied();
        self.objects.color_copied();
    }

    /// The process's own state, rebuilt after a restore of either kind.
    fn process_reinit(&mut self) {
        self.random = crate::random::Random::from_entropy();
        self.doc_file = None;
        self.rooted = crate::handle::RootSet::default();
        self.gc.stress.rearm();
        self.reset_collection_counters();
        self.forget_system_name();
        self.forget_source_directory();
        self.reseed_text_revisions();
    }
}

/// Capture VM, and CARRY, what the embedder keeps beside it, into FILE as an
/// image keyed KEY: none unless the VM is at rest. The arena is this
/// process's heap; nothing else allocates while the image is written, and
/// the process exits after it. CARRY travels as it is, unencoded: the image
/// records its type's tag and name, and `restore` checks both beside the
/// key.
pub fn capture<T: super::safe::SnapshotSafe + super::safe::Schema>(vm: Vm, carry: T, file: &std::fs::File, key: [u8; 32]) -> Result<usize, String> {
    let fields = settled_root(vm.at_rest_for_image(true)?, carry, key)?;
    // UNSAFE(write_image's root is a promise only this caller can keep)
    // SAFETY: ROOT is the Box `image_root` leaked for this capture, which the
    // image owns from here and `restore` takes back.
    let written = unsafe { arena::write_image(file, fields) }.map_err(|e| format!("world image: {e}"))?;
    // The VM stays allocated: the image owns it, and this process exits.
    whole_in_memory(file, written).map(|()| written)
}

/// VM, at rest, and CARRY boxed as an image's root for KEY: the fields to
/// write it with. None when a table is not dense or a table out of reach
/// is empty.
fn settled_root<T: super::safe::SnapshotSafe + super::safe::Schema>(mut vm: AtRest, mut carry: T, key: [u8; 32]) -> Result<ImageFields, String> {
    // A restore makes the image's entries the indices below each table's
    // length (`Vm::make_image_permanent`): a table with a free entry among
    // them would hand it to a young one.
    let tables = &vm.0;
    if tables.conses.unused() + tables.closures.unused() + tables.cells.unused() + tables.objects.unused() != 0 {
        return Err("world image: the tables are not dense (collect compacting first)".into());
    }
    settle(&mut vm.0, &mut carry)?;
    Ok(image_fields(vm, carry, key))
}

/// VM, at rest, and CARRY boxed as an image's root for KEY: the fields to
/// write it with.
fn image_fields<T: super::safe::SnapshotSafe + super::safe::Schema>(vm: AtRest, carry: T, key: [u8; 32]) -> ImageFields {
    let counters = [crate::expand::next_generated(), crate::char_table::image_serials(), 0, 0];
    let root = image_root(vm, carry);
    ImageFields { len: 0, root, counters, executable: arena::executable_base(), key, carry: carry_tag::<T>(),
                  carry_name: carry_name::<T>() }
}

/// The copy VM of a live image (`world::save`), on its writer's thread, in
/// the save arena: made at rest (`Vm::rest_copy`), its generations settled
/// as a world's are (the minors' books it carries) but keeping its slots'
/// write generations, and boxed as the image's root for KEY, with no carry.
/// The fields to write it with (`arena::write_save`). What a world is
/// checked for the copy holds by its making: its pass began on a VM at rest
/// (`Vm::copy_at_rest`), what a world holds at rest it makes anew
/// (`#[snapshot(at_rest)]`, `#[snapshot(fresh)]`), its tables are dense
/// (`Table::copied`), and each map it makes has an allocation of its own.
pub(crate) fn prepare_live(mut vm: Vm, key: [u8; 32]) -> Result<ImageFields, String> {
    vm.rest_copy();
    Ok(image_fields(vm.at_rest_for_image(false)?, (), key))
}

/// tmpfs's `f_type` (linux/magic.h).
const TMPFS_MAGIC: u32 = 0x0102_1994;

/// The image FILE of LEN bytes, its holes filled where it lies in memory
/// (tmpfs). There a hole is a page the filesystem makes on first touch,
/// and a process that maps the image and touches one while the
/// filesystem is full dies of SIGBUS; filled here, a full filesystem fails
/// this build with ENOSPC instead, as any failed write does. On a disk
/// the holes stay holes.
fn whole_in_memory(file: &std::fs::File, len: usize) -> Result<(), String> {
    // HOST(rustix::file, pure): the type of filesystem of the image file the builder opened through host
    let in_memory = rustix::fs::fstatfs(file).map_err(|e| format!("world image: {e}"))?.f_type;
    if u32::try_from(in_memory).ok() != Some(TMPFS_MAGIC) {
        return Ok(());
    }
    // HOST(thread, escape): fills the image file's holes, in a world capture, which consumes its VM: no turn follows
    rustix::fs::fallocate(file, rustix::fs::FallocateFlags::empty(), 0, len as u64)
        .map_err(|e| format!("world image in memory (tmpfs): {e}"))
}

/// Make VM and CARRY hold nothing of the executable (`romacs_snapshot::
/// Settle`): every empty hash table they hold gets an allocation of its
/// own, so an image restores wherever this process's executable lay. None,
/// naming the type, when a table out of reach is empty.
fn settle<T: super::safe::Schema>(vm: &mut Vm, carry: &mut T) -> Result<(), String> {
    let mut settle = romacs_snapshot::Settle::default();
    vm.settle(&mut settle);
    carry.settle(&mut settle);
    match settle.unsettled() {
        [] => Ok(()),
        held => Err(format!("no world captured: an empty hash table, out of reach, in {}", held.join(", "))),
    }
}

/// The census of VM and CARRY as an image holds them
/// (`romacs_snapshot::Walk`): every kind with its count, bytes and layout;
/// the values that name something by an ordinal of this build's tables,
/// which another build numbers otherwise; and, in a process that mapped
/// the image, its arena's own counts of the bytes in use and free, against
/// which the walk's owned bytes show how much of the image is the values
/// it holds. The ordinals noted are the types `ordinals` names: a type that
/// comes to hold another is noted when it is added there.
#[must_use]
pub fn census<T: super::safe::Schema>(vm: &Vm, carry: &T) -> serde_json::Value {
    let mut observe = |value: &dyn std::any::Any, notes: &mut romacs_snapshot::Notes| ordinals(value, notes);
    let mut walk = romacs_snapshot::Walk::new(&mut observe);
    walk.value(vm);
    walk.value(carry);
    let mut census = walk.census();
    census["image"] = arena::image_census().map_or(serde_json::Value::Null, |arena| serde_json::json!({
        "used": arena.used, "small_free": arena.small_free, "slab_rest": arena.slab_rest,
        "runs_kept": arena.runs_kept, "runs_released": arena.runs_released,
    }));
    census
}

/// Count VALUE's ordinals of this build's tables into NOTES.
fn ordinals(value: &dyn std::any::Any, notes: &mut romacs_snapshot::Notes) {
    if let Some(value) = value.downcast_ref::<Value>() {
        if value.index_if(6).is_some() {
            notes.add("ordinal: a primitive, by its index in the primitive table", 1);
        }
    } else if value.downcast_ref::<crate::forwarded::Fwd>().is_some() {
        notes.add("ordinal: a forwarded variable, by its place in C_VARIABLES", 1);
    } else if let Some(slots) = value.downcast_ref::<crate::forwarded::PerBuffer>() {
        notes.add("ordinal: a buffer's per-buffer slots, by forwarded place", slots.slots() as u64);
    } else if value.downcast_ref::<crate::properties::Key>().is_some_and(|key| key.is_builtin()) {
        notes.add("ordinal: a built-in property key, at its fixed symbol slot", 1);
    } else if value.downcast_ref::<crate::PendingBody>().is_some() {
        notes.add("ordinal: a pending compiled body, its primitives as raw bits", 1);
    }
}

/// The tag of type T in an image: one carried as T is restored only as T.
/// An image serves the executable that made it, so T's `TypeId` there is
/// T's here.
fn carry_tag<T: ?Sized + 'static>() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    std::any::TypeId::of::<T>().hash(&mut hasher);
    hasher.finish()
}

/// T's name as an image keeps it: cut to `arena::CARRY_NAME` bytes.
fn carry_name<T: ?Sized>() -> [u8; arena::CARRY_NAME] {
    let mut name = [0; arena::CARRY_NAME];
    let full = std::any::type_name::<T>().as_bytes();
    let kept = full.len().min(name.len());
    name[..kept].copy_from_slice(&full[..kept]);
    name
}

/// The VM and carry of the image this process mapped, when it was made for
/// KEY and carried a T, with the process-global counters it depends on
/// restored. Taken once.
///
/// # Errors
///
/// Why not, for the world's record: no image mapped, one made for another
/// key, one made for another carry (naming both), or one restored already.
pub fn restore<T: super::safe::SnapshotSafe + 'static>(key: &[u8; 32]) -> Result<(Vm, T), String> {
    use std::sync::atomic::AtomicBool;
    static TAKEN: AtomicBool = AtomicBool::new(false);
    let fields = arena::mapped_image().ok_or("no image mapped")?;
    if fields.key != *key {
        return Err("made for another key".into());
    }
    // The tag decides, and the name, as far as the image keeps it, must
    // agree: two types would need both to coincide.
    if fields.carry != carry_tag::<T>() || fields.carry_name != carry_name::<T>() {
        let found = fields.carry_name.split(|&b| b == 0).next().unwrap_or_default();
        return Err(format!("made for the carry {}; this process needs {}", String::from_utf8_lossy(found), std::any::type_name::<T>()));
    }
    if TAKEN.swap(true, Ordering::AcqRel) {
        return Err("restored already".into());
    }
    crate::expand::raise_generated(fields.counters[0]);
    crate::char_table::restore_serials(fields.counters[1]);
    // UNSAFE(an image's root is a Box another process leaked: no type carries it across)
    // SAFETY: the image was made by this binary (KEY binds it) and carried a
    // T (its carry tag and name checked above), so its root is the
    // `Box<(Vm, T)>` `image_root` leaked, mapped where it was made; TAKEN
    // lets it be taken once.
    let mut root = unsafe { Box::from_raw(fields.root as *mut (Vm, T)) };
    // The at-rest fields are this process's to make, before anything runs.
    // Only the VM, the image's root, has them (`#[snapshot(root)]`).
    root.0.renew();
    // Profiler is `#[snapshot(at_rest)]`, so a live image captured with
    // profiling on restores with an idle profiler: recompute `call_flags`.
    root.0.sync_call_flags();
    // To this process the image is a generation no collection frees, and of
    // which a full reads only what may name the rest.
    root.0.make_image_permanent();
    // With the other counters of the process: what the VM stores from now
    // on is stamped at or above the epoch its last collection ended at.
    crate::epoch::raise(root.0.allocation.since);
    Ok(*root)
}

#[cfg(test)]
mod tests {
    use crate::{Value, Vm};

    /// A sparse image in memory (tmpfs) comes out whole, every page its
    /// own, so no later touch of it needs the filesystem's room; on another
    /// filesystem its holes stay. Each is tried where one is at hand.
    #[test]
    fn an_image_in_memory_has_no_holes_and_one_elsewhere_keeps_them() {
        use std::os::unix::fs::MetadataExt;
        let len = 16 << 20;
        // (whether it is in memory, the bytes allocated once filled) of a
        // sparse file made in DIR, or None where none can be made.
        let tried = |dir: &std::path::Path| {
            let path = dir.join(format!("romacs-image-holes-{}", std::process::id()));
            let file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).ok()?;
            let in_memory = rustix::fs::fstatfs(&file).is_ok_and(|fs| u32::try_from(fs.f_type).ok() == Some(super::TMPFS_MAGIC));
            let filled = file.set_len(len as u64).map_err(|e| e.to_string()).and_then(|()| super::whole_in_memory(&file, len));
            let allocated = std::fs::metadata(&path).map(|m| m.blocks() * 512);
            let _ = std::fs::remove_file(&path);
            filled.unwrap();
            Some((in_memory, allocated.unwrap()))
        };
        let found: Vec<(bool, u64)> = [std::path::PathBuf::from("/dev/shm"), std::env::temp_dir(), std::path::PathBuf::from("/var/tmp")]
            .iter().filter_map(|dir| tried(dir)).collect();
        if let Some((_, allocated)) = found.iter().find(|(in_memory, _)| *in_memory) {
            assert!(*allocated >= len as u64, "an image on tmpfs kept holes: {allocated} of {len} bytes");
        }
        if let Some((_, allocated)) = found.iter().find(|(in_memory, _)| !*in_memory) {
            assert!(*allocated < len as u64, "an image elsewhere lost its holes: {allocated} of {len} bytes");
        }
    }

    /// What a capture writes is one old generation: an entry made and a
    /// store since the last collection are settled before the write. The
    /// image's root takes only what `at_rest_for_image` returns.
    #[test]
    fn a_capture_settles_the_generations_before_it_writes() {
        use crate::hash::{HashTable, Test, Weakness};
        let mut vm = Vm::new();
        let old = vm.alloc_cons(Value::NIL, Value::NIL);
        let table = vm.allocate_object(crate::data::Object::HashTable(Box::new(HashTable::new(Test::Eq, Weakness::None, 8))));
        let mut roots = [old, table];
        vm.collect(&mut roots);
        assert_eq!(roots[1].index_if(0), Some(1), "the table is the first object");
        assert!(vm.generations_settled());
        // Each alone would leave the heap unsettled: a young entry, a dirty
        // old one, and a log.
        let unsettle: [fn(&mut Vm, Value); 3] = [
            |vm, _| { vm.alloc_cons(Value::NIL, Value::NIL); },
            |vm, old| vm.conses.set_car(old.index_if(3).unwrap(), Value::TRUE),
            |vm, old| vm.objects.log_a_put(0, old),
        ];
        for change in unsettle {
            change(&mut vm, roots[0]);
            assert!(!vm.generations_settled());
            vm = vm.at_rest_for_image(true).expect("a VM at rest").0;
            assert!(vm.generations_settled());
        }
    }

    /// An image's entries are the indices below each table's length, so a
    /// capture refuses a table with a free entry among them, before it
    /// writes anything.
    #[test]
    fn a_capture_refuses_a_table_with_a_hole() {
        let mut vm = Vm::new();
        let [a, _, c] = [(); 3].map(|()| vm.alloc_cons(Value::NIL, Value::NIL));
        let mut roots = [a, c];
        vm.collect(&mut roots);
        assert!(vm.conses.unused() > 0, "a hole between two live conses");
        let path = std::env::temp_dir().join(format!("romacs-dense-{}", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        let refused = super::capture(vm, (), &file, [0; 32]).unwrap_err();
        let written = file.metadata().unwrap().len();
        let _ = std::fs::remove_file(&path);
        assert!(refused.contains("not dense"), "{refused}");
        assert_eq!(written, 0, "nothing written");
    }

    /// A census meets the VM once and counts what it names by this build's
    /// tables: a fresh VM's function cells name every primitive. (Its
    /// forwarded variables' places are made as variables are first read.)
    #[test]
    fn a_census_counts_the_vm_and_its_ordinals() {
        let census = super::census(&Vm::new(), &());
        let vm = census["kinds"].as_array().unwrap().iter().find(|kind| kind["type"] == "romacs_vm::Vm").unwrap();
        assert_eq!(vm["count"], 1);
        let primitives = census["notes"]["ordinal: a primitive, by its index in the primitive table"].as_u64().unwrap_or(0);
        assert!(primitives >= crate::prim::count() as u64, "{}", census["notes"]);
    }

    #[test]
    fn the_collectors_reentry_state_is_at_rest_or_not_captured() {
        let not_captured = |change: fn(&mut Vm)| {
            let mut vm = Vm::new();
            assert_eq!(vm.world_quiescent(), Ok(()));
            change(&mut vm);
            vm.world_quiescent().unwrap_err()
        };
        assert!(not_captured(|vm| vm.mutator.stack.suspend()).contains("suspended_stacks"));
        assert!(not_captured(|vm| vm.mutator.running_engines = 1).contains("running_engines"));
        assert!(not_captured(|vm| vm.mutator.gc_holds = 1).contains("gc_holds"));
        assert!(not_captured(|vm| vm.mutator.rooted_write = true).contains("rooted_write"));
        assert!(not_captured(|vm| vm.mutator.deferred_writes.push((crate::watchers::NativeWrite::set(0, crate::Value::NIL), crate::Value::NIL))).contains("deferred_writes"));
        // A window's layout record, derived display state.
        assert!(not_captured(|vm| vm.display_state.record_laid_for_test()).contains("laid"));
    }
}
