//! A string search of a pattern that reads no syntax or category table
//! (`CompiledPattern::reads_lookup`): it passes the engine's constant
//! `DefaultSyntaxLookup`, so the VM prepares no syntax for it; and the
//! search without match data, which reads its subject where it lies.
use super::{Fault, PatternId, SearchResult, Translation, syntax};
use crate::{Value, Vm, prim};
use romacs_regex as regex;

/// The compiled patterns `find-file-name-handler` matches file names with,
/// kept apart from the mutators' pattern caches. Every file primitive walks
/// `file-name-handler-alist`, and a pattern that left a mutator's cache (a
/// parked turn's cache empties at every collection) costs a compile
/// per pattern per walk. Only a pattern that reads no syntax or category
/// table is kept: it holds no Value, so collections leave it alone. An
/// entry is found by the pattern's text, so a changed alist or an `aset`
/// pattern needs no invalidation; the table empties when it is full.
#[derive(Default)]
pub(crate) struct FileNamePatterns {
    entries: Vec<FileNamePattern>,
}

impl FileNamePatterns {
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

struct FileNamePattern {
    bytes: Box<[u8]>,
    multibyte: bool,
    kept: KeptPattern,
}

enum KeptPattern {
    Plain(Box<regex::CompiledPattern>),
    Lookup,
}

#[cfg(test)]
thread_local! {
    /// Compilations [`Vm::file_name_pattern_kept`] performed.
    pub(super) static FILE_NAME_COMPILED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The patterns [`FileNamePatterns`] keeps before it empties.
const FILE_NAME_PATTERNS: usize = 64;

impl Vm {
    #[inline(always)]
    fn regexp_plain_slot(&self, pattern: Value, posix: bool, key: Translation) -> Option<usize> {
        let view = self.str_view(pattern)?;
        let multibyte = view.is_multibyte();
        self.mutator_rest.regexp_cache.find(view.bytes(), |entry| entry.multibyte == multibyte
            && entry.posix == posix && entry.translation == key && entry.syntax.is_none() && !entry.reads_lookup)
    }

    /// A cached plain case-sensitive file name pattern needs no syntax
    /// preparation or compilation to establish its validity.
    #[inline]
    pub(crate) fn file_name_pattern_cached(&self, pattern: Value) -> bool {
        self.file_name_pattern_slot(pattern)
            .is_some_and(|slot| matches!(self.file_name_patterns.entries[slot].kept, KeptPattern::Plain(_)))
            || self.regexp_plain_slot(pattern, false, Translation::None).is_some()
    }

    fn file_name_pattern_slot(&self, pattern: Value) -> Option<usize> {
        let view = self.str_view(pattern)?;
        let (bytes, multibyte) = (view.bytes(), view.is_multibyte());
        self.file_name_patterns.entries.iter().position(|e| e.multibyte == multibyte && *e.bytes == *bytes)
    }

    /// PATTERN compiled into [`FileNamePatterns`], or marked as reading a
    /// table so later walks go straight to the cached search. Invalid
    /// patterns return None so the cached search signals.
    fn file_name_pattern_kept(&mut self, pattern: Value) -> Option<usize> {
        let view = self.str_view(pattern)?;
        let (bytes, multibyte) = (view.bytes().to_vec(), view.is_multibyte());
        #[cfg(test)]
        FILE_NAME_COMPILED.with(|c| c.set(c.get() + 1));
        let compiled = regex::regex_compile_lisp_with_translation(&regex::EmacsStr::new(&bytes, multibyte), false, None).ok()?;
        let kept = if compiled.reads_lookup() || compiled.used_syntax() {
            KeptPattern::Lookup
        } else {
            KeptPattern::Plain(Box::new(compiled))
        };
        let patterns = &mut self.file_name_patterns.entries;
        if patterns.len() >= FILE_NAME_PATTERNS { patterns.clear(); }
        patterns.push(FileNamePattern { bytes: bytes.into(), multibyte, kept });
        Some(patterns.len() - 1)
    }

    /// GNU `fast_string_match` for `find-file-name-handler`: PATTERN against
    /// STRING, case-sensitive, without match data; the match's position.
    pub(crate) fn file_name_match(&mut self, pattern: Value, string: Value) -> std::result::Result<Option<usize>, prim::Fault> {
        let Some(slot) = self.file_name_pattern_slot(pattern).or_else(|| self.file_name_pattern_kept(pattern)) else {
            return self.string_match_no_data(pattern, string, Translation::None, None);
        };
        if !matches!(self.file_name_patterns.entries[slot].kept, KeptPattern::Plain(_)) {
            return self.string_match_no_data(pattern, string, Translation::None, None);
        }
        let run = |vm: &mut Self| -> SearchResult<Option<usize>> {
            let multibyte = vm.regexp_subject(string)?.multibyte;
            let KeptPattern::Plain(compiled) = &mut vm.file_name_patterns.entries[slot].kept else {
                unreachable!("checked Plain above");
            };
            compiled.set_target_multibyte(multibyte);
            let armed = vm.arm_regexp_quit();
            let found = {
                let input = vm.regexp_subject(string)?;
                let KeptPattern::Plain(compiled) = &vm.file_name_patterns.entries[slot].kept else {
                    unreachable!("checked Plain above");
                };
                let (bytes, end) = (&input.bytes[..], input.bytes.len().cast_signed());
                regex::re_search(compiled, bytes, 0, end, &regex::DefaultSyntaxLookup, usize::MAX).map(|(at, _)| at)
            };
            vm.regexp_quit(armed)?;
            if regex::take_matcher_overflow() {
                return Err(Fault::Text("error", regex::MATCHER_OVERFLOW_MESSAGE.into()));
            }
            Ok(found)
        };
        let found = if crate::host::inspect_enabled() { self.with_site_leaf(run) } else { run(self) };
        found.map_err(|fault| self.regexp_fault(fault))
    }

    /// PATTERN's cached compilation for POSIX and KEY when it reads no syntax
    /// or category table (`reads_lookup`), found from the string's own bytes:
    /// such a pattern matches alike under any table, so its search needs
    /// neither the current syntax nor the subject's properties, and passes
    /// the constant `DefaultSyntaxLookup`; set for a search of MULTIBYTE
    /// text. None leaves the search to the full path, which compiles and
    /// caches as before.
    #[inline(always)]
    pub(super) fn regexp_plain_hit(&mut self, pattern: Value, posix: bool, key: Translation, multibyte: bool)
        -> Option<PatternId> {
        let slot = self.regexp_plain_slot(pattern, posix, key)?;
        self.mutator_rest.regexp_cache.touch(slot, Some(multibyte))
    }

    /// PATTERN against STRING with the translation KEY names (built as
    /// TRANSLATION), without touching the match data.
    pub(crate) fn string_match_no_data(&mut self, pattern: Value, string: Value, key: Translation,
                                       translation: Option<regex::CaseTranslation>) -> std::result::Result<Option<usize>, prim::Fault> {
        let run = |vm: &mut Self| -> SearchResult<Option<usize>> {
            let multibyte = vm.regexp_subject(string)?.multibyte;
            let (id, source) = if let Some(id) = vm.regexp_plain_hit(pattern, false, key, multibyte) {
                (id, None)
            } else {
                let pattern = vm.regexp_input(pattern)?;
                let source = vm.regexp_syntax(Some(string))?;
                let id = vm.regexp_pattern(&pattern, false, key, move || translation, &source)?;
                vm.regexp_aim(id, multibyte)?;
                (id, Some(source))
            };
            let armed = vm.arm_regexp_quit();
            // The string is read where it lies: nothing moves or changes it
            // while the search borrows the VM.
            let found = {
                let input = vm.regexp_subject(string)?;
                let compiled = vm.regexp_cached(id)?;
                let (bytes, end) = (&input.bytes[..], input.bytes.len().cast_signed());
                let found = if let Some(source) = source {
                    regex::re_search(compiled, bytes, 0, end, &syntax::VmSyntax::new(vm, source), usize::MAX)
                } else {
                    regex::re_search(compiled, bytes, 0, end, &regex::DefaultSyntaxLookup, usize::MAX)
                };
                found.map(|(at, _)| at)
            };
            vm.regexp_quit(armed)?;
            if regex::take_matcher_overflow() {
                return Err(Fault::Text("error", regex::MATCHER_OVERFLOW_MESSAGE.into()));
            }
            Ok(found)
        };
        // A leaf reaches this search, and the matcher answers inspections.
        let found = if crate::host::inspect_enabled() { self.with_site_leaf(run) } else { run(self) };
        found.map_err(|fault| self.regexp_fault(fault))
    }
}
