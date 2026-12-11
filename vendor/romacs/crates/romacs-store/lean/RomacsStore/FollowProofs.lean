import RomacsStore.Follow

/-!
# Proofs: `follow` is exact over the log and sound over the steps

For every op history `ops` and any store `s` holding it (`Inv ops s`), as
every retention rule makes one (`inv_replay`; today's rule, `inv_run`):

- `follow_exact`: from a version the log holds, `follow` is `mapAll` over the
  history after it;
- `follow_sound`: from any version, a `some` answer is `mapAll`'s;
- `droppedSince_le_touch`: the steps' bound at a trimmed version never exceeds
  a position that a trimmed op after it touched, so no position a trimmed op
  may have moved is kept;
- `mapAll_append`: composition, mapping through two runs of changes is
  mapping through the first, then the second. A combined edit (the ops folded
  into one changeset) is not modelled: nothing consumes one, since the core
  hands main a list; it becomes its own target when a consumer appears.
-/

namespace RomacsStore.Follow

/-! ## Ops tagged with their versions -/

/-- The ops L tagged with their versions, the first `N + 1`, oldest first. -/
def tagged : List LoggedOp → Nat → List (Nat × LoggedOp)
  | [], _ => []
  | o :: os, n => (n + 1, o) :: tagged os (n + 1)

theorem tagged_append (l₁ l₂ : List LoggedOp) (n : Nat) :
    tagged (l₁ ++ l₂) n = tagged l₁ n ++ tagged l₂ (n + l₁.length) := by
  induction l₁ generalizing n with
  | nil => simp [tagged]
  | cons o os ih =>
    simp only [tagged, List.cons_append, ih, List.length_cons]
    rw [Nat.add_assoc, Nat.add_comm 1]

theorem length_tagged (l : List LoggedOp) (n : Nat) : (tagged l n).length = l.length := by
  induction l generalizing n with
  | nil => rfl
  | cons o os ih => simp [tagged, ih]

theorem map_snd_tagged (l : List LoggedOp) (n : Nat) : (tagged l n).map Prod.snd = l := by
  induction l generalizing n with
  | nil => rfl
  | cons o os ih => simp [tagged, ih]

theorem drop_tagged (l : List LoggedOp) (n m : Nat) :
    (tagged l n).drop m = tagged (l.drop m) (n + m) := by
  induction l generalizing n m with
  | nil => simp [tagged]
  | cons o os ih =>
    cases m with
    | zero => simp [tagged]
    | succ m => simp [tagged, ih]; congr 1; omega

theorem take_tagged (l : List LoggedOp) (n m : Nat) :
    (tagged l n).take m = tagged (l.take m) n := by
  induction l generalizing n m with
  | nil => simp [tagged]
  | cons o os ih =>
    cases m with
    | zero => simp [tagged]
    | succ m => simp [tagged, ih]

theorem mem_tagged {l : List LoggedOp} {n u : Nat} {o : LoggedOp} :
    (u, o) ∈ tagged l n → n < u := by
  induction l generalizing n with
  | nil => simp [tagged]
  | cons p ps ih =>
    simp only [tagged, List.mem_cons, Prod.mk.injEq]
    rintro (⟨rfl, -⟩ | h)
    · omega
    · have := ih h; omega

theorem exists_mem_tagged {l : List LoggedOp} {o : LoggedOp} (h : o ∈ l) (n : Nat) :
    ∃ u, (u, o) ∈ tagged l n := by
  induction l generalizing n with
  | nil => simp at h
  | cons p ps ih =>
    simp only [List.mem_cons] at h
    rcases h with rfl | h
    · exact ⟨n + 1, by simp [tagged]⟩
    · obtain ⟨u, hu⟩ := ih h (n + 1)
      exact ⟨u, by simp [tagged, hu]⟩

theorem tagged_pairwise (l : List LoggedOp) (n : Nat) :
    (tagged l n).Pairwise (fun a b => a.1 < b.1) := by
  induction l generalizing n with
  | nil => simp [tagged]
  | cons o os ih =>
    simp only [tagged, List.pairwise_cons]
    exact ⟨fun b hb => by have := mem_tagged (o := b.2) (u := b.1) hb; simpa using this,
      ih (n + 1)⟩

theorem tagged_le {l : List LoggedOp} {n : Nat} {e : Nat × LoggedOp} :
    e ∈ tagged l n → e.1 ≤ n + l.length := by
  induction l generalizing n with
  | nil => simp [tagged]
  | cons o os ih =>
    simp only [tagged, List.mem_cons]
    rintro (rfl | h)
    · simp
    · have := ih h; simp; omega

/-! ## The steps -/

/-- A step covers a touch when it ends no earlier and its low is no higher. -/
def Covers (S : List (Nat × Nat)) (t : Nat × Nat) : Prop :=
  ∃ st ∈ S, t.1 ≤ st.1 ∧ st.2 ≤ t.2

/-- Steps oldest first: versions and lows both rise. -/
def Rising (S : List (Nat × Nat)) : Prop :=
  S.Pairwise fun a b => a.1 < b.1 ∧ a.2 < b.2

/-- Steps newest first: versions and lows both fall. -/
def Falling (S : List (Nat × Nat)) : Prop :=
  S.Pairwise fun a b => b.1 < a.1 ∧ b.2 < a.2

theorem covers_self {S : List (Nat × Nat)} {t : Nat × Nat} (h : t ∈ S) : Covers S t :=
  ⟨t, h, Nat.le_refl _, Nat.le_refl _⟩

theorem covers_reverse {S : List (Nat × Nat)} {t : Nat × Nat} :
    Covers S.reverse t ↔ Covers S t := by
  simp [Covers]

theorem rising_reverse {S : List (Nat × Nat)} : Rising S.reverse ↔ Falling S := by
  simp [Rising, Falling, List.pairwise_reverse]

theorem falling_reverse {S : List (Nat × Nat)} : Falling S.reverse ↔ Rising S := by
  simp [Rising, Falling, List.pairwise_reverse]

/-- What dropping the dominated steps leaves of a falling R. -/
theorem dropWhile_spec (R : List (Nat × Nat)) (t : Nat × Nat) (hR : Falling R) :
    Falling (R.dropWhile fun s => t.2 ≤ s.2) ∧
    (∀ x ∈ R.dropWhile (fun s => t.2 ≤ s.2), x ∈ R ∧ x.2 < t.2) ∧
    (∀ x ∈ R, x ∈ R.dropWhile (fun s => t.2 ≤ s.2) ∨ t.2 ≤ x.2) := by
  induction R with
  | nil => simp [Falling]
  | cons a l ih =>
    simp only [Falling, List.pairwise_cons] at hR
    obtain ⟨ha, hl⟩ := hR
    obtain ⟨ih1, ih2, ih3⟩ := ih hl
    by_cases hp : t.2 ≤ a.2
    · have hd : (a :: l).dropWhile (fun s => t.2 ≤ s.2) = l.dropWhile (fun s => t.2 ≤ s.2) := by
        simp [hp]
      rw [hd]
      refine ⟨ih1, fun x hx => ⟨List.mem_cons_of_mem _ (ih2 x hx).1, (ih2 x hx).2⟩, ?_⟩
      intro x hx
      simp only [List.mem_cons] at hx
      rcases hx with rfl | hx
      · exact Or.inr hp
      · exact ih3 x hx
    · have hd : (a :: l).dropWhile (fun s => t.2 ≤ s.2) = a :: l := by
        simp [hp]
      rw [hd]
      refine ⟨List.Pairwise.cons ha hl, ?_, fun x hx => Or.inl hx⟩
      intro x hx
      refine ⟨hx, ?_⟩
      simp only [List.mem_cons] at hx
      rcases hx with rfl | hx
      · omega
      · have := (ha x hx).2; omega

theorem pushTouch_spec (R : List (Nat × Nat)) (t : Nat × Nat) (hR : Falling R)
    (ht : ∀ a ∈ R, a.1 < t.1) :
    Falling (pushTouch R t) ∧ (∀ x ∈ pushTouch R t, x ∈ R ∨ x = t) ∧
    (∀ x, Covers R x → Covers (pushTouch R t) x) ∧ Covers (pushTouch R t) t := by
  obtain ⟨h1, h2, h3⟩ := dropWhile_spec R t hR
  refine ⟨?_, ?_, ?_, covers_self (by simp [pushTouch])⟩
  · simp only [pushTouch, Falling, List.pairwise_cons]
    exact ⟨fun b hb => ⟨ht b (h2 b hb).1, (h2 b hb).2⟩, h1⟩
  · intro x hx
    simp only [pushTouch, List.mem_cons] at hx
    rcases hx with rfl | hx
    · exact Or.inr rfl
    · exact Or.inl (h2 x hx).1
  · rintro x ⟨st, hst, hv, hl⟩
    rcases h3 st hst with h | h
    · exact ⟨st, by simp [pushTouch, h], hv, hl⟩
    · exact ⟨t, by simp [pushTouch], by have := ht st hst; omega, by omega⟩

theorem pushAll_spec (T R : List (Nat × Nat)) (hR : Falling R)
    (hT : T.Pairwise fun a b => a.1 < b.1) (hRT : ∀ a ∈ R, ∀ t ∈ T, a.1 < t.1) :
    Falling (T.foldl pushTouch R) ∧ (∀ x ∈ T.foldl pushTouch R, x ∈ R ∨ x ∈ T) ∧
    (∀ x, Covers R x → Covers (T.foldl pushTouch R) x) ∧
    (∀ t ∈ T, Covers (T.foldl pushTouch R) t) := by
  induction T generalizing R with
  | nil => exact ⟨hR, fun x hx => Or.inl hx, fun _ h => h, by simp⟩
  | cons t T ih =>
    simp only [List.pairwise_cons] at hT
    obtain ⟨p1, p2, p3, p4⟩ := pushTouch_spec R t hR (fun a ha => hRT a ha t (by simp))
    have hR' : ∀ a ∈ pushTouch R t, ∀ t' ∈ T, a.1 < t'.1 := by
      intro a ha t' ht'
      rcases p2 a ha with h | rfl
      · exact hRT a h t' (by simp [ht'])
      · exact hT.1 t' ht'
    obtain ⟨i1, i2, i3, i4⟩ := ih (pushTouch R t) p1 hT.2 hR'
    simp only [List.foldl_cons]
    refine ⟨i1, ?_, fun x hx => i3 x (p3 x hx), ?_⟩
    · intro x hx
      rcases i2 x hx with h | h
      · rcases p2 x h with h | rfl
        · exact Or.inl h
        · exact Or.inr (by simp)
      · exact Or.inr (by simp [h])
    · intro t' ht'
      simp only [List.mem_cons] at ht'
      rcases ht' with rfl | h
      · exact i3 _ p4
      · exact i4 t' h

