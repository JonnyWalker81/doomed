use super::*;
use crate::regexp::Translation;
use romacs_regex::{CaseTable, CaseTranslation};

#[derive(Debug)]
struct CompletionCase {
    ranges: std::sync::Arc<Vec<(u32, u32, i64)>>,
}

impl CaseTable for CompletionCase {
    fn translate(&self, code: u32) -> u32 {
        let at = self.ranges.partition_point(|&(start, _, _)| start <= code);
        if let Some(&(_, end, mapped)) = at.checked_sub(1).and_then(|i| self.ranges.get(i)) {
            if code <= end {
                return if mapped < 0 { code } else { mapped as u32 };
            }
        }
        CaseTranslation::canonicalize_char(code)
    }
    fn write_tick(&self) -> u64 {
        0
    }
    fn folds_into_ascii(&self, _: u64, _: bool) -> Option<bool> {
        Some(true)
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl Leaf<'_> {
    pub(crate) fn completion_obarray_find(
        &self,
        table: Value,
        name: Value,
    ) -> std::result::Result<Option<Value>, Fault> {
        let name = self.string_view(name)?;
        Ok(self.vm.obarray_lookup_value(table, &name.bytes, name.chars, name.multibyte))
    }

    pub(crate) fn completion_hash_next(
        &self,
        value: Value,
        from: usize,
    ) -> std::result::Result<Option<(usize, Value, Value)>, Fault> {
        let Some(data::Object::HashTable(table)) = self.vm.object_if(value) else {
            return Err(Fault::Wrong("hash-table-p", value));
        };
        Ok(table
            .next_used(from)
            .and_then(|i| table.entry(i).map(|(key, value)| (i, key, value))))
    }

    pub(crate) fn completion_hash_find(
        &mut self,
        table: Value,
        key: Value,
    ) -> std::result::Result<Option<(Value, Value)>, Fault> {
        self.vm.completion_hash_find(table, key)
    }

    /// How completion folds case when FOLD: as dired.c, with the standard
    /// canonical table (FILE), or as minibuf.c, with the current buffer's
    /// case-canon table; as the pattern cache's key and the translation it
    /// compiles with. WALK names the `all-completions' walk asking, which
    /// walks the canon table once (`walk_case_ranges').
    fn completion_translation(&mut self, fold: bool, file: bool, walk: Option<u64>)
        -> std::result::Result<(Translation, Option<CaseTranslation>), Fault> {
        Ok(match (fold, file) {
            (false, _) => (Translation::None, None),
            (true, true) => (Translation::Standard, Some(CaseTranslation::standard())),
            (true, false) => {
                let canon = self.completion_case_canon()?;
                let case = CompletionCase { ranges: self.walk_case_ranges(canon, walk)? };
                (Translation::Completion(canon), Some(CaseTranslation::from_case_table(std::sync::Arc::new(case))))
            }
        })
    }

    /// The current buffer's case-canon translation (`case_canon_table'),
    /// as minibuf.c folds case with it.
    pub(crate) fn case_canon_translation(&mut self) -> std::result::Result<CaseTranslation, Fault> {
        Ok(self.completion_translation(true, false, None)?.1.expect("folding translates"))
    }

    /// A new `all-completions' walk's identity.
    pub(crate) fn next_completion_walk(&mut self) -> u64 {
        self.vm.completion_walks += 1;
        self.vm.completion_walks
    }

    /// The canon table CANON's case ranges, the walk of the whole table
    /// `completion_translation' folds with, made once per `all-completions'
    /// WALK: its predicate runs Lisp between candidates, and the walk
    /// resumes after each call. A predicate that changes the table's
    /// entries in place during the walk is not seen until the next walk.
    fn walk_case_ranges(&mut self, canon: Value, walk: Option<u64>)
        -> std::result::Result<std::sync::Arc<Vec<(u32, u32, i64)>>, Fault> {
        let root = match self.vm.object_if(canon) {
            Some(data::Object::CharTable(table)) => std::sync::Arc::as_ptr(table.root()) as usize,
            _ => 0,
        };
        if let (Some(walk), Some((at, kept, ranges))) = (walk, &self.vm.completion_case_memo)
            && *at == walk && *kept == root && root != 0 {
            return Ok(ranges.clone());
        }
        let ranges = std::sync::Arc::new(self.completion_case_ranges()?);
        if let Some(walk) = walk { self.vm.completion_case_memo = Some((walk, root, ranges.clone())); }
        Ok(ranges)
    }

    pub(crate) fn completion_regexp_match(
        &mut self,
        pattern: Value,
        string: Value,
        fold: bool,
    ) -> std::result::Result<bool, Fault> {
        let (key, translation) = self.completion_translation(fold, false, None)?;
        Ok(self.vm.string_match_no_data(pattern, string, key, translation)?.is_some())
    }

    /// PATTERNS, the `completion-regexp-list' regexps, to test the
    /// candidates of one pass, folding case as `completion_regexp_match'
    /// (FILE: as `file_completion_regexp_match'); None when each candidate's
    /// own `syntax-table' properties matter, so each is tested alone.
    pub(crate) fn completion_matcher(&mut self, patterns: &[Value], fold: bool, file: bool, walk: Option<u64>)
        -> std::result::Result<Option<crate::regexp::StringMatcher>, Fault> {
        let (key, translation) = self.completion_translation(fold, file, walk)?;
        self.vm.string_matcher(patterns, key, translation)
    }

    pub(crate) fn completion_matches(&mut self, matcher: &mut crate::regexp::StringMatcher, name: Value)
        -> std::result::Result<bool, Fault> {
        self.vm.string_matcher_matches(matcher, name)
    }

    pub(crate) fn buffer_completion_matcher(&mut self, patterns: &[Value], fold: bool)
        -> std::result::Result<crate::regexp::StringMatcher, Fault> {
        let (key, translation) = self.completion_translation(fold, false, None)?;
        self.vm.plain_string_matcher(patterns, key, translation)
    }

    pub(crate) fn buffer_completion_regexps_match(&mut self, matcher: &mut crate::regexp::StringMatcher, buffer: Value)
        -> std::result::Result<bool, Fault> {
        let Some(name) = self.live_buffer_name(buffer) else { return Ok(false) };
        let bytes = crate::buffer::buffer_name_bytes(name).into_owned();
        self.vm.string_matcher_matches_bytes(matcher, &bytes)
    }

    /// dired.c file_name_completion matches `completion-regexp-list' with
    /// the standard canonical table when ignoring case, whatever the current
    /// buffer's case table.
    pub(crate) fn file_completion_regexp_match(
        &mut self,
        pattern: Value,
        string: Value,
        fold: bool,
    ) -> std::result::Result<bool, Fault> {
        let (key, translation) = self.completion_translation(fold, true, None)?;
        Ok(self.vm.string_match_no_data(pattern, string, key, translation)?.is_some())
    }
}

/// Orderless components compiled for one pass over candidates, during which
/// no Lisp runs: each component's regexp, and the native matcher
/// (crate::orderless) that answers for it where the native rules hold.
/// Case folds as `CaseFold`; the completion translation, which walks the
/// whole case table, is built only once a regexp has to run.
pub(crate) struct OrderlessPass {
    natives: Vec<Option<crate::orderless::Component>>,
    sources: Vec<Value>,
    regexps: Option<OrderlessRegexps>,
    fold: Option<CaseFold>,
    words: [bool; 128],
    original: Vec<u32>,
    folded: Vec<u32>,
}

/// Case folding for the native matchers (orderless, fzf): through the
/// current buffer's case-canon table, as the completion translation does,
/// read entry by entry and kept per character.
pub(crate) struct CaseFold {
    canon: Value,
    /// Whether CANON is Romacs's own standard table, whose non-ASCII
    /// entries it leaves to the standard folding.
    native: bool,
    standard: CaseTranslation,
    pub(super) ascii: [u32; 128],
    other: std::collections::HashMap<u32, u32>,
}

impl CaseFold {
    /// Whether ASCII folds as `u8::to_ascii_lowercase' has it.
    pub(super) fn plain_ascii(&self) -> bool {
        (0..).zip(self.ascii).all(|(c, folded): (u8, u32)| folded == u32::from(c.to_ascii_lowercase()))
    }
}

struct OrderlessRegexps {
    matcher: Option<crate::regexp::StringMatcher>,
    key: crate::regexp::Translation,
    translation: Option<CaseTranslation>,
}

/// A component as Lisp gives it: its regexp, and its native style and
/// pieces (character codes) when it has one.
pub(crate) struct OrderlessSpec {
    pub regexp: Value,
    pub native: Option<(crate::orderless::Style, Vec<Vec<u32>>)>,
}

impl Leaf<'_> {
    /// SPECS ready to match, ignoring case when FOLD as `all-completions'
    /// does under `completion-ignore-case'.
    pub(crate) fn orderless_pass(&mut self, specs: Vec<OrderlessSpec>, fold: bool) -> std::result::Result<OrderlessPass, Fault> {
        let fold = if fold { Some(self.case_fold()?) } else { None };
        let mut pass = OrderlessPass { natives: vec![], sources: specs.iter().map(|spec| spec.regexp).collect(),
                                       regexps: None, fold, words: self.vm.ascii_word_syntax()?,
                                       original: vec![], folded: vec![] };
        for spec in specs {
            let native = match spec.native {
                Some((style, pieces)) => {
                    let mut folded = Vec::with_capacity(pieces.len());
                    for piece in pieces {
                        let mut codes = Vec::with_capacity(piece.len());
                        for c in piece { codes.push(self.fold_code(pass.fold.as_mut(), c)?); }
                        folded.push(codes);
                    }
                    // Word syntax a candidate's properties may change is the regexp's.
                    crate::orderless::Component::new(style, folded)
                        .filter(|c| !(c.reads_words() && self.vm.string_syntax_properties()))
                }
                None => None,
            };
            pass.natives.push(native);
        }
        Ok(pass)
    }

