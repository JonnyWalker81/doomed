//! UTF-8/Latin-1 source loading. Feature state lives in the Lisp `features`
//! variable, not a shadow Rust set. Unsupported coding/compiled files fail closed.
use super::*;
use crate::brand::{Gc, Mx};
use crate::gc::RootFrame;
use std::path::{Path, PathBuf};

mod history;
/// What a readevalloop sets for its forms, as it was: `Vm::enter_regime`.
#[derive(romacs_snapshot::Snapshot)]
struct SourceRegime {
    lazy: bool,
    defer: bool,
    interpreting: bool,
    dynamic: bool,
    /// The outer compile's runaway count.
    expansions: usize,
    expanded_symbols: Option<NameSet<String>>,
}

/// A load's native continuation, apart from the session's load report.
pub(super) struct LoadActive {
    propagate: usize,
    active: Vec<PathBuf>,
    in_artifact: usize,
    regimes: Vec<SourceRegime>,
    file_specials: Vec<LocalSpecials>,
    reading: Vec<(Vec<u8>, usize)>,
}
#[derive(Default, romacs_snapshot::Snapshot)]
pub(super) struct Loader {
    pub(super) propagate: usize,
    active: Vec<PathBuf>,
    /// Every file a step was entered in, once, in first-step order.
    pub(super) files: Vec<PathBuf>,
    /// The steps entered and not yet finished, outermost first.
    entered: Vec<Entered>,
    /// Steps entered so far: the next one's token.
    tokens: usize,
    /// Whether `steps` records every step (`Vm::record_load_steps`).
    record: bool,
    /// Every step entered while `record` is on, in order.
    steps: Vec<Step>,
    completed_files: usize,
    completed_forms: usize,
    /// Each compiled load's file (an index in `files`) and the artifact
    /// it ran (`compiled_lisp`), in load order.
    compiled: Vec<(usize, PathBuf)>,
    /// How many compiled loads are running their units.
    in_artifact: usize,
    /// What each readevalloop in progress (a source load's, an
    /// `eval-buffer` form's) set for its forms, saved.
    regimes: Vec<SourceRegime>,
    /// The outer file's `(defvar X)`s, saved by each load in progress.
    file_specials: Vec<LocalSpecials>,
    /// Each source load in progress, innermost last: its file's bytes and
    /// where its reading stands, the stream GNU binds `standard-input` to
    /// (lread.c readevalloop), so a `read` of nil there takes the next form.
    reading: Vec<(Vec<u8>, usize)>,
    /// The last compiled load's local specials memo, with the slots its
    /// names resolve to: another load's units start a memo of their own.
    pub(super) specials: Option<(Arc<Vec<usize>>, crate::function_codec::SpecialsMemo)>,
}
impl Loader {
    pub(super) fn take_active(&mut self) -> LoadActive {
        LoadActive {
            propagate: std::mem::take(&mut self.propagate),
            active: std::mem::take(&mut self.active),
            in_artifact: std::mem::take(&mut self.in_artifact),
            regimes: std::mem::take(&mut self.regimes),
            file_specials: std::mem::take(&mut self.file_specials),
            reading: std::mem::take(&mut self.reading),
        }
    }

    pub(super) fn restore_active(&mut self, active: LoadActive) {
        self.propagate = active.propagate;
        self.active = active.active;
        self.in_artifact = active.in_artifact;
        self.regimes = active.regimes;
        self.file_specials = active.file_specials;
        self.reading = active.reading;
    }

    /// The innermost source load's unread bytes and where they start.
    pub(crate) fn load_stream(&self) -> Option<(Vec<u8>, usize)> {
        self.reading.last().map(|(source, at)| (source[*at..].to_vec(), *at))
    }

    /// Move the innermost source load's reading to byte AT.
    pub(crate) fn load_stream_read_to(&mut self, at: usize) {
        if let Some(reading) = self.reading.last_mut() { reading.1 = at }
    }