theorem mergeStep_spec (acc : List (Nat × Nat)) (s : Nat × Nat) (hacc : Falling acc)
    (hs : ∀ a ∈ acc, a.1 < s.1 ∧ a.2 < s.2) :
    Falling (mergeStep acc s) ∧
    (∀ x ∈ mergeStep acc s, x ∈ acc ∨ (x.1 = s.1 ∧ x.2 ≤ s.2)) ∧
    (∀ x, Covers acc x → Covers (mergeStep acc s) x) ∧ Covers (mergeStep acc s) s := by
  have pushed : mergeStep acc s = s :: acc ∨
      ∃ u l rest, acc = (u, l) :: rest ∧ mergeStep acc s = (s.1, l) :: rest := by
    unfold mergeStep
    split
    · split
      · exact Or.inr ⟨_, _, _, rfl, rfl⟩
      · exact Or.inl rfl
    · exact Or.inl rfl
  rcases pushed with h | ⟨u, l, rest, rfl, h⟩
  · rw [h]
    refine ⟨List.Pairwise.cons (fun b hb => hs b hb) hacc, ?_, ?_, covers_self (by simp)⟩
    · intro x hx
      simp only [List.mem_cons] at hx
      rcases hx with rfl | hx
      · exact Or.inr ⟨rfl, Nat.le_refl _⟩
      · exact Or.inl hx
    · rintro x ⟨st, hst, hv, hl⟩
      exact ⟨st, List.mem_cons_of_mem _ hst, hv, hl⟩
  · rw [h]
    have hul := hs (u, l) (by simp)
    simp only at hul
    simp only [Falling, List.pairwise_cons] at hacc
    obtain ⟨hhead, hrest⟩ := hacc
    refine ⟨?_, ?_, ?_, ⟨(s.1, l), by simp, by simp, by simp; omega⟩⟩
    · refine List.Pairwise.cons (fun b hb => ?_) hrest
      have := hhead b hb
      simp only at this ⊢
      omega
    · intro x hx
      simp only [List.mem_cons] at hx
      rcases hx with rfl | hx
      · exact Or.inr ⟨rfl, by simp; omega⟩
      · exact Or.inl (by simp [hx])
    · rintro x ⟨st, hst, hv, hl⟩
      simp only [List.mem_cons] at hst
      rcases hst with rfl | hst
      · exact ⟨(s.1, l), by simp, by simp at hv ⊢; omega, hl⟩
      · exact ⟨st, by simp [hst], hv, hl⟩

