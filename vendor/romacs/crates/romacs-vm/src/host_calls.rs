//! The calls the evaluator makes out of the VM, counted by name and by
//! side (`romacs--host-calls`): each method of the five host traits, each
//! host.rs result counted through `counted`, and each call the
//! evaluator's thread makes on the paint sender (romacs-display-runtime
//! counts those, in romacs-display-protocol's `call_count`).
//!
//! A call's side says where it would land if the evaluator ran in its own
//! process with layout and fonts beside it: `Own` when the GUI's
//! implementation touches only state the evaluator's thread owns, `Cross`
//! when it reaches another thread or a descriptor the display side would
//! own, and `Through` for a trait method whose crossings are the paint
//! sender's calls it makes, counted under their own names, so a sum of
//! `Cross` counts each crossing once. The sides are read from
//! romacs-vm-gui's implementations (`SIDES`); a name the table lacks is a
//! host.rs result, which crosses unless it is the process's own clock,
//! identity or environment (`OWN`).
//!
//! The counting hosts wrap the embedder's at attachment, so every caller
//! is counted, present or future. `every_trait_method_is_counted` holds
//! the wrappers to the traits: a method they do not forward would run the
//! trait's default instead of the embedder's.
use crate::{DisplayHost, FaceFont, FontEntity, FontQuery, GlyphMetrics, HostEvent, HostFrame, HostInput, ImageFacts, ImageQuery,
            LayoutHost, ModelCreate, NativeWindow, OpenedFont, TerminalHost, TerminalInputState, WindowEnd};
use romacs_layout_input::{FontsetState, FrameSnapshot, MeasureInput, Measured, OpenedDefFont};
use std::time::Duration;

/// Where a call would land with the evaluator in its own process. `Own`
/// is Lisp's `local`: the crate's rooted handle is `Local`, and a second
/// public item of that name makes the compiler spell both out in full.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Side { Own, Cross, Through }

use Side::{Cross, Own, Through};

