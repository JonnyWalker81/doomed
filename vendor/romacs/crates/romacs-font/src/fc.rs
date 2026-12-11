//! Owned and borrowed handles over the Fontconfig C API, so the catalog
//! (`fontconfig_catalog`) is safe code. Each foreign call is made here,
//! once. Every font question names the configuration it asks (a [`Config`] the
//! catalog prepared), never Fontconfig's current one, whose listing would
//! run Fontconfig's refresh and could reload it mid-question; callers hold
//! `fontconfig_catalog::serialize()` while they use these handles.
//!
//! The `fontconfig` crate (0.11) cannot carry this: it asks only
//! Fontconfig's current configuration, has no handle for a held one
//! (`FcConfigReference`, `FcInitBringUptoDate`), and cannot add a language
//! set to a pattern, read a boolean, ask a pattern's charset for a
//! character, or reach the application font set or the configuration's
//! file lists. Handing its patterns to those calls would go through its
//! raw pointers all the same, so the catalog's whole chain stays here, one
//! owner per handle, each call beside why it is sound.

use fontconfig_sys as sys;

/// Fontconfig's function NAME: linked, or on macOS, which ships no
/// Fontconfig, from the library opened at its first use.
#[cfg(not(target_os = "macos"))]
macro_rules! fc { ($name:ident) => { sys::$name }; }
#[cfg(target_os = "macos")]
macro_rules! fc { ($name:ident) => { *sys::statics::LIB.$name }; }
use std::ffi::{CStr, c_int};
use std::marker::PhantomData;
use std::ptr::{NonNull, null_mut};

/// A pointer Fontconfig allocated, released once by its destructor.
struct Owned<T> {
    ptr: NonNull<T>,
    destroy: unsafe extern "C" fn(*mut T),
}

impl<T> Owned<T> {
    fn new(ptr: *mut T, destroy: unsafe extern "C" fn(*mut T)) -> Option<Self> {
        NonNull::new(ptr).map(|ptr| Self { ptr, destroy })
    }

    fn get(&self) -> *mut T {
        self.ptr.as_ptr()
    }
}

impl<T> Drop for Owned<T> {
    fn drop(&mut self) {
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: `ptr` came from the allocator `destroy` pairs with, and
        // this owner, which nothing copies, releases it once.
        unsafe { (self.destroy)(self.ptr.as_ptr()) }
    }
}

/// A pattern this process built.
pub(crate) struct Pattern(Owned<sys::FcPattern>);

impl Pattern {
    pub fn new() -> Option<Self> {
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: FcPatternCreate takes nothing; a null result is refused.
        Owned::new(unsafe { fc!(FcPatternCreate)() }, fc!(FcPatternDestroy)).map(Self)
    }

    /// Add VALUE under KEY; false when Fontconfig refuses.
    pub fn add_string(&mut self, key: &CStr, value: &CStr) -> bool {
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: the pattern is live; KEY and VALUE are NUL-terminated,
        // and Fontconfig copies VALUE.
        unsafe { fc!(FcPatternAddString)(self.0.get(), key.as_ptr(), value.as_ptr().cast()) != 0 }
    }

    pub fn add_charset(&mut self, key: &CStr, charset: &CharSet) -> bool {
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: both are live and KEY is NUL-terminated; Fontconfig takes
        // its own reference to the charset.
        unsafe { fc!(FcPatternAddCharSet)(self.0.get(), key.as_ptr(), charset.0.get()) != 0 }
    }

    pub fn add_langset(&mut self, key: &CStr, langs: &LangSet) -> bool {
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: both are live and KEY is NUL-terminated; Fontconfig copies
        // the language set.
        unsafe { fc!(FcPatternAddLangSet)(self.0.get(), key.as_ptr(), langs.0.get()) != 0 }
    }

    /// Apply CONFIG's match rules, then the defaults, as a pattern is
    /// prepared for matching or sorting.
    pub fn substitute(&mut self, config: &Config) {
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: the pattern and the configuration are live.
        unsafe {
            fc!(FcConfigSubstitute)(config.0.get(), self.0.get(), sys::FcMatchPattern);
            fc!(FcDefaultSubstitute)(self.0.get());
        }
    }
}

pub(crate) struct CharSet(Owned<sys::FcCharSet>);

impl CharSet {
    pub fn new() -> Option<Self> {
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: FcCharSetCreate takes nothing; a null result is refused.
        Owned::new(unsafe { fc!(FcCharSetCreate)() }, fc!(FcCharSetDestroy)).map(Self)
    }

    pub fn add(&mut self, ch: u32) -> bool {
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: the charset is live.
        unsafe { fc!(FcCharSetAddChar)(self.0.get(), ch) != 0 }
    }
}

pub(crate) struct LangSet(Owned<sys::FcLangSet>);

impl LangSet {
    pub fn new() -> Option<Self> {
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: FcLangSetCreate takes nothing; a null result is refused.
        Owned::new(unsafe { fc!(FcLangSetCreate)() }, fc!(FcLangSetDestroy)).map(Self)
    }