theorem mergeAll_spec (L acc : List (Nat × Nat)) (B : Nat) (hacc : Falling acc)
    (hL : Rising L) (hAL : ∀ a ∈ acc, ∀ x ∈ L, a.1 < x.1 ∧ a.2 < x.2)
    (hB : ∀ y ∈ acc ++ L, y.1 ≤ B) :
    Falling (L.foldl mergeStep acc) ∧ (∀ x ∈ L.foldl mergeStep acc, x.1 ≤ B) ∧
    (∀ x, Covers acc x → Covers (L.foldl mergeStep acc) x) ∧
    (∀ x ∈ L, Covers (L.foldl mergeStep acc) x) := by
  induction L generalizing acc with
  | nil => exact ⟨hacc, fun x hx => hB x (by simpa using hx), fun _ h => h, by simp⟩
  | cons s L ih =>
    simp only [Rising, List.pairwise_cons] at hL
    obtain ⟨m1, m2, m3, m4⟩ := mergeStep_spec acc s hacc (fun a ha => hAL a ha s (by simp))
    have hAL' : ∀ a ∈ mergeStep acc s, ∀ x ∈ L, a.1 < x.1 ∧ a.2 < x.2 := by
      intro a ha x hx
      rcases m2 a ha with h | ⟨h1, h2⟩
      · exact hAL a h x (by simp [hx])
      · have := hL.1 x hx; omega
    have hB' : ∀ y ∈ mergeStep acc s ++ L, y.1 ≤ B := by
      intro y hy
      simp only [List.mem_append] at hy
      rcases hy with hy | hy
      · rcases m2 y hy with h | ⟨h1, _⟩
        · exact hB y (by simp [h])
        · rw [h1]; exact hB s (by simp)
      · exact hB y (by simp [hy])
    obtain ⟨i1, i2, i3, i4⟩ := ih (mergeStep acc s) m1 hL.2 hAL' hB'
    simp only [List.foldl_cons]
    refine ⟨i1, i2, fun x hx => i3 x (m3 x hx), ?_⟩
    intro x hx
    simp only [List.mem_cons] at hx
    rcases hx with rfl | hx
    · exact i3 _ m4
    · exact i4 x hx