    /// PATH's index in `files`, added at the end when new.
    fn file_index(&mut self, path: &Path) -> usize {
        self.files.iter().rposition(|p| p == path).unwrap_or_else(|| {
            self.files.push(path.to_owned());
            self.files.len() - 1
        })
    }
    /// A form's step, entered: its token, by which `step_ok` or
    /// `step_failed` finishes it.
    fn enter_step(&mut self, file: usize, ordinal: usize, byte: usize, line: usize) -> usize {
        let recorded = self.record.then(|| {
            self.steps.push(Step { file, ordinal, byte, line, status: StepStatus::Entered, error: None, source: None });
            self.steps.len() - 1
        });
        let token = self.tokens;
        self.tokens += 1;
        self.entered.push(Entered { token, recorded, file, ordinal, byte, line });
        token
    }
    /// The step of TOKEN finished: out of `entered`, its record (if any) updated by FINISH.
    fn finish_step(&mut self, token: usize, finish: impl FnOnce(&mut Step)) {
        let entered = match self.entered.last() {
            Some(last) if last.token == token => self.entered.pop(),
            _ => self.entered.iter().rposition(|e| e.token == token).map(|at| self.entered.remove(at)),
        };
        if let Some(step) = entered.and_then(|e| e.recorded).and_then(|i| self.steps.get_mut(i)) {
            finish(step);
        }
    }
    fn step_ok(&mut self, token: usize) {
        self.completed_forms += 1;
        self.finish_step(token, |step| step.status = StepStatus::Ok);
    }
    fn step_failed(&mut self, token: usize, error: String, source: String) {
        self.finish_step(token, |step| {
            step.status = StepStatus::Error;
            step.error = Some(error);
            step.source = Some(source);
        });
    }
}
/// A step entered and not yet finished: its token (`enter_step`), its
/// place in `steps` when recorded, and its form's place.
#[derive(romacs_snapshot::Snapshot)]
struct Entered {
    token: usize,
    recorded: Option<usize>,
    file: usize,
    ordinal: usize,
    byte: usize,
    line: usize,
}
/// One top-level form the loader read, as the load report tells it: the
/// file (`Vm::load_step_file`), the form's place and what became of it.
/// A form that signalled keeps its error and its text; a completed one
/// keeps neither, so a session's record stays small.
#[derive(Clone, Debug, romacs_snapshot::Snapshot)]
pub struct Step {
    file: usize,
    /// 1-based, in its file.
    pub ordinal: usize,
    /// Byte offset of the form in its file.
    pub byte: usize,
    /// 1-based line of the form.
    pub line: usize,
    pub status: StepStatus,
    pub error: Option<String>,
    pub source: Option<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub enum StepStatus {
    /// Read and entered, not yet finished.
    Entered,
    Ok,
    Error,
}
impl StepStatus {
    fn name(self) -> &'static str {
        match self { StepStatus::Entered => "entered", StepStatus::Ok => "ok", StepStatus::Error => "error" }
    }
}
impl Vm {
    pub(super) fn source_string_if(&self, v: Value) -> Option<&str> {
        if v.tag() != 0 {
            return None;
        }
        match self.object_if(v) {
            Some(data::Object::String(s)) => Some(s.as_str()),
            Some(data::Object::Bytes(b)) if b.is_ascii() => std::str::from_utf8(b).ok(),
            _ => None,
        }
    }
    pub(super) fn source_string(&self, v: Value) -> Result<&str> {
        match self.object(v)? {
            data::Object::String(s) => Ok(s.as_str()),
            data::Object::Bytes(b) if b.is_ascii() => std::str::from_utf8(b).map_err(|_| "not-unicode-string".into()),
            data::Object::RawString(_) | data::Object::Bytes(_) => Err("not-unicode-string".into()),
            _ => Err("string required".into()),
        }
    }
    pub(super) fn initialize_loader(&mut self) {
        self.declare_special_name("features");
        for name in [
            "load-path",
            "load-prefer-newer",
            "dump-mode",
            "command-line-args",
        ] {
            self.declare_special_raw(name, Value::NIL);
        }
    }
    pub fn set_load_path(&mut self, paths: &[PathBuf]) -> Result<()> {
        let values = paths
            .iter()
            .map(|p| self.literal(&Form::String(p.to_string_lossy().into_owned())))
            .collect::<Result<Vec<_>>>()?;
        let value = self.list_value(&values);
        let slot = self.slot("load-path");
        self.set_var(slot, value);
        Ok(())
    }
    /// The loader's record as JSON: the counters and every recorded step
    /// (`record_load_steps`), with a failed step's `error` and `source`.
    pub fn load_report(&self) -> serde_json::Value {
        let steps: Vec<serde_json::Value> = self.loader.steps.iter().map(|step| {
            let mut json = serde_json::json!({"file": self.load_step_file(step), "ordinal": step.ordinal, "byte": step.byte,
                                              "line": step.line, "status": step.status.name()});
            if let Some(error) = &step.error { json["error"] = error.clone().into(); }
            if let Some(source) = &step.source { json["source"] = source.clone().into(); }
            json
        }).collect();
        let compiled: Vec<serde_json::Value> = self.loader.compiled.iter()
            .map(|(file, artifact)| serde_json::json!({"file": self.loader.files[*file], "artifact": artifact}))
            .collect();
        serde_json::json!({"completed_files":self.loader.completed_files,"completed_forms":self.loader.completed_forms,"steps":steps,
                           "compiled":compiled})
    }
    /// Every top-level form the loader has read while recording
    /// (`record_load_steps`), in order.
    pub fn load_steps(&self) -> &[Step] {
        &self.loader.steps
    }
    /// Whether the loader records every step it enters, for a caller that
    /// reads them back (`load_steps`, `load_report`): off by default, so a
    /// session keeps no record that grows with each form it loads. Turning
    /// it off drops the record.
    pub fn record_load_steps(&mut self, on: bool) {
        self.loader.record = on;
        if !on {
            self.loader.steps = Vec::new();
            self.loader.entered.iter_mut().for_each(|e| e.recorded = None);
        }
    }
    /// Whether the loader records its steps (`record_load_steps`).
    pub fn recording_load_steps(&self) -> bool {
        self.loader.record
    }
    /// The steps entered and not yet finished, outermost first, as
    /// (FILE LINE ORDINAL BYTE).
    pub(crate) fn loads_entered(&self) -> impl Iterator<Item = (&Path, usize, usize, usize)> {
        self.loader.entered.iter().map(|e| (self.loader.files[e.file].as_path(), e.line, e.ordinal, e.byte))
    }
    /// The file STEP's form is in.
    pub fn load_step_file(&self, step: &Step) -> &Path {
        &self.loader.files[step.file]
    }
    /// fns.c Fprovide up to its load hooks: record FEATURE (always noting it
    /// for the autoload queue) and SUBFEATURES.
    pub(crate) fn provide_feature(&mut self, feature: Value, subfeature: Value) -> std::result::Result<(), prim::Fault> {
        self.symbol_plist(feature).map_err(|_| prim::Fault::Wrong("symbolp", feature))?;
        if subfeature != Value::NIL && subfeature.tag() != 3 {
            return Err(prim::Fault::Wrong("listp", subfeature));
        }
        let present = self.feature_present(feature).map_err(prim::Fault::Error)?;
        self.autoload_note_provide();
        if !present {
            let slot = self.slot("features");
            let old = self.var(slot);
            let cell_value = self.alloc_cons(feature, old);
            self.set_var(slot, cell_value);
            self.live_image_feature_loaded();
        }
        if subfeature != Value::NIL {
            let key = self.intern("subfeatures");
            self.put_symbol_property(feature, key, subfeature).map_err(prim::Fault::Error)?;
        }
        let provide = self.intern("provide");
        let entry = self.alloc_cons(provide, feature);
        self.attach_load_history(entry).map_err(prim::Fault::Error)
    }
    fn feature_present(&mut self, feature: Value) -> Result<bool> {
        if !matches!(feature.tag(), 7) && feature != Value::NIL && feature != Value::TRUE {
            return Err("symbol required".into());
        }
        let Some(&slot) = self.names.get("features") else {
            return Ok(self.unmade_specials.contains("features") && self.names.get("emacs").is_some_and(|&s| Value::reference(s + 1, 7) == feature));
        };
        self.features_member(self.var(slot), feature)
    }
    // Fmember's equal comparison and FOR_EACH_TAIL semantics. This read-only
    // helper is also used to recover a typed fault at the legacy call boundary.
    pub(super) fn feature_subfeature_matches(&self, feature: Value, query: Value)
        -> std::result::Result<bool, prim::Fault>
    {
        use prim::Fault;
        let Some(&slot) = self.names.get("subfeatures") else { return Ok(false); };
        let key = Value::reference(slot + 1, 7);
        let list = self.symbol_property(feature, key).map_err(|_| Fault::Wrong("symbolp", feature))?;
        let (mut tail, mut tortoise, mut steps) = (list, list, 0u64);
        while let Ok((item, rest)) = self.cons_pair(tail) {
            if self.equal(query, item).map_err(|e| match e {
                hash::HashFault::Wrong(p, v) => Fault::Wrong(p, v),
                hash::HashFault::Error("circular-list", Some(v)) => Fault::Circular(v),
                hash::HashFault::Error(m, _) => Fault::Error(m.into()),
                _ => Fault::Error("equal failed".into()),
            })? { return Ok(true); }
            tail = rest;
            if tail == tortoise { return Err(Fault::Circular(tail)); }
            steps += 1;
            if steps & 4095 == 0 && steps.is_power_of_two() { tortoise = tail; }
        }
        if tail != Value::NIL { return Err(Fault::Wrong("listp", list)); }
        Ok(false)
    }
    /// NAME's source file on `load-path`, and whether it was found by adding `.el`: a
    /// load GNU would satisfy with an `.elc` first when there is one
    /// (lread.c openp over `load-suffixes`).
    pub(super) fn source_path(&mut self, name: &str, nosuffix: bool, must_suffix: bool) -> Result<Option<(PathBuf, bool)>> {
        // A compile process records each resolution, not its probes: a
        // load of its artifact resolves the name again on the `load-path'
        // then in force (`compiled_lisp').
        if crate::host::mode() != crate::host::Mode::Record {
            return self.resolve_source(name, nosuffix, must_suffix);
        }
        let found = crate::host::unrecorded(|| self.resolve_source(name, nosuffix, must_suffix))?;
        {
            crate::host::record("resolved", serde_json::json!({"name": name, "nosuffix": nosuffix,
                "path": found.as_ref().map(|(p, _)| p.to_string_lossy())}));
        }
        Ok(found)
    }
    /// The directories `load-path` names, as a load searches them (lread.c
    /// openp expands the name against each entry): an entry under `~'
    /// through the user's home, nil and a relative entry against
    /// `default-directory`, expanded; an absolute one as written. A compile
    /// gets these, so it searches what this session would, and an
    /// artifact's library resolutions are checked against the same names.
    pub(crate) fn load_path_roots(&mut self) -> Result<Vec<String>> {
        let slot = self.names["load-path"];
        let entries = self.list_values(self.var(slot))?;
        let mut roots = Vec::with_capacity(entries.len());
        let mut directory = None;
        for entry in entries {
            if entry != Value::NIL {
                let dir = self.source_string(entry)?.to_owned();
                let dir = self.expand_home_name(&dir)?.unwrap_or(dir);
                if Path::new(&dir).is_absolute() {
                    roots.push(dir);
                    continue;
                }
            }
            let directory = match directory {
                Some(directory) => directory,
                None => {
                    let slot = self.slot("default-directory");
                    *directory.insert(self.variable_value(slot)?)
                }
            };
            let name = if entry == Value::NIL { directory } else { entry };
            // A name only a file name handler expands is kept as written.
            let expanded = self.expand_file_name_legacy(name, directory).unwrap_or_else(|_| {
                self.mutator.propagated_escape = None;
                name
            });
            roots.push(self.source_string(expanded)?.to_owned());
        }
        Ok(roots)
    }
    fn resolve_source(&mut self, name: &str, nosuffix: bool, must_suffix: bool) -> Result<Option<(PathBuf, bool)>> {
        // lread.c openp: a name under `~' is absolute, expanded through
        // the user's home, never looked up along `load-path'.
        let expanded = self.expand_home_name(name)?;
        let name = expanded.as_deref().unwrap_or(name);
        let path = Path::new(name);
        let roots = if path.is_absolute() {
            vec![PathBuf::new()]
        } else {
            self.load_path_roots()?.into_iter().map(PathBuf::from).collect()
        };
        Ok(find_source(&roots, path, nosuffix, must_suffix))
    }
    /// `featurep`, and the bootstrap's `#:vm2-provide`: data only, so no Lisp
    /// runs (the `provide` Lisp calls runs `after-load-alist` as a continuation,
    /// prims/provide.rs).
    pub(super) fn feature_primitive(&mut self, p: Primitive, args: &[Value]) -> Result<Value> {
        if args.is_empty() || args.len() > 2 {
            return Err("wrong primitive arity".into());
        }
        // Match GNU's CHECK_SYMBOL then CHECK_LIST before inspecting features.
        self.symbol_plist(args[0])?;
        let subfeature = args.get(1).copied().unwrap_or(Value::NIL);
        if p == Primitive::Provide && subfeature != Value::NIL && subfeature.tag() != 3 {
            return Err("provide subfeatures list required".into());
        }
        let present = self.feature_present(args[0])?;
        if p == Primitive::Featurep {
            let found = present && (subfeature == Value::NIL
                || self.feature_subfeature_matches(args[0], subfeature)
                    .map_err(|_| "featurep subfeature fault".to_owned())?);
            return Ok(if found { Value::TRUE } else { Value::NIL });
        }
        // fns.c:3751: recorded whether or not FEATURE is present.
        self.autoload_note_provide();
        if !present {
            let slot = self.slot("features");
            let old = self.var(slot);
            let cell_value = self.alloc_cons(args[0], old);
            self.set_var(slot, cell_value);
        }
        if subfeature != Value::NIL {
            let key = self.intern("subfeatures");
            self.put_symbol_property(args[0], key, subfeature)?;
        }
        let provide = self.intern("provide");
        let entry = self.alloc_cons(provide, args[0]);
        self.attach_load_history(entry)?;
        Ok(args[0])
    }
    pub(super) fn loader_primitive(&mut self, p: Primitive, args: &[Value]) -> Result<Value> {
        match p {
            Primitive::Featurep | Primitive::Provide => self.feature_primitive(p, args),
            Primitive::Load | Primitive::Require | Primitive::AutoloadDoLoad | Primitive::EvalToplevel => {
                let frame = self.root_frame(args);
                let out = self.root_frame(&[Value::NIL]);
                let outcome = threaded::toplevel(self, (p, &frame, &out), |mut m, gc, (p, args, out)| load_primitive(&mut m, gc, p, args, (out, 0)));
                let [value] = self.release_frame(out);
                self.drop_frame(frame);
                outcome.map(|()| value)
            }
            Primitive::MakeInterpretedClosure => {
                self.interpreted_closure_values(Primitive::MakeInterpretedClosure, args.to_vec())
            }
            // REENTRY(eval_primitive, clean): ARGS are not used after the evaluation
            Primitive::Eval => self.eval_primitive(args),
            // REENTRY(macroexpand_primitive, clean): ARGS are not used after the expansion
            Primitive::Macroexpand => self.macroexpand_primitive(args),
            Primitive::FormatModeLine => self.format_mode_line(args),
            _ => unreachable!(),
        }
    }
    /// `load`'s target: the file and whether a suffix was added to its name, or
    /// None when NOERROR found none.
    fn load_target(&mut self, args: &RootFrame) -> Result<Option<(PathBuf, bool)>> {
        let args = self.rooted_values(args).to_vec();
        if args.is_empty() || args.len() > 5 {
            return Err("wrong primitive arity".into());
        }
        let name = self.source_string(args[0])?.to_owned();
        let noerror = args.get(1).is_some_and(|v| *v != Value::NIL);
        let nosuffix = args.get(3).is_some_and(|v| *v != Value::NIL);
        let must_suffix = args.get(4).is_some_and(|v| *v != Value::NIL);
        let Some((path, suffixed)) = self.source_path(&name, nosuffix, must_suffix)? else {
            return if noerror { Ok(None) } else { Err(format!("file missing: {name}")) };
        };
        Ok(Some((path, suffixed)))
    }
    /// `require` up to its load: the file, rooted, and NOERROR and MUST-SUFFIX
    /// (fns.c Frequire: `load_with_autoload_queue (FILE, NOERROR, Qt, Qnil,
    /// NILP (FILENAME))`, so a failed load is undone), or None with the feature
    /// already in OUT.
    fn require_target(&mut self, args: &RootFrame, out: Out<'_>) -> Result<Option<(RootFrame, bool, bool)>> {
        let args = self.rooted_values(args).to_vec();
        if args.is_empty() || args.len() > 3 {
            return Err("wrong primitive arity".into());
        }
        let feature = self.sympos_bare(args[0]);
        let noerror = args.get(2).is_some_and(|v| *v != Value::NIL);
        if self.symbol_plist(feature).is_ok() { self.attach_require(feature)?; }
        if self.feature_present(feature)? {
            self.set_rooted(out.0, out.1, args[0]);
            return Ok(None);
        }
        let (file, must_suffix) = match args.get(1) {
            Some(v) if *v != Value::NIL => (*v, false),
            _ => {
                let name = self.display(feature)?;
                (self.literal(&Form::String(name))?, true)
            }
        };
        Ok(Some((self.root_frame(&[file]), noerror, must_suffix)))
    }
    /// `require` after its load of PATH, the empty path when none was found.
    fn require_finished(&mut self, args: &RootFrame, out: Out<'_>, path: &Path) -> Result<()> {
        let feature = self.sympos_bare(self.rooted(args, 0));
        if path.as_os_str().is_empty() {
            self.set_rooted(out.0, out.1, Value::NIL);
            return Ok(());
        }
        if !self.feature_present(feature)? {
            return Err(format!("feature was not provided: {} by {}", self.display(feature)?, path.display()));
        }
        self.set_rooted(out.0, out.1, self.rooted(args, 0));
        Ok(())
    }
    /// Enter macroexp.el internal-macroexpand-for-load's `condition-case` clause
    /// `(debug error)`, for what expands a top-level form: the debugger is
    /// considered as GNU's would, and no handler around the load sees an error
    /// the expansion signals, which `eager_expansion_failure` wraps. The mark
    /// for `Self::leave_load_expansion`.
    fn enter_load_expansion(&mut self) -> usize {
        let mark = self.mutator.signal_handlers.len();
        let choices = self.known_symbol(crate::known::Known::Error);
        self.mutator.signal_handlers.push(threaded::SignalHandler::Condition { choices, debug: true });
        mark
    }
    fn leave_load_expansion(&mut self, mark: usize) {
        self.mutator.signal_handlers.truncate(mark);
    }
    /// A `(defvar NAME)` a top-level form has just declared:
    /// `macroexpand--all-toplevel` records it in the file's `macroexp--dynvars`
    /// (macroexp.el), which macros such as `eval-and-compile` hand to `eval` as its
    /// lexical environment.
    /// The variable's slot and its new value, rooted, for the watchers' write;
    /// None when this file had declared it.
    fn declared_file_special(&mut self, name: &str) -> Result<Option<(usize, RootFrame)>> {
        if !self.mutator.file_specials.insert(name.to_owned()) {
            return Ok(None);
        }
        let symbol = self.intern(name);
        let dynvars = self.slot("macroexp--dynvars");
        let declared = self.variable_value(dynvars)?;
        let declared = self.keymap_cons(symbol, declared);
        Ok(Some((dynvars, self.root_frame(&[declared]))))
    }
    /// A form's EVALUATED outcome: in a world build, one that ended is done
    /// for the tracking (`world_form_done`).
    fn world_form_finished(&mut self, evaluated: Result<()>) -> Result<()> {
        if crate::host::mode() == crate::host::Mode::Build && evaluated.is_ok() {
            self.world_form_done();
        }
        evaluated
    }
    /// SYMBOL's name as interned, or None for a non-symbol.
    pub(crate) fn symbol_name_of(&self, symbol: Value) -> Option<String> {
        let slot = symbol.index_if(7).and_then(|i| i.checked_sub(1))?;
        self.symbol_names.get(slot).cloned()
    }
    /// macroexp.el internal-macroexpand-for-load: an error that expanding a
    /// top-level form signals reaches the loader's caller as (error "Eager
    /// macro-expansion failure: ERR"), ERR printed as `%S' prints it. A quit
    /// or another signal that is no error passes as it is, as does a throw
    /// to a catch outside the load.
    fn eager_expansion_failure(&mut self, error: String) -> String {
        let (condition, object) = match self.mutator.propagated_escape {
            Some(threaded::Escape::Signal(condition, data)) => {
                let cons = self.alloc_cons(condition, data);
                (condition, cons)
            }
            Some(threaded::Escape::Error { condition, object, .. }) => (condition, object),
            _ => return error,
        };
        let error_symbol = self.intern("error");
        if !self.condition_matches(condition, error_symbol) {
            return error;
        }
        let Ok(printed) = self.print_render(object, true, Value::NIL, false) else { return error };
        let message = format!("Eager macro-expansion failure: {printed}");
        let Ok(text) = self.literal(&Form::String(message.clone())) else { return error };
        let data = self.list_value(&[text]);
        self.mutator.propagated_escape = Some(threaded::Escape::Signal(error_symbol, data));
        message
    }
    /// Whether a load, or an `eval-buffer` form, is being evaluated.
    pub(super) fn source_load_active(&self) -> bool {
        !self.loader.active.is_empty() || !self.loader.regimes.is_empty()
    }