/// Each counted trait method and loop call with its side, by what
/// romacs-vm-gui's implementation touches.
const SIDES: &[(&str, Side)] = &[
    // measure.rs: the layout engine, an Rc the evaluator's thread owns.
    ("layout.measure", Own), ("layout.measure_band", Own), ("layout.lay_out", Own), ("layout.query", Own),
    // fonts.rs: a constant, the process environment, and the display's own
    // font resolver and tables.
    ("display.window_system", Own), ("display.display_name", Own), ("display.list_fonts", Own),
    ("display.family_fonts", Own), ("display.font_families", Own), ("display.open_font", Own),
    ("display.char_font", Own), ("display.glyph_metrics", Own), ("display.clear_font_cache", Own),
    ("display.set_fontsets", Own), ("display.opened_def_font", Own),
    // fonts.rs: the launch screen's report, a lock in the host's own process.
    ("display.startup_progress", Own),
    // main.rs: hooks that call the paint sender.
    ("display.set_frame_alpha", Through), ("display.set_visual_config", Through), ("display.lose_device", Through),
    // fonts.rs: native models and document views go to the renderer through the paint sender.
    ("display.model_available", Through), ("display.create_model", Through), ("display.update_model", Through),
    ("display.create_document", Through), ("display.update_document", Through),
    ("display.bind_browser_surface", Through), ("display.unbind_browser_surface", Through),
    // fonts.rs: noted in the evaluator's own residency list; the command
    // goes later, as `sender.free_surface`.
    ("display.free_surface", Own),
    // fonts.rs: the decoder and channels shared with the decode worker
    // (`finish_decode` blocks on its results), and image files read
    // outside host.rs.
    ("display.decode_image", Cross), ("display.release_image", Cross), ("display.begin_decode", Cross),
    ("display.finish_decode", Cross), ("display.image_header_size", Cross),
    // fonts.rs: looks at the worker's results (`decode.results`) only
    // once the worker has sent one.
    ("display.finished_decodes", Through), ("decode.results", Cross),
    // prompt.rs: each calls the paint sender for the render thread's
    // input channel, paint channel, rendered state, clipboard, adapter,
    // window or pointer.
    ("input.input_pending", Through), ("input.key_pending", Through), ("input.redisplay", Through), ("input.next_event", Through),
    ("input.peek_input", Through), ("input.wait_turn_input", Through), ("input.wait_turn_arrival", Through),
    ("input.clipboard_text", Through), ("input.set_clipboard_text", Through), ("input.display_animates", Through),
    ("input.native_window", Through), ("input.pointer", Through), ("input.take_key_repeats", Through),
    ("input.top_level_frames", Through), ("input.focus_frame", Through), ("input.event_frame", Through),
    ("input.discard_input", Through),
    // prompt.rs: a list kept for the next wait, and the images' own flag;
    // the keys' latency records, a diagnostic written only under
    // --trace-latency.
    ("input.watch_processes", Own), ("input.images_behind", Own), ("input.typing_settled", Own),
    // terminal/service.rs: each session's mirror is locked against the
    // thread that reads its helper's pushes, and the mailbox against every
    // session's.
    ("terminal.create", Cross), ("terminal.adopt", Cross), ("terminal.send", Cross), ("terminal.send_on_screen", Cross), ("terminal.resize", Cross),
    ("terminal.input_state", Cross), ("terminal.changed_sessions", Cross),
    ("terminal.close", Cross), ("terminal.transport_counts", Cross), ("terminal.helper_version", Cross),
    ("terminal.attach_error", Cross), ("terminal.publication", Cross), ("terminal.published", Cross),
    // browser_service.rs: the pages' mirror is locked against the thread
    // that reads the helper's pushes, and requests go down its socket.
    ("browser.open", Cross), ("browser.navigate", Cross), ("browser.go", Cross), ("browser.resize", Cross),
    ("browser.set_hidden", Cross), ("browser.focus", Cross), ("browser.key", Cross), ("browser.text", Cross), ("browser.mouse", Cross),
    ("browser.close", Cross), ("browser.page_state", Cross),
    ("browser.settled", Cross), ("browser.call", Cross), ("browser.take_reply", Cross), ("browser.cancel", Cross),
    ("browser.answer", Cross), ("browser.download", Cross),
    ("browser.watch", Cross), ("browser.unwatch", Cross), ("browser.take_events", Cross), ("browser.status", Cross), ("browser.cef_runtime", Cross), ("browser.shutdown", Cross),
    ("browser.pending_flag", Own),
    // paint_host.rs, one-way commands queued for the render thread:
    ("sender.submit_scene", Cross), ("sender.load_image", Cross), ("sender.retire_image", Cross),
    ("sender.debug_lose_device", Cross), ("sender.set_frame_alpha", Cross), ("sender.set_title", Cross),
    ("sender.hide", Cross), ("sender.set_visual_config", Cross), ("sender.raise", Cross),
    ("sender.shutdown", Cross), ("sender.on_render", Cross), ("sender.create_model", Cross), ("sender.update_model", Cross),
    ("sender.create_document", Cross), ("sender.update_document", Cross), ("sender.free_surface", Cross),
    // requests that block for the render thread's answer (a rendered
    // presentation, the clipboard, a window made):
    ("sender.wait_for_render", Cross), ("sender.clipboard_text", Cross), ("sender.set_clipboard_text", Cross),
    ("sender.realize", Cross),
    // and reads of what the evaluator's own input bridge keeps of the
    // render thread's events (romacs-display-runtime `input_bridge'): the
    // queue of the rest, the latest rendered presentation, the lost images,
    // the adapter, the pointer, key-repeat timing and the model renderer.
    ("sender.input", Own), ("sender.discard_input", Own), ("sender.render_poll", Own), ("sender.take_lost_images", Own),
    ("sender.images_reset_pending", Own), ("sender.software_adapter", Own), ("sender.pointer", Own),
    ("sender.take_key_repeats", Own),
    ("sender.model_renderer_live", Own),
    // The browser's frames: the render node and formats the input bridge
    // keeps from the render thread are read here; the frame socket and the
    // page bindings are handed to the render thread.
    ("sender.browser_display", Own),
    ("sender.attach_browser_frames", Cross), ("sender.bind_browser_surface", Cross), ("sender.unbind_browser_surface", Cross),
];

/// The host.rs results that are the process's own: its clocks, counters,
/// identity and environment.
const OWN: &[&str] = &["monotonic", "clock", "boot-clock", "run-time", "instructions", "display-instructions", "display-trigger-instructions", "tid", "pid", "ppid", "processors",
                       "getenv", "environment", "cwd", "umask"];

/// NAME's side.
#[must_use]
pub fn side(name: &str) -> Side {
    match SIDES.iter().find(|(known, _)| *known == name) {
        Some(&(_, side)) => side,
        None if OWN.contains(&name) => Own,
        None => Cross,
    }
}

pub(crate) use romacs_display_protocol::call_count::{add, count};

