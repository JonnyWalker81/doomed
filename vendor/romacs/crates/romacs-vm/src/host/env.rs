//! Process environment, launch markers, runtime tree discovery, and source
//! directory resolution.
use serde_json::json;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::fs::{Probe, canonicalize, entry_type, probe, read_to_string};
use super::process::current_exe;
use super::record::{Fact, FactClass, building, capturing, class, encoded, host_fact, note_uncaptured, p_read, path_json, record};
use super::runtime_epoch;

// HOST(pure): reads the environment, the arguments or a path: a query
pub fn getenv(name: &str) -> Option<OsString> {
    let value = crate::host_calls::counted("getenv", || env_var(OsStr::new(name)));
    if building() {
        env_read("host", name.as_bytes(), value.as_ref());
    }
    value
}

/// Environment NAME for a variable each process sets from its own
/// environment, which restore sets again (`Vm::world_reinit`): none in a
/// world build, so a world holds no process's value and binds none; this
/// process's otherwise.
// HOST(pure): reads the environment, the arguments or a path: a query
pub fn per_process_env(name: &str) -> Option<OsString> {
    if capturing() { None } else { getenv(name) }
}

/// Whether this process runs one test alone, as nextest's process per test
/// runs each (every check runs them so): a test's world may be mapped only
/// then (`World::for_test`).
// HOST(pure): reads the environment, the arguments or a path: a query
#[must_use]
pub fn one_test_process() -> bool {
    std::env::var_os("NEXTEST_EXECUTION_MODE").is_some_and(|mode| mode == "process-per-test")
}

/// This process's arguments after its executable's name: what a builder of
/// a test's world runs this executable with, to run the same test again.
// HOST(pure): reads the environment, the arguments or a path: a query
#[must_use]
pub fn own_arguments() -> Vec<OsString> {
    std::env::args_os().skip(1).collect()
}

/// SHA-256 of the sorted, NUL-terminated epoch fragment names at build time.
pub(crate) const RUNTIME_EPOCH: &str = env!("ROMACS_RUNTIME_EPOCH");

/// The file beside an executable that names its runtime tree, for one that
/// was copied out of its build: one line, a directory, relative to the file's
/// own directory or absolute.
pub const RUNTIME_RECORD: &str = "romacs-runtime-root";

/// The runtime tree (lisp/, etc/), found from where the
/// executable is, never from where it was once built:
///   1. `ROMACS_RUNTIME_ROOT`, said outright (the Nix wrapper sets it);
///   2. `share/romacs` beside the executable's `bin/` (an installation, or an
///      unpacked release, wherever it lives), or the executable's own
///      directory when the tree was laid out around it (a test install);
///   3. the tree [`RUNTIME_RECORD`] beside the executable names (a copy of a
///      development build);
///   4. the tree it was built in, while it still sits in that build's Cargo
///      target directory.
///
/// The tree found must be one of this executable's generation. With none
/// found, or a wrong one, the process says which and why and ends: loading
/// another tree's Lisp and data into this executable fails later, and
/// far from the cause.
///
/// It is found once, the first time it is asked for, and is the session's
/// from then on: a target directory cleaned or a variable changed under a
/// running session moves nothing and ends nothing. A build that records what
/// it reads has the session's tree in its record, read again as it is now:
/// the tree a session finds by its true name, however it was found or
/// spelled (`ROMACS_RUNTIME_ROOT` naming the tree through a symlink or a
/// directory linking its lisp/ and etc/, or the tree the executable's place
/// gives, is the same tree), and its generation. A tree that has stopped being this executable's is noted,
/// and that build is not published; the session goes on.
// HOST(pure): finds the runtime tree by path, once per process, as its first VM starts; a process
// with none says why and exits, which ends every segment rather than escaping one
pub fn runtime_root() -> PathBuf {
    found_runtime().unwrap_or_else(|why| {
        eprintln!("romacs: no usable runtime tree: {why}\n  \
                   Set ROMACS_RUNTIME_ROOT to a Romacs tree (the directory holding lisp/ and etc/), \
                   or name one in a file `{RUNTIME_RECORD}' beside the executable.");
        std::process::exit(2)
    })
}