    /// The embedder's load of PATH, read as its name says: the last form's value.
    pub(crate) fn load_file_raw(&mut self, path: &Path) -> Result<Value> {
        let out = self.root_frame(&[Value::NIL]);
        let outcome = threaded::toplevel(self, (path, &out), |mut m, gc, (path, out)| load_file(&mut m, gc, path, false, false, (out, 0)));
        let [value] = self.release_frame(out);
        outcome.map(|()| value)
    }
    /// The name and resolved path of a load of PATH. GNU names the file as openp
    /// found it, expanded but not resolved through symlinks (`hist_file_name`,
    /// lread.c:1452): that name is `load-file-name`, its `load-history` entry and
    /// the after-load argument. The canonical path detects recursion and reads.
    fn admitted_load(&mut self, path: &Path) -> Result<(String, PathBuf)> {
        if path.extension().is_some_and(|s| s == "elc") {
            return Err("compiled .elc input is not supported".into());
        }
        let named = expanded_path(path)?;
        let path = crate::host::canonicalize(&named)
            .map_err(|e| format!("file missing: {}: {e}", path.display()))?;
        if self.loader.active.len() >= 128 {
            return Err(format!("recursive source load: {}", path.display()));
        }
        // lread.c Fload: a file may be in progress three times; the fourth
        // signals (error "Recursive load" FILE . LOADS-IN-PROGRESS).
        if self.loader.active.iter().filter(|active| **active == path).count() > 3 {
            let text = |vm: &mut Self, s: String| vm.literal(&Form::String(s));
            let mut data = vec![text(self, "Recursive load".into())?, text(self, path.to_string_lossy().into_owned())?];
            for active in self.loader.active.clone().iter().rev() {
                data.push(text(self, active.to_string_lossy().into_owned())?);
            }
            let condition = self.intern("error");
            let data = self.list_value(&data);
            self.mutator.propagated_escape = Some(threaded::Escape::Signal(condition, data));
            return Err(format!("Recursive load: {}", path.display()));
        }
        Ok((named, path))
    }
    /// The compiled form of PATH to load, recorded in a compile process,
    /// with the route the load takes (`compiled_lisp::Route`).
    fn compiled_for_load(&mut self, path: &Path) -> Result<(crate::compiled_lisp::Route, Option<crate::compiled_lisp::Compiled>)> {
        let (route, compiled) = self.compiled_load(path)?;
        if let Some(compiled) = &compiled && crate::host::mode() == crate::host::Mode::Record {
            self.note_loaded(path);
            compiled.inherit_inputs();
        }
        Ok((route, compiled))
    }
    /// What a load of PATH runs: its compiled form, when COMPILED lets it
    /// have one and there is one, else its source text. A load that could
    /// run compiled Lisp is counted by its route once its input is in hand
    /// (`compiled_lisp::note_load`): an artifact chosen, or its source read.
    fn load_input(&mut self, (path, compiled): (&Path, bool)) -> Result<(Option<crate::compiled_lisp::Compiled>, Vec<u8>)> {
        let (route, artifact) = if compiled {
            let (route, artifact) = self.compiled_for_load(path)?;
            (Some(route), artifact)
        } else {
            (None, None)
        };
        let source = if artifact.is_some() { vec![] } else { self.source_for_load(path)? };
        if let Some(route) = route {
            crate::compiled_lisp::note_load(path, route);
        }
        Ok((artifact, source))
    }
    /// PATH's text as GNU internal multibyte bytes.
    fn source_for_load(&mut self, path: &Path) -> Result<Vec<u8>> {
        let bytes = crate::host::read_file(path).map_err(|e| format!("file error: {}: {e}", path.display()))?;
        if crate::host::mode() == crate::host::Mode::Record {
            self.note_loaded(path);
        }
        match decode_source(&bytes).map_err(|e| format!("{}: {e}", path.display()))? {
            Some(source) => Ok(source),
            None => self.detected_source(&bytes).map_err(|e| format!("{}: {e}", path.display())),
        }
    }
    /// The values a load binds, for `bind_named`: FILE, and what later fills in.
    fn load_values(&mut self, file: &str) -> Result<RootFrame> {
        let file = self.literal(&Form::String(file.to_owned()))?;
        Ok(self.root_frame(&[Value::NIL, Value::TRUE, file, Value::NIL, Value::NIL, Value::NIL, Value::NIL]))
    }
    /// `loadhist_initialize` (lread.c:1031): `load` binds `current-load-list` to
    /// (FILE), so `LOADHIST_ATTACH` conses this file's definitions before its name
    /// and `macroexp-file-name` finds the file being loaded. `macroexp--dynvars`
    /// binds to its own value.
    fn load_history_values(&mut self, values: &RootFrame) -> Result<()> {
        let dynvars = self.slot("macroexp--dynvars");
        let dynvars = self.variable_value(dynvars)?;
        self.set_rooted(values, LOAD_DYNVARS, dynvars);
        let file = self.rooted(values, LOAD_FILE);
        let history = self.list_value(&[file]);
        self.set_rooted(values, LOAD_HISTORY, history);
        Ok(())
    }
    /// Enter a source load of PATH: among the loads in progress, in its regime.
    /// What it replaces goes back with `Self::leave_regime`.
    fn enter_source_regime(&mut self, path: &Path, explicit: bool, lexical: bool) {
        self.loader.active.push(path.to_owned());
        // GNU readevalloop (src/lread.c:2183-2188) decides ONCE per load:
        // forms are eagerly macroexpanded only if `internal-macroexpand-for-
        // load' (macroexp.el) is already fbound. Otherwise each form goes
        // through eval_sub, which expands a form only when it is reached and
        // leaves closure bodies unexpanded (R215). VM2 compiles eagerly in
        // the first regime and lazily in the second.
        let expander = self.slot("internal-macroexpand-for-load");
        let lazy = matches!(self.slots[expander].function, f if f == Value::UNBOUND || f == Value::NIL);
        // GNU's readevalloop interprets a file it reads as source: its
        // `let's decide as they bind (VM2-LATE-SPECIAL1).
        let interpreting = self.gnu_interprets(path, explicit);
        // readevalloop binds `lexical-binding' to the file's cookie
        // (lread.c lisp_file_lexical_cookie): a file without one, or with
        // `lexical-binding: nil', reads dynamically, as GNU 31's default.
        self.enter_regime(lazy, interpreting, !lexical);
    }
    /// Enter a readevalloop's regime: LAZY when its forms are not expanded
    /// eagerly, INTERPRETING when GNU interprets them, DYNAMIC for dynamic
    /// binding. `Self::leave_regime` puts back what it replaces.
    fn enter_regime(&mut self, lazy: bool, interpreting: bool, dynamic: bool) {
        let saved_lazy = std::mem::replace(&mut self.mutator.lazy_regime, lazy);
        let defer = std::mem::replace(&mut self.mutator.defer_expansion_errors, lazy);
        let interpreting = std::mem::replace(&mut self.mutator.interpreting_source, interpreting);
        let dynamic = std::mem::replace(&mut self.mutator.dynamic_scope, dynamic);
        // readevalloop binds `internal-interpreter-environment' once for the
        // file, so a top-level `(defvar NAME)' reaches every LATER form of
        // this file and no other file (VM2-FILESPECIAL1 in ledger/divergences).
        self.enter_file_specials();
        // A macro can load a file while an outer compilation is suspended.
        // Child compilations must not erase its nonconstant-macro guards.
        let expansions = std::mem::take(&mut self.macro_record.expansions);
        let expanded_symbols = std::mem::take(&mut self.mutator.expanded_symbols);
        self.loader.regimes.push(SourceRegime { lazy: saved_lazy, defer, interpreting, dynamic, expansions, expanded_symbols });
    }
    /// Enter `eval_toplevel_primitive`'s regime; its FORM stays in ARGS.
    fn enter_toplevel_form(&mut self, args: &RootFrame) -> Result<()> {
        let [_, environment, eager] = self.rooted_values(args) else { return Err("wrong primitive arity".into()) };
        let (environment, eager) = (*environment, *eager);
        let declared = self.environment_specials(environment);
        self.enter_regime(eager == Value::NIL, true, environment == Value::NIL);
        self.mutator.file_specials = declared.into();
        Ok(())
    }
    /// The names a readevalloop ENVIRONMENT declares special: every symbol
    /// in it but its `t'.
    fn environment_specials(&self, environment: Value) -> NameSet<String> {
        let mut names = NameSet::default();
        let mut tail = environment;
        while let Ok((name, next)) = self.cons_pair(tail) {
            if name != Value::TRUE {
                names.extend(self.symbol_name_of(name));
            }
            tail = next;
        }
        names
    }
    /// Leave `enter_toplevel_form`'s regime; OUT's value becomes (VALUE .
    /// ENVIRONMENT), the names the form declared consed on a lexical one.
    fn leave_toplevel_form(&mut self, (args, out): (&RootFrame, Out<'_>)) {
        let declared = std::mem::take(&mut self.mutator.file_specials);
        self.leave_regime();
        let mut environment = self.rooted(args, 1);
        if environment != Value::NIL {
            let known = self.environment_specials(environment);
            let mut added: Vec<&String> = declared.iter().filter(|name| !known.contains(*name)).collect();
            added.sort_unstable();
            for name in added {
                let symbol = self.intern(name);
                environment = self.alloc_cons(symbol, environment);
                self.set_rooted(args, 1, environment);
            }
        }
        let value = self.rooted(out.0, out.1);
        let result = self.alloc_cons(value, environment);
        self.set_rooted(out.0, out.1, result);
    }
    /// A load's own set of `(defvar X)`s, empty; `Self::leave_file_specials` puts
    /// the outer file's back.
    fn enter_file_specials(&mut self) {
        let outer = std::mem::take(&mut self.mutator.file_specials);
        self.loader.file_specials.push(outer);
    }
    fn leave_file_specials(&mut self) {
        self.mutator.file_specials = self.loader.file_specials.pop().expect("a load's saved specials");
    }
    fn leave_regime(&mut self) {
        let saved = self.loader.regimes.pop().expect("a readevalloop's regime");
        self.mutator.lazy_regime = saved.lazy;
        self.mutator.defer_expansion_errors = saved.defer;
        self.mutator.interpreting_source = saved.interpreting;
        self.mutator.dynamic_scope = saved.dynamic;
        self.leave_file_specials();
        self.macro_record.expansions = saved.expansions;
        self.mutator.expanded_symbols = saved.expanded_symbols;
    }
    /// In a compile process, record that it loaded PATH, with its digest
    /// (`compiled_lisp`): a change to it changes what the compile saw.
    fn note_loaded(&self, path: &Path) {
        if let Some(store) = crate::compiled_lisp::store_dir()
            && let Ok(digest) = crate::compiled_lisp::store::source_digest(store, path)
        {
            crate::host::record("loaded", serde_json::json!({"path": path.to_string_lossy(),
                "sha256": crate::compiled_lisp::store::hex(&digest)}));
        }
    }
    /// lread.c build_load_history for an entire file: the file's entry,
    /// `current-load-list' in definition order, replaces any older entry
    /// for the same name at the front of `load-history'.
    fn build_load_history(&mut self, history_slot: usize) -> Result<()> {
        let current = self.variable_value(history_slot)?;
        let mut entry = self.list_values(current)?;
        entry.reverse();
        let Some(&file) = entry.first() else { return Ok(()) };
        let name = self.source_string(file).ok().map(str::to_owned);
        let slot = self.slot("load-history");
        let mut kept = vec![];
        let history = self.variable_value(slot)?;
        for old in self.list_values(history)? {
            let same = matches!(self.cons_pair(old), Ok((head, _)) if name.is_some() && self.source_string(head).ok() == name.as_deref());
            if !same { kept.push(old); }
        }
        let entry = self.list_value(&entry);
        kept.insert(0, entry);
        let history = self.list_value(&kept);
        self.assign_variable(slot, history)?;
        // lread.c:2112 stores t without notifying; the load's unbinding
        // restores the outer list.
        let fwd = self.native_forwarding(history_slot).expect("current-load-list is forwarded");
        self.set_forwarded(history_slot, fwd, Value::TRUE, forwarded::SetFlag::Set).map_err(forwarded::fault_text)
    }
}
/// Where a value goes: a root frame's slot.
pub(crate) type Out<'f> = (&'f RootFrame, usize);
/// A request's value stored at OUT, or its failure.
fn stored(vm: &mut Vm, out: Out<'_>, value: Result<Value>) -> Result<()> {
    value.map(|value| vm.set_rooted(out.0, out.1, value))
}
// A load's values (`Vm::load_values`), each bound from its slot.
const LOAD_NIL: usize = 0;
const LOAD_T: usize = 1;
const LOAD_FILE: usize = 2;
const LOAD_SHORTHANDS: usize = 3;
const LOAD_DYNVARS: usize = 4;
const LOAD_HISTORY: usize = 5;
/// What the after-load call returns: its value goes nowhere.
const LOAD_SCRATCH: usize = 6;

