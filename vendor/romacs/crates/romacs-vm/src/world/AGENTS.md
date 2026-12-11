# crates/romacs-vm/src/world
World builds and their images: the VM's side of a build's recipe, an
image's capture and restore (`crates/romacs-vm/src/world/image.rs`), the
arenas images live in, and live images, the running session copied at
idle for its workers to adopt (`crates/romacs-vm/src/world/save.rs`).

## Contracts
- A live image pass reads the VM and never writes it. Its copy allocates
  from the save arena only inside a step, on the VM's thread. Anything that
  runs between two steps (a call, an allocation, a collection, a function
  definition) abandons the pass and drops its arena whole.
- When an image is due is native and allocates nothing: idle for the
  delay and a feature loaded since the last image; one refused as it began
  is tried again only after a collection. Lisp runs only as a pass begins,
  after a quiet half second, and input, output or a timer abandons a pass
  at once (`crates/romacs-vm-gui/src/live_image.rs`).
- Off a pass, an allocation or a free reads the one word it read before
  (`ROUTE`): an adopted process tells its route by one comparison.
- A worker of a live image has the session as it was when the pass began.
  What was set since, it gets as arguments; a job whose `:require` names a
  feature the image lacks starts from the world (`lisp/vm/live-image.el`).
  One zygote serves every image's feature set.
- A worker runs nothing of the session's process: its processes read as
  killed with no sentinel or filter, its exit hooks are gone. The image
  before the last stays while a worker may start from it, and one that
  cannot open its image boots from the world, which stays. A session
  removes its images as it ends; the next sweeps those of dead ones.

## Tests
- `cargo test -p romacs-vm --test live_image`: a copy in steps, the VM
  untouched by a completed or abandoned pass, a child adopting the image.
- `cargo test -p romacs-snapshot --test copy`: the derived copy and steps.

## Traps
- Some single entries of the function table cost up to 1 ms of CPU in one
  step while the size estimate calls them small, so a step can pass 2 ms
  under load 80. The cause is not found. A suspect: a weak pointer met
  before its target's strong owner copies the target whole, in one step.
- So the case tables' roots are copied after the objects that own them.
- A tree-sitter node in a copy is an invalid object: its tree is the
  runtime's C memory. A rig session's variables held none.
- The copy keeps a table's free entries as dead permanent ones, so tables
  stay dense: 340k to 520k entries, 6.5 to 9.4 MB of an image.
- A pass begins only after half a second with no timer due: a blinking
  cursor (on in a -Q session) leaves no such moment until it stops.
- The save arena has its own lock: a step once spun 526 ms on a preempted
  holder of the shared one.

## Decisions
- An image is due when a feature was loaded since the last one, not when
  a command ran: a child is warm by what its image loaded, and a session
  set up by timers, agents or a script runs no command.
- A tree-sitter query is copied as its source, compiled again at first
  use; a parser becomes a deleted one.
- A map's copy resumes by skipping what it copied: taking its entries'
  addresses in one step doubled a pass's longest step (measured).
- A copy reads cells and locks in place (`try_borrow`, `try_lock`): it
  dirtied no measurable page of the world's image over a pass.
- Images go to /dev/shm, in memory, never synced: on a compressed,
  encrypted disk their write-out took a CPU from typing (measured).