/// The runtime tree's lisp/PATH, or why this process has none: the VM's
/// own Lisp (lisp/vm/) is read from its tree, never from a copy compiled
/// into the executable.
///
/// # Errors
///
/// Why no runtime tree was found ([`runtime_root`]).
// HOST(block): finds the runtime tree, reading its record by path once per process: a FIFO blocks
pub fn runtime_lisp(path: &str) -> Result<PathBuf, String> {
    found_runtime().map(|root| root.join("lisp").join(path))
}

/// [`runtime_root`], or why there is none, for a lookup that has a
/// fallback: a process with no runtime tree goes on.  Found once, by its
/// true name ([`true_tree`]): every file of the tree is then named one way
/// in every session, as what is keyed by the names of the files a build
/// read (a compile identity, `world::store::lisp_digest`) needs.
fn found_runtime() -> Result<PathBuf, String> {
    static FOUND: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
    let root = FOUND.get_or_init(|| located_runtime().map(|root| true_tree(&root))).as_ref().map_err(String::clone)?;
    if building() {
        match runtime_tree(root) {
            Ok(()) => host_fact("runtime-root", path_json(root)),
            Err(why) => note_uncaptured("runtime-tree", json!({"path": path_json(root), "why": why})),
        }
    }
    Ok(root.clone())
}

/// The tree ROOT names, by its true name: the directory its lisp/ and etc/
/// truly lie in, when that is one directory, else ROOT resolved. A
/// directory linking both into another tree is that tree, as a link to it
/// is: an installation's top directory whose lisp/ and etc/ link its
/// share/romacs/ names the tree its executable finds beside its bin/.
fn true_tree(root: &Path) -> PathBuf {
    // The directory holding NAME as its own NAME, not under another name.
    let holder = |name: &str| canonicalize(root.join(name)).ok()
        .filter(|path| path.file_name().is_some_and(|n| n == name))
        .and_then(|path| path.parent().map(Path::to_path_buf));
    match (holder("lisp"), holder("etc")) {
        (Some(lisp), Some(etc)) if lisp == etc => lisp,
        _ => canonicalize(root).unwrap_or_else(|_| root.to_path_buf()),
    }
}

/// [`runtime_root`], or why there is none.
fn located_runtime() -> Result<PathBuf, String> {
    let exe = current_exe().ok();
    let (root, from) = if let Some(dir) = getenv("ROMACS_RUNTIME_ROOT") {
        (PathBuf::from(dir), "ROMACS_RUNTIME_ROOT")
    } else if let Some(root) = exe.as_deref().and_then(installed_root) {
        (root, "share/romacs beside the executable")
    } else if let Some(root) = exe.as_deref().and_then(Path::parent).filter(|dir| probe(Probe::IsDir, dir.join("lisp"))) {
        (root.to_path_buf(), "the executable's own directory")
    } else if let Some(root) = exe.as_deref().and_then(recorded_root) {
        (root, "named beside the executable")
    } else if exe.as_deref().is_some_and(|exe| in_build_target(exe, &build_root())) {
        (build_root(), "the tree this executable was built in")
    } else {
        let exe = exe.map_or_else(|| "this executable".to_owned(), |exe| exe.display().to_string());
        return Err(format!("{exe} is neither installed (no share/romacs beside its bin/, no tree around it), nor in its build's target directory, and names no tree"));
    };
    runtime_tree(&root).map_err(|why| format!("{} ({from}) {why}", root.display()))?;
    Ok(root)
}

/// `PREFIX/share/romacs` for an executable `PREFIX/bin/NAME`, when it holds a
/// `lisp/` directory.
fn installed_root(exe: &Path) -> Option<PathBuf> {
    let root = exe.parent()?.parent()?.join("share/romacs");
    probe(Probe::IsDir, root.join("lisp")).then_some(root)
}

/// The tree [`RUNTIME_RECORD`] beside EXE names, when there is such a file.
fn recorded_root(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let text = read_to_string(dir.join(RUNTIME_RECORD)).ok()?;
    let named = text.lines().next().map(str::trim).filter(|line| !line.is_empty())?;
    let tree = dir.join(named);          // an absolute name replaces DIR
    // The directory's own name, as file names under it are compared with it.
    Some(canonicalize(&tree).unwrap_or(tree))
}

/// The file in a Cargo profile directory (`target/PROFILE`) that lists the
/// trees built into it, one a line: this crate's build script adds its own.
pub const BUILD_TREES: &str = "romacs-build-trees";