    pub fn add(&mut self, lang: &CStr) -> bool {
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: the set is live and LANG NUL-terminated; Fontconfig copies it.
        unsafe { fc!(FcLangSetAdd)(self.0.get(), lang.as_ptr().cast()) != 0 }
    }
}

/// The properties a listing's patterns carry.
pub(crate) struct ObjectSet(Owned<sys::FcObjectSet>);

impl ObjectSet {
    pub fn of(keys: &[&CStr]) -> Option<Self> {
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: FcObjectSetCreate takes nothing; a null result is refused.
        let set = Owned::new(unsafe { fc!(FcObjectSetCreate)() }, fc!(FcObjectSetDestroy))?;
        for key in keys {
            // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
            // SAFETY: the set is live and KEY NUL-terminated; Fontconfig
            // copies the name.
            if unsafe { fc!(FcObjectSetAdd)(set.get(), key.as_ptr()) } == 0 {
                return None;
            }
        }
        Some(Self(set))
    }
}

/// A font set this process owns: a listing or a sort.
pub(crate) struct FontSet(Owned<sys::FcFontSet>);

impl FontSet {
    /// `FcFontList`: CONFIG's faces matching PATTERN, carrying OBJECTS.
    pub fn list(config: &Config, pattern: &Pattern, objects: &ObjectSet) -> Option<Self> {
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: all three are live.
        let set = unsafe { fc!(FcFontList)(config.0.get(), pattern.0.get(), objects.0.get()) };
        Owned::new(set, fc!(FcFontSetDestroy)).map(Self)
    }

    /// `FcFontSort` without trimming: every face of CONFIG, in its
    /// preference order for PATTERN.
    pub fn sort(config: &Config, pattern: &Pattern) -> Option<Self> {
        let mut result = sys::FcResultNoMatch;
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: the configuration and pattern are live, `result` a live
        // local, and the null charset pointer asks for no coverage union.
        let set = unsafe { fc!(FcFontSort)(config.0.get(), pattern.0.get(), 0, null_mut(), &mut result) };
        Owned::new(set, fc!(FcFontSetDestroy)).map(Self)
    }

    pub fn patterns(&self) -> impl Iterator<Item = PatternRef<'_>> {
        pattern_slice(self.0.get()).iter().filter_map(|&pattern| PatternRef::new(pattern))
    }

    pub fn get(&self, index: usize) -> Option<PatternRef<'_>> {
        pattern_slice(self.0.get()).get(index).and_then(|&pattern| PatternRef::new(pattern))
    }
}

/// The patterns of SET, borrowed for as long as the caller keeps SET.
fn pattern_slice<'a>(set: *mut sys::FcFontSet) -> &'a [*mut sys::FcPattern] {
    // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
    // SAFETY: SET is a live font set; Fontconfig keeps `nfont` pattern
    // pointers at `fonts`, unchanged until the set is destroyed or, for the
    // configuration's own sets, the configuration changes, which the
    // caller's `serialize` guard excludes.
    unsafe {
        let count = usize::try_from((*set).nfont).unwrap_or(0);
        if count == 0 || (*set).fonts.is_null() {
            &[]
        } else {
            std::slice::from_raw_parts((*set).fonts, count)
        }
    }
}

/// The patterns of CONFIG's font set WHICH (`FcSetSystem` or
/// `FcSetApplication`), borrowed while CONFIG is.
fn config_set(config: &Config, which: sys::FcSetName) -> &[*mut sys::FcPattern] {
    // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
    // SAFETY: the configuration is live and owns the set.
    let set = unsafe { fc!(FcConfigGetFonts)(config.0.get(), which) };
    if set.is_null() { &[] } else { pattern_slice(set) }
}

/// The files of CONFIG's application font set: the fonts this process added
/// (`add_app_font_file`).
pub(crate) fn application_files(config: &Config) -> Vec<String> {
    config_set(config, sys::FcSetApplication)
        .iter()
        .filter_map(|&pattern| PatternRef::new(pattern)?.string(fontconfig::FC_FILE))
        .collect()
}

/// Every face of CONFIG, the system's font set then the application's: the
/// faces `FcFontSort` ranks.
pub(crate) fn config_faces(config: &Config) -> impl Iterator<Item = PatternRef<'_>> {
    [sys::FcSetSystem, sys::FcSetApplication]
        .into_iter()
        .flat_map(|which| config_set(config, which))
        .filter_map(|&pattern| PatternRef::new(pattern))
}

/// A pattern owned by a font set.
#[derive(Clone, Copy)]
pub(crate) struct PatternRef<'a> {
    ptr: NonNull<sys::FcPattern>,
    owner: PhantomData<&'a ()>,
}

