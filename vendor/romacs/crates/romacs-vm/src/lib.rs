//! A deliberately small Rust register compiler and strand-private VM.
//! There is no dependency on the old evaluator, reader, or byte compiler.
#![deny(private_interfaces, private_bounds)]
// A Fault has drop glue (`Error(String)`), so an eager `ok_or(Fault::..)` builds one and calls its destructor on
// every success. The lazy form builds it on failure only; tests/fault_lazy_lint.rs refuses the eager one.
#![expect(clippy::unnecessary_lazy_evaluations, reason = "Fault has drop glue: an eager Fault costs a destructor call on every success")]
#[cfg(test)] mod callint_tests;
#[cfg(test)] mod park_tests;
#[cfg(test)] mod search_scaling_tests;
#[cfg(test)] mod insdel_prepare_tests;
#[cfg(test)] mod change_hold_tests;
#[cfg(test)] mod undo_auto_quiet_tests;
#[cfg(test)] mod file_name_handler_tests;
#[cfg(test)] mod keymap_tests;
#[cfg(test)] mod lazy_tests;
#[cfg(test)] mod alone_tests;
#[cfg(test)] mod locals_ownership_tests;
#[cfg(test)] mod plist_tests;
#[cfg(test)] mod rest_tests;
#[cfg(test)] #[path = "window_tests.rs"] mod window_tests;
mod repr;
mod load_profile;
mod ir;
mod compile;
mod symbols;
mod unbind;
mod legacy_prim;
mod vm_display;
mod vm_init;
pub use repr::{Form, GeneratedName, Result};
pub(crate) use repr::{
    CALL_OBSERVING, CALL_PROFILER, GcAccounting, Imm, Let, LocalZone, Localness, NameMap, NameSet,
    NameState, RECENT_KEYS, RecentKey, SpecialKind, TreesitRedisplay, Value, VariableRedirect,
};
#[cfg(test)]
pub(crate) use repr::TestStats;
pub(crate) use ir::{Binding, Builder, Function, LazyBody, Name, Op, PendingBody, lambda_arity, optimize};
mod keymap;
mod char_table;
mod graphics;
mod width_rule;
pub use width_rule::WidthRule;
mod map_keymap;
mod where_is;
#[cfg(test)]
mod map_keymap_tests;
mod charset;
mod obarray;
mod names;
mod command_set;
mod command;
mod command_loop;
mod owner_turn;
mod park;
mod turn_claims;
mod turn_selection;
mod interpreted_closure;
use interpreted_closure::{CaptureBinding, CaptureLayout, CaptureSlot};
mod cell_pairs;
mod oclosure;
mod host_input;
mod typing;
pub use typing::{KeyOutcome, Outcome, SubmittedFrame, TypingPicture, Unattributed};
pub use display::{DisplayAcceptance, Staleness};
mod quit;
mod gap_probe;
pub use gc_mark::{forbid_threads as forbid_gc_threads, set_workers as set_gc_workers};
pub use quit::QuitSignal;
#[cfg(feature = "test-hooks")]
pub use hash::declaration_stores;
#[cfg(feature = "test-hooks")]
pub use treesit::query_memo::SharedGraphsCheck;
mod layout_host;
mod layout_view;
mod display_host;
mod session_host;
mod text_terminal;
pub use text_terminal::TextTerminal;
mod ui;
mod terminal;
mod browser_host;
mod browser_keys;
mod process_jobs;
mod subprocess;
mod file_watch;
mod framing;
mod tls;
mod html;
mod html_entities;
mod xml_read;
pub mod host;
pub mod world;
pub mod host_calls;
mod twin;
pub mod compiled_lisp;
mod environment;
mod watchers;
mod user_db;
mod locale_info;
pub use command::{CommandEvent, CommandOutcome, CommandSignal, PointerAction, PointerEvent};
pub use park::CommandStep;
pub use command_loop::IdleRound;
pub use host_input::{HostEvent, HostFrame, HostInput, NativeWindow, QUIT_CHAR};
pub use subprocess::{ProcessWatch, poll_now, ready_now};
pub use layout_host::LayoutHost;
pub use display::{cursor_colour, placed_animations};
pub use display_host::{DECODE_QUIT, DisplayHost, DocumentCreate, FaceFont, FontEntity, FontQuery, GlyphMetrics, ModelCreate, NO_MODELS, OpenedFont, OtfTable};
pub use graphics::{ImageFacts, ImageQuery, ImageSource};
pub use session_host::SessionHost;
pub use romacs_layout_input::WindowEnd;
pub use browser_host::{
    BrowserButton, BrowserDownloadAction, BrowserEvent, BrowserEventKind, BrowserField, BrowserGo, BrowserHost, BrowserKey, BrowserMouse, BrowserOpen, BrowserPageState, BrowserPointer,
    BrowserStatus, BrowserTicket,
};
pub use terminal::{DEFAULT_ANSI, KITTY_DISAMBIGUATE, KITTY_REPORT_ALL_KEYS, KITTY_REPORT_ALTERNATE, KITTY_REPORT_EVENTS, KITTY_REPORT_TEXT, MOUSE_DRAG, MOUSE_MOTION, MOUSE_REPORT_CLICK, MOUSE_SGR, TerminalAttachStatus, TerminalBatch, TerminalColor, TerminalCommand, TerminalCursorShape, TerminalDelta, TerminalEdit, TerminalFallback, TerminalHost, TerminalInputState, TerminalKeyMode, TerminalLinkRun, TerminalNotification, TerminalPalette, TerminalProgramState, TerminalProgramStatus, TerminalProgress, TerminalProgressState, TerminalPublication, TerminalResume, TerminalSideband, TerminalStyle, TerminalStyleRun, TerminalUnderline, dim as terminal_dim};
// Maps keyed by slots and ids the VM allocates use FxHash. Maps keyed by
// names, which Lisp, files and the network supply, use foldhash with a random
// seed per map, so a precomputed set of colliding names cannot make their
// lookups quadratic.
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::sync::Arc;
mod sqlite;
mod foreign;
mod module;
mod document_host;
pub use document_host::{DocumentHost, DocumentHostError, set_document_host};
mod treesit;
pub use treesit::native::parses_on_this_thread as treesit_parses_on_this_thread;
pub use treesit::native::comparisons_on_this_thread as treesit_comparisons_on_this_thread;
pub use treesit::native::parses_in_process as treesit_parses_in_process;
pub use treesit::{BundledGrammar, register_bundled_grammars};
mod random;
mod digest;
mod pass;
mod posix_tz;
mod tzfile;
mod undo;
mod insdel;
mod known;
pub(crate) use known::Known;
mod fontify;
mod change_hold;
mod change_due;
mod indirect;
use romacs_brand as brand;
mod gc;
mod registers;
mod mutator;
mod gc_check;
mod gc_image;
mod functions;
mod epoch;
mod slots;
use slots::Slot;
mod gc_mark;
mod table;
mod handle;
pub use handle::{Arg, Fixed, Local, Rooted};
mod frozen;
mod function_codec;
mod isolate;
mod keeper;
pub use isolate::{refuse as isolate_refuse, set_build_id as isolate_set_build_id, worker_socket as isolate_worker_socket};
mod request_code;
mod macro_record;
pub use gc::HeapStats;
mod active_keymaps;
mod annotation_primitives;
mod annotations;
mod buffer;
mod buffer_order;
mod buffer_swap;
mod bytes;
mod modification;
mod conditions;
mod sealed;
pub mod coordinates;
mod data;
mod bool_vector;
mod lstring;
mod let_forms;
mod symkey;
mod display;
mod motion;
mod display_stats;
mod step_call;
pub use display_stats::{TriggerBracket, phase_times, tallies};
mod fringe;
mod tab_bar;
mod overlay_order;
mod window;
mod fontsets;
mod frame;
mod hash;
mod local_vars;
mod properties;
pub mod text;
mod store_val;
mod text_access;
mod backtrace;
mod binding_exchange;
mod inspect;
pub mod stall_sample;
mod profiler;
mod threaded;
mod expand;
mod match_save;
mod prim_call;
mod save_excursion;
mod map_list;
mod closure_key;
mod numbers;
mod metadata;
mod variable_definitions;
mod variable_runtime;
mod char_widths;
mod forwarded;
mod eval_depth;
mod eval_data;
mod eval_buffer;
mod source_cache;
mod macroexpand;
pub use source_cache::{PreparedHandle, SourceCacheStats};
mod bootstrap;
mod capture;
mod list_index;
mod loader;
mod local_specials;
mod node;
use node::Node;
use local_specials::LocalSpecials;
pub use loader::{Step as LoadStep, StepStatus as LoadStepStatus};
mod autoload;
mod eval_form;
mod productivity;
mod protocol;
mod reader;
mod regexp;
mod line_events;
mod syntax_index;
mod markdown;
mod spell;
mod spell_frames;
pub mod agent_log;
mod syntax_scan;
mod syntax_summary;
mod surface;
mod tails;
mod prim;
mod point_reads;
mod orderless;
mod fzf;
pub use fzf::advance_completion_generation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum Primitive {
    Add,
    Div,
    Abs,
    Sub,
    Mul,
    Less,
    Equal,
    Inc,
    Dec,
    Cons,
    Car,
    Cdr,
    Length,
    Nreverse,
    Apply,
    Throw,
    Signal,
    Vector,
    Aref,
    Aset,
    CopySequence,
    Assq,
    Setcar,
    Setcdr,
    Insert,
    DeleteRegion,
    Substring,
    SearchForward,
    Narrow,
    Widen,
    CharToByte,
    ByteToChar,
    GetProperty,
    SetMultibyte,
    BufferString,
    ByteString,
    EncodeUtf8,
    DecodeUtf8,
    StringToBytes,
    IsMultibyte,
    InsertFileBytes,
    EncodeBufferUtf8,
    DecodeBufferUtf8,
    ProcessLines,
    Format,
    CacheStats,
    CacheClear,
    CacheEntries,
    Load,
    Require,
    Eval,
    Provide,
    Featurep,
    Message,
    List,
    Member,
    Nth,
    Stringp,
    Null,
    Nconc,
    ExpandFileName,
    FileDirectoryP,
    Max,
    Boundp,
    Defalias,
    Get,
    Put,
    BareSymbol,
    Eq,
    Memq,
    RawPropertiesAt,
    GetCharProperty,
    BufferSubstring,
    InsertInherit,
    KillNew,
    CurrentKill,
    YankPart,
    YankFinalize,
    YankPropertyRun,
    YankFontLockFace,
    YankCategory,
    MakeMarker,
    SetMarker,
    CopyMarker,
    MarkerPosition,
    MarkerBuffer,
    MarkerInsertionType,
    SetMarkerInsertionType,
    InsertBeforeMarkers,
    MakeOverlay,
    MoveOverlay,
    DeleteOverlay,
    OverlayStart,
    OverlayEnd,
    OverlayGet,
    OverlayPut,
    OverlaysAt,
    OverlaysIn,
    NextOverlayChange,
    RemoveOverlays,
    Consp,
    CarSafe,
    Symbolp,
    DefineError,
    ErrorMessage,
    // Hash tables: appended, so earlier executable-image indices are unchanged.
    MakeHashTable,
    Gethash,
    Puthash,
    Remhash,
    Clrhash,
    HashTableCount,
    HashTableP,
    HashTableTest,
    HashTableSize,
    HashTableWeakness,
    HashTableRehashSize,
    HashTableRehashThreshold,
    CopyHashTable,
    DefineHashTableTest,
    HashTableKeys,
    HashTableValues,
    HashTableContainsP,
    HashNext,
    HashKeyAt,
    HashValueAt,
    Integerp,
    Fixnump,
    Bignump,
    LookingAt,
    StringMatch,
    MatchString,
    MatchBeginning,
    MatchEnd,
    MatchData,
    ReSearchForward,
    ReSearchBackward,
    PosixLookingAt,
    PosixStringMatch,
    PosixSearchForward,
    PosixSearchBackward,
    SyntaxTable,
    StandardSyntaxTable,
    CopySyntaxTable,
    SetSyntaxTable,
    ModifySyntaxEntry,
    DisplayDefineFace,
    SelectedWindow,
    SelectedFrame,
    WindowBuffer,
    WindowStart,
    WindowPoint,
    FramePixelWidth,
    FramePixelHeight,
    Fset,
    WindowVscroll,
    SetWindowVscroll,
    DisplayError,
    DeleteWindowInternal,
    FrameSelectedWindow,
    MinibufferWindow,
    SetWindowMargins,
    SetWindowParameter,
    SetWindowPoint,
    SetWindowStart,
    WindowTotalHeight,
    SplitWindowInternal,
    WindowResizeApply,
    SetWindowNewPixel,
    WindowNewPixel,
    WindowParent,
    WindowNextSibling,
    WindowPrevSibling,
    WindowChild,
    FrameRootWindow,
    Windowp,
    WindowLiveP,
    WindowParameter,
    WindowParameters,
    WindowMargins,
    WindowPixelWidth,
    WindowPixelHeight,
    WindowTotalWidth,
    DefineKey,
    MakeSparseKeymap,
    Keymapp,
    LookupKey,
    GlobalSetKey,
    CurrentGlobalMap,
    UseLocalMap,
    Kbd,
    MakeObsolete,
    MakeObsoleteVariable,
    SetAdvertisedCallingConvention,
    SymbolValue,
    SpecialVariableP,
    MakeVariableBufferLocal,
    CustomVariableP,
    DefvarBoundp,
    DefvarSetDefault,
    DefvarFileLocal,
    DeepEqual,
    Min,
    Append,
    GetBuffer,
    SwitchToBuffer,
    EmacsLispMode,
    MenuBarMode,
    ForceModeLineUpdate,
    LocateLibrary,
    Daemonp,
    DaemonInitialized,
    Fboundp,
    Set,
    Makunbound,
    MakeLocalVariable,
    TempBuffer,
    // Engine control like `load': it loads a file (autoload.rs).
    AutoloadDoLoad,
    // Engine control like `load': waits for a host key, redisplaying in a
    // nested engine first (host_input.rs).
    ReadHostEvent,
    FormatModeLine,
    Macroexpand,
    ClosureMetadata,
    ClosureDocument,
    MakeInterpretedClosure,
    SearchBackward,
    // Engine control like `load': one top-level form of `eval-buffer' (loader.rs).
    EvalToplevel,
}