/// Whether EXE is in a Cargo profile directory (or its `deps` or `examples`)
/// that TREE was built into, by that directory's own list. An executable
/// carried into another build's target directory finds a list without its
/// tree, and one carried anywhere else finds none: it has left its build,
/// and the tree compiled into it is no longer its own to assume.
///
/// Decided, not missed: the list says which checkouts built into a
/// directory, not which directory built this executable. One carried into
/// a pooled target that also built the same checkout path is taken for that
/// directory's own, and assumes that same path. Naming the build's directory
/// in the executable would close that, and would make one tree build a
/// different executable in every target directory; checks key their results
/// on the executable, so that was the dearer loss. What a checkout holds
/// after a build is not this rule's to judge either: Lisp edited under a
/// build is meant to be picked up.
fn in_build_target(exe: &Path, tree: &Path) -> bool {
    let Some(dir) = exe.parent() else { return false };
    let profile = match dir.file_name().and_then(OsStr::to_str) {
        Some("deps" | "examples") => dir.parent().unwrap_or(dir),
        _ => dir,
    };
    read_to_string(profile.join(BUILD_TREES)).is_ok_and(|built| built.lines().any(|line| Path::new(line) == tree))
}

/// Whether ROOT is a runtime tree of this executable's generation, or why not.
/// The runtime-root fact is published only after this check passes. Recording
/// the listing here would key that same fact to the directory's enumeration order.
fn runtime_tree(root: &Path) -> Result<(), String> {
    if !probe(Probe::IsDir, root.join("lisp")) || !probe(Probe::IsDir, root.join("etc")) {
        return Err("is not a Romacs runtime tree (it has no lisp or no etc)".into());
    }
    let wanted = RUNTIME_EPOCH;
    let directory = root.join(runtime_epoch::DIRECTORY);
    let generation = crate::host_calls::counted("runtime-epoch", || {
        std::fs::read_dir(&directory)
            .and_then(|entries| runtime_epoch::digest(entries.map(|entry| entry.map(|entry| entry.file_name()))))
    });
    match generation {
        Ok(found) if found == wanted => Ok(()),
        Ok(found) => Err(format!("is a runtime tree of generation {found}, and this executable was built for generation {wanted}")),
        Err(error) => Err(format!("has no runtime generation ({}: {error}), and this executable was built for generation {wanted}", runtime_epoch::DIRECTORY)),
    }
}

/// The link in a runtime tree naming the Romacs source tree it was
/// installed from: an installed runtime holds Lisp, not Rust.
pub const SOURCE_LINK: &str = "source";

/// The Romacs source tree this build came from, `source-directory':
/// `ROMACS_SOURCE_DIRECTORY` when set, read as each process's own as SHELL
/// is (`per_process_env`: a world build reads and records none, and a
/// restored VM asks again, `Vm::world_reinit`), none if it names no tree;
/// else the tree the runtime tree's [`SOURCE_LINK`] names, else the build's
/// own root while it is a git checkout of one and the runtime tree is that
/// checkout's (a development binary's), else none.  An installation's
/// processes never name the checkout it was built from, which its installer
/// deletes: the worlds and compiled Lisp they make would record it, and
/// their every later process would find them stale.  A gate's build
/// slot mirrors a checkout without `.git`, so a build made there names no
/// tree it would not find again.  Every way of starting a session finds the
/// same one, as the link belongs to the runtime tree.  The checks are kinds
/// of entry, not stats: a world built while the tree is edited stays valid
/// when a file under it is added or renamed, or a commit touches `.git`.
// HOST(block): finds the runtime tree, reading its record by path once per process: a FIFO blocks
pub fn source_directory() -> Option<PathBuf> {
    source_directory_from(per_process_env("ROMACS_SOURCE_DIRECTORY"), || found_runtime().ok(), &build_root())
}

/// [`source_directory`] from the variable's VALUE, the runtime tree RUNTIME
/// gives if there is one, and the build's ROOT.
fn source_directory_from(value: Option<OsString>, runtime: impl FnOnce() -> Option<PathBuf>, root: &Path) -> Option<PathBuf> {
    let tree = |dir: &Path| probe(Probe::IsDir, dir.join("crates/romacs-vm/src/prims"));
    if let Some(dir) = value.filter(|d| !d.is_empty()).map(PathBuf::from) {
        // Absolute, so a buffer's own directory never resolves it.
        return std::path::absolute(&dir).ok().filter(|dir| tree(dir));
    }
    let runtime = runtime();
    // The tree itself, so its files are visited under their own names.
    if let Some(linked) = runtime.as_ref().map(|dir| dir.join(SOURCE_LINK)).filter(|linked| tree(linked)) {
        return canonicalize(&linked).ok();
    }
    // Asked of the file system directly, unrecorded: for an installation
    // the answer is the same whether its checkout exists or not.
    let installed = runtime.is_some_and(|dir| std::fs::canonicalize(&dir).ok() != std::fs::canonicalize(root).ok());
    (!installed && tree(root) && entry_type(&root.join(".git")).is_ok()).then(|| root.to_path_buf())
}