    /// The current buffer's case folding, as `completion-ignore-case' folds.
    pub(crate) fn case_fold(&mut self) -> std::result::Result<CaseFold, Fault> {
        let canon = self.completion_case_canon()?;
        let native = self.native_case_mapping(canon, 2);
        let mut fold = CaseFold { canon, native, standard: CaseTranslation::standard(), ascii: [0; 128],
                                  other: Default::default() };
        for c in 0..128 { fold.ascii[c] = self.canon_code(&fold, c as u32)?; }
        Ok(fold)
    }

    /// CODE through FOLD's canon table, as CompletionCase translates it.
    fn canon_code(&self, fold: &CaseFold, code: u32) -> std::result::Result<u32, Fault> {
        let mapped = self.char_table_element(fold.canon, code as usize)?;
        Ok(match mapped.integer_value() {
            Some(n) if n >= 0 => n as u32,
            _ if fold.native && code >= 128 && mapped == Value::NIL => fold.standard.translate(code),
            _ => code,
        })
    }

    /// CODE folded by FOLD, or itself without one.
    pub(crate) fn fold_code(&self, fold: Option<&mut CaseFold>, code: u32) -> std::result::Result<u32, Fault> {
        let Some(fold) = fold else { return Ok(code) };
        if let Some(&folded) = fold.ascii.get(code as usize) { return Ok(folded); }
        if let Some(&folded) = fold.other.get(&code) { return Ok(folded); }
        let folded = self.canon_code(fold, code)?;
        fold.other.insert(code, folded);
        Ok(folded)
    }