/// The file declaring [`PRIMITIVES`], relative to the source tree.
pub(crate) const PRIMITIVES_FILE: &str = file!();
/// One past the largest legacy primitive's ordinal.
pub(crate) fn legacy_primitive_count() -> usize {
    PRIMITIVES.iter().map(|&(_, p)| p as usize + 1).max().unwrap_or(0)
}
/// Every legacy primitive.
pub(crate) fn legacy_primitives() -> impl Iterator<Item = Primitive> {
    PRIMITIVES.iter().map(|&(_, p)| p)
}
/// A lib.rs primitive's name, for the gap probe (`gap_probe`).
pub(crate) fn legacy_primitive_name(primitive: Primitive) -> &'static str {
    PRIMITIVES.iter().find(|(_, p)| *p == primitive).map_or("(legacy)", |(name, _)| name)
}

const PRIMITIVES: &[(&str, Primitive)] = &[
    ("+", Primitive::Add),
    ("/", Primitive::Div),
    ("abs", Primitive::Abs),
    ("-", Primitive::Sub),
    ("*", Primitive::Mul),
    ("<", Primitive::Less),
    ("=", Primitive::Equal),
    ("1+", Primitive::Inc),
    ("1-", Primitive::Dec),
    ("cons", Primitive::Cons),
    ("car", Primitive::Car),
    ("cdr", Primitive::Cdr),
    ("length", Primitive::Length),
    ("nreverse", Primitive::Nreverse),
    ("apply", Primitive::Apply),
    ("throw", Primitive::Throw),
    ("signal", Primitive::Signal),
    ("vector", Primitive::Vector),
    ("aref", Primitive::Aref),
    ("aset", Primitive::Aset),
    ("copy-sequence", Primitive::CopySequence),
    ("assq", Primitive::Assq),
    ("setcar", Primitive::Setcar),
    ("setcdr", Primitive::Setcdr),
    // The storage kernel under `insert' (prims/insdel.rs), which runs no hooks.
    ("#:vm2-insert", Primitive::Insert),
    // The storage kernel under `delete-region' (prims/insdel.rs), which runs no hooks.
    ("#:vm2-delete-region", Primitive::DeleteRegion),
    ("buffer-substring-no-properties", Primitive::Substring),
    ("search-forward", Primitive::SearchForward),
    ("narrow-to-region", Primitive::Narrow),
    ("widen", Primitive::Widen),
    ("position-bytes", Primitive::CharToByte),
    ("byte-to-position", Primitive::ByteToChar),
    ("get-text-property", Primitive::GetProperty),
    ("set-buffer-multibyte", Primitive::SetMultibyte),
    ("buffer-string", Primitive::BufferString),
    ("unibyte-string", Primitive::ByteString),
    ("string-as-unibyte", Primitive::EncodeUtf8),
    ("string-as-multibyte", Primitive::DecodeUtf8),
    ("string-to-unibyte", Primitive::StringToBytes),
    ("multibyte-string-p", Primitive::IsMultibyte),
    ("insert-file-contents-literally", Primitive::InsertFileBytes),
    ("buffer-encode-utf8", Primitive::EncodeBufferUtf8),
    ("buffer-decode-utf8", Primitive::DecodeBufferUtf8),
    ("process-lines", Primitive::ProcessLines),
    ("format", Primitive::Format),
    ("eval-cache-stats", Primitive::CacheStats),
    ("eval-cache-clear", Primitive::CacheClear),
    ("eval-cache-entries", Primitive::CacheEntries),
    ("load", Primitive::Load),
    ("require", Primitive::Require),
    ("#:vm2-eval", Primitive::Eval), // T2 defsubr now (prims/eval.rs); the ordinal stays.
    // `provide' is a T2 defsubr (prims/provide.rs) so it can run load hooks;
    // the row stays because legacy primitive references are table ordinals.
    ("#:vm2-provide", Primitive::Provide),
    ("featurep", Primitive::Featurep),
    ("#:vm2-message", Primitive::Message), // T2 defsubr now (prims/message.rs); the ordinal stays.
    ("list", Primitive::List),
    ("member", Primitive::Member),
    ("nth", Primitive::Nth),
    ("stringp", Primitive::Stringp),
    ("null", Primitive::Null),
    ("#:vm2-nconc", Primitive::Nconc), // T1 defsubr now (prims/fns_seq.rs); the ordinal stays.
    // T2 defsubrs (prims/expand_file_name.rs, prims/filesave.rs) so they can
    // call file name handlers; the rows stay because legacy primitive
    // references are table ordinals.
    ("#:vm2-expand-file-name", Primitive::ExpandFileName),
    ("#:vm2-file-directory-p", Primitive::FileDirectoryP),
    ("max", Primitive::Max),
    ("boundp", Primitive::Boundp),
    ("defalias", Primitive::Defalias),
    ("get", Primitive::Get),
    ("put", Primitive::Put),
    ("#:vm2-bare-symbol", Primitive::BareSymbol), // T1 defsubr now (prims/symbol_with_pos.rs); the ordinal stays.
    ("eq", Primitive::Eq),
    ("memq", Primitive::Memq),
    ("text-properties-at", Primitive::RawPropertiesAt),
    ("get-char-property", Primitive::GetCharProperty),
    ("buffer-substring", Primitive::BufferSubstring),
    // The storage kernel under `insert-and-inherit' (prims/insdel.rs), which runs no hooks.
    ("#:vm2-insert-and-inherit", Primitive::InsertInherit),
    ("kill-new", Primitive::KillNew),
    ("current-kill", Primitive::CurrentKill),
    ("#:vm2-yank-part", Primitive::YankPart),
    ("#:vm2-yank-finalize", Primitive::YankFinalize),
    ("#:vm2-yank-property-run", Primitive::YankPropertyRun),
    (
        "yank-handle-font-lock-face-property",
        Primitive::YankFontLockFace,
    ),
    ("yank-handle-category-property", Primitive::YankCategory),
    ("make-marker", Primitive::MakeMarker),
    ("set-marker", Primitive::SetMarker),
    ("copy-marker", Primitive::CopyMarker),
    ("marker-position", Primitive::MarkerPosition),
    ("marker-buffer", Primitive::MarkerBuffer),
    ("marker-insertion-type", Primitive::MarkerInsertionType),
    (
        "set-marker-insertion-type",
        Primitive::SetMarkerInsertionType,
    ),
    // The storage kernel under `insert-before-markers' (prims/insdel.rs), which runs no hooks.
    ("#:vm2-insert-before-markers", Primitive::InsertBeforeMarkers),
    ("make-overlay", Primitive::MakeOverlay),
    ("move-overlay", Primitive::MoveOverlay),
    ("delete-overlay", Primitive::DeleteOverlay),
    ("overlay-start", Primitive::OverlayStart),
    ("overlay-end", Primitive::OverlayEnd),
    ("overlay-get", Primitive::OverlayGet),
    ("overlay-put", Primitive::OverlayPut),
    ("overlays-at", Primitive::OverlaysAt),
    ("overlays-in", Primitive::OverlaysIn),
    ("next-overlay-change", Primitive::NextOverlayChange),
    ("remove-overlays", Primitive::RemoveOverlays),
    ("consp", Primitive::Consp),
    ("car-safe", Primitive::CarSafe),
    ("symbolp", Primitive::Symbolp),
    ("define-error", Primitive::DefineError),
    ("error-message-string", Primitive::ErrorMessage),
    ("make-hash-table", Primitive::MakeHashTable),
    ("gethash", Primitive::Gethash),
    ("puthash", Primitive::Puthash),
    ("remhash", Primitive::Remhash),
    ("clrhash", Primitive::Clrhash),
    ("hash-table-count", Primitive::HashTableCount),
    ("hash-table-p", Primitive::HashTableP),
    ("hash-table-test", Primitive::HashTableTest),
    ("hash-table-size", Primitive::HashTableSize),
    ("hash-table-weakness", Primitive::HashTableWeakness),
    ("hash-table-rehash-size", Primitive::HashTableRehashSize),
    (
        "hash-table-rehash-threshold",
        Primitive::HashTableRehashThreshold,
    ),
    ("copy-hash-table", Primitive::CopyHashTable),
    ("define-hash-table-test", Primitive::DefineHashTableTest),
    ("hash-table-keys", Primitive::HashTableKeys),
    ("hash-table-values", Primitive::HashTableValues),
    ("hash-table-contains-p", Primitive::HashTableContainsP),
    ("#:vm2-hash-next", Primitive::HashNext),
    ("#:vm2-hash-key", Primitive::HashKeyAt),
    ("#:vm2-hash-value", Primitive::HashValueAt),
    ("integerp", Primitive::Integerp),
    ("fixnump", Primitive::Fixnump),
    ("bignump", Primitive::Bignump),
    ("looking-at", Primitive::LookingAt),
    ("string-match", Primitive::StringMatch),
    ("match-string", Primitive::MatchString),
    ("match-beginning", Primitive::MatchBeginning),
    ("match-end", Primitive::MatchEnd),
    ("match-data", Primitive::MatchData),
    ("re-search-forward", Primitive::ReSearchForward),
    ("re-search-backward", Primitive::ReSearchBackward),
    ("posix-looking-at", Primitive::PosixLookingAt),
    ("posix-string-match", Primitive::PosixStringMatch),
    ("posix-search-forward", Primitive::PosixSearchForward),
    ("posix-search-backward", Primitive::PosixSearchBackward),
    ("syntax-table", Primitive::SyntaxTable),
    ("standard-syntax-table", Primitive::StandardSyntaxTable),
    ("copy-syntax-table", Primitive::CopySyntaxTable),
    ("set-syntax-table", Primitive::SetSyntaxTable),
    ("modify-syntax-entry", Primitive::ModifySyntaxEntry),
    ("#:vm2-defface", Primitive::DisplayDefineFace),
    ("selected-window", Primitive::SelectedWindow),
    ("selected-frame", Primitive::SelectedFrame),
    ("window-buffer", Primitive::WindowBuffer),
    ("window-start", Primitive::WindowStart),
    ("window-point", Primitive::WindowPoint),
    ("frame-pixel-width", Primitive::FramePixelWidth),
    ("frame-pixel-height", Primitive::FramePixelHeight),
    ("fset", Primitive::Fset),
    ("window-vscroll", Primitive::WindowVscroll),
    ("set-window-vscroll", Primitive::SetWindowVscroll),
    ("error", Primitive::DisplayError),
    ("delete-window-internal", Primitive::DeleteWindowInternal),
    ("frame-selected-window", Primitive::FrameSelectedWindow),
    ("minibuffer-window", Primitive::MinibufferWindow),
    ("set-window-margins", Primitive::SetWindowMargins),
    ("set-window-parameter", Primitive::SetWindowParameter),
    ("set-window-point", Primitive::SetWindowPoint),
    ("set-window-start", Primitive::SetWindowStart),
    ("window-total-height", Primitive::WindowTotalHeight),
    ("split-window-internal", Primitive::SplitWindowInternal),
    ("window-resize-apply", Primitive::WindowResizeApply),
    ("set-window-new-pixel", Primitive::SetWindowNewPixel),
    ("window-new-pixel", Primitive::WindowNewPixel),
    ("window-parent", Primitive::WindowParent),
    ("window-next-sibling", Primitive::WindowNextSibling),
    ("window-prev-sibling", Primitive::WindowPrevSibling),
    ("window-child", Primitive::WindowChild),
    ("frame-root-window", Primitive::FrameRootWindow),
    ("windowp", Primitive::Windowp),
    ("window-live-p", Primitive::WindowLiveP),
    ("window-parameter", Primitive::WindowParameter),
    ("window-parameters", Primitive::WindowParameters),
    ("window-margins", Primitive::WindowMargins),
    ("window-pixel-width", Primitive::WindowPixelWidth),
    ("window-pixel-height", Primitive::WindowPixelHeight),
    ("window-total-width", Primitive::WindowTotalWidth),
    ("define-key", Primitive::DefineKey),
    ("make-sparse-keymap", Primitive::MakeSparseKeymap),
    ("keymapp", Primitive::Keymapp),
    // `lookup-key' is a T2 subr (prims/keymap.rs) so menu filters can run.
    ("#:vm2-lookup-key", Primitive::LookupKey),
    ("global-set-key", Primitive::GlobalSetKey),
    ("current-global-map", Primitive::CurrentGlobalMap),
    ("use-local-map", Primitive::UseLocalMap),
    ("kbd", Primitive::Kbd),
    ("make-obsolete", Primitive::MakeObsolete),
    ("make-obsolete-variable", Primitive::MakeObsoleteVariable),
    ("set-advertised-calling-convention", Primitive::SetAdvertisedCallingConvention),
    ("symbol-value", Primitive::SymbolValue),
    ("special-variable-p", Primitive::SpecialVariableP),
    ("make-variable-buffer-local", Primitive::MakeVariableBufferLocal),
    ("custom-variable-p", Primitive::CustomVariableP),
    ("#:vm2-defvar-boundp", Primitive::DefvarBoundp),
    ("#:vm2-defvar-set-default", Primitive::DefvarSetDefault),
    ("#:vm2-defvar-file-local", Primitive::DefvarFileLocal),
    ("equal", Primitive::DeepEqual),
    ("min", Primitive::Min),
    ("append", Primitive::Append),
    ("get-buffer", Primitive::GetBuffer),
    ("switch-to-buffer", Primitive::SwitchToBuffer),
    ("emacs-lisp-mode", Primitive::EmacsLispMode),
    ("menu-bar-mode", Primitive::MenuBarMode),
    ("force-mode-line-update", Primitive::ForceModeLineUpdate),
    ("locate-library", Primitive::LocateLibrary),
    ("daemonp", Primitive::Daemonp),
    ("daemon-initialized", Primitive::DaemonInitialized),
    ("fboundp", Primitive::Fboundp),
    ("set", Primitive::Set),
    ("makunbound", Primitive::Makunbound),
    ("make-local-variable", Primitive::MakeLocalVariable),
    ("#:vm2-temp-buffer", Primitive::TempBuffer),
    // Table index must equal the enum discriminant: append only.
    ("autoload-do-load", Primitive::AutoloadDoLoad),
    ("romacs--read-host-event", Primitive::ReadHostEvent),
    ("format-mode-line", Primitive::FormatModeLine),
    ("macroexpand", Primitive::Macroexpand),
    ("#:vm2-closure-metadata", Primitive::ClosureMetadata),
    ("#:vm2-closure-document", Primitive::ClosureDocument),
    ("make-interpreted-closure", Primitive::MakeInterpretedClosure),
    ("search-backward", Primitive::SearchBackward),
    ("romacs--eval-toplevel", Primitive::EvalToplevel),
];

