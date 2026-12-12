//! The VM up to the batch chain's end from a world image
//! (`romacs_vm::world`): the heap as the chain left it at GNU's dump point
//! (`romacs--dumping`), mapped back at the address it was made at, so a
//! session skips the chain's ~0.6 s of reading, expanding and compiling
//! Lisp. Each restored process takes the per-process startup steps itself
//! (`romacs-world-restart`), so one world serves every HOME and locale.
//!
//! The world is keyed by this executable's content and the libraries it
//! loaded (dyld's images and the OS build on macOS), and by [`recipe`]: the
//! Lisp tree and the load path. Its manifest records every file the build
//! read, and a launch checks each again (by identity, then content), so
//! an edited Lisp file makes the world stale. A missing or stale world
//! boots the chain from source while a detached builder, holding the
//! world's lock, makes it for the next session; a session never waits for
//! one. An image that is truncated, or whose digest no longer matches its
//! manifest, is refused, and the session boots from source.
//!
//! The store is `--world-store DIR`, else `$NEOMACS_WORLD_STORE`, else
//! `$XDG_CACHE_HOME/neomacs/worlds`, else `~/.cache/neomacs/worlds`.
//! `ROMACS_WORLD=off` boots from source. `NEOMACS_WORLD_TRACE=1` says on
//! stderr which way a session booted and why.

use romacs_vm::Vm;
use romacs_vm::world::store::{Launch, World};
use std::path::{Path, PathBuf};

/// The VM at the batch chain's end, past its startup steps, on GNU
/// batch's 80 by 25 frame of one-pixel cells: restored from STORE's world
/// when that holds, else booted from source. A builder process builds the
/// world here and exits.
pub fn boot(store: Option<PathBuf>) -> Result<Vm, String> {
    let t0 = std::time::Instant::now();
    let lisp = super::lisp_dir()?;
    let load_path = super::load_path::batch_load_path(&lisp)?;
    let Some(world) = open(store, &lisp, &load_path) else { return chain(&lisp, &load_path) };
    match world.launch::<()>(|| builder_args(&world), false, |_| {}) {
        Launch::Restored { mut vm, .. } => {
            let t1 = std::time::Instant::now();
            vm.world_reinit();
            let t2 = std::time::Instant::now();
            vm.eval_source("(romacs-world-restart)")?;
            trace(&serde_json::json!({"mode": "restored", "store": world.store, "launch_ms": (t1 - t0).as_secs_f64() * 1e3,
                                      "reinit_ms": (t2 - t1).as_secs_f64() * 1e3, "restart_ms": t2.elapsed().as_secs_f64() * 1e3}));
            Ok(*vm)
        }
        Launch::Build => {
            // Room for this world among its family's (the same recipe from
            // this executable's path): each rebuilt binary makes a new key,
            // and the images it leaves behind are ~160 MiB each.
            if let Err(error) = world.prune_family() {
                eprintln!("neomacs-world: prune failed: {error}");
            }
            let result = build(&world, &lisp, &load_path);
            if let Err(error) = &result {
                eprintln!("neomacs-world: build failed: {error}");
            }
            std::process::exit(i32::from(result.is_err()))
        }
        Launch::Chain { reason } => {
            trace(&serde_json::json!({"mode": "source", "reason": reason}));
            chain(&lisp, &load_path)
        }
    }
}

/// The world over LISP in STORE, or the default store; None when worlds
/// are off or the store cannot be used.
fn open(store: Option<PathBuf>, lisp: &Path, load_path: &[PathBuf]) -> Option<World> {
    if romacs_vm::world::store::disabled() {
        return None;
    }
    let store = store.or_else(default_store)?;
    match World::new(store, recipe(lisp, load_path)) {
        Ok(world) => Some(world),
        Err(reason) => {
            trace(&serde_json::json!({"mode": "source", "reason": reason.to_string()}));
            None
        }
    }
}

/// `$NEOMACS_WORLD_STORE`, else `$XDG_CACHE_HOME/neomacs/worlds`, else
/// `~/.cache/neomacs/worlds`: absolute paths only.
pub(crate) fn default_store() -> Option<PathBuf> {
    let absolute = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    absolute("NEOMACS_WORLD_STORE")
        .or_else(|| absolute("XDG_CACHE_HOME").map(|c| c.join("neomacs/worlds")))
        .or_else(|| absolute("HOME").map(|h| h.join(".cache/neomacs/worlds")))
}

/// What keys the world beside the executable and its libraries: this
/// boot, its frame, the Lisp tree and the load path the launcher computed
/// from it (the build's own file reads are its manifest's records).
fn recipe(lisp: &Path, load_path: &[PathBuf]) -> Vec<String> {
    let exe = std::env::current_exe().map_or_else(|e| e.to_string(), |p| p.display().to_string());
    let path: Vec<String> = load_path.iter().map(|p| p.display().to_string()).collect();
    vec!["consumer neomacs".into(), "launch batch".into(), format!("exe {exe}"), "geometry 80 25 1 1".into(),
         format!("lisp {}", lisp.display()), format!("load-path {}", serde_json::to_string(&path).unwrap_or_default())]
}

/// A builder's arguments: the store, absolute, then `--batch`, which
/// reaches [`boot`], where the builder builds and exits.
fn builder_args(world: &World) -> Vec<std::ffi::OsString> {
    vec!["--world-store".into(), world.store.clone().into(), "--batch".into()]
}

/// The batch chain from source over LISP on GNU batch's initial terminal
/// frame, 80 columns by 25 lines of 1x1 characters.
fn chain(lisp: &Path, load_path: &[PathBuf]) -> Result<Vm, String> {
    let mut vm = Vm::new();
    vm.world_begin();
    vm.set_frame_geometry(80, 25, 1, 1)?;
    super::boot(&mut vm, lisp, load_path)?;
    Ok(vm)
}

/// The builder: the chain in build mode up to GNU's dump point, then the
/// world published.
fn build(world: &World, lisp: &Path, load_path: &[PathBuf]) -> Result<usize, String> {
    world.begin_build().map_err(|e| e.to_string())?;
    romacs_vm::host::end_at_dump_point();
    let built = world.build(|| Ok((chain(lisp, load_path)?, (), serde_json::Value::Null)))?;
    trace(&serde_json::json!({"event": "world-build", "image_bytes": built}));
    Ok(built)
}

fn trace(what: &serde_json::Value) {
    if std::env::var_os("NEOMACS_WORLD_TRACE").is_some() {
        eprintln!("neomacs-world: {what}");
    }
}