theorem covers_trans {S P : List (Nat × Nat)} {x : Nat × Nat}
    (hP : ∀ y ∈ P, Covers S y) (hx : Covers P x) : Covers S x := by
  obtain ⟨p, hp, h1, h2⟩ := hx
  obtain ⟨st, hst, h3, h4⟩ := hP p hp
  exact ⟨st, hst, by omega, by omega⟩

/-- `fold_steps` keeps the steps rising and bounded, keeps covering what they
covered, and covers every new touch. -/
theorem foldSteps_spec (S T : List (Nat × Nat)) (B : Nat) (hS : Rising S)
    (hT : T.Pairwise fun a b => a.1 < b.1) (hST : ∀ a ∈ S, ∀ t ∈ T, a.1 < t.1)
    (hB : ∀ y ∈ S ++ T, y.1 ≤ B) :
    Rising (foldSteps S T) ∧ (∀ x ∈ foldSteps S T, x.1 ≤ B) ∧
    (∀ x, Covers S x → Covers (foldSteps S T) x) ∧ (∀ t ∈ T, Covers (foldSteps S T) t) := by
  obtain ⟨p1, p2, p3, p4⟩ := pushAll_spec T S.reverse (falling_reverse.mpr hS) hT
    (fun a ha t ht => hST a (by simpa using ha) t ht)
  · let P := T.foldl pushTouch S.reverse
    have hPB : ∀ y ∈ ([] : List (Nat × Nat)) ++ P.reverse, y.1 ≤ B := by
      intro y hy
      simp only [List.nil_append, List.mem_reverse] at hy
      rcases p2 y hy with h | h
      · exact hB y (by simp at h; simp [h])
      · exact hB y (by simp [h])
    obtain ⟨m1, m2, m3, m4⟩ := mergeAll_spec P.reverse [] B (by simp [Falling])
      (falling_reverse.mp (by simpa using p1)) (by simp) hPB
    have hcov : ∀ y ∈ P, Covers (foldSteps S T) y := by
      intro y hy
      simp only [foldSteps]
      exact covers_reverse.mpr (m4 y (by simpa using hy))
    refine ⟨?_, fun x hx => m2 x (by simpa [foldSteps] using hx), ?_, ?_⟩
    · simp only [foldSteps]; exact rising_reverse.mpr m1
    · intro x hx
      exact covers_trans hcov (p3 x (covers_reverse.mpr hx))
    · intro t ht
      exact covers_trans hcov (p4 t ht)