/// LIVE's result, counted as NAME.
pub(crate) fn counted<T>(name: &'static str, live: impl FnOnce() -> T) -> T {
    count(name);
    live()
}

/// This thread's counts so far, by name.
#[must_use]
pub fn counts() -> Vec<(&'static str, Side, u64)> {
    romacs_display_protocol::call_count::counts().into_iter().map(|(name, n)| (name, side(name), n)).collect()
}

impl crate::Vm {
    /// `romacs--host-calls`: ((NAME SIDE COUNT)...), SIDE `local`, `cross` or `through`.
    pub(crate) fn host_calls(&mut self) -> crate::Result<crate::Value> {
        let mut list = crate::Value::NIL;
        for (name, side, n) in counts().into_iter().rev() {
            let n = crate::Value::integer(i64::try_from(n).map_err(|e| e.to_string())?)?;
            let side = self.intern(match side { Own => "local", Cross => "cross", Through => "through" });
            let name = self.intern(name);
            let mut row = self.keymap_cons(n, crate::Value::NIL);
            row = self.keymap_cons(side, row);
            row = self.keymap_cons(name, row);
            list = self.keymap_cons(row, list);
        }
        Ok(list)
    }
}

/// A host that counts each call before the embedder's own answers it.
pub(crate) struct Counted<H>(pub H);

/// The `&mut self` methods of a trait, each counted as PREFIX.NAME and
/// forwarded.
macro_rules! counted {
    ($prefix:literal; $(fn $name:ident(&mut self $(, $arg:ident: $ty:ty)*) $(-> $ret:ty)?;)*) => {
        $(fn $name(&mut self $(, $arg: $ty)*) $(-> $ret)? {
            count(concat!($prefix, ".", stringify!($name)));
            self.0.$name($($arg),*)
        })*
    };
}

