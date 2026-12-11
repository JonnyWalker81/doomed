//! Browser primitives (lisp/browser/romacs-browser.el) that never wait:
//! Lisp's values checked and turned into the host's (`crate::browser_host`),
//! and the host's answers made plain lists. The waits are in
//! `browser_wait.rs`.
use super::{Fault, Leaf, Value};
use crate::browser_host::{BrowserButton, BrowserDownloadAction, BrowserEvent, BrowserField, BrowserGo, BrowserKey, BrowserMouse, BrowserOpen, BrowserPageState, BrowserPointer, BrowserStatus};
use crate::prim::Out;
use std::path::PathBuf;

type R<T> = std::result::Result<T, Fault>;

/// VALUE as a page id.
pub(crate) fn page_id(value: Value) -> R<u64> {
    value.integer_value().and_then(|n| u64::try_from(n).ok()).ok_or_else(|| Fault::Wrong("natnump", value))
}

fn dimension(value: Value) -> R<u32> {
    value.integer_value().and_then(|n| u32::try_from(n).ok()).map(|n| n.max(1)).ok_or_else(|| Fault::Wrong("natnump", value))
}

/// VALUE as a pixel coordinate.
fn coordinate(value: Value) -> R<i32> {
    value.integer_value().and_then(|n| i32::try_from(n).ok()).ok_or_else(|| Fault::Wrong("fixnump", value))
}

/// Emacs's mouse button NUMBER as the page's.
fn button(number: Value) -> R<BrowserButton> {
    match number.integer_value() {
        Some(1) => Ok(BrowserButton::Left),
        Some(2) => Ok(BrowserButton::Middle),
        Some(3) => Ok(BrowserButton::Right),
        _ => Err(Fault::Error("A page's mouse button is 1, 2 or 3".into())),
    }
}