    /// The spans orderless highlights for each of PASS's components in
    /// STRING, in character positions: a component's groups, or its whole
    /// match when no group took part; None for a component that does not
    /// match.  When ALL, stop at the first such.
    pub(crate) fn orderless_find(&mut self, pass: &mut OrderlessPass, string: Value, all: bool)
        -> std::result::Result<Vec<Option<Vec<(usize, usize)>>>, Fault> {
        let (ascii, unibyte_raw) = self.orderless_text(pass, string)?;
        let mut found = Vec::with_capacity(pass.natives.len());
        for i in 0..pass.natives.len() {
            let native = pass.natives[i].as_ref().filter(|c| !unibyte_raw && (ascii || !c.reads_words()));
            let spans = match native {
                Some(component) => {
                    let (original, words) = (&pass.original, &pass.words);
                    let word = |at: usize| words.get(original[at] as usize).copied().unwrap_or(false);
                    component.find(&pass.folded, &word)
                }
                None => self.orderless_regexp(pass, i, string)?,
            };
            let stop = all && spans.is_none();
            found.push(spans);
            if stop { break; }
        }
        Ok(found)
    }

    /// Decode STRING into PASS's buffers; whether it is ASCII, and whether
    /// it is unibyte with raw bytes, which only the regexps read right.
    fn orderless_text(&mut self, pass: &mut OrderlessPass, string: Value) -> std::result::Result<(bool, bool), Fault> {
        let view = self.vm.str_view(string).ok_or_else(|| Fault::Wrong("stringp", string))?;
        let (ascii, multibyte) = (view.bytes().is_ascii(), view.is_multibyte());
        pass.original.clear();
        pass.original.extend(view.chars());
        pass.folded.clear();
        for &c in &pass.original {
            pass.folded.push(self.fold_code(pass.fold.as_mut(), c)?);
        }
        Ok((ascii, !ascii && !multibyte))
    }