/-! ## The store's invariant -/

/-- What the trimmed ops before version D touched, oldest first. -/
def trimmedTouches (ops : List LoggedOp) (d : Nat) : List (Nat × Nat) :=
  (tagged (ops.take d) 0).filterMap touchOf

theorem touchOf_fst {e : Nat × LoggedOp} {t : Nat × Nat} (h : touchOf e = some t) :
    t.1 = e.1 := by
  unfold touchOf at h
  cases h' : e.2 <;> simp [h'] at h; rw [← h]

theorem touches_pairwise (l : List LoggedOp) (n : Nat) :
    ((tagged l n).filterMap touchOf).Pairwise (fun a b => a.1 < b.1) := by
  refine List.Pairwise.filterMap _ (fun a b hab x hx y hy => ?_) (tagged_pairwise l n)
  rw [touchOf_fst hx, touchOf_fst hy]; exact hab

theorem touches_bounds {l : List LoggedOp} {n : Nat} {t : Nat × Nat}
    (h : t ∈ (tagged l n).filterMap touchOf) : n < t.1 ∧ t.1 ≤ n + l.length := by
  obtain ⟨e, he, ht⟩ := List.mem_filterMap.mp h
  rw [touchOf_fst ht]
  exact ⟨mem_tagged (o := e.2) (u := e.1) he, tagged_le he⟩

/-- What `run K ops` keeps, in terms of the whole history OPS. -/
structure Inv (ops : List LoggedOp) (s : Store) : Prop where
  version : s.version = ops.length
  dropped_le : s.droppedUpto ≤ ops.length
  log : s.log = (tagged (ops.drop s.droppedUpto) s.droppedUpto).reverse
  logLen : s.logLen = ops.length - s.droppedUpto
  rising : Rising s.steps
  steps_le : ∀ st ∈ s.steps, st.1 ≤ s.droppedUpto
  covers : ∀ t ∈ trimmedTouches ops s.droppedUpto, Covers s.steps t

theorem inv_nil : Inv [] {} :=
  ⟨rfl, Nat.le_refl _, rfl, rfl, List.Pairwise.nil, by simp,
    by simp [trimmedTouches, tagged]⟩

theorem inv_trim (K : Nat) (ops : List LoggedOp) (s : Store) (h : Inv ops s)
    (hK : K < s.logLen) : Inv ops (trim K s) := by
  obtain ⟨hv, hd, hlog, hlen, hr, hsl, hc⟩ := h
  obtain ⟨d, hdd⟩ : ∃ d, s.droppedUpto = d := ⟨_, rfl⟩
  rw [hdd] at hd hlog hlen hsl hc
  have hL : (tagged (ops.drop d) d).length = ops.length - d := by simp [length_tagged]
  have hdK : d ≤ ops.length - K := by omega
  -- What the trim keeps and what it folds.
  have hkeep : s.log.take K = (tagged (ops.drop (ops.length - K)) (ops.length - K)).reverse := by
    rw [hlog, List.take_reverse, hL, drop_tagged, List.drop_drop,
      show d + (ops.length - d - K) = ops.length - K by omega]
  have hgone : (s.log.drop K).filterMap touchOf
      = (((tagged ((ops.drop d).take (ops.length - K - d)) d).filterMap touchOf)).reverse := by
    rw [hlog, List.drop_reverse, hL, take_tagged, List.filterMap_reverse]
    congr 4; omega
  have hsplit : trimmedTouches ops (ops.length - K) = trimmedTouches ops d
      ++ (tagged ((ops.drop d).take (ops.length - K - d)) d).filterMap touchOf := by
    unfold trimmedTouches
    have : ops.take (ops.length - K) = ops.take d ++ (ops.drop d).take (ops.length - K - d) := by
      rw [← List.take_add]; congr 1; omega
    rw [this, tagged_append, List.filterMap_append]
    congr 3
    simp; omega
  obtain ⟨T, hT⟩ : ∃ T, T = (tagged ((ops.drop d).take (ops.length - K - d)) d).filterMap touchOf :=
    ⟨_, rfl⟩
  rw [← hT] at hgone hsplit
  have hTb : ∀ t ∈ T, d < t.1 ∧ t.1 ≤ ops.length - K := by
    intro t ht
    rw [hT] at ht
    have := touches_bounds ht
    simp only [List.length_take, List.length_drop] at this
    omega
  obtain ⟨f1, f2, f3, f4⟩ := foldSteps_spec s.steps T (ops.length - K) hr
    (hT ▸ touches_pairwise _ _)
    (fun a ha t ht => by have := hsl a ha; have := (hTb t ht).1; omega)
    (fun y hy => by
      simp only [List.mem_append] at hy
      rcases hy with hy | hy
      · have := hsl y hy; omega
      · exact (hTb y hy).2)
  refine ⟨hv, by simp only [trim, hv]; omega, ?_, ?_, ?_, ?_, ?_⟩
  · simp only [trim, hv]; exact hkeep
  · simp only [trim, hv]; omega
  · simp only [trim]; unfold touched; rw [hgone, List.reverse_reverse]; exact f1
  · simp only [trim, hv]; unfold touched; rw [hgone, List.reverse_reverse]; exact f2
  · simp only [trim, hv]; unfold touched; rw [hgone, List.reverse_reverse, hsplit]
    intro t ht
    simp only [List.mem_append] at ht
    rcases ht with ht | ht
    · exact f3 t (hc t ht)
    · exact f4 t ht