/// Whether `load_primitive` runs P.
pub(crate) fn loads(p: Primitive) -> bool {
    matches!(p, Primitive::Load | Primitive::Require | Primitive::AutoloadDoLoad | Primitive::EvalToplevel)
}
/// `load`, `require`, `autoload-do-load` or `romacs--eval-toplevel` on ARGS, rooted; the value goes to OUT,
/// which holds nil.
/// A load's orchestration from here down holds the permission and no Value
/// (`crate::brand`): each request's value goes straight to a leaf.
pub(crate) fn load_primitive<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, p: Primitive, args: &RootFrame, out: Out<'_>) -> Result<()> {
    match p {
        Primitive::Load => load(m, gc, args, out),
        Primitive::Require => require(m, gc, args, out),
        Primitive::AutoloadDoLoad => autoload_do_load_primitive(m, gc, args, out),
        Primitive::EvalToplevel => eval_toplevel_primitive(m, gc, args, out),
        _ => unreachable!("a primitive that loads"),
    }
}
fn load<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, args: &RootFrame, out: Out<'_>) -> Result<()> {
    let Some((path, suffixed)) = m.leaf(args, Vm::load_target)? else { return Ok(()) };
    load_discarding(m, gc, &path, suffixed)?;
    m.leaf(out, |vm, out| vm.set_rooted(out.0, out.1, Value::TRUE));
    Ok(())
}
fn require<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, args: &RootFrame, out: Out<'_>) -> Result<()> {
    let Some((file, noerror, must_suffix)) = m.leaf((args, out), |vm, (args, out)| vm.require_target(args, out))? else { return Ok(()) };
    let path = crate::autoload::queued_load(m, gc, (&file, 0), noerror, must_suffix);
    m.leaf(file, Vm::drop_frame);
    let path = path?;
    m.leaf((args, out, path.as_path()), |vm, (args, out, path)| vm.require_finished(args, out, path))
}
fn autoload_do_load_primitive<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, args: &RootFrame, out: Out<'_>) -> Result<()> {
    let frame = m.leaf(args, |vm, args| {
        let args = vm.rooted_values(args).to_vec();
        if args.is_empty() || args.len() > 3 {
            return Err("wrong primitive arity".to_owned());
        }
        let arg = |i: usize| args.get(i).copied().unwrap_or(Value::NIL);
        Ok(vm.autoload_args(arg(0), arg(1), arg(2)))
    })?;
    let outcome = crate::autoload::do_load(m, gc, &frame);
    m.leaf((frame, outcome, out), |vm, (frame, outcome, out)| {
        let value = vm.autoload_result(frame, outcome);
        stored(vm, out, value)
    })
}
/// `(romacs--eval-toplevel FORM ENVIRONMENT EAGER)`, one form of prelude.el's
/// `romacs--readevalloop` (`eval-buffer`, `eval-region`): lread.c
/// readevalloop_eager_expand_eval, run as a source load runs a top-level form
/// (`eval_toplevel`), so both loops expand and compile alike. The regime is
/// the loop's: eager when EAGER, interpreted, dynamic binding when
/// ENVIRONMENT is nil, else lexical with ENVIRONMENT (t) and, consed on
/// it, each NAME a `(defvar NAME)' among the forms before declared. OUT gets (VALUE . ENVIRONMENT),
/// this form's new names consed on.
fn eval_toplevel_primitive<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, args: &RootFrame, out: Out<'_>) -> Result<()> {
    m.leaf(args, Vm::enter_toplevel_form)?;
    // FORM is the loop's datum, which macroexp.el's expansion would have
    // handed on: it converts as an expansion does.
    let evaluated = eval_toplevel(m, gc, (args, 0), false, 0, out);
    m.leaf((args, out), Vm::leave_toplevel_form);
    evaluated
}
/// A load of PATH for its effects, `suffixed` when its name was found by adding
/// `.el`: the load is compiled when the file has a compiled form (`compiled_lisp`),
/// else the `.el` was named.
pub(crate) fn load_discarding<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, path: &Path, suffixed: bool) -> Result<()> {
    let out = m.leaf((), |vm, ()| vm.root_frame(&[Value::NIL]));
    let result = load_file(m, gc, path, suffixed, !suffixed, (&out, 0));
    m.leaf(out, Vm::drop_frame);
    result
}
/// Load PATH, the last form's value going to OUT. COMPILED when the file's
/// compiled form may run; EXPLICIT when a Lisp `load` named its `.el`
/// (`Vm::gnu_interprets`). The load, its after-load forms included, is a
/// detached scope of the macro record: what it expands is no part of a
/// compile that triggered it.
fn load_file<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, path: &Path, compiled: bool, explicit: bool, out: Out<'_>) -> Result<()> {
    // lread.c Fload: a module file is `module-load'ed.
    if crate::module::is_module_path(path) {
        return m.leaf((path, out), |vm, (path, out)| vm.load_module_file(path, out));
    }
    let (named, path) = m.leaf(path, Vm::admitted_load)?;
    let began = crate::load_profile::begin();
    let input = crate::load_profile::timed(crate::load_profile::Phase::Read, || m.leaf((path.as_path(), compiled), Vm::load_input));
    let (artifact, source) = match input {
        Ok(input) => input,
        Err(error) => {
            crate::load_profile::finished(&path, began, false);
            return Err(error);
        }
    };
    let (values, scope) = m.leaf(named.as_str(), |vm, named| Ok::<_, String>((vm.load_values(named)?, vm.open_detached_scope())))?;
    let result = match &artifact {
        Some(artifact) => load_compiled(m, gc.by_ref(), &named, &path, artifact, &values, out),
        None => load_source(m, gc.by_ref(), (&named, &path), (&source, explicit), &values, out),
    };
    m.leaf((values, scope), |vm, (values, scope)| {
        vm.close_scope(scope);
        vm.drop_frame(values);
    });
    crate::load_profile::finished(&path, began, result.is_ok());
    result
}
/// Each public variable binds as a `let` does, in pinned GNU's order: Fload's
/// `lexical-binding` (lread.c:1323), bound t only in a source load inside a
/// compiled one, which binds it nil: VM2 reads every file lexically
/// (VM2-LEXBIND1), elsewhere under its default t; then its
/// `lread--unescaped-character-literals`, then `load-with-code-conversion`'s
/// `load-in-progress` (held over the after-load forms) and file names, then
/// readevalloop's. GNU's binding of `standard-input` to the file is
/// `Loader::reading`, which a `read` of nil reads from; `eval-buffer-list`
/// has no counterpart: VM2 reads the file's bytes.
fn load_source<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, (named, path): (&str, &Path), (source, explicit): (&[u8], bool), values: &RootFrame, out: Out<'_>) -> Result<()> {
    file_shorthands(m, gc.by_ref(), source, (values, LOAD_SHORTHANDS))?;
    let (outer, history_slot) = m.leaf((), |vm, ()| (vm.mutator.dynamic.len(), vm.slot("current-load-list")));
    let lexical = lexical_cookie(source);
    let inner = match bind_source_load(m, gc.by_ref(), values, lexical) {
        Ok(inner) => inner,
        Err(error) => {
            crate::threaded::unwind_to(m, gc, outer);
            return Err(error);
        }
    };
    m.leaf((path, explicit, lexical), |vm, (path, explicit, lexical)| vm.enter_source_regime(path, explicit, lexical));
    let evaluated = eval_file_forms(m, gc.by_ref(), path, source, history_slot, out);
    m.leaf((), |vm, ()| vm.leave_regime());
    let result = leave_bindings(m, gc.by_ref(), inner, evaluated);
    // lread.c:1538: the eval-after-load forms for this file. The file stays among
    // the loads in progress until they finish, as GNU's unwind keeps it.
    let result = result.and_then(|()| after_load(m, gc.by_ref(), named, (values, LOAD_SCRATCH)));
    let result = leave_bindings(m, gc.by_ref(), outer, result);
    m.leaf((), |vm, ()| { vm.loader.active.pop(); });
    result
}
fn bind_source_load<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, values: &RootFrame, lexical: bool) -> Result<usize> {
    bind_named(m, gc.by_ref(), values, &[("lexical-binding", if lexical { LOAD_T } else { LOAD_NIL })])?;
    bind_named(m, gc.by_ref(), values, &[("lread--unescaped-character-literals", LOAD_NIL), ("load-in-progress", LOAD_T)])?;
    let inner = m.leaf((), |vm, ()| vm.mutator.dynamic.len());
    m.leaf(values, Vm::load_history_values)?;
    bind_named(m, gc, values, &[("inhibit-file-name-operation", LOAD_NIL), ("load-file-name", LOAD_FILE), ("load-true-file-name", LOAD_FILE),
        ("read-symbol-shorthands", LOAD_SHORTHANDS), ("macroexp--dynvars", LOAD_DYNVARS), ("current-load-list", LOAD_HISTORY)])?;
    Ok(inner)
}
/// lread.c lisp_file_lexical_cookie: whether SOURCE's `-*-' line (its
/// second line after a `#!' one) sets `lexical-binding' to other than nil.
/// A file without the cookie reads dynamically, GNU 31's default
/// (`internal--get-default-lexical-binding' returns nil there).
pub(crate) fn lexical_cookie(source: &[u8]) -> bool {
    let mut lines = source.split(|&b| b == b'\n');
    let Some(mut line) = lines.next() else { return false };
    if line.starts_with(b"#!") {
        let Some(next) = lines.next() else { return false };
        line = next;
    }
    let text = String::from_utf8_lossy(line);
    let Some(start) = text.find("-*-").map(|at| at + 3) else { return false };
    let end = text[start..].find("-*-").map_or(text.len(), |at| start + at);
    let Some(at) = text[start..end].find("lexical-binding:") else { return false };
    let value: String = text[start + at + "lexical-binding:".len()..end].trim_start()
        .chars().take_while(|c| !c.is_whitespace() && *c != ';').collect();
    value != "nil"
}
/// Read and evaluate SOURCE's forms, the last one's value going to OUT,
/// SOURCE being the load's stream meanwhile (`Loader::reading`).
fn eval_file_forms<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, path: &Path, source: &[u8], history_slot: usize, out: Out<'_>) -> Result<()> {
    m.leaf(source, |vm, source| vm.loader.reading.push((source.to_vec(), 0)));
    let result = eval_stream_forms(m, gc.by_ref(), path, source, history_slot, out);
    m.leaf((), |vm, ()| { vm.loader.reading.pop(); });
    result
}
fn eval_stream_forms<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, path: &Path, source: &[u8], history_slot: usize, out: Out<'_>) -> Result<()> {
    let step_file = m.leaf(path, |vm, path| vm.loader.file_index(path));
    let mut at = 0;
    let mut ordinal = 0;
    // The line of byte `counted`, kept as reading advances: counting from the
    // start for each form made a file's load quadratic.
    let (mut line, mut counted) = (1, 0);
    loop {
        // readevalloop's maybe_quit between forms: a form that reaches no
        // safepoint of its own still lets C-g end the load, the forms before it
        // kept.
        m.leaf((), |vm, ()| vm.poll_quit())?;
        let read = crate::load_profile::timed(crate::load_profile::Phase::Read, || crate::reader::read_next(m, gc.by_ref(), &source[at..], (), |vm, (), read| {
            read.map(|read| read.map(|(value, begin, used)| (vm.root_frame(&[value]), begin, used)))
        }));
        let Some((form, begin, used)) = read.map_err(|(e, begin)| read_failed(m, step_file, path, source, at + begin, ordinal + 1, e))?
        else {
            break;
        };
        ordinal += 1;
        // The form's text, for a build's site and an error: copied only then.
        let form_source = || String::from_utf8_lossy(&source[at + begin..at + used]);
        line += source[counted..at + begin].iter().filter(|b| **b == b'\n').count();
        counted = at + begin;
        let step = m.leaf((step_file, ordinal, at + begin, line), |vm, (file, ordinal, byte, line)| vm.loader.enter_step(file, ordinal, byte, line));
        let site = crate::host::enter_site(|| crate::host::Site {
            file: path.to_string_lossy().into_owned(), line,
            head: form_source().trim_start().lines().next().unwrap_or("").chars().take(80).collect(),
        });
        m.leaf(at + used, |vm, end| vm.loader.load_stream_read_to(end));
        let evaluated = eval_toplevel(m, gc.by_ref(), (&form, 0), true, 0, out);
        m.leaf(form, Vm::drop_frame);
        let evaluated = m.leaf(evaluated, Vm::world_form_finished);
        drop(site);
        match evaluated {
            Ok(()) => m.leaf(step, |vm, step| vm.loader.step_ok(step)),
            Err(e) => {
                let form_source = form_source();
                m.leaf((step, e.clone(), form_source.to_string()), |vm, (step, error, source)| vm.loader.step_failed(step, error, source));
                return Err(format!(
                    "{}: line {} form {}: {}: {e}",
                    path.display(),
                    source[..at + begin].iter().filter(|b| **b == b'\n').count() + 1,
                    ordinal,
                    form_source.trim().chars().take(180).collect::<String>()
                ));
            }
        }
        at = m.leaf((), |vm, ()| vm.loader.reading.last().map(|reading| reading.1)).unwrap_or(at + used);
    }
    m.leaf(history_slot, |vm, history_slot| {
        vm.loader.completed_files += 1;
        vm.build_load_history(history_slot)
    })
}
/// The ORDINAL-th form of PATH, at byte AT of SOURCE, that the reader could
/// not read (ERROR): a step that failed, where a report finds its file,
/// line and form as it finds an evaluated form's; and the load's error.
fn read_failed(m: &mut Mx<'_, '_, Vm>, file: usize, path: &Path, source: &[u8], at: usize, ordinal: usize, error: impl std::fmt::Display) -> String {
    let line = source[..at].iter().filter(|b| **b == b'\n').count() + 1;
    m.leaf(((file, ordinal), at, line, format!("reader: {error}")), |vm, ((file, ordinal), byte, line, error)| {
        let step = vm.loader.enter_step(file, ordinal, byte, line);
        vm.loader.step_failed(step, error, String::new());
    });
    format!("{}: line {line} form {ordinal}: reader: {error}", path.display())
}
/// GNU's load of a compiled file (lread.c Fload with `compiled`), running
/// COMPILED's units in order. NAMED is the file's name as openp found it, PATH
/// its resolved one. Its bindings are Fload's, in its order: the loads in
/// progress, `lexical-binding` nil (the variable; each unit keeps the dialect it
/// was compiled in), the unescaped-literal list, the file names,
/// `load-in-progress`, then readevalloop's `current-load-list` and
/// `macroexp--dynvars`. All of them unwind before the file's after-load forms run
/// (lread.c:1536), where a source load keeps them (`load-with-code-conversion`).
fn load_compiled<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, named: &str, path: &Path, compiled: &crate::compiled_lisp::Compiled, values: &RootFrame, out: Out<'_>) -> Result<()> {
    let (outer, history_slot) = m.leaf(path, |vm, path| {
        vm.loader.active.push(path.to_owned());
        (vm.mutator.dynamic.len(), vm.slot("current-load-list"))
    });
    if let Err(error) = bind_compiled_load(m, gc.by_ref(), values) {
        crate::threaded::unwind_to(m, gc, outer);
        m.leaf((), |vm, ()| { vm.loader.active.pop(); });
        return Err(error);
    }
    // An `.elc' carries no `(defvar X)' for readevalloop to see.
    m.leaf((path, compiled), |vm, (path, compiled)| {
        let step_file = vm.loader.file_index(path);
        vm.loader.compiled.push((step_file, compiled.artifact.clone()));
        vm.loader.in_artifact += 1;
        vm.enter_file_specials();
    });
    let evaluated = run_compiled_units(m, gc.by_ref(), path, compiled, history_slot, out);
    m.leaf((), |vm, ()| {
        vm.loader.in_artifact -= 1;
        vm.leave_file_specials();
    });
    let result = leave_bindings(m, gc.by_ref(), outer, evaluated);
    m.leaf((), |vm, ()| { vm.loader.active.pop(); });
    result?;
    after_load(m, gc, named, (values, LOAD_SCRATCH))
}
fn bind_compiled_load<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, values: &RootFrame) -> Result<()> {
    bind_named(m, gc.by_ref(), values, &[("lexical-binding", LOAD_NIL), ("lread--unescaped-character-literals", LOAD_NIL),
        ("load-file-name", LOAD_FILE), ("load-true-file-name", LOAD_FILE), ("inhibit-file-name-operation", LOAD_NIL),
        ("load-in-progress", LOAD_T)])?;
    m.leaf(values, Vm::load_history_values)?;
    bind_named(m, gc, values, &[("current-load-list", LOAD_HISTORY), ("macroexp--dynvars", LOAD_DYNVARS)])
}
fn run_compiled_units<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, path: &Path, compiled: &crate::compiled_lisp::Compiled, history_slot: usize, out: Out<'_>) -> Result<()> {
    let (step_file, slots) = m.leaf((path, compiled), |vm, (path, compiled)| (vm.loader.file_index(path), vm.compiled_slots(compiled)));
    let units: Vec<_> = compiled.units().collect();
    for (index, &(ordinal, byte, end, line)) in units.iter().enumerate() {
        m.leaf((), |vm, ()| vm.poll_quit())?;
        let step = m.leaf((step_file, ordinal, byte, line), |vm, (file, ordinal, byte, line)| vm.loader.enter_step(file, ordinal, byte, line));
        let entry = m.leaf((compiled, &slots, index), |vm, (compiled, slots, index)| {
            let entry = vm.install_compiled_unit(compiled, slots, index);
            vm.mutator.propagate_next |= entry.is_ok() && vm.loader.propagate != 0;
            entry
        });
        let evaluated = entry.and_then(|entry| crate::load_profile::timed(crate::load_profile::Phase::Run, || crate::threaded::run_function(m, gc.by_ref(), entry, (entry, out), finished_form)));
        match evaluated {
            Ok(()) => m.leaf(step, |vm, step| vm.loader.step_ok(step)),
            Err(e) => {
                // The form's text, for the report, from the source.
                let text = crate::host::read_file(path).ok()
                    .and_then(|bytes| decode_source(&bytes).ok().flatten())
                    .and_then(|source| source.get(byte..end).map(|b| String::from_utf8_lossy(b).into_owned()))
                    .unwrap_or_default();
                m.leaf((step, e.clone(), text.clone()), |vm, (step, error, source)| vm.loader.step_failed(step, error, source));
                return Err(format!("{}: line {line} form {ordinal}: {}: {e}", path.display(),
                                   text.trim().chars().take(180).collect::<String>()));
            }
        }
    }
    m.leaf(history_slot, |vm, history_slot| {
        vm.loader.completed_files += 1;
        vm.build_load_history(history_slot)
    })
}
/// A form's entry has a single owner, as `eval`'s does: its code goes as it
/// returns. The definitions and closures it made stay while reachable; only those
/// count toward a code collection.
fn finished_form(vm: &mut Vm, (entry, out): (usize, Out<'_>), outcome: Result<Value>) -> Result<()> {
    vm.release_request_entry(entry);
    stored(vm, out, outcome)
}
/// lread.c:1538: the eval-after-load forms for the file NAMED.
fn after_load<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, named: &str, scratch: Out<'_>) -> Result<()> {
    let hooked = m.leaf((), |vm, ()| {
        let hook_slot = vm.slot("do-after-load-evaluation");
        let hook = vm.slots[hook_slot].function;
        hook != Value::UNBOUND && hook != Value::NIL
    });
    if !hooked {
        return Ok(());
    }
    let call = m.leaf(named, |vm, named| {
        let head = vm.known_symbol(Known::DoAfterLoadEvaluation);
        let name = vm.literal(&Form::String(named.to_owned()))?;
        let tail = vm.alloc_cons(name, Value::NIL);
        let call = vm.alloc_cons(head, tail);
        Ok::<_, String>(vm.root_frame(&[call]))
    })?;
    let evaluated = eval_toplevel(m, gc, (&call, 0), false, 0, scratch);
    m.leaf(call, Vm::drop_frame);
    evaluated
}
/// GNU lread.c `readevalloop_eager_expand_eval`: expand the head only, then recurse
/// into a resulting progn before expanding its next child. A prog2 macro can
/// produce a progn too; prog1 itself is not split. The last value goes to OUT.
/// Each form, and each piece its expansion splits into, is one scope of the
/// macro record (`Vm::open_toplevel_scope`), open while it is expanded and run.
fn eval_toplevel<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, form: TopForm<'_>, source: bool, depth: usize, out: Out<'_>) -> Result<()> {
    let scope = m.leaf((), |vm, ()| vm.open_toplevel_scope());
    let result = eval_toplevel_form(m, gc, form, source, depth, out);
    m.leaf(scope, Vm::close_scope);
    result
}
/// A top-level form, the Lisp value rooted at a frame's slot; its expansion
/// replaces it there. Converted to the compiler's `Form` once, when it is
/// neither a macro call nor a `progn` (`eval_one_form`).
type TopForm<'f> = (&'f RootFrame, usize);
/// What a top-level form with no expansion is, by its head's identity (an
/// uninterned `progn' is no `progn'), as `Vm::top_shape` answers:
/// `(progn ...)', each child a top-level form;
const TOP_PROGN: u8 = 1;
/// `(prog2 A B ...)' before subr.el defines `prog2': A, then `(prog1 B ...)';
const TOP_PROG2: u8 = 2;
/// `(defvar NAME)', NAME special in the rest of the file; else a plain form.
const TOP_DECLARATION: u8 = 3;
const TOP_OTHER: u8 = 0;
fn eval_toplevel_form<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, form: TopForm<'_>, source: bool, depth: usize, out: Out<'_>) -> Result<()> {
    if depth >= 128 || !eval_depth::native_stack_room() {
        return Err("top-level macro expansion limit exceeded".into());
    }
    // These are per-compilation dependency collectors, not a lifetime expansion
    // budget across sibling top-level forms.
    let mark = m.leaf((), |vm, ()| {
        vm.macro_record.expansions = 0;
        if let Some(names) = &mut vm.mutator.expanded_symbols {
            names.clear();
        }
        vm.mutator.propagated_escape = None;
        vm.set_heading(true);
        vm.enter_load_expansion()
    });
    let expanded = crate::load_profile::timed(crate::load_profile::Phase::Expand, || crate::threaded::expand_toplevel(m, gc.by_ref(), form, source));
    m.leaf(mark, |vm, mark| {
        vm.set_heading(false);
        vm.leave_load_expansion(mark);
    });
    match expanded {
        Ok(true) => return eval_toplevel(m, gc, form, false, depth + 1, out),
        Ok(false) => {}
        Err(error) => return Err(m.leaf(error, Vm::eager_expansion_failure)),
    }
    let (shape, declared) = m.leaf(form, Vm::top_shape)?;
    match shape {
        TOP_PROGN => {
            m.leaf(out, |vm, out| vm.set_rooted(out.0, out.1, Value::NIL));
            let children = m.leaf(form, |vm, (frame, i)| {
                let tail = vm.cons_pair(vm.rooted(frame, i)).map_or(Value::NIL, |(_, tail)| tail);
                vm.root_frame(&[tail, Value::NIL, tail])
            });
            let evaluated = eval_children(m, gc, &children, source, depth, out);
            m.leaf(children, Vm::drop_frame);
            evaluated
        }
        TOP_PROG2 => {
            // GNU's bootstrap surface expansion exposes the same progn
            // boundary: (progn A (prog1 B ...)), which needs no temporary.
            let children = m.leaf(form, |vm, (frame, i)| {
                let (_, args) = vm.cons_pair(vm.rooted(frame, i)).expect("a prog2 call");
                let (first, rest) = vm.cons_pair(args).expect("prog2's first form");
                let prog1 = vm.known_symbol(Known::Prog1);
                let rest = vm.alloc_cons(prog1, rest);
                let tail = vm.alloc_cons(rest, Value::NIL);
                let tail = vm.alloc_cons(first, tail);
                vm.root_frame(&[tail, Value::NIL, tail])
            });
            m.leaf(out, |vm, out| vm.set_rooted(out.0, out.1, Value::NIL));
            let evaluated = eval_children(m, gc, &children, source, depth, out);
            m.leaf(children, Vm::drop_frame);
            evaluated
        }
        TOP_DECLARATION => {
            eval_one_form(m, gc.by_ref(), form, out)?;
            let name = declared.unwrap_or_default();
            if let Some((dynvars, declared)) = m.leaf(name.as_str(), Vm::declared_file_special)? {
                let written = crate::threaded::write_from(m, gc, dynvars, &declared, 0);
                m.leaf(declared, Vm::drop_frame);
                written?;
            }
            Ok(())
        }
        _ => eval_one_form(m, gc, form, out),
    }
}
/// Each element of the list rooted at CHILDREN's slot 0 as a top-level form,
/// in its slot 1, the tail read again after each runs, as GNU's
/// `readevalloop_eager_expand_eval' walks a progn (FOR_EACH_TAIL: a circular
/// tail is an error; slot 2 is its tortoise).
fn eval_children<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, children: &RootFrame, source: bool, depth: usize, out: Out<'_>) -> Result<()> {
    let mut steps = 0usize;
    loop {
        let more = m.leaf(children, |vm, children| match vm.cons_pair(vm.rooted(children, 0)) {
            Ok((child, _)) => {
                vm.set_rooted(children, 1, child);
                true
            }
            Err(_) => false,
        });
        if !more {
            return Ok(());
        }
        eval_toplevel(m, gc.by_ref(), (children, 1), source, depth + 1, out)?;
        steps += 1;
        let circular = m.leaf((children, steps), |vm, (children, steps)| {
            let tail = vm.cons_pair(vm.rooted(children, 0)).map_or(Value::NIL, |(_, tail)| tail);
            vm.set_rooted(children, 0, tail);
            if steps % 2 == 0 {
                let tortoise = vm.cons_pair(vm.rooted(children, 2)).map_or(Value::NIL, |(_, tail)| tail);
                vm.set_rooted(children, 2, tortoise);
            }
            tail != Value::NIL && tail == vm.rooted(children, 2)
        });
        if circular {
            return Err("circular source list".into());
        }
    }
}
impl Vm {
    /// FORM's shape at the top level (`TOP_PROGN` ...), with the name a
    /// declaration declares.
    fn top_shape(&mut self, (frame, i): TopForm<'_>) -> Result<(u8, Option<String>)> {
        let form = self.rooted(frame, i);
        let Ok((head, args)) = self.cons_pair(form) else { return Ok((TOP_OTHER, None)) };
        if head == self.known_symbol(Known::Progn) {
            return Ok((TOP_PROGN, None));
        }
        if head == self.known_symbol(Known::Prog2) {
            // Only a proper call with two forms or more splits; fewer is the
            // special form's own error, a dotted one compiles as written.
            return match self.proper_list(args).map(|items| items.len()) {
                Some(n) if n >= 2 => Ok((TOP_PROG2, None)),
                Some(_) => Err("prog2 has too few arguments".into()),
                None => Ok((TOP_OTHER, None)),
            };
        }
        if head == self.known_symbol(Known::Defvar)
            && let Ok((name, Value::NIL)) = self.cons_pair(args)
            && name != Value::NIL
            && name != Value::TRUE
            && let Some(slot) = name.index_if(7).and_then(|slot| slot.checked_sub(1))
            && !self.generated_slots.contains_key(&slot)
        {
            return Ok((TOP_DECLARATION, Some(self.symbol_names[slot].clone())));
        }
        Ok((TOP_OTHER, None))
    }
}
/// A top-level form that is no `progn`: compiled, as the datum it is, and run.
fn eval_one_form<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, form: TopForm<'_>, out: Out<'_>) -> Result<()> {
    let mark = m.leaf((), |vm, ()| {
        vm.mutator.seed_file_specials = true;
        vm.mutator.file_level_request = true;
        vm.enter_load_expansion()
    });
    let compiled = crate::load_profile::timed(crate::load_profile::Phase::Compile, || crate::threaded::compile_rooted(m, gc.by_ref(), form));
    m.leaf(mark, |vm, mark| {
        vm.leave_load_expansion(mark);
        vm.mutator.seed_file_specials = false;
        vm.mutator.file_level_request = false;
    });
    let function = match compiled {
        Ok(function) => function,
        Err(error) => return Err(m.leaf(error, Vm::eager_expansion_failure)),
    };
    m.leaf((), |vm, ()| vm.mutator.propagate_next |= vm.loader.propagate != 0);
    crate::load_profile::timed(crate::load_profile::Phase::Run, || crate::threaded::run_function(m, gc, function, (function, out), finished_form))
}
/// `load-with-code-conversion`'s `read-symbol-shorthands` for SOURCE (mule.el),
/// stored at OUT: what `hack-read-symbol-shorthands-function` finds with the
/// file's text in a temporary buffer, nil while that function is unset. A file
/// that never names the variable has none, so it is not copied into a buffer.
fn file_shorthands<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, source: &[u8], out: Out<'_>) -> Result<()> {
    let frame = m.leaf(source, |vm, source| {
        let slot = vm.slot("hack-read-symbol-shorthands-function");
        let function = vm.variable_value(slot).unwrap_or(Value::NIL);
        if matches!(function, Value::NIL | Value::UNBOUND) || !source.windows(22).any(|w| w == b"read-symbol-shorthands") {
            return None;
        }
        let text = vm.make_lisp_string(source.to_vec(), true);
        Some(vm.root_frame(&[Value::NIL, text, Value::NIL]))
    });
    let Some(frame) = frame else { return Ok(()) };
    let found = shorthands_in_text(m, gc, &frame, out);
    m.leaf(frame, Vm::drop_frame);
    found
}
/// FRAME holds a slot for the reader, the text, and a slot for the function.
fn shorthands_in_text<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, frame: &RootFrame, out: Out<'_>) -> Result<()> {
    crate::threaded::eval_text(m, gc.by_ref(), "(lambda (source function) (let ((buffer (get-buffer-create (generate-new-buffer-name \" *load-shorthands*\") t))) (unwind-protect (save-current-buffer (set-buffer buffer) (insert source) (funcall function)) (kill-buffer buffer))))",
        (frame, 0), stored)?;
    m.leaf(frame, |vm, frame| {
        let slot = vm.slot("hack-read-symbol-shorthands-function");
        vm.variable_value(slot).map(|function| vm.set_rooted(frame, 2, function))
    })?;
    crate::threaded::call_frame(m, gc, frame, out, stored)
}
/// Bind each (NAME, its value in VALUES) in order as `let` does. A watcher's
/// signal leaves the bindings made so far for the caller to unwind.
fn bind_named<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, values: &RootFrame, bindings: &[(&str, usize)]) -> Result<()> {
    for &(name, value) in bindings {
        let slot = m.leaf(name, Vm::slot);
        crate::threaded::bind_from(m, gc.by_ref(), slot, values, value)?;
    }
    Ok(())
}
/// Leave a region that finished with RESULT, popping its bindings down to MARK:
/// unbind on normal completion, unwind under an escape.
pub(crate) fn leave_bindings<'b, T>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, mark: usize, result: Result<T>) -> Result<T> {
    match result {
        Ok(value) => crate::threaded::unbind_to(m, gc, mark).map(|()| value),
        Err(error) => {
            crate::threaded::unwind_to(m, gc, mark);
            Err(error)
        }
    }
}
/// The library PATH (absolute, or relative to each of ROOTS in turn) as a
/// load finds it (lread.c openp): `PATH.el', then PATH unless NOSUFFIX,
/// and whether the suffix was added.
/// lread.c openp over ROOTS: PATH as is under NOSUFFIX, else PATH.el then
/// PATH, but PATH alone only when it carries a suffix if MUST_SUFFIX (Fload:
/// "don't accept just FILE unless it ends in one of those suffixes"), so a
/// suffixless file of that name (Doom's bin/org-capture) is passed over and
/// the search goes on.
pub(crate) fn find_source(roots: &[PathBuf], path: &Path, nosuffix: bool, must_suffix: bool) -> Option<(PathBuf, bool)> {
    let suffixed = path.extension().is_some_and(|e| e == "el" || e == "elc");
    // lread.c openp over `load-suffixes': a module's suffixes come first
    // (".so", then this system's own), then ".el"; a name that already ends
    // in ".el" or ".elc" probes for no module.
    let modules: &[&str] = if suffixed { &[] } else { crate::module::LOAD_SUFFIXES };
    for root in roots {
        let base = root.join(path);
        let with = |suffix: &str| PathBuf::from(format!("{}{suffix}", base.display()));
        let mut candidates: Vec<(PathBuf, bool)> = Vec::new();
        if nosuffix {
            candidates.push((base, false));
        } else {
            candidates.extend(modules.iter().map(|suffix| (with(suffix), false)));
            candidates.push((with(".el"), true));
            if !must_suffix || suffixed {
                candidates.push((base, false));
            }
        }
        for (p, el) in candidates {
            if crate::host::probe(crate::host::Probe::IsFile, &p) {
                return Some((p, el));
            }
        }
    }
    None
}
/// An absolute file name with `.' and `..' resolved lexically, as
/// expand-file-name would leave openp's result.
fn expanded_path(path: &Path) -> Result<String> {
    let absolute = crate::host::absolute(path).map_err(|e| format!("file missing: {}: {e}", path.display()))?;
    let mut parts: Vec<std::path::Component> = vec![];
    for part in absolute.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => { if parts.len() > 1 { parts.pop(); } }
            other => parts.push(other),
        }
    }
    Ok(parts.iter().collect::<std::path::PathBuf>().to_string_lossy().into_owned())
}
/// Source text as GNU internal multibyte bytes, or None when it names no
/// coding system and is not UTF-8, so the coding priority must decide.
fn decode_source(bytes: &[u8]) -> Result<Option<Vec<u8>>> {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let header = String::from_utf8_lossy(
        bytes
            .split_inclusive(|b| *b == b'\n')
            .take(2)
            .flatten()
            .copied()
            .collect::<Vec<_>>()
            .as_slice(),
    )
    .into_owned();
    let coding = header.find("coding:").map(|at| {
        header[at + 7..]
            .trim_start()
            .split(|c: char| c.is_whitespace() || c == ';')
            .next()
            .unwrap_or("")
    });
    let name = coding.unwrap_or("utf-8");
    let base = name
        .strip_suffix("-unix")
        .or_else(|| name.strip_suffix("-dos"))
        .or_else(|| name.strip_suffix("-mac"))
        .unwrap_or(name);
    let mut source = match base {
        // GNU's utf-8 and utf-8-emacs share decode_coding_utf_8.
        "utf-8" | "utf-8-emacs" => {
            let (text, raw) = utf_8_decode(bytes);
            // Without a cookie GNU detects the coding system
            // (load-with-code-conversion); its UTF-8 detector accepts
            // exactly what this decodes without a raw byte.
            if raw && coding.is_none() { return Ok(None) }
            text
        }
        "latin-1" | "iso-latin-1" | "iso-8859-1" => bytes.iter().map(|b| char::from(*b)).collect::<String>().into_bytes(),
        "us-ascii" if bytes.is_ascii() => bytes.to_vec(),
        _ => return Err(format!("unsupported source coding system: {name}")),
    };
    // CR and LF are single bytes in every internal character sequence.
    if name.ends_with("-dos") {
        let mut out = Vec::with_capacity(source.len());
        for (i, &b) in source.iter().enumerate() {
            if !(b == b'\r' && source.get(i + 1) == Some(&b'\n')) { out.push(b); }
        }
        source = out;
    }
    if name.ends_with("-mac") {
        for b in &mut source { if *b == b'\r' { *b = b'\n'; } }
    }
    Ok(Some(source))
}