#[derive(Clone, romacs_snapshot::Snapshot)]
struct Closure {
    function: usize,
    captures: Vec<Value>,
    metadata: Vec<Value>,
    document: Value,
}

// What a world image may hold of a VM (`world::safe`): every field, each
// SnapshotSafe or, at rest, checked by `world_quiescent`: the hosts, the
// children and jobs, the mapped code image, the tracking, the lowered code
// (function pointers), the suspended engines (pointers into it), the
// compiled patterns (their SIMD searchers hold function pointers) and the
// idle clock reading (process-relative). The restoring process remakes the
// at-rest fields (`Schema::renew`).
//
// The image's root (`#[snapshot(root)]`), not itself SnapshotSafe: a VM
// enters an image only as the primary, which `world::image::capture`
// validates, never inside a carry, where nothing would.
#[derive(romacs_snapshot::Snapshot)]
#[snapshot(root)]
pub struct Vm {
    // GC_CLASS(Root)
    charsets: charset::Registry,
    // GC_CLASS(Root)
    standard_case_tables: [Value; 4],
    // GC_CLASS(Root)
    json_empty_vector: Value,
    /// The slots of the symbols the VM's Rust names (`known::Known`), each
    /// resolved on first use (usize::MAX until then).
    // GC_CLASS(Free)
    known_slots: [usize; known::KNOWN_COUNT],
    /// print.c's print_number_index: the last print-circle label assigned.
    // GC_CLASS(Free)
    print_number_index: usize,
    // `Shown`'s Values are compared only while `collections` still matches, and
    // `previous` and the bar's caches go the same way; faces are hidden slots.
    // GC_CLASS(Cache)
    display_state: display::DisplayState,
    // GC_CLASS(Free)
    window_state: window::WindowState,
    // GC_CLASS(Free)
    world_version: u64,
    /// Nonzero while a rare VM-wide call hook is active (`CALL_PROFILER`,
    /// `CALL_OBSERVING`), tested once with `Engine::call_flags` on frame entry.
    // GC_CLASS(Free)
    call_flags: u8,
    #[cfg(test)]
    // GC_CLASS(Free)
    test_stats: TestStats,
    /// The running mutator's context (`mutator.rs`).
    pub(crate) mutator: mutator::Mutator,
    /// The rest of that context, which no world image holds: the engines'
    /// parked activations and lowered code (`mutator.rs`).
    #[snapshot(at_rest)]
    pub(crate) mutator_rest: mutator::MutatorRest,
    #[snapshot(at_rest)]
    // GC_CLASS(Root)
    owner_turns: owner_turn::Turns,
    /// The host turns' buffer write claims (`turn_claims.rs`).
    #[snapshot(at_rest)]
    // Turn and buffer serials: no Value.
    // GC_CLASS(Free)
    turn_claims: turn_claims::TurnClaims,
    /// Compiled tree-sitter queries by grammar and text (`treesit::query_memo`).
    #[snapshot(at_rest)]
    // Compiled tree-sitter queries by grammar and text: no Value (`treesit::query_memo`).
    // GC_CLASS(Free)
    treesit_queries: treesit::query_memo::Memo,
    /// The compiled `file-name-handler-alist` patterns (`regexp_plain.rs`).
    #[snapshot(at_rest)]
    // Compiled file-name patterns: no Value, so no collection drops them.
    // GC_CLASS(Free)
    file_name_patterns: regexp::FileNamePatterns,
    /// The char tables read as flat rows (`char_table::flat`).
    #[snapshot(at_rest)]
    // Copies of char tables' entries, dropped at every collection
    // (`clear_collection_caches`) and every char-table write.
    // GC_CLASS(Cache)
    flat_tables: char_table::FlatTables,
    /// Dead strings' boxes, inline and without properties, kept by the
    /// sweep for the next strings made (`Vm::string_object`): a new string
    /// takes one instead of the allocator's pair. At most `STRING_POOL`.
    #[snapshot(at_rest)]
    // A dead string's box, holding no Value; emptied before a capture.
    // GC_CLASS(Free)
    string_pool: data::KeptStrings,
    /// GNU's image caches (graphics.rs): facts of the images frames have
    /// loaded, their pixels the display host's.
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    images: graphics::ImageCache,
    /// The closures `(lambda ...)' lists called as functions compiled to,
    /// by the list object (`Vm::lambda_list_closure`): an ephemeron, each
    /// entry traced while its list lives and moved with it (`Vm::weak_round`).
    #[snapshot(at_rest)]
    // An ephemeron table: each entry is traced while its list, the key, lives
    // (gc.rs `weak_round`), so what it holds survives through it.
    // GC_CLASS(Root)
    lambda_lists: std::collections::HashMap<u64, source_cache::LambdaList>,
    /// Each pane header's parts as last drawn, by its window's id, which a
    /// click reads.
    #[snapshot(at_rest)]
    // Its parts' bands hold object constants as `Rooted` handles, their `rule`s a `CharTableView` no root list
    // reads. Inert: those Values reach only `== NIL` and `integer_value()` (width_rule.rs); read sets and keys hold value bits only to compare, under keys every collection changes.
    // GC_CLASS(Cache)
    pane_headers: display::HeaderParts,
    // GC_CLASS(Free)
    loader: loader::Loader,
    #[snapshot(at_rest)]
    // GC_CLASS(Cache)
    list_indexes: list_index::ListIndexes,
    // GC_CLASS(Free)
    source_cache: source_cache::SourceCache,
    /// True while compiling built-in annotation definitions (`annotations.rs`),
    /// so reader interning never expands user macros.
    #[snapshot(fresh)]
    // GC_CLASS(Free)
    macros_inhibited: bool,
    /// profiler.c's CPU and memory profilers (`profiler.rs`).
    #[snapshot(at_rest)]
    // GC_CLASS(Root)
    profiler: profiler::Profiler,
    /// A host event a `switch-frame' event went before, and the id of the
    /// top-level frame it came from: the next read's (host_input.rs).
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    deferred_event: Option<(host_input::HostEvent, Option<u64>)>,
    /// The native keys command steps read, and the frames that showed
    /// what the steps did (typing.rs).
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    typing: typing::Typing,
    /// This VM's key to the UI its host attached on the host's thread
    /// (ui.rs): the layout, session, display and terminal hosts live
    /// there, not in the VM.
    /// Detach every host before moving a VM to another thread.
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    ui_key: Option<ui::UiKey>,
    /// The visual configuration Lisp asked for (`romacs--effect-set'),
    /// which the open display shows.
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    visual: Box<romacs_display_protocol::VisualConfig>,
    /// keyboard.c timer_idleness_start_time: when the command loop began
    /// waiting idle for a key, while it does.
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    idle_since: Option<std::time::Instant>,
    /// `romacs--redisplay-since-mark': None unmarked; marked, the first
    /// redisplay's microseconds after the mark, None until it runs.
    // GC_CLASS(Free)
    redisplay_since_mark: Option<Option<u64>>,
    /// Tree-sitter deferred and plain redisplay window tracking (`display.rs`).
    // GC_CLASS(Free)
    treesit_redisplay: TreesitRedisplay,
    /// The escapes deferred to a reach so far (`defer_escape`): each one`s
    /// id, never used again, so code compiled for a spent one takes no other.
    // GC_CLASS(Free)
    deferred_escapes: i64,
    /// The symbols face primitives compare against.
    // Interned symbols, which no collection frees, and indices.
    // GC_CLASS(Free)
    pub(crate) face_keys: crate::prim::FaceKeys,
    /// Counts keymap stores and parent changes, GNU's two flushes of the
    /// reverse-map cache `where-is-internal' keeps (keymap.c where_is_cache).
    // GC_CLASS(Free)
    keymap_generation: u64,
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    process_jobs: process_jobs::Jobs,
    /// GNU process.c chan_process and friends: subprocess descriptors.
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    subprocesses: subprocess::Table,
    // GC_CLASS(Free)
    environment_snapshot: Option<Vec<Vec<u8>>>,
    /// SYMBOL_TRAPPED_WRITE base slots: variables with watchers (watchers.rs).
    // GC_CLASS(Free)
    trapped: HashSet<usize>,
    /// etc/DOC as last read, keyed by path and modification time
    /// (prims/doc.rs). None in a copy, which reads it again if it needs it.
    #[snapshot(fresh)]
    // GC_CLASS(Free)
    doc_file: Option<(std::path::PathBuf, std::time::SystemTime, std::sync::Arc<prim::prims::doc::DocFile>)>,
    /// The terminals' hosts this process runs (`terminal/`): none in
    /// a copy, whose process has its own.
    #[snapshot(fresh)]
    // GC_CLASS(Root)
    terminal_bindings: terminal::binding::TerminalRegistry,
    /// The buffer list's order (buffer_order.rs): roots for collection.
    // The buffer list's order: read at every mark and rewritten when objects
    // move. Its buffers' name slots are symbols Lisp can set, so the order
    // roots them itself (buffer_order.rs).
    // GC_CLASS(Root)
    buffer_order: buffer_order::BufferOrder,
    /// The numbers of the signature the last window change functions run
    /// saw (host_input.rs `window_change_signature'); its objects are in a
    /// slot, which the collector updates.
    // GC_CLASS(Free)
    window_change_seen: Vec<u64>,
    /// The macro cells the open compiles expanded through, by scope
    /// (`macro_record`).
    // GC_CLASS(Free)
    macro_record: macro_record::MacroRecord,
    /// Frozen regions by id (`frozen.rs`); index 0 is unused.
    #[snapshot(at_rest)]
    // A frozen region's symbols, read once it is marked. Written when it is
    // placed and when its hash tables are put in, both before it is returned
    // and before any heap Value names it, with no collection between
    // (frozen.rs), so no store.
    // GC_CLASS(Rescanned)
    regions: frozen::Regions,
    /// Worker isolates and, in a worker, the parent peer (`isolate.rs`).
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    isolates: isolate::Isolates,
    /// This session's keeper, once attached (`keeper.rs`).
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    keeper: Option<keeper::Link>,
    /// This process's live images (`world::save`): the pass under way and
    /// its writer, which an image never holds.
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    live_image: world::save::Saver,
    /// GNU inotify.c inotifyfd: the file notification instance, made by
    /// the first watch and closed with the last (`prim/leaf/inotify.rs`).
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    inotify: Option<std::os::fd::OwnedFd>,
    /// Native file watcher (`file_watch/`) and remote client (`romacs-remote`).
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    file_watch: file_watch::FileWatch,
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    remote: std::sync::Arc<romacs_remote::client::RemoteManager>,
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    agent_logs: prim::AgentLogs,
    /// Owner of syntax.c's defun-start cache (`BufferState::defun_start`).
    // GC_CLASS(Free)
    defun_start_epoch: u64,
    /// The last id given a forward list scan's leaf read carried across a
    /// stop for Lisp (`syntax_index::forward`): one counter for every
    /// buffer's index, so a rerun in another buffer never joins a read.
    // GC_CLASS(Free)
    pub(crate) suspension_ids: u64,
    // An alias names a symbol slot, a Value in all but type.
    // GC_CLASS(Owed)
    variable_redirects: Vec<Option<VariableRedirect>>,
    /// Storage of GNU's built-in (C) variables; collector roots (`gc.rs`).
    // GC_CLASS(Root)
    forwarded: forwarded::Forwarded,
    /// The input streams (GNU's KBOARDs, `command_loop/stream.rs`), reached
    /// through `streams` and `streams_mut`; collector roots.
    // The input streams and the reads in progress (command_loop/stream.rs).
    // GC_CLASS(Root)
    streams: command_loop::Streams,
    /// The key reads in progress and the reader's scratch
    /// (`command_loop::Reads`): no image holds a read; collector roots.
    #[snapshot(at_rest)]
    // GC_CLASS(Root)
    reads: command_loop::Reads,
    /// GC accounting, timing, log, pacing, and stress state (`gc.rs`).
    // GC_CLASS(Free)
    gc: GcAccounting,
    /// The restored world image, as `make_image_permanent` found it.
    // The restored image's symbols of obarrays of their own, by slot: roots of
    // every full (a minor reclaims no symbol); the rest of it holds no Value.
    // GC_CLASS(Root)
    world_image: gc_image::WorldImage,
    /// `gc.payload_bytes` as the last collection left it: what the minors
    /// since the last full promoted (`Vm::minor`).
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    payload_settled: usize,
    /// In a child forked for one job: the heap it was forked with and the
    /// growth over it allowed, in objects (`Vm::set_job_budget`).
    // GC_CLASS(Free)
    job_budget: Option<(usize, usize)>,
    /// What the funnels have handed out (gc.rs).
    // GC_CLASS(Free)
    allocation: gc::Allocation,
    /// The initial obarray's names, by their bytes (names.rs).
    // GC_CLASS(Free)
    names: names::Names,
    // GC_CLASS(Free)
    symbol_names: Vec<String>,
    /// The names `symbol-name` kept for nil and t, which have no slot
    /// (`Slots::name` holds the rest); UNBOUND for none yet.
    // GC_CLASS(Root)
    constant_names: [Value; 2],
    /// Counted-handle pool for Lisp values stored inside `romacs-store`.
    // GC_CLASS(Root)
    pub(crate) store_pool: store_val::StorePool,
    /// Monotonic serial counter for `romacs_store::AnchorId` handles.
    // GC_CLASS(Free)
    pub(crate) next_anchor_serial: u32,
    // GC_CLASS(Free)
    obarray_free_slots: Vec<usize>,
    // GC_CLASS(Free)
    generated_symbols: HashMap<GeneratedName, usize>,
    // GC_CLASS(Free)
    generated_slots: HashMap<usize, GeneratedName>,
    // GC_CLASS(Root)
    slots: slots::Slots,
    /// The names declared special before their symbols are made (the C
    /// variables, special from the start): `new_slot` takes a name's
    /// declaration onto its slot, so a symbol made again after `unintern`
    /// is not special.
    // GC_CLASS(Free)
    unmade_specials: NameSet<String>,
    /// Bumped whenever a declaration changes or a name stops naming its
    /// symbol: it keys `kept_memo` and the display's variable slots.
    // GC_CLASS(Free)
    special_changes: u64,
    /// `Vm::kept_specials`'s last answer (local_specials.rs).
    // GC_CLASS(Free)
    kept_memo: local_specials::KeptMemo,
    // Each function's ops hold constants, traced from the code that is live.
    // GC_CLASS(Root)
    functions: functions::Functions,
    // GC_CLASS(Root)
    request_code: request_code::RequestCode,
    /// By argument count, the permanent function through which native code
    /// calls Lisp (`threaded::Vm::reader_call`), compiled at first use.
    // GC_CLASS(Free)
    reader_trampolines: Vec<Option<usize>>,
    // GC_CLASS(Barrier)
    closures: table::Table<Closure>,
    // GC_CLASS(Barrier)
    cells: table::Table<Value>,
    // A paired cell's trace pushes the pair's Value, and its writes will shade.
    // GC_CLASS(Owed)
    cell_pairs: cell_pairs::CellPairs,
    /// fns.c `random's generator, seeded from entropy as at GNU startup.
    // GC_CLASS(Free)
    random: random::Random,
    /// A world build's P tracking (`world`); None outside build mode.
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    tracking: Option<Box<world::Tracking>>,
    /// The keymap and char-table traversals under way (`map_keymap::Cursors`).
    // GC_CLASS(Root)
    map_cursors: map_keymap::Cursors,
    /// The local time zone set-time-zone-rule installed.
    // GC_CLASS(Free)
    local_zone: LocalZone,
    /// The zone rule last read, by the TZ rule it was read for (None:
    /// /etc/localtime, with that file's mtime and inode): another TZ or a
    /// changed file misses it, set-time-zone-rule drops it.
    #[snapshot(at_rest)]
    // GC_CLASS(Free)
    zone_cache: Option<(Option<String>, Option<(i64, i64, u64)>, std::sync::Arc<prim::prims::time::ZoneRule>)>,
    /// keyboard.c recent_keys: the last input events and the commands they
    /// ran, as names (the heap may compact under the command loop).
    // GC_CLASS(Free)
    recent_keys: std::collections::VecDeque<RecentKey>,
    /// keyboard.c lossage_limit: how many RECENT_KEYS entries are kept.
    // GC_CLASS(Free)
    lossage_limit: usize,
    // GC_CLASS(Barrier)
    conses: table::Table<(Value, Value)>,
    // GC_CLASS(Barrier)
    objects: table::Table<data::Object>,
    /// The serials of the four case tables made at startup
    /// (`char_table::CharTable::edits`): those tables, written or not, and no
    /// copy of them, read as the native startup tables.
    // GC_CLASS(Free)
    native_case_serials: [u64; 4],
    /// The writes to this VM's char tables so far (`Vm::char_table_at_mut`):
    /// while it stands, no table a flat view or syntax summary read changed.
    // GC_CLASS(Free)
    char_table_writes: u64,
    /// The objects that name a buffer: each buffer's markers and overlays
    /// (GNU's BUF_MARKERS and overlay trees) and the windows, so a buffer's
    /// or a window are found without walking the heap. None until
    /// `referrers` first lists them; a collection keeps it, without what
    /// died and with what moved where it went (`Referrers::forget`,
    /// `Referrers::forward`). A chain may name a member that left it.
    // GC_CLASS(Cache)
    referrers: Option<buffer::Referrers>,
    /// The `all-completions' walks begun, and the case ranges the latest
    /// one folds with: (walk, canon table root, ranges)
    /// (prim/leaf/completion.rs `walk_case_ranges').
    // GC_CLASS(Free)
    completion_walks: u64,
    /// The symbols M-x lists (`command_set.rs`).
    // GC_CLASS(Free)
    command_set: command_set::CommandSet,
    // GC_CLASS(Free)
    completion_case_memo: Option<(u64, usize, std::sync::Arc<Vec<(u32, u32, i64)>>)>,
    /// alloc.c's `finalizers': every finalizer not yet found unreachable.
    /// Not roots; the collector dooms those it does not reach.
    // Not roots: the collector dooms those it does not reach.
    // GC_CLASS(Cache)
    finalizers: Vec<Value>,
    /// alloc.c's `doomed_finalizers': unreachable finalizers kept alive
    /// until `romacs--run-finalizers' calls their functions.
    // GC_CLASS(Root)
    doomed_finalizers: std::collections::VecDeque<Value>,
    /// A collection ended since `post-gc-hook' last ran or was found nil (`Vm::post_gc_hook_due').
    // GC_CLASS(Free)
    post_gc_due: bool,
    /// A collection found a list for `undo-outer-limit-function`, and the
    /// aftermath has not looked (`Vm::take_undo_offer`).
    // GC_CLASS(Free)
    undo_offers_due: bool,
    /// Embedder `Rooted` handles; see handle.rs. None in a copy, which no
    /// embedder holds.
    #[snapshot(fresh)]
    // GC_CLASS(Root)
    rooted: handle::RootSet,
    /// Gives the arena's free memory back once the fields above are
    /// dropped (`gc_mark::ArenaSettle`): last, so that it drops last.
    #[snapshot(fresh)]
    // GC_CLASS(Free)
    settle: gc_mark::ArenaSettle,
}

impl Default for Vm { fn default() -> Self { Self::new() } }