theorem inv_push (ops : List LoggedOp) (s : Store) (o : LoggedOp) (h : Inv ops s) :
    Inv (ops ++ [o]) (push s o) := by
  obtain ⟨hv, hd, hlog, hlen, hr, hsl, hc⟩ := h
  unfold push
  refine ⟨by simp [hv], by simp; omega, ?_, by simp [hlen]; omega, hr, hsl, ?_⟩
  · simp only
    rw [List.drop_append_of_le_length hd, tagged_append, List.reverse_append, hlog]
    rw [show tagged [o] (s.droppedUpto + (List.drop s.droppedUpto ops).length)
        = [(s.version + 1, o)] by simp [tagged, hv]; omega]
    rfl
  · simp only [trimmedTouches] at hc ⊢
    rw [List.take_append_of_le_length hd]; exact hc

theorem inv_apply (K : Nat) (ops : List LoggedOp) (s : Store) (o : LoggedOp) (h : Inv ops s) :
    Inv (ops ++ [o]) (apply K s o) := by
  have h1 := inv_push ops s o h
  unfold apply
  dsimp only
  split
  next hgt => exact inv_trim K _ _ h1 (by omega)
  next => exact h1

theorem inv_foldl (K : Nat) (ops pre : List LoggedOp) (s : Store) (h : Inv pre s) :
    Inv (pre ++ ops) (ops.foldl (apply K) s) := by
  induction ops generalizing pre s with
  | nil => simpa using h
  | cons o os ih =>
    have := ih (pre ++ [o]) _ (inv_apply K pre s o h)
    simpa using this

theorem inv_run (K : Nat) (ops : List LoggedOp) : Inv ops (run K ops) := by
  unfold run
  simpa using inv_foldl K ops [] {} inv_nil

theorem inv_event (ops : List LoggedOp) (s : Store) (e : Event) (h : Inv ops s) :
    Inv (ops ++ opsOf [e]) (e.apply s) := by
  cases e with
  | op o => exact inv_push ops s o h
  | trim keep =>
    simp only [Event.apply, opsOf, List.filterMap_cons, List.filterMap_nil, List.append_nil]
    split
    next hk => exact inv_trim keep ops s h hk
    next => exact h

/-- Any retention rule keeps the invariant: whatever the trims, the store
holds the history of its ops. -/
theorem inv_replay (events : List Event) : Inv (opsOf events) (replay events) := by
  suffices ∀ (pre : List LoggedOp) (s : Store), Inv pre s →
      Inv (pre ++ opsOf events) (events.foldl Event.apply s) by
    unfold replay
    simpa using this [] {} inv_nil
  induction events with
  | nil => intro pre s h; simpa [opsOf] using h
  | cons e es ih =>
    intro pre s h
    have := ih _ _ (inv_event pre s e h)
    have hsplit : opsOf (e :: es) = opsOf [e] ++ opsOf es := by
      cases e <;> simp [opsOf]
    simpa [hsplit] using this