    fn orderless_regexp(&mut self, pass: &mut OrderlessPass, i: usize, string: Value)
        -> std::result::Result<Option<Vec<(usize, usize)>>, Fault> {
        if pass.regexps.is_none() {
            let (key, translation) = self.completion_translation(pass.fold.is_some(), false, None)?;
            let matcher = self.vm.string_matcher(&pass.sources, key, translation.clone())?;
            pass.regexps = Some(OrderlessRegexps { matcher, key, translation });
        }
        let regexps = pass.regexps.as_mut().unwrap();
        let groups = match regexps.matcher.as_mut() {
            Some(matcher) => self.vm.string_matcher_groups(matcher, i, string)?,
            None => self.vm.string_match_groups(pass.sources[i], string, regexps.key, regexps.translation.clone())?,
        };
        // orderless--highlight: (or (cddr (match-data)) (match-data)), whose
        // list ends at the last group that took part.
        Ok(groups.map(|groups| match groups.iter().rposition(Option::is_some) {
            Some(last) if last > 0 => groups[1..=last].iter().flatten().copied().collect(),
            _ => groups[0].into_iter().collect(),
        }))
    }
}

impl Leaf<'_> {
    /// QUERY compiled to fzf terms (crate::fzf).  CASE is `smart' (a
    /// term with an upper-case letter respects case, others ignore it),
    /// nil (all respect it) or anything else (all ignore it).  The
    /// folding, when a term ignores case, comes back to decode the
    /// candidates with.
    pub(crate) fn fzf_query(&mut self, query: Value, case: Value)
        -> std::result::Result<(crate::fzf::Query, Option<CaseFold>), Fault> {
        let codes: Vec<u32> = self.string_view(query)?.chars().collect();
        let smart = case == self.intern("smart");
        let has_upper = |t: &[u32]| t.iter().any(|&c| char::from_u32(c).is_some_and(|ch| !ch.to_lowercase().eq([ch])));
        let sensitive = |t: &[u32]| if smart { has_upper(t) } else { case == Value::NIL };
        let mut query = crate::fzf::parse(&codes, &sensitive);
        let folds = query.sets.iter().flatten().any(|term| !term.sensitive);
        let mut fold = if folds { Some(self.case_fold()?) } else { None };
        for term in query.sets.iter_mut().flatten().filter(|term| !term.sensitive) {
            for c in term.text.iter_mut() { *c = self.fold_code(fold.as_mut(), *c)?; }
        }
        Ok((query, fold))
    }

    /// Add STRING's characters to CORPUS, folded too when FOLD.
    pub(crate) fn fzf_decode(&mut self, corpus: &mut crate::fzf::Corpus, fold: &mut Option<CaseFold>, string: Value)
        -> std::result::Result<(), Fault> {
        let start = corpus.original.len();
        self.fzf_extend(corpus, fold, string)?;
        corpus.end(start);
        Ok(())
    }

    /// `fzf_decode' of STRING as more of the candidate CORPUS is at.
    pub(super) fn fzf_extend(&mut self, corpus: &mut crate::fzf::Corpus, fold: &mut Option<CaseFold>, string: Value)
        -> std::result::Result<(), Fault> {
        let start = corpus.original.len();
        let view = self.vm.str_view(string).ok_or_else(|| Fault::Wrong("stringp", string))?;
        if view.bytes().is_ascii() {
            corpus.original.extend(view.bytes().iter().map(|&b| b as u32));
        } else {
            corpus.original.extend(view.chars());
        }
        if let Some(case) = fold.as_mut() {
            for i in start..corpus.original.len() {
                let c = corpus.original[i];
                let folded = match case.ascii.get(c as usize) { Some(&f) => f, None => self.fold_code(Some(&mut *case), c)? };
                corpus.folded.push(folded);
            }
        }
        Ok(())
    }
    /// A completion walk's INPUT, read once for the walk: what each
    /// candidate's prefix is compared with.
    pub(crate) fn completion_input(&self, input: Value, compares: bool) -> std::result::Result<CompletionInput, Fault> {
        let view = self.vm.str_view(input).ok_or_else(|| Fault::Wrong("stringp", input))?;
        let single = view.bytes.len() == view.chars;
        // Only what the walk's comparison reads: the bytes of a one-byte-a-
        // character input, else its codes; nothing when case folds.
        Ok(CompletionInput {
            chars: view.chars,
            single,
            multibyte: view.multibyte,
            bytes: if compares && single { view.bytes.to_vec() } else { Vec::new() },
            codes: if compares && !single { view.chars().map(raw_byte_code(view.multibyte)).collect() } else { Vec::new() },
        })
    }
    /// NAME as a completion candidate against INPUT's first LENGTH
    /// characters, from one read of NAME: None when NAME is no string,
    /// else its length in characters and whether it begins with them,
    /// compared in place up to the first difference, as
    /// `string_compare::codes` reads them.  With EXACT, a name of another
    /// length is rejected before any comparison, so a test walk stays
    /// linear in its names however long they are.
    pub(crate) fn completion_candidate(&self, name: Value, input: &CompletionInput, length: usize, exact: bool)
        -> std::result::Result<Option<(usize, bool)>, Fault> {
        let Some(view) = self.vm.str_view(name) else {
            // A string kind without text to read is an error, as reading its length was.
            return match self.kind(name) {
                Kind::String | Kind::Bytes => Err(Fault::Wrong("stringp", name)),
                _ => Ok(None),
            };
        };
        if view.chars < length || (exact && view.chars != input.chars) {
            return Ok(Some((view.chars, false)));
        }
        // One byte to a character in each (ASCII, or unibyte): a byte above
        // 127 is a raw byte in a unibyte string and in no ASCII one, so the
        // bytes agree exactly when the characters do.
        let same = if length == 0 {
            true
        } else if input.single && view.bytes.len() == view.chars {
            view.bytes[..length] == input.bytes[..length]
        } else {
            let name_codes = view.chars().map(raw_byte_code(view.multibyte)).take(length);
            if input.single {
                name_codes.eq(input.bytes[..length].iter().map(|&b| raw_byte_code(input.multibyte)(u32::from(b))))
            } else {
                name_codes.eq(input.codes[..length].iter().copied())
            }
        };
        Ok(Some((view.chars, same)))
    }

    /// The interned, defined symbols whose `commandp` verdict the command
    /// set must judge now (`command_set.rs`): every one on its first ask,
    /// else those whose definition or interning changed, and every alias.
    /// Each other changed slot leaves the set here.
    pub(crate) fn command_set_stale(&mut self) -> Vec<(usize, Value)> {
        let vm = &mut *self.vm;
        let slots: Vec<usize> = match vm.command_set.take_stale() {
            crate::command_set::Stale::Fresh => return Vec::new(),
            crate::command_set::Stale::All => (0..vm.slots.len()).collect(),
            crate::command_set::Stale::Changed(mut changed) => {
                changed.extend((0..vm.slots.len()).filter(|&slot| vm.slots[slot].function.index_if(7).is_some()));
                changed.sort_unstable();
                changed.dedup();
                changed
            }
        };
        let mut stale = Vec::new();
        for slot in slots {
            let named = vm.in_initial_obarray(slot) && !matches!(vm.symbol_names[slot].as_str(), "nil" | "t");
            if named && !matches!(vm.slots[slot].function, Value::NIL | Value::UNBOUND) {
                stale.push((slot, Value::reference(slot + 1, 7)));
            } else {
                vm.command_set.set(slot, false);
            }
        }
        stale
    }

    pub(crate) fn command_set_mark(&mut self, slot: usize, member: bool) {
        self.vm.command_set.set(slot, member);
    }

    /// The command set's symbols, in the initial obarray's order.
    pub(crate) fn command_set_symbols(&mut self) -> Value {
        let slots: Vec<usize> = self.vm.command_set.slots().collect();
        slots.into_iter().rev().fold(Value::NIL, |list, slot| self.cons(Value::reference(slot + 1, 7), list))
    }

    pub(crate) fn command_set_epoch(&self) -> u64 {
        self.vm.command_set.epoch()
    }
}

/// A completion walk's input, read once (`Leaf::completion_input`): its
/// bytes, its character codes, and whether it has one byte to each character.
pub(crate) struct CompletionInput {
    /// Its length in characters.
    pub(crate) chars: usize,
    single: bool,
    multibyte: bool,
    bytes: Vec<u8>,
    codes: Vec<u32>,
}

/// A character code as `string_compare::codes` reads it: in a unibyte
/// string a byte above 127 is a raw byte.
fn raw_byte_code(multibyte: bool) -> impl Fn(u32) -> u32 {
    move |c| if !multibyte && c >= 128 { c + crate::lstring::BYTE8_OFFSET } else { c }
}