/// The checkout this crate was built from: a compile-time path that no
/// installed system has, kept for development binaries under `target/`.
/// It is the manifest directory's grandparent itself, not `DIR/../..`:
/// `data-directory' and the other runtime directories are directory names
/// as GNU's are, so file names built from them compare equal to their
/// expansions (find-func's library completion, bug#43393's test).
fn build_root() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest.parent().and_then(Path::parent).map_or_else(|| manifest.join("../.."), Path::to_path_buf)
}

/// A read of environment NAME through FORM: a K name is recorded with its
/// launch VALUE, a P name is a P read.
fn env_read(form: &str, name: &[u8], value: Option<&OsString>) {
    let shown = String::from_utf8_lossy(name);
    match class(Fact::Env(name), None) {
        // A compile process (`Mode::Record`) pins nothing: a per-process
        // name it reads is an input like any other.
        FactClass::P if capturing() => p_read(Fact::Env(name), format!("env {shown} ({form})")),
        _ => record("env", json!({"form": form, "name": encoded(name), "value": value.map(|v| encoded(v.as_bytes()))})),
    }
}

/// The launch protocol's variables: each tells this process what to be (a
/// world builder, and the lock it is handed; a compile's parent, and where it
/// records). They are this process's alone:
/// it acts on each once (`take_marker`), its Lisp's environment lists leave
/// them out (`env_snapshot`), and no child inherits them (`command`,
/// `inherited_env`); a child that is to have one is given it. The
/// environment itself is never changed to hide them: a change while another
/// thread reads it is undefined behaviour in the C library.
pub const LAUNCH_MARKERS: [&str; 4] =
    ["ROMACS_WORLD_BUILD", "ROMACS_WORLD_LOCK_FD", "ROMACS_COMPILE_RECORD", "ROMACS_COMPILE_PARENT"];

fn is_marker(name: &OsStr) -> bool {
    LAUNCH_MARKERS.iter().any(|marker| name == *marker)
}

/// Variable NAME of the environment as this process's own lookups and its
/// world's facts see it: a launch marker is not there (`take_marker` reads
/// one), so a world a builder made records none and matches a launch's.
fn env_var(name: &OsStr) -> Option<OsString> {
    if is_marker(name) { None } else { std::env::var_os(name) }
}

/// The launch markers this process has not acted on yet, read from the
/// environment on first use.
static MARKERS: std::sync::Mutex<Option<Vec<(&str, OsString)>>> = std::sync::Mutex::new(None);