/-! ## Mapping -/

/-- Composition: mapping through A then B is mapping through `A ++ B`. -/
theorem mapAll_append (a b : List Change) (pos : Nat) :
    mapAll (a ++ b) pos = (mapAll a pos).bind (mapAll b) := by
  simp [mapAll, List.foldlM_append]
  rfl

/-- A change touching no position below POS keeps it. -/
theorem step_keep {pos : Nat} {c : Change} (h : pos ≤ touch c) : step pos c = some pos := by
  cases c with
  | ins a l => simp only [touch] at h; simp [step]; omega
  | del a l => simp only [touch] at h; simp [step]; omega
  | recode => simp only [touch] at h; simp [step]; omega

theorem mapAll_keep {cs : List Change} {pos : Nat} (h : ∀ c ∈ cs, pos ≤ touch c) :
    mapAll cs pos = some pos := by
  induction cs with
  | nil => rfl
  | cons c cs ih =>
    have := ih (fun c hc => h c (by simp [hc]))
    simp only [mapAll, List.foldlM_cons, step_keep (h c (by simp))] at this ⊢
    exact this

/-! ## Reading the log -/

theorem since_eq {ops : List LoggedOp} {s : Store} (h : Inv ops s) {v : Nat}
    (hd : s.droppedUpto ≤ v) (hv : v ≤ ops.length) : since s v = some (ops.drop v) := by
  have hL : (tagged (ops.drop s.droppedUpto) s.droppedUpto).length = ops.length - s.droppedUpto := by
    simp [length_tagged]
  have hd' := h.dropped_le
  unfold since
  have hn : ¬v > s.version := by rw [h.version]; omega
  simp only [hn, ↓reduceIte]
  rw [h.log, List.take_reverse, hL, drop_tagged, List.drop_drop,
    h.version]
  have hk : s.droppedUpto + (ops.length - s.droppedUpto - (ops.length - v)) = v := by omega
  have hl : (tagged (List.drop v ops) v).reverse.length = ops.length - v := by
    simp [length_tagged]
  simp only [hk, hl, ↓reduceIte]
  simp [List.map_reverse, map_snd_tagged]

theorem since_none {ops : List LoggedOp} {s : Store} (h : Inv ops s) {v : Nat}
    (hv : ops.length < v) : since s v = none := by
  have hn : v > s.version := by rw [h.version]; omega
  simp [since, hn]

theorem changesSince_eq {ops : List LoggedOp} {s : Store} (h : Inv ops s) {v : Nat}
    (hd : s.droppedUpto ≤ v) (hv : v ≤ ops.length) : changesSince s v = some (history ops v) := by
  simp [changesSince, since_eq h hd hv, history]

/-! ## Exactness over the log -/

/-- From a version the log holds, `follow` maps through every change after it. -/
theorem follow_exact {ops : List LoggedOp} {s : Store} (h : Inv ops s) (v pos : Nat)
    (hd : s.droppedUpto ≤ v) (hv : v ≤ ops.length) :
    follow s v pos = mapAll (history ops v) pos := by
  simp [follow, droppedSince, hd, changesSince_eq h hd hv]

/-! ## Soundness of the steps -/

theorem find_covers (S : List (Nat × Nat)) (hS : Rising S) (t : Nat × Nat) (hc : Covers S t)
    (v : Nat) (hv : v < t.1) :
    ∃ st, S.find? (fun st => v < st.1) = some st ∧ st.2 ≤ t.2 := by
  induction S with
  | nil => obtain ⟨_, h, _⟩ := hc; simp at h
  | cons a rest ih =>
    simp only [Rising, List.pairwise_cons] at hS
    obtain ⟨st, hst, h1, h2⟩ := hc
    by_cases hva : v < a.1
    · refine ⟨a, by simp [hva], ?_⟩
      simp only [List.mem_cons] at hst
      rcases hst with rfl | hst
      · exact h2
      · have := (hS.1 st hst).2; omega
    · have hst' : st ∈ rest := by
        simp only [List.mem_cons] at hst
        rcases hst with rfl | hst
        · omega
        · exact hst
      obtain ⟨st', h3, h4⟩ := ih hS.2 ⟨st, hst', h1, h2⟩
      exact ⟨st', by simp [hva, h3], h4⟩

