import RomacsStore.Follow

/-!
# Checks of the model by evaluation

Each `#guard` runs when the module builds. Small `K` so histories trim many
times; the proofs in `RomacsStore.FollowProofs` cover every history.
-/

namespace RomacsStore.Follow.Check

open RomacsStore.Follow

/-- A deterministic history of N ops from SEED: inserts and deletes over
positions below 40, a recode now and then, and ops that move no text. -/
def history' (seed n : Nat) : List LoggedOp :=
  (List.range n).foldl (fun (acc, x) _ =>
    let x := (x * 6364136223846793005 + 1442695040888963407) % 2 ^ 64
    let r := x / 2 ^ 33
    let op : LoggedOp := match r % 9 with
      | 0 => none
      | 1 => if r % 7 = 0 then some .recode else none
      | 2 | 3 | 4 => some (.ins ((r / 16) % 40) ((r / 1024) % 5 + 1))
      | _ => some (.del ((r / 16) % 40) ((r / 1024) % 5))
    (acc ++ [op], x)) ([], seed) |>.1

/-- Exactness: from every version the log reaches, `follow` is `mapAll`. -/
def exact (K : Nat) (ops : List LoggedOp) : Bool :=
  let s := run K ops
  ((List.range (s.version + 1)).filter (s.droppedUpto ≤ ·)).all fun v =>
    (List.range 50).all fun pos => follow s v pos == mapAll (history ops v) pos

/-- Soundness: from a trimmed version, a `some` answer is `mapAll`'s. -/
def sound (K : Nat) (ops : List LoggedOp) : Bool :=
  let s := run K ops
  (List.range s.droppedUpto).all fun v =>
    (List.range 50).all fun pos =>
      match follow s v pos with
      | some p => mapAll (history ops v) pos == some p
      | none => true

/-- The steps' effective bound at V (`none` is Rust's `usize::MAX`) never
exceeds the lowest position a trimmed op after V touched. -/
def boundBelowTouches (K : Nat) (ops : List LoggedOp) : Bool :=
  let s := run K ops
  (List.range s.droppedUpto).all fun v =>
    let trimmed := ((ops.take s.droppedUpto).drop v).filterMap id
    match droppedSince s v with
    | some (some low, _) => trimmed.all (low ≤ touch ·)
    | some (none, _) => trimmed.isEmpty
    | none => false

/-- Some trimmed version still maps a position, so the steps are used. -/
def keepsSome (K : Nat) (ops : List LoggedOp) : Bool :=
  let s := run K ops
  (List.range s.droppedUpto).any fun v =>
    (List.range 50).any fun pos => (follow s v pos).isSome && pos ≠ 0

/-- History' with a trim to a seeded size after every few ops: a
retention rule other than today's. -/
def trimmed' (seed n : Nat) : List Event :=
  ((history' seed n).zipIdx.flatMap fun (o, i) =>
    if (i * 7 + seed) % 5 = 0 then [.op o, .trim ((i * 13 + seed) % 9)] else [.op o])

/-- Exactness and soundness of the store EVENTS make, at every version. -/
def replayed (events : List Event) : Bool :=
  let s := replay events
  let ops := opsOf events
  (List.range (s.version + 1)).all fun v =>
    (List.range 50).all fun pos =>
      if s.droppedUpto ≤ v then follow s v pos == mapAll (history ops v) pos
      else match follow s v pos with
        | some p => mapAll (history ops v) pos == some p
        | none => true

#guard (List.range 6).all fun seed => replayed (trimmed' seed 80)
#guard (List.range 6).all fun seed => (replay (trimmed' seed 80)).droppedUpto > 40
#guard (List.range 6).all fun seed => exact 3 (history' seed 80)
#guard (List.range 6).all fun seed => sound 3 (history' seed 80)
#guard (List.range 6).all fun seed => boundBelowTouches 3 (history' seed 80)
#guard (List.range 6).all fun seed => exact 1 (history' seed 40)
#guard (List.range 6).all fun seed => sound 1 (history' seed 40)
#guard (List.range 6).any fun seed => keepsSome 3 (history' seed 80)

/-- Two lows in one band merge, keeping the lower low and the later version. -/
example : foldSteps [] [(1, 4), (2, 5)] = [(2, 4)] := by decide
/-- A later, lower touch replaces the steps above it. -/
example : foldSteps [(1, 4), (3, 100)] [(5, 7)] = [(1, 4), (5, 7)] := by decide
/-- A recode touches 0 and lowers every step. -/
example : foldSteps [(1, 4), (3, 100)] [(5, 0)] = [(5, 0)] := by decide
/-- A position at an insert point stays; one past it moves. -/
example : mapAll [.ins 3 2] 3 = some 3 ∧ mapAll [.ins 3 2] 4 = some 6 := by decide
/-- A position inside a deletion collapses to its start. -/
example : mapAll [.del 3 4] 5 = some 3 ∧ mapAll [.del 3 4] 9 = some 5 := by decide

end RomacsStore.Follow.Check