impl LayoutHost for Counted<Box<dyn LayoutHost>> {
    counted! { "layout";
        fn measure(&mut self, input: &MeasureInput, columns: &dyn romacs_layout_input::Columns) -> Result<Measured, String>;
        fn measure_band(&mut self, input: &MeasureInput, columns: &dyn romacs_layout_input::Columns) -> Result<Vec<f32>, String>;
        fn lay_out(&mut self, frame: &FrameSnapshot, columns: &dyn romacs_layout_input::Columns) -> Result<Vec<WindowEnd>, String>;
        fn query(&mut self, view: &dyn romacs_layout_input::TextView, ctx: &romacs_layout_input::WindowCtx<'_>, columns: &dyn romacs_layout_input::Columns, query: romacs_layout_input::Query) -> Result<romacs_layout_input::Reply, String>;
    }
}

impl DisplayHost for Counted<Box<dyn DisplayHost>> {
    fn window_system(&self) -> &str { count("display.window_system"); self.0.window_system() }
    fn display_name(&self) -> String { count("display.display_name"); self.0.display_name() }
    fn model_available(&self) -> bool { count("display.model_available"); self.0.model_available() }
    counted! { "display";
        fn list_fonts(&mut self, query: &FontQuery) -> Vec<FontEntity>;
        fn family_fonts(&mut self, family: Option<&str>) -> std::rc::Rc<Vec<FontEntity>>;
        fn font_families(&mut self) -> Vec<String>;
        fn open_font(&mut self, entity: &FontEntity, pixel_size: i64) -> Option<OpenedFont>;
        fn char_font(&mut self, face: &FaceFont, ch: char) -> Option<(OpenedFont, u32)>;
        fn glyph_metrics(&mut self, font: &OpenedFont, ch: char) -> Option<GlyphMetrics>;
        fn clear_font_cache(&mut self);
        fn set_fontsets(&mut self, state: std::sync::Arc<FontsetState>);
        fn opened_def_font(&mut self, font: &OpenedDefFont) -> Option<OpenedFont>;
        fn set_frame_alpha(&mut self, frame: u64, alpha: [f32; 2], limit: f32);
        fn set_visual_config(&mut self, config: &romacs_display_protocol::VisualConfig);
        fn lose_device(&mut self) -> bool;
        fn startup_progress(&mut self, stage: &str, label: &str, count: Option<(u64, u64)>, failed: bool) -> bool;
        fn decode_image(&mut self, query: ImageQuery) -> Result<ImageFacts, String>;
        fn release_image(&mut self, id: u64);
        fn begin_decode(&mut self, query: ImageQuery) -> Result<ImageFacts, String>;
        fn finish_decode(&mut self, id: u64, quit: &dyn Fn() -> bool) -> Result<ImageFacts, String>;
        fn finished_decodes(&mut self) -> Vec<(u64, Result<ImageFacts, String>)>;
        fn image_header_size(&mut self, path: &str) -> Option<(u32, u32)>;
        fn create_model(&mut self, id: u32, model: ModelCreate) -> Result<(), String>;
        fn update_model(&mut self, id: u32, req: u64, change: romacs_display_protocol::model::ModelChange) -> Result<(), String>;
        fn free_surface(&mut self, id: u32);
        fn create_document(&mut self, id: u32, document: crate::DocumentCreate) -> Result<(), String>;
        fn update_document(&mut self, id: u32, change: romacs_display_protocol::document::DocumentChange) -> Result<(), String>;
        fn bind_browser_surface(&mut self, page: u64, id: u32) -> Result<(), String>;
        fn unbind_browser_surface(&mut self, page: u64);
    }
}

impl HostInput for Counted<Box<dyn HostInput>> {
    counted! { "input";
        fn input_pending(&mut self) -> bool;
        fn key_pending(&mut self) -> bool;
        fn take_quit_char(&mut self) -> bool;
        fn redisplay(&mut self, frame: HostFrame) -> Result<Vec<WindowEnd>, String>;
        fn next_event(&mut self, timeout: Option<Duration>) -> Result<HostEvent, String>;
        fn typing_settled(&mut self, outcomes: Vec<crate::KeyOutcome>) -> Vec<crate::KeyOutcome>;
        fn watch_processes(&mut self, fds: &[(std::os::fd::RawFd, i16)]);
        fn images_behind(&mut self) -> bool;
        fn clipboard_text(&mut self) -> Result<Option<String>, String>;
        fn set_clipboard_text(&mut self, text: &str) -> Result<(), String>;
        fn display_animates(&mut self) -> Option<bool>;
        fn native_window(&mut self, action: NativeWindow) -> Option<bool>;
        fn pointer(&mut self) -> Option<(i32, i32)>;
        fn take_key_repeats(&mut self) -> Option<romacs_display_protocol::key_repeat_log::KeyRepeatCounts>;
        fn top_level_frames(&mut self) -> bool;
        fn event_frame(&mut self) -> Option<u64>;
        fn focus_frame(&mut self, frame: u64);
        fn discard_input(&mut self);
    }
}

impl TerminalHost for Counted<Box<dyn TerminalHost>> {
    counted! { "terminal";
        fn create(&mut self, shell: &str, directory: &str, columns: u16, rows: u16) -> Result<u64, String>;
        fn adopt(&mut self, control: std::os::fd::OwnedFd, pty: Option<std::os::fd::OwnedFd>, columns: u16, rows: u16) -> Result<u64, String>;
        fn send(&mut self, session: u64, bytes: &[u8]) -> Result<(), String>;
        fn send_on_screen(&mut self, session: u64, alternate: bool, screen_gen: u64, bytes: &[u8]) -> Result<bool, String>;
        fn resize(&mut self, session: u64, columns: u16, rows: u16) -> Result<(), String>;
        fn input_state(&mut self, session: u64) -> Result<TerminalInputState, String>;
        fn changed_sessions(&mut self) -> Vec<u64>;
        fn publication(&mut self, session: u64) -> Result<crate::TerminalPublication, String>;
        fn published(&mut self, session: u64, revision: u64, applied: bool) -> Result<(), String>;
        fn close(&mut self, session: u64) -> Result<(), String>;
        fn transport_counts(&mut self, session: u64) -> Option<(u64, u64)>;
        fn helper_version(&mut self, session: u64) -> Option<u16>;
        fn attach_error(&mut self, session: u64) -> Option<String>;
    }
}

impl crate::BrowserHost for Counted<Box<dyn crate::BrowserHost>> {
    counted! { "browser";
        fn open(&mut self, open: &crate::BrowserOpen) -> Result<u64, String>;
        fn navigate(&mut self, page: u64, url: &str) -> Result<(), String>;
        fn go(&mut self, page: u64, go: crate::BrowserGo) -> Result<(), String>;
        fn resize(&mut self, page: u64, width: u32, height: u32, scale: f32) -> Result<(), String>;
        fn set_hidden(&mut self, page: u64, hidden: bool) -> Result<(), String>;
        fn focus(&mut self, page: u64, focused: bool) -> Result<(), String>;
        fn key(&mut self, page: u64, key: &crate::BrowserKey) -> Result<(), String>;
        fn mouse(&mut self, page: u64, mouse: &crate::BrowserMouse) -> Result<(), String>;
        fn text(&mut self, page: u64, text: &str) -> Result<(), String>;
        fn close(&mut self, page: u64) -> Result<(), String>;
        fn page_state(&mut self, page: u64) -> Result<crate::BrowserPageState, String>;
        fn settled(&mut self, page: u64) -> Result<bool, String>;
        fn call(&mut self, page: u64, method: &str, params: &str) -> Result<crate::BrowserTicket, String>;
        fn take_reply(&mut self, id: u64) -> Option<Result<String, String>>;
        fn cancel(&mut self, id: u64);
        fn answer(&mut self, prompt: u64, ok: bool, values: &[String]) -> Result<(), String>;
        fn download(&mut self, download: u64, action: crate::BrowserDownloadAction) -> Result<(), String>;
        fn watch(&mut self, page: u64) -> Result<crate::BrowserTicket, String>;
        fn unwatch(&mut self, id: u64);
        fn take_events(&mut self) -> Vec<crate::BrowserEvent>;
        fn status(&mut self) -> crate::BrowserStatus;
        fn cef_runtime(&mut self, dirs: &[std::path::PathBuf]) -> Option<std::path::PathBuf>;
        fn shutdown(&mut self);
        fn pending_flag(&mut self) -> std::sync::Arc<std::sync::atomic::AtomicBool>;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The methods of `pub trait NAME` in SOURCE.
    fn trait_methods(source: &str, name: &str) -> Vec<String> {
        let body = source.split_once(&format!("pub trait {name} {{")).expect("the trait").1;
        let body = body.split_once("\n}").expect("the trait's end").0;
        body.lines().filter_map(|line| line.strip_prefix("    fn ")).map(|rest| rest.split('(').next().unwrap().to_owned()).collect()
    }

    #[test]
    fn every_trait_method_is_counted() {
        let traits = [("LayoutHost", "layout", include_str!("layout_host.rs")), ("DisplayHost", "display", include_str!("display_host.rs")),
                      ("HostInput", "input", include_str!("host_input.rs")), ("TerminalHost", "terminal", include_str!("terminal/mod.rs")),
                      ("BrowserHost", "browser", include_str!("browser_host.rs"))];
        let wrappers = include_str!("host_calls.rs");
        for (name, prefix, source) in traits {
            let methods = trait_methods(source, name);
            assert!(methods.len() >= 2, "{name}: {methods:?}");
            for method in methods {
                assert!(wrappers.contains(&format!("fn {method}(&")), "{name}::{method} is not forwarded");
                assert!(SIDES.iter().any(|(known, _)| *known == format!("{prefix}.{method}")), "{name}::{method} has no side");
            }
        }
    }

    #[test]
    fn a_counted_host_counts_and_forwards() {
        struct Terminals;
        impl TerminalHost for Terminals {
            fn create(&mut self, _: &str, _: &str, _: u16, _: u16) -> Result<u64, String> { Err("none".into()) }
            fn send(&mut self, _: u64, _: &[u8]) -> Result<(), String> { Err("none".into()) }
            fn resize(&mut self, _: u64, _: u16, _: u16) -> Result<(), String> { Err("none".into()) }
            fn input_state(&mut self, _: u64) -> Result<TerminalInputState, String> { Err("none".into()) }
            fn changed_sessions(&mut self) -> Vec<u64> { vec![7] }
            fn publication(&mut self, _: u64) -> Result<crate::TerminalPublication, String> { Ok(crate::TerminalPublication::Pending) }
            fn close(&mut self, _: u64) -> Result<(), String> { Err("none".into()) }
        }
        let counted = |name| counts().into_iter().find(|row| row.0 == name).map_or(0, |row| row.2);
        let was = counted("terminal.changed_sessions");
        let mut host = Counted(Box::new(Terminals) as Box<dyn TerminalHost>);
        assert_eq!((host.changed_sessions(), host.changed_sessions()), (vec![7], vec![7]));
        assert_eq!(counted("terminal.changed_sessions"), was + 2);
        assert_eq!((side("layout.query"), side("clock"), side("read-file"), side("input.redisplay"), side("sender.wait_for_render")), (Own, Own, Cross, Through, Cross));
        assert_eq!((side("sender.browser_display"), side("sender.bind_browser_surface")), (Own, Cross));
    }
}