/-- The changes trimmed after version V, up to the trim boundary D. -/
def trimmedAfter (ops : List LoggedOp) (v d : Nat) : List Change :=
  ((ops.take d).drop v).filterMap id

theorem history_split (ops : List LoggedOp) {v d : Nat} (hvd : v ≤ d) (hd : d ≤ ops.length) :
    history ops v = trimmedAfter ops v d ++ history ops d := by
  unfold history trimmedAfter
  rw [← List.filterMap_append]
  congr 1
  conv => lhs; rw [← List.take_append_drop d ops]
  rw [List.drop_append_of_le_length (by simp; omega)]

theorem trimmed_touch (ops : List LoggedOp) {v d : Nat} (hvd : v ≤ d) (hd : d ≤ ops.length)
    {c : Change} (hc : c ∈ trimmedAfter ops v d) :
    ∃ u, v < u ∧ (u, touch c) ∈ trimmedTouches ops d := by
  obtain ⟨o, ho, hoc⟩ := List.mem_filterMap.mp hc
  simp only [id] at hoc
  subst hoc
  obtain ⟨u, hu⟩ := exists_mem_tagged ho v
  refine ⟨u, mem_tagged hu, ?_⟩
  unfold trimmedTouches
  rw [← List.take_append_drop v (ops.take d), tagged_append]
  have hlen : ((ops.take d).take v).length = v := by simp; omega
  refine List.mem_filterMap.mpr ⟨(u, some c), ?_, rfl⟩
  simp only [List.mem_append, hlen, Nat.zero_add]
  exact Or.inr hu

/-- The steps never keep a position that a trimmed op after V may have moved:
their bound at V is no higher than any such op's touch. -/
theorem droppedSince_le_touch {ops : List LoggedOp} {s : Store} (h : Inv ops s) {v : Nat}
    (hv : v < s.droppedUpto) {c : Change} (hc : c ∈ trimmedAfter ops v s.droppedUpto) :
    ∃ low, droppedSince s v = some (some low, s.droppedUpto) ∧ low ≤ touch c := by
  obtain ⟨u, hu, ht⟩ := trimmed_touch ops (Nat.le_of_lt hv) h.dropped_le hc
  obtain ⟨st, hf, hle⟩ := find_covers _ h.rising _ (h.covers _ ht) v hu
  refine ⟨st.2, ?_, hle⟩
  simp [droppedSince, Nat.not_le.mpr hv, hf]

/-- From any version, a `some` answer of `follow` is the exact mapped position. -/
theorem follow_sound {ops : List LoggedOp} {s : Store} (h : Inv ops s) (v pos p : Nat)
    (hf : follow s v pos = some p) : mapAll (history ops v) pos = some p := by
  by_cases hd : s.droppedUpto ≤ v
  · by_cases hv : v ≤ ops.length
    · rwa [follow_exact h v pos hd hv] at hf
    · simp [follow, droppedSince, hd, changesSince, since_none h (Nat.lt_of_not_le hv)] at hf
  · have hvd : v < s.droppedUpto := Nat.lt_of_not_le hd
    have hdl := h.dropped_le
    -- The guard held, and the answer is the log's from the trim boundary.
    have hguard : ∀ low, droppedSince s v = some (some low, s.droppedUpto) →
        pos ≤ low := by
      intro low hl
      simp only [follow, hl] at hf
      by_cases hle : pos ≤ low
      · exact hle
      · simp [hle] at hf
    have hkeep : ∀ c ∈ trimmedAfter ops v s.droppedUpto, pos ≤ touch c := by
      intro c hc
      obtain ⟨low, hl, hle⟩ := droppedSince_le_touch h hvd hc
      exact Nat.le_trans (hguard low hl) hle
    obtain ⟨b, hb⟩ : ∃ b, droppedSince s v = some (b, s.droppedUpto) :=
      ⟨_, by simp only [droppedSince, hd, ↓reduceIte]; rfl⟩
    have hall : b.all (pos ≤ ·) = true := by
      cases b with
      | none => rfl
      | some low => simpa using hguard low hb
    simp only [follow, hb, hall, ↓reduceIte, Option.bind_some, bind,
      changesSince_eq h (Nat.le_refl _) hdl] at hf
    rw [history_split ops (Nat.le_of_lt hvd) hdl, mapAll_append, mapAll_keep hkeep]
    simpa using hf

end RomacsStore.Follow