/// coding.c decode_coding_utf_8, which utf-8 and utf-8-emacs share: the
/// internal encoding (characters up to MAX_CHAR, beyond Unicode included),
/// every byte that starts no valid character becoming a raw-byte
/// character. As in coding.c, the internal 2-byte raw-byte forms (C0/C1
/// leads) and surrogate codes are not characters in a file. Also says
/// whether any raw byte was made.
fn utf_8_decode(bytes: &[u8]) -> (Vec<u8>, bool) {
    let mut out = Vec::with_capacity(bytes.len());
    let mut raw_seen = false;
    let mut at = 0;
    while at < bytes.len() {
        // Standard UTF-8 is internal text as it stands: copy a valid run
        // whole, and decode one character where it stops.
        let valid = match std::str::from_utf8(&bytes[at..]) {
            Ok(_) => bytes.len() - at,
            Err(error) => error.valid_up_to(),
        };
        out.extend_from_slice(&bytes[at..at + valid]);
        at += valid;
        if at == bytes.len() {
            break;
        }
        let decoded = crate::lstring::decode_char(&bytes[at..])
            .filter(|_| bytes[at] < 0x80 || bytes[at] > 0xc1)
            .filter(|&(code, _)| !(0xd800..=0xdfff).contains(&code));
        match decoded {
            Some((_, width)) => { out.extend_from_slice(&bytes[at..at + width]); at += width; }
            None => {
                let mut raw = [0; 5];
                let n = crate::lstring::char_string(crate::lstring::BYTE8_OFFSET + u32::from(bytes[at]), &mut raw);
                out.extend_from_slice(&raw[..n]);
                raw_seen = true;
                at += 1;
            }
        }
    }
    (out, raw_seen)
}

#[cfg(test)]
mod tests {
    use super::utf_8_decode;

    fn raw(byte: u8) -> Vec<u8> {
        let mut out = [0; 5];
        let n = crate::lstring::char_string(crate::lstring::BYTE8_OFFSET + u32::from(byte), &mut out);
        out[..n].to_vec()
    }

    /// Valid runs pass whole; each byte that starts no character becomes a
    /// raw-byte character where it stands, and decoding goes on after it.
    #[test]
    fn source_utf_8_keeps_valid_runs_and_makes_raw_bytes() {
        assert_eq!(utf_8_decode("a\u{e9}\u{1F600}b".as_bytes()), ("a\u{e9}\u{1F600}b".as_bytes().to_vec(), false));
        let mut want = b"a".to_vec();
        want.extend(raw(0xff));
        want.extend("\u{e9}".as_bytes());
        // A surrogate's and an overlong form's bytes are each raw.
        for byte in [0xed, 0xa0, 0x80, 0xc0, 0x80] { want.extend(raw(byte)); }
        want.extend(b"z");
        assert_eq!(utf_8_decode(b"a\xff\xc3\xa9\xed\xa0\x80\xc0\x80z"), (want, true));
    }
}