impl PatternRef<'_> {
    fn new(ptr: *mut sys::FcPattern) -> Option<Self> {
        NonNull::new(ptr).map(|ptr| Self { ptr, owner: PhantomData })
    }

    /// KEY's Nth string, trimmed; None when absent, empty or not UTF-8.
    pub fn string_at(self, key: &CStr, n: c_int) -> Option<String> {
        let mut value: *mut sys::FcChar8 = null_mut();
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: the pattern is live while its set is; Fontconfig points
        // VALUE into the pattern's own storage, which is copied out at once.
        let text = unsafe {
            if fc!(FcPatternGetString)(self.ptr.as_ptr(), key.as_ptr(), n, &mut value)
                != sys::FcResultMatch
                || value.is_null()
            {
                return None;
            }
            CStr::from_ptr(value.cast())
        };
        let text = text.to_str().ok()?.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }

    pub fn string(self, key: &CStr) -> Option<String> {
        self.string_at(key, 0)
    }

    pub fn strings(self, key: &CStr) -> Vec<String> {
        (0..).map_while(|n| self.string_at(key, n)).collect()
    }

    pub fn int(self, key: &CStr) -> Option<i32> {
        let mut value = 0;
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: the pattern is live; `value` is a live local.
        let found = unsafe { fc!(FcPatternGetInteger)(self.ptr.as_ptr(), key.as_ptr(), 0, &mut value) };
        (found == sys::FcResultMatch).then_some(value)
    }

    pub fn bool(self, key: &CStr) -> Option<bool> {
        let mut value = 0;
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: the pattern is live; `value` is a live local.
        let found = unsafe { fc!(FcPatternGetBool)(self.ptr.as_ptr(), key.as_ptr(), 0, &mut value) };
        (found == sys::FcResultMatch).then_some(value != 0)
    }

    /// Whether the pattern's charset has CH; false without a charset.
    pub fn has_char(self, ch: char) -> bool {
        let mut charset: *mut sys::FcCharSet = null_mut();
        // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
        // SAFETY: the pattern is live; the charset it yields is the
        // pattern's own and is only read while the pattern lives.
        unsafe {
            fc!(FcPatternGetCharSet)(self.ptr.as_ptr(), fontconfig::FC_CHARSET.as_ptr(), 0, &mut charset)
                == sys::FcResultMatch
                && !charset.is_null()
                && fc!(FcCharSetHasChar)(charset, u32::from(ch)) != 0
        }
    }
}

/// A Fontconfig configuration, held: while this lives its address names it
/// alone, so a configuration Fontconfig reloads compares unequal.
pub(crate) struct Config(Owned<sys::FcConfig>);

// UNSAFE(the catalog keeps the configuration it prepared in its static lock, which needs Send)
// SAFETY: Fontconfig counts a configuration's references atomically and
// frees it on the last release from whichever thread; the catalog uses a
// held configuration only under its lock.
unsafe impl Send for Config {}

impl Config {
    /// The current configuration once Fontconfig has brought it up to date,
    /// as `FcFontList` on the current one does: at most once per rescan
    /// interval it checks its configuration files and font directories, and
    /// reloads the configuration when one changed. A reload that fails
    /// leaves the current configuration as it was.
    pub fn current() -> Option<Self> {
        // UNSAFE(Fontconfig's refresh and its reference counts are only reachable through its C API)
        // SAFETY: FcInitBringUptoDate takes nothing; FcConfigReference on a
        // null config references the current one, which this owner releases
        // once.
        let config = unsafe {
            fc!(FcInitBringUptoDate)();
            fc!(FcConfigReference)(null_mut())
        };
        Owned::new(config, fc!(FcConfigDestroy)).map(Self)
    }
}

impl PartialEq for Config {
    fn eq(&self, other: &Self) -> bool {
        self.0.get() == other.0.get()
    }
}

impl Eq for Config {}

/// Add FILE's faces to CONFIG's application font set.
pub(crate) fn add_app_font_file(config: &Config, file: &CStr) -> bool {
    // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
    // SAFETY: the configuration is live; FILE is NUL-terminated.
    unsafe { fc!(FcConfigAppFontAddFile)(config.0.get(), file.as_ptr().cast()) != 0 }
}

/// The configuration's files, its configuration directories and its font
/// directories, as it names them.
pub(crate) fn configuration_inputs() -> Vec<String> {
    let mut inputs = vec![];
    // UNSAFE(fontconfig 0.11 asks only the current configuration: module doc)
    // SAFETY: a null config names the current one. Each list is walked to
    // its end and then released; each string is copied before the next.
    unsafe {
        for list in [
            fc!(FcConfigGetConfigFiles)(null_mut()),
            fc!(FcConfigGetConfigDirs)(null_mut()),
            fc!(FcConfigGetFontDirs)(null_mut()),
        ] {
            if list.is_null() {
                continue;
            }
            loop {
                let next = fc!(FcStrListNext)(list);
                if next.is_null() {
                    break;
                }
                inputs.push(CStr::from_ptr(next.cast()).to_string_lossy().into_owned());
            }
            fc!(FcStrListDone)(list);
        }
    }
    inputs
}