impl Leaf<'_> {
    fn browser_scale(&self, value: Value) -> R<f32> {
        #[expect(clippy::cast_precision_loss, clippy::cast_possible_truncation, reason = "a window's scale is small")]
        let scale = value.integer_value().map(|n| n as f32).map_or_else(|| self.float_value(value).map(|x| x as f32), Ok);
        scale.ok().filter(|x| x.is_finite() && *x > 0.0).ok_or_else(|| Fault::Wrong("numberp", value))
    }

    /// The value of KEY in PLIST, nil when absent.
    fn browser_plist_get(&mut self, plist: Value, key: &str) -> R<Value> {
        let items = self.vm.list_values(plist).map_err(|_| Fault::Wrong("listp", plist))?;
        let key = self.intern(key);
        Ok(items.chunks(2).find(|pair| pair[0] == key).and_then(|pair| pair.get(1).copied()).unwrap_or(Value::NIL))
    }

    fn browser_path(&self, value: Value) -> R<Option<PathBuf>> {
        if value == Value::NIL { return Ok(None) }
        Ok(Some(PathBuf::from(self.string_text(value)?)))
    }

    /// DIRS, a list of directory names.
    fn browser_dirs(&mut self, dirs: Value) -> R<Vec<PathBuf>> {
        let dirs = self.vm.list_values(dirs).map_err(|_| Fault::Wrong("listp", dirs))?;
        dirs.into_iter().map(|dir| self.string_text(dir).map(PathBuf::from)).collect()
    }

    /// `romacs-browser--cef-runtime` DIRS: the directory of the first CEF
    /// runtime among DIRS, or nil.
    pub(crate) fn browser_cef_runtime(&mut self, dirs: Value) -> Out {
        let dirs = self.browser_dirs(dirs)?;
        let found = self.vm.with_browser_host(|host| host.cef_runtime(&dirs)).map_err(Fault::Error)?;
        Ok(found.map_or(Value::NIL, |dir| self.browser_text(&dir.to_string_lossy())))
    }

    /// `romacs-browser--open`'s PLIST: `:cef-path`, `:profile`, `:helper`.
    fn browser_open_plist(&mut self, plist: Value) -> R<(Vec<PathBuf>, Option<PathBuf>, Option<PathBuf>)> {
        let dirs = self.browser_plist_get(plist, ":cef-path")?;
        let cef_path = self.browser_dirs(dirs)?;
        let profile = self.browser_plist_get(plist, ":profile")?;
        let helper = self.browser_plist_get(plist, ":helper")?;
        Ok((cef_path, self.browser_path(profile)?, self.browser_path(helper)?))
    }

    /// `romacs-browser--open` URL WIDTH HEIGHT SCALE HIDDEN PLIST: the new page's id.
    pub(crate) fn browser_open(&mut self, url: Value, size: (Value, Value), scale: Value, hidden: Value, plist: Value) -> Out {
        let (cef_path, profile, helper) = self.browser_open_plist(plist)?;
        let open = BrowserOpen { url: self.string_text(url)?, width: dimension(size.0)?, height: dimension(size.1)?,
                                 scale: self.browser_scale(scale)?, hidden: hidden != Value::NIL, cef_path, profile, helper };
        let id = self.vm.with_browser_host(|host| host.open(&open)).map_err(Fault::Error)?.map_err(Fault::Error)?;
        Value::integer(i64::try_from(id).map_err(|e| Fault::Error(e.to_string()))?).map_err(Fault::Error)
    }

    /// F on the browser host, its error signalled; nil.
    pub(crate) fn browser_do(&mut self, f: impl FnOnce(&mut dyn crate::BrowserHost) -> Result<(), String>) -> Out {
        self.vm.with_browser_host(|host| f(host)).map_err(Fault::Error)?.map_err(Fault::Error)?;
        Ok(Value::NIL)
    }

    pub(crate) fn browser_navigate(&mut self, id: Value, url: Value) -> Out {
        let (page, url) = (page_id(id)?, self.string_text(url)?);
        self.browser_do(|host| host.navigate(page, &url))
    }

    /// `romacs-browser--go` ID HOW, HOW one of back, forward, reload, stop.
    pub(crate) fn browser_go(&mut self, id: Value, how: Value) -> Out {
        let page = page_id(id)?;
        let go = match self.symbol_name_ref(how)? {
            "back" => BrowserGo::Back,
            "forward" => BrowserGo::Forward,
            "reload" => BrowserGo::Reload,
            "stop" => BrowserGo::Stop,
            _ => return Err(Fault::Error("How to go is one of back, forward, reload or stop".into())),
        };
        self.browser_do(|host| host.go(page, go))
    }

    /// EVENT, a Lisp input event, as a press on a page (`browser_keys`):
    /// none for a key that stays Romacs's. When EDITING is set, Emacs
    /// editing chords carry their Chromium commands.
    fn browser_event_key(&mut self, event: Value, editing: bool) -> R<Option<BrowserKey>> {
        use crate::terminal::keys::{character_event, symbol_event};
        if let Ok(code) = event.as_integer() {
            let key = character_event(code).ok_or_else(|| Fault::Error("Invalid character event".into()))?;
            return crate::browser_keys::page_key(key, editing).map_err(Fault::Error);
        }
        if event.tag() == 7 || event == Value::NIL || event == Value::TRUE {
            let name = self.symbol_name(event)?;
            return crate::browser_keys::page_key(symbol_event(&name), editing).map_err(Fault::Error);
        }
        Err(Fault::Error("A page key is a character or a key symbol".into()))
    }

    /// `romacs-browser--key` ID EVENT &optional EDITING: press EVENT's key
    /// on the page.
    pub(crate) fn browser_key(&mut self, id: Value, event: Value, editing: Value) -> Out {
        let (page, key) = (page_id(id)?, self.browser_event_key(event, editing != Value::NIL)?);
        let Some(key) = key else { return Ok(Value::NIL) };
        self.browser_do(|host| host.key(page, &key))
    }

    /// A pointer action as Lisp gives it: `move`, `leave`, `(down BUTTON
    /// CLICKS)`, `(up BUTTON CLICKS)` or `(wheel DX DY)`.
    fn browser_pointer(&mut self, action: Value) -> R<BrowserPointer> {
        let items = if self.pair(action).is_some() { self.vm.list_values(action).map_err(|_| Fault::Wrong("listp", action))? } else { vec![action] };
        let name = self.symbol_name(items[0])?;
        let clicks = |v: Option<&Value>| v.and_then(|v| v.integer_value()).and_then(|n| u8::try_from(n.clamp(1, 255)).ok());
        let pixels = |v: Option<&Value>| v.and_then(|v| v.integer_value()).and_then(|n| i32::try_from(n).ok());
        Ok(match (name.as_str(), items.len()) {
            ("move", 1) => BrowserPointer::Move,
            ("leave", 1) => BrowserPointer::Leave,
            ("down" | "up", 3) => {
                let (button, clicks) = (button(items[1])?, clicks(items.get(2)).ok_or_else(|| Fault::Wrong("natnump", items[2]))?);
                if name == "down" { BrowserPointer::Down { button, clicks } } else { BrowserPointer::Up { button, clicks } }
            }
            ("wheel", 3) => match (pixels(items.get(1)), pixels(items.get(2))) {
                (Some(dx), Some(dy)) => BrowserPointer::Wheel { dx, dy },
                _ => return Err(Fault::Wrong("fixnump", action)),
            },
            _ => return Err(Fault::Error("A pointer action is move, leave, (down BUTTON CLICKS), (up BUTTON CLICKS) or (wheel DX DY)".into())),
        })
    }

    /// `romacs-browser--mouse` ID ACTION X Y MODS: the pointer's ACTION at
    /// (X, Y) of page ID's view, in CSS pixels, with MODS, a list of
    /// `shift`, `control` and `meta`.
    pub(crate) fn browser_mouse(&mut self, id: Value, action: Value, (x, y): (Value, Value), mods: Value) -> Out {
        let (page, action, x, y) = (page_id(id)?, self.browser_pointer(action)?, coordinate(x)?, coordinate(y)?);
        let mods = self.vm.list_values(mods).map_err(|_| Fault::Wrong("listp", mods))?;
        let names = mods.into_iter().map(|m| self.symbol_name(m)).collect::<R<Vec<String>>>()?;
        let has = |name: &str| names.iter().any(|m| m == name);
        let mouse = BrowserMouse { action, x, y, shift: has("shift"), control: has("control"), alt: has("meta") };
        self.browser_do(|host| host.mouse(page, &mouse))
    }

    /// `romacs-browser--bind-surface` ID: a fresh surface on the open
    /// display that page ID's paints draw as, or nil with no display.
    pub(crate) fn browser_bind_surface(&mut self, id: Value) -> Out {
        let page = page_id(id)?;
        let surface = self.vm.with_display(|display| -> R<Option<u32>> {
            if !display.open { return Ok(None) }
            let surface = display.surfaces.allocate();
            display.host.bind_browser_surface(page, surface).map_err(Fault::Error)?;
            display.surfaces.insert(surface, 0);
            Ok(Some(surface))
        }).transpose()?.flatten();
        surface.map_or(Ok(Value::NIL), |surface| Value::integer(i64::from(surface)).map_err(Fault::Error))
    }

    /// `romacs-browser--unbind-surface` ID SURFACE: page ID's paints are
    /// dropped and SURFACE freed.
    pub(crate) fn browser_unbind_surface(&mut self, id: Value, surface: Value) -> Out {
        let page = page_id(id)?;
        let surface = surface.integer_value().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| Fault::Wrong("natnump", surface))?;
        self.vm.with_display(|display| {
            if display.surfaces.remove(surface) {
                display.host.unbind_browser_surface(page);
            }
        });
        Ok(Value::NIL)
    }

    /// `romacs-browser--text` ID STRING: type STRING into the page.
    pub(crate) fn browser_type_text(&mut self, id: Value, text: Value) -> Out {
        let (page, text) = (page_id(id)?, self.string_text(text)?);
        self.browser_do(|host| host.text(page, &text))
    }

    pub(crate) fn browser_resize(&mut self, id: Value, width: Value, height: Value, scale: Value) -> Out {
        let (page, width, height, scale) = (page_id(id)?, dimension(width)?, dimension(height)?, self.browser_scale(scale)?);
        self.browser_do(|host| host.resize(page, width, height, scale))
    }

    /// `romacs-browser-page-state` ID: the mirror's plist, never waiting.
    pub(crate) fn browser_page_state(&mut self, id: Value) -> Out {
        let page = page_id(id)?;
        let state = self.vm.with_browser_host(|host| host.page_state(page)).map_err(Fault::Error)?.map_err(Fault::Error)?;
        Ok(self.browser_state_plist(&state))
    }

    fn browser_text(&mut self, text: &str) -> Value {
        self.make_string(text.as_bytes().to_vec(), !text.is_ascii())
    }

    fn browser_plist(&mut self, pairs: Vec<(&str, Value)>) -> Value {
        let items: Vec<Value> = pairs.into_iter().flat_map(|(key, value)| [self.intern(key), value]).collect();
        self.vm.list_value(&items)
    }

    pub(crate) fn browser_state_plist(&mut self, state: &BrowserPageState) -> Value {
        let flag = |on: bool| if on { Value::TRUE } else { Value::NIL };
        let (url, title, progress) = (self.browser_text(&state.url), self.browser_text(&state.title), self.float(f64::from(state.progress)));
        self.browser_plist(vec![(":url", url), (":title", title), (":loading", flag(state.loading)), (":progress", progress),
                                (":can-go-back", flag(state.can_go_back)), (":can-go-forward", flag(state.can_go_forward)),
                                (":editable-focus", flag(state.editable_focus)), (":dead", flag(state.dead))])
    }

    /// N as a Lisp integer, a bignum past the fixnums: a server's word
    /// (a download's size, say) never fails an event, nor so its drained batch.
    fn browser_int(&mut self, n: i128) -> Value {
        i64::try_from(n).ok().and_then(|n| Value::integer(n).ok()).unwrap_or_else(|| self.bigint(num_bigint::BigInt::from(n)))
    }

    /// FIELD as Lisp reads it.
    fn browser_field(&mut self, field: &BrowserField) -> Value {
        match field {
            BrowserField::Int(n) => self.browser_int(i128::from(*n)),
            BrowserField::Text(text) => self.browser_text(text),
            BrowserField::Texts(texts) => {
                let items: Vec<Value> = texts.iter().map(|text| self.browser_text(text)).collect();
                self.vm.list_value(&items)
            }
            BrowserField::Symbol(name) => self.intern(name),
            BrowserField::Flag(on) => if *on { Value::TRUE } else { Value::NIL },
        }
    }

    /// EVENT as Lisp reads it; never fails, its batch being drained.
    fn browser_event_value(&mut self, event: &BrowserEvent) -> Value {
        let id = self.browser_int(i128::from(event.page));
        let kind = self.intern(event.kind.name());
        let plist = if let Some(state) = &event.state { self.browser_state_plist(state) } else if !event.fields.is_empty() {
            let fields = event.fields.iter().map(|(key, field)| (*key, self.browser_field(field))).collect();
            self.browser_plist(fields)
        } else {
            let status = self.browser_int(i128::from(event.status));
            let mut fields = vec![(":status", status)];
            if let Some(message) = &event.message { fields.push((":message", self.browser_text(message))); }
            self.browser_plist(fields)
        };
        let tail = self.cons(kind, plist);
        self.cons(id, tail)
    }

    /// `romacs-browser--take-events`: each queued event (ID TYPE . PLIST), drained.
    pub(crate) fn browser_take_events(&mut self) -> Value {
        let events = self.vm.with_browser_host(crate::BrowserHost::take_events).unwrap_or_default();
        let values: Vec<Value> = events.iter().map(|event| self.browser_event_value(event)).collect();
        self.vm.list_value(&values)
    }

    /// `romacs-browser--answer` PROMPT OK VALUES: answer the prompt.
    pub(crate) fn browser_answer(&mut self, prompt: Value, ok: Value, values: Value) -> Out {
        let prompt = page_id(prompt)?;
        let items = self.vm.list_values(values).map_err(|_| Fault::Wrong("listp", values))?;
        let values = items.into_iter().map(|value| self.string_text(value)).collect::<R<Vec<String>>>()?;
        self.browser_do(|host| host.answer(prompt, ok != Value::NIL, &values))
    }

    /// `romacs-browser--download` ID ACTION, ACTION one of cancel, pause, resume.
    pub(crate) fn browser_download(&mut self, id: Value, action: Value) -> Out {
        let download = page_id(id)?;
        let action = match self.symbol_name_ref(action)? {
            "cancel" => BrowserDownloadAction::Cancel,
            "pause" => BrowserDownloadAction::Pause,
            "resume" => BrowserDownloadAction::Resume,
            _ => return Err(Fault::Error("A download's action is cancel, pause or resume".into())),
        };
        self.browser_do(|host| host.download(download, action))
    }

    /// `romacs-browser-status`: the helper as the session knows it.
    pub(crate) fn browser_status(&mut self) -> Out {
        let status = self.vm.with_browser_host(crate::BrowserHost::status)
            .unwrap_or_else(|error| BrowserStatus { error: Some(error), ..BrowserStatus::default() });
        let mut text = |value: &Option<String>| value.as_deref().map_or(Value::NIL, |text| self.browser_text(text));
        let (dir, version, note, error) = (text(&status.cef_dir), text(&status.cef_version), text(&status.note), text(&status.error));
        let headless = text(&status.headless);
        let flag = |on: bool| if on { Value::TRUE } else { Value::NIL };
        let count = |n: Result<i64, std::num::TryFromIntError>| Value::integer(n.unwrap_or(i64::MAX)).map_err(Fault::Error);
        let (pages, paints) = (count(i64::try_from(status.pages))?, count(i64::try_from(status.paints))?);
        let dropped = count(i64::try_from(status.paints_dropped))?;
        Ok(self.browser_plist(vec![(":running", flag(status.running)), (":starting", flag(status.starting)), (":pages", pages),
                                   (":cef-dir", dir), (":cef-version", version), (":note", note), (":headless", headless),
                                   (":paints", paints), (":paints-dropped", dropped), (":error", error)]))
    }
}
