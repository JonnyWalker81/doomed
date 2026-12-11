/-!
# The store's position mapping, as `crates/romacs-store` computes it

A transcription of `follow` (`crates/romacs-store/src/rows.rs`) and of what it
reads in `crates/romacs-store/src/buffer.rs`: the op log (newest first, as the
`PList` keeps it), its trim, the folded steps of trimmed edits, `since` and
`dropped_since`. Positions are `Nat`; Rust's `usize::MAX` bound (no step) is
`none`. `K` is `LOG_KEEP`.

The spec is `mapAll`: a position mapped through every text change in order.
`run` replays a whole op history from the empty buffer, which the proofs
compare against.
-/

namespace RomacsStore.Follow

/-- The positional shadow of a text op (`Change` in `ops.rs`). -/
inductive Change where
  | ins (a len : Nat)
  | del (a len : Nat)
  | recode
  deriving Repr, DecidableEq, Inhabited

/-- One change applied to POS: an insert before it moves it by its length,
one at it keeps it (left bias); a deletion before it pulls it back, collapsing
a position inside it to its start; a recode keeps only position 0. -/
def step (pos : Nat) : Change → Option Nat
  | .ins a l => some (if a < pos then pos + l else pos)
  | .del a l => some (if a < pos then max a (pos - l) else pos)
  | .recode => if pos = 0 then some 0 else none

/-- POS mapped through the changes CS, oldest first. The spec. -/
def mapAll (cs : List Change) (pos : Nat) : Option Nat :=
  cs.foldlM step pos

/-- The lowest position a change can move, as `trim_log` records it. -/
def touch : Change → Nat
  | .ins a _ | .del a _ => a
  | .recode => 0

/-- A logged op: its text change, or `none` for an op that moves no text
(properties, markers, overlays). -/
abbrev LoggedOp := Option Change

/-- What `Buffer` keeps for `follow`. `logLen` is the log's length, kept as
the `PList` keeps it. -/
structure Store where
  version : Nat := 0
  /-- `(version, op)`, newest first. -/
  log : List (Nat × LoggedOp) := []
  logLen : Nat := 0
  /-- `(upto, low)`, oldest first: no trimmed op after a version below
  `upto` touched a position below `low`. -/
  steps : List (Nat × Nat) := []
  droppedUpto : Nat := 0
  deriving Repr, Inhabited

/-- A step's band: steps whose lows share a power of two merge. -/
def band (low : Nat) : Nat := Nat.log2 (low + 1)

/-- One touched `(version, position)` pushed onto steps kept newest first:
every step at or above it is dominated and goes. -/
def pushTouch (rev : List (Nat × Nat)) (t : Nat × Nat) : List (Nat × Nat) :=
  t :: rev.dropWhile (fun s => t.2 ≤ s.2)

/-- One step merged onto ACC (newest first): in the last step's band it
extends that step to its version, keeping the lower low. -/
def mergeStep (acc : List (Nat × Nat)) (s : Nat × Nat) : List (Nat × Nat) :=
  match acc with
  | (_, l) :: rest => if band l = band s.2 then (s.1, l) :: rest else s :: acc
  | [] => [s]

/-- `fold_steps`: STEPS with TOUCHED (oldest first) folded in, then merged by
band. Both lists and the result are oldest first. -/
def foldSteps (steps touched : List (Nat × Nat)) : List (Nat × Nat) :=
  let pushed := (touched.foldl pushTouch steps.reverse).reverse
  (pushed.foldl mergeStep []).reverse

/-- A logged op's touched `(version, position)`, if it changes text. -/
def touchOf (e : Nat × LoggedOp) : Option (Nat × Nat) :=
  e.2.map fun c => (e.1, touch c)

/-- What the trimmed ops GONE (newest first) touched, oldest first. -/
def touched (gone : List (Nat × LoggedOp)) : List (Nat × Nat) :=
  (gone.filterMap touchOf).reverse

/-- A trim of the log to its newest KEEP ops, folding the rest into the
steps. Any retention rule is a choice of when to trim and what to keep. -/
def trim (keep : Nat) (s : Store) : Store :=
  { s with
    log := s.log.take keep
    logLen := keep
    droppedUpto := s.version - keep
    steps := foldSteps s.steps (touched (s.log.drop keep)) }

/-- An op that bumps the version, logged. -/
def push (s : Store) (op : LoggedOp) : Store :=
  { s with
    version := s.version + 1
    log := (s.version + 1, op) :: s.log
    logLen := s.logLen + 1 }

/-- `Buffer::apply` with today's rule: past 2K logged ops, keep the newest K. -/
def apply (K : Nat) (s : Store) (op : LoggedOp) : Store :=
  let s := push s op
  if s.logLen > 2 * K then trim K s else s

/-- The store after OPS under today's rule, from an empty buffer. -/
def run (K : Nat) (ops : List LoggedOp) : Store :=
  ops.foldl (apply K) {}

/-- What happens to a store under any retention rule: an op is logged, or
the log is trimmed to its newest KEEP ops. -/
inductive Event where
  | op (o : LoggedOp)
  | trim (keep : Nat)
  deriving Repr, Inhabited

/-- One event applied; a trim that would keep everything does nothing. -/
def Event.apply (s : Store) : Event → Store
  | .op o => push s o
  | .trim keep => if keep < s.logLen then Follow.trim keep s else s

/-- The store after EVENTS, from an empty buffer. -/
def replay (events : List Event) : Store :=
  events.foldl Event.apply {}

/-- The op history of EVENTS. -/
def opsOf (events : List Event) : List LoggedOp :=
  events.filterMap fun | .op o => some o | .trim _ => none

/-- `since`: the ops after version V, oldest first, while the log holds them. -/
def since (s : Store) (v : Nat) : Option (List LoggedOp) :=
  if v > s.version then none
  else
    let ops := s.log.take (s.version - v)
    if ops.length = s.version - v then some (ops.map (·.2)).reverse else none

/-- `changes_since`: the text changes after version V. -/
def changesSince (s : Store) (v : Nat) : Option (List Change) :=
  (since s v).map (·.filterMap id)

/-- `dropped_since`: when ops after V were trimmed, the lowest position they
may have moved (`none`: no bound, Rust's `usize::MAX`) and the version from
which the log holds every op. -/
def droppedSince (s : Store) (v : Nat) : Option (Option Nat × Nat) :=
  if s.droppedUpto ≤ v then none
  else some ((s.steps.find? (fun st => v < st.1)).map (·.2), s.droppedUpto)

/-- `follow`: POS at version V mapped to the current version, or `none`
when the store cannot say. -/
def follow (s : Store) (v pos : Nat) : Option Nat := do
  let start ← match droppedSince s v with
    | some (low, upto) => if low.all (pos ≤ ·) then some upto else none
    | none => some v
  mapAll (← changesSince s start) pos

/-- The text changes after version V in a whole op history. The spec's input. -/
def history (ops : List LoggedOp) (v : Nat) : List Change :=
  (ops.drop v).filterMap id

end RomacsStore.Follow