fn with_markers<R>(f: impl FnOnce(&mut Vec<(&'static str, OsString)>) -> R) -> R {
    let mut markers = MARKERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(markers.get_or_insert_with(|| LAUNCH_MARKERS.iter().filter_map(|m| Some((*m, std::env::var_os(m)?))).collect()))
}

/// Launch marker NAME's value, the first time it is asked for: a process
/// acts on its marker once (a lock descriptor has one owner, a parent one
/// watch), so a second take finds none, as a removed variable did.
// HOST(take): takes a launch marker once: host input (the environment) a second take no longer sees
pub fn take_marker(name: &str) -> Option<OsString> {
    debug_assert!(LAUNCH_MARKERS.contains(&name), "{name} is not a launch marker");
    with_markers(|markers| markers.iter().position(|(m, _)| *m == name).map(|at| markers.remove(at).1))
}

/// Whether launch marker NAME is there to take.
// HOST(pure): reads the environment, the arguments or a path: a query
pub fn has_marker(name: &str) -> bool {
    debug_assert!(LAUNCH_MARKERS.contains(&name), "{name} is not a launch marker");
    with_markers(|markers| markers.iter().any(|(m, _)| *m == name))
}

/// This process's environment as a child it starts inherits it: without
/// the launch markers. For a child another process starts for this one
/// (the terminal's shell, by the keeper); `command`'s children have it
/// already.
// HOST(pure): reads the environment, the arguments or a path: a query
pub fn inherited_env() -> Vec<(OsString, OsString)> {
    std::env::vars_os().filter(|(name, _)| !is_marker(name)).collect()
}

/// The process environment, in the host's order, without the launch
/// markers: what `process-environment` starts as.
// HOST(pure): reads the environment, the arguments or a path: a query
pub fn env_snapshot() -> Vec<(OsString, OsString)> {
    if building() {
        p_read(Fact::Environment, "environment".into());
    }
    crate::host_calls::counted("environment", inherited_env)
}

/// Which Lisp list a Rust environment lookup walks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvList {
    /// `process-environment`.
    Process,
    /// `initial-environment`.
    Initial,
    /// A list the caller passed.
    Explicit,
}

/// A Rust lookup of NAME in a Lisp environment list. The lookup itself reads
/// Lisp data; this marks it as a host fact, recorded with the launch value
/// whatever list was walked. A no-op in `Mode::Off`.
// HOST(pure): reads the environment, the arguments or a path: a query
pub fn lisp_env(list: EnvList, name: &[u8]) {
    if building() {
        let form = match list { EnvList::Process => "process", EnvList::Initial => "initial", EnvList::Explicit => "explicit" };
        env_read(form, name, env_var(OsStr::from_bytes(name)).as_ref());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;
    use super::super::fs::read_dir;
    use super::super::record::{Pinned, begin_recipe, decoded, enter_build, leave_build};

    /// A copy of a development build names its tree in a file beside it:
    /// absolute, or relative to the file. No file, no tree.
    #[test]
    fn a_copied_executable_reads_the_tree_named_beside_it() {
        let dir = std::env::temp_dir().join(format!("romacs-runtime-record-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let exe = dir.join("bin/romacs-vm-gui");
        assert_eq!(recorded_root(&exe), None);
        std::fs::write(dir.join("bin").join(RUNTIME_RECORD), "../tree\n").unwrap();
        assert_eq!(recorded_root(&exe), Some(dir.join("bin/../tree")), "a tree that is not there keeps the name given");
        std::fs::create_dir_all(dir.join("tree")).unwrap();
        assert_eq!(recorded_root(&exe), Some(std::fs::canonicalize(dir.join("tree")).unwrap()), "one that is there has its own name, with no parent steps");
        std::fs::write(dir.join("bin").join(RUNTIME_RECORD), "/somewhere/else\n").unwrap();
        assert_eq!(recorded_root(&exe), Some(PathBuf::from("/somewhere/else")));
        std::fs::write(dir.join("bin").join(RUNTIME_RECORD), "\n").unwrap();
        assert_eq!(recorded_root(&exe), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Only an executable in a target directory its tree was built into may
    /// assume that tree. The directory's list decides, not its shape:
    /// another build's target, and any other directory, give it nothing to
    /// assume. (Made-up directories only: this test's own executable may
    /// have been carried off by an archive, with its tree said outright.)
    #[test]
    fn only_an_executable_in_a_target_its_tree_built_into_assumes_that_tree() {
        let tree = build_root();
        let dir = std::env::temp_dir().join(format!("romacs-runtime-target-{}", std::process::id()));
        for sub in ["gate/deps", "gate/examples", "gate/.fingerprint", "gate/build"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let places = ["gate/romacs-vm-gui", "gate/deps/some_test-0123456789abcdef", "gate/examples/demo"];
        assert!(places.iter().all(|place| !in_build_target(&dir.join(place), &tree)), "a target's shape is no list");
        std::fs::write(dir.join("gate").join(BUILD_TREES), "/another/checkout\n").unwrap();
        assert!(places.iter().all(|place| !in_build_target(&dir.join(place), &tree)), "another build's target");
        std::fs::write(dir.join("gate").join(BUILD_TREES), format!("/another/checkout\n{}\n", tree.display())).unwrap();
        assert!(places.iter().all(|place| in_build_target(&dir.join(place), &tree)));
        assert!(!in_build_target(&dir.join("gate/elsewhere/romacs-vm-gui"), &tree));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A tree has one name however it is named: itself, a link to it, and
    /// an installation's top directory linking its lisp/ and etc/ are the
    /// tree; a directory linking them into two trees is itself.
    #[test]
    fn a_runtime_tree_is_named_by_where_its_lisp_and_etc_lie() {
        let dir = std::env::temp_dir().join(format!("romacs-true-tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tree = dir.join("install/share/romacs");
        for sub in ["lisp", "etc"] {
            std::fs::create_dir_all(tree.join(sub)).unwrap();
            std::os::unix::fs::symlink(Path::new("share/romacs").join(sub), dir.join("install").join(sub)).unwrap();
        }
        std::os::unix::fs::symlink(&tree, dir.join("link")).unwrap();
        std::os::unix::fs::symlink(dir.join("install"), dir.join("current")).unwrap();
        let tree = std::fs::canonicalize(&tree).unwrap();
        for name in ["install/share/romacs", "link", "install", "current"] {
            assert_eq!(true_tree(&dir.join(name)), tree, "{name}");
        }
        std::fs::create_dir_all(dir.join("other/etc")).unwrap();
        std::fs::create_dir(dir.join("mixed")).unwrap();
        std::os::unix::fs::symlink(tree.join("lisp"), dir.join("mixed/lisp")).unwrap();
        std::os::unix::fs::symlink(dir.join("other/etc"), dir.join("mixed/etc")).unwrap();
        assert_eq!(true_tree(&dir.join("mixed")), std::fs::canonicalize(dir.join("mixed")).unwrap());
        std::fs::create_dir_all(dir.join("renamed/custom-lisp")).unwrap();
        std::fs::create_dir(dir.join("renamed/etc")).unwrap();
        std::fs::create_dir(dir.join("aliased")).unwrap();
        std::os::unix::fs::symlink(dir.join("renamed/custom-lisp"), dir.join("aliased/lisp")).unwrap();
        std::os::unix::fs::symlink(dir.join("renamed/etc"), dir.join("aliased/etc")).unwrap();
        assert_eq!(true_tree(&dir.join("aliased")), std::fs::canonicalize(dir.join("aliased")).unwrap(), "lisp/ under another name");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A tree is the executable's own only with its generation: a directory
    /// that is no tree, a tree with no generation and a tree of another are
    /// each noted, by name.
    #[test]
    fn a_runtime_tree_must_be_of_the_executables_generation() {
        assert_eq!(runtime_tree(&build_root()), Ok(()));
        let dir = std::env::temp_dir().join(format!("romacs-runtime-tree-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(runtime_tree(&dir).unwrap_err().contains("not a Romacs runtime tree"));
        std::fs::create_dir_all(dir.join("lisp")).unwrap();
        std::fs::create_dir_all(dir.join("etc")).unwrap();
        assert!(runtime_tree(&dir).unwrap_err().contains("has no runtime generation"));
        let fragments = dir.join(runtime_epoch::DIRECTORY);
        std::fs::create_dir(&fragments).unwrap();
        for entry in std::fs::read_dir(build_root().join(runtime_epoch::DIRECTORY)).unwrap() {
            std::fs::write(fragments.join(entry.unwrap().file_name()), "Unrelated wording\n").unwrap();
        }
        assert_eq!(runtime_tree(&dir), Ok(()));
        std::fs::write(fragments.join("2026-11-26-extra-test-fragment"), "New contract\n").unwrap();
        let found = runtime_epoch::digest(read_dir(fragments).unwrap().map(|entry| entry.map(|entry| entry.file_name()))).unwrap();
        let reason = runtime_tree(&dir).unwrap_err();
        assert!(reason.contains(&format!("generation {found}")), "{reason}");
        assert!(reason.contains(&format!("generation {RUNTIME_EPOCH}")), "{reason}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The build tree is a directory name with no `..` in it, so the
    /// runtime directories built from it are what they expand to.
    #[test]
    fn the_build_root_has_no_parent_steps() {
        let root = build_root();
        assert!(root.is_absolute(), "{}", root.display());
        assert!(!root.components().any(|c| matches!(c, std::path::Component::ParentDir)), "{}", root.display());
        assert!(root.join("lisp").is_dir() && root.join("etc").is_dir(), "{}", root.display());
    }

    /// A world built from a checkout keys only the kinds of the tree's
    /// entries, never their times, so editing the tree leaves it valid.
    #[test]
    fn source_directory_keys_no_times_of_the_tree() {
        enter_build(Pinned { clock: SystemTime::UNIX_EPOCH, pid: 0, seed: [0; 4] });
        begin_recipe();
        let found = source_directory();
        let trace = leave_build().expect("a build trace");
        let root = build_root();
        let watched = [root.join("crates/romacs-vm/src/prims"), root.join(".git")];
        let probes: Vec<_> = trace["records"].as_array().unwrap().iter()
            .filter(|r| r["kind"] == "probe" && watched.iter().any(|p| decoded(&r["path"]).as_deref() == Some(p.as_os_str().as_bytes())))
            .map(|r| r["probe"].as_str().unwrap_or("").to_owned())
            .collect();
        assert!(!probes.is_empty(), "the tree checks are recorded");
        assert!(probes.iter().all(|p| p == "IsDir" || p == "entry-type"), "{probes:?}, found {found:?}");
    }

    /// An installed runtime holds no Rust: its `source` link names the
    /// tree; the variable comes first. The build's own checkout only for a
    /// runtime tree that is that checkout, or none: an installation never
    /// names the checkout it was built from.
    #[test]
    fn source_directory_follows_the_runtime_trees_link() {
        let dir = std::env::temp_dir().join(format!("romacs-source-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tree = |name: &str| {
            let tree = dir.join(name);
            std::fs::create_dir_all(tree.join("crates/romacs-vm/src/prims")).unwrap();
            std::fs::canonicalize(tree).unwrap()
        };
        let (checkout, build, named) = (tree("checkout"), tree("build"), tree("named"));
        std::fs::create_dir(build.join(".git")).unwrap();
        let runtime = dir.join("runtime");
        std::fs::create_dir(&runtime).unwrap();
        std::os::unix::fs::symlink(&checkout, runtime.join(SOURCE_LINK)).unwrap();
        let found = |value: Option<&Path>, runtime: &Path| {
            source_directory_from(value.map(|v| v.as_os_str().to_owned()), || Some(runtime.to_path_buf()), &build)
        };
        assert_eq!(found(None, &runtime), Some(checkout.clone()), "the link before the build's checkout");
        assert_eq!(found(Some(&named), &runtime), Some(named.clone()), "the variable before the link");
        assert_eq!(found(None, &dir.join("unlinked")), None, "an installed tree without a link: none, not the build's checkout");
        assert_eq!(found(None, &build), Some(build.clone()), "the runtime tree is the build's checkout: it");
        assert_eq!(source_directory_from(None, || None, &build), Some(build.clone()), "no runtime tree: the build's checkout");
        std::fs::remove_dir_all(&checkout).unwrap();
        assert_eq!(found(None, &runtime), None, "a link to no tree: none");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A world built by an installation, whose runtime tree is not the
    /// checkout its binary was built from, records nothing of that
    /// checkout: it holds once the checkout is gone.
    #[test]
    fn an_installations_build_records_nothing_of_its_checkout() {
        let dir = std::env::temp_dir().join(format!("romacs-installed-build-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let checkout = dir.join("checkout");
        std::fs::create_dir_all(checkout.join("crates/romacs-vm/src/prims")).unwrap();
        std::fs::create_dir(checkout.join(".git")).unwrap();
        let installed = dir.join("share/romacs");
        std::fs::create_dir_all(&installed).unwrap();
        enter_build(Pinned { clock: SystemTime::UNIX_EPOCH, pid: 0, seed: [0; 4] });
        begin_recipe();
        let found = source_directory_from(None, || Some(installed.clone()), &checkout);
        let trace = leave_build().expect("a build trace");
        assert_eq!(found, None);
        let named: Vec<_> = trace["records"].as_array().unwrap().iter()
            .filter(|r| decoded(&r["path"]).is_some_and(|p| p.starts_with(checkout.as_os_str().as_bytes())))
            .collect();
        assert!(named.is_empty(), "records of the checkout: {named:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An unpacked release finds its runtime tree beside its `bin/`; a
    /// development binary under `target/` has none there.
    #[test]
    fn installed_root_is_share_romacs_beside_bin() {
        let prefix = std::env::temp_dir().join(format!("romacs-installed-root-{}", std::process::id()));
        let exe = prefix.join("bin/romacs-vm-gui");
        assert_eq!(installed_root(&exe), None);
        std::fs::create_dir_all(prefix.join("share/romacs/lisp")).unwrap();
        assert_eq!(installed_root(&exe), Some(prefix.join("share/romacs")));
        std::fs::remove_dir_all(&prefix).unwrap();
    }
}
