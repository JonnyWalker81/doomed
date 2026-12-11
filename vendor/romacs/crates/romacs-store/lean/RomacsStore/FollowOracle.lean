import RomacsStore.Follow

/-!
# The oracle: the model of `follow` over stdin

Reads one command a line, and prints one line per query:

- `i AT LEN`, `d AT LEN`: an insert or deletion; `r`: a recode; `n`: an op
  that moves no text. Each is an op that bumped the buffer's version.
- `t KEEP`: the log trimmed to its newest KEEP ops, as the store under test
  did; the oracle follows any retention rule (`inv_replay`).
- `q V POS`: `follow` of POS from version V, `some P` or `none`.
- `b V`: `dropped_since` V, `none`, or the bound (`max` for none) and the
  version the log holds from.
-/

namespace RomacsStore.Follow.Oracle

open RomacsStore.Follow

/-- The line answering a `follow` query. -/
def showFollow : Option Nat → String
  | none => "none"
  | some p => s!"some {p}"

/-- The line answering a `dropped_since` query. -/
def showBound : Option (Option Nat × Nat) → String
  | none => "none"
  | some (low, upto) => s!"{(low.map toString).getD "max"} {upto}"

/-- A command's words, parsed as naturals. -/
def nats (ws : List String) : Except String (List Nat) :=
  ws.mapM fun w => match w.toNat? with
    | some n => .ok n
    | none => .error s!"not a number: {w}"

/-- One command run against S: the store after it and its answer, if a query. -/
def command (s : Store) (line : String) : Except String (Store × Option String) := do
  match (line.splitOn " ").filter (· ≠ "") with
  | [] => return (s, none)
  | "r" :: [] => return (Event.apply s (.op (some .recode)), none)
  | "n" :: [] => return (Event.apply s (.op none), none)
  | c :: ws =>
    match c, ← nats ws with
    | "i", [a, l] => return (Event.apply s (.op (some (.ins a l))), none)
    | "d", [a, l] => return (Event.apply s (.op (some (.del a l))), none)
    | "t", [keep] => return (Event.apply s (.trim keep), none)
    | "q", [v, p] => return (s, some (showFollow (follow s v p)))
    | "b", [v] => return (s, some (showBound (droppedSince s v)))
    | _, _ => throw s!"bad command: {line}"

/-- Run every line from STDIN, printing each answer. -/
partial def loop (stdin : IO.FS.Stream) (stdout : IO.FS.Stream) (s : Store) : IO Unit := do
  let line ← stdin.getLine
  if line.isEmpty then return
  match command s (line.replace "\n" "") with
  | .error e => throw (IO.userError e)
  | .ok (s, answer) =>
    if let some a := answer then stdout.putStrLn a
    loop stdin stdout s

end RomacsStore.Follow.Oracle

open RomacsStore.Follow.Oracle in
def main : IO Unit := do
  let stdout ← IO.getStdout
  loop (← IO.getStdin) stdout {}
  stdout.flush
