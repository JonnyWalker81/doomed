//! The browser's synchronous calls, lent from their engine: a `DevTools` call
//! waits for its reply (`romacs-browser--call`), a load wait for the page's
//! load to end (`romacs-browser--wait`). Each waits on a descriptor the
//! browser host makes readable (`BrowserTicket`), at a lend
//! (`threaded::block`), pumping nothing: no timer, filter or page hook runs
//! in the caller's extent. A C-g, or the call's budget spent, ends the wait
//! with `quit`, the request given up (a late reply is dropped); TIMEOUT
//! ends it with an error. Under `inhibit-quit` the wait hears no press and
//! ends only by its answer or its TIMEOUT. Between waits it holds no Value:
//! what it asks is plain data, and its tickets are descriptors.
use super::{Fault, Leaf, Value};
use crate::prim::{ReadCall, land};
use crate::quit::{Quit, WaitRecord};
use crate::{BrowserHost, Vm, threaded::block};
use std::os::fd::{AsRawFd, OwnedFd};
use std::time::Duration;

type R<T> = std::result::Result<T, Fault>;

/// What a wait asks: the page, and for a `DevTools` call its method and
/// parameters (else the page's load to end). Plain data, as a leaf takes.
type Ask = (u64, Option<(String, String)>);

/// A request or watch in flight: its id, and its descriptor.
type Ticket = (u64, OwnedFd);

/// What a look found.
enum Found {
    /// The call's result, JSON.
    Json(String),
    /// The page's load ended.
    Settled,
    Failed(String),
    /// Nothing yet: wait on the ticket.
    Pending(Ticket),
}

/// TIMEOUT, nil or seconds, as a deadline.
fn deadline(cx: &Leaf<'_>, timeout: Value) -> R<Option<std::time::Instant>> {
    if timeout == Value::NIL { return Ok(None) }
    #[expect(clippy::cast_precision_loss, reason = "seconds of a timeout")]
    let seconds = timeout.integer_value().map(|n| n as f64).map_or_else(|| cx.float_value(timeout), Ok)?;
    let duration = Duration::try_from_secs_f64(seconds.max(0.0)).map_err(|_| Fault::Wrong("numberp", timeout))?;
    Ok(crate::quit::deadline_after(Some(duration)))
}

/// The call's arguments in the registers from START, ARGC of them: what it
/// asks (a `DevTools` call when CALL), and its deadline.
fn ask(vm: &mut Vm, (start, argc): (usize, usize), call: bool) -> R<(Ask, Option<std::time::Instant>)> {
    let values: Vec<Value> = (0..4).map(|i| if i < argc { vm.mutator.stack[start + i] } else { Value::NIL }).collect();
    let cx = Leaf::new(vm);
    let page = super::browser::page_id(values[0])?;
    if !call { return Ok(((page, None), deadline(&cx, values[1])?)) }
    let (method, params) = (cx.string_text(values[1])?, cx.string_text(values[2])?);
    Ok(((page, Some((method, params))), deadline(&cx, values[3])?))
}

/// ASK's answer if it is in, else the ticket to wait on. A call's request
/// is sent at its first look (REQUEST None); a load is watched first, so a
/// change between the look and the wait wakes it.
fn look(host: &mut dyn BrowserHost, (page, call): &Ask, request: Option<Ticket>) -> Found {
    let Some((method, params)) = call else {
        let ticket = match host.watch(*page) { Ok(ticket) => ticket, Err(e) => return Found::Failed(e) };
        return match host.settled(*page) {
            Ok(false) => Found::Pending((ticket.id, ticket.ready)),
            settled => {
                host.unwatch(ticket.id);
                settled.map_or_else(Found::Failed, |_| Found::Settled)
            }
        };
    };
    let ticket = match request {
        Some(ticket) => ticket,
        None => match host.call(*page, method, params) { Ok(ticket) => (ticket.id, ticket.ready), Err(e) => return Found::Failed(e) },
    };
    match host.take_reply(ticket.0) {
        Some(Ok(json)) => Found::Json(json),
        Some(Err(message)) => Found::Failed(message),
        None => Found::Pending(ticket),
    }
}

/// Retire ASK's TICKET: a call's request given up (CANCEL), its late reply
/// dropped, or a load's watch ended.
fn retire(vm: &mut Vm, (_, call): &Ask, id: u64, cancel: bool) {
    let _ = vm.with_browser_host(|host| if call.is_none() { host.unwatch(id) } else if cancel { host.cancel(id) });
}

/// A look, and what the wait does after it: the outcome, or the ticket to
/// wait on and whether a press ends the wait. A quit or the deadline
/// passed gives the request up.
fn step(vm: &mut Vm, ask: &Ask, request: Option<Ticket>, deadline: Option<std::time::Instant>) -> std::result::Result<(Ticket, bool), crate::prim::Out> {
    let found = vm.with_browser_host(|host| look(host, ask, request)).unwrap_or_else(Found::Failed);
    let ticket = match found {
        Found::Json(json) => {
            let multibyte = !json.is_ascii();
            return Err(Ok(Leaf::new(vm).make_string(json.into_bytes(), multibyte)));
        }
        Found::Settled => return Err(state(vm, ask.0)),
        Found::Failed(message) => return Err(Err(Fault::Error(message))),
        Found::Pending(ticket) => ticket,
    };
    if let Err(fault) = vm.quit_fault() {
        retire(vm, ask, ticket.0, true);
        return Err(Err(fault));
    }
    if deadline.is_some_and(|end| end <= crate::host::monotonic()) {
        retire(vm, ask, ticket.0, true);
        return Err(Err(Fault::Error("Timed out waiting for the browser".into())));
    }
    // A press ends the wait only where a quit can be taken: outside
    // `inhibit-quit`, while the evaluator is busy (else it would spin).
    let [_, inhibit, _] = vm.quit_variables();
    Ok((ticket, inhibit == Value::NIL && vm.native_quit_reached()))
}

/// PAGE's state plist.
fn state(vm: &mut Vm, page: u64) -> crate::prim::Out {
    let state = vm.with_browser_host(|host| host.page_state(page)).map_err(Fault::Error)?.map_err(Fault::Error)?;
    Ok(Leaf::new(vm).browser_state_plist(&state))
}

/// The wait of a call whose arguments are CALL's: a `DevTools` call when
/// DEVTOOLS, else a load wait. Whether it signalled.
fn wait(call: ReadCall<'_, '_, '_, '_>, devtools: bool) -> bool {
    let ReadCall { m, mut gc, start, argc, out } = call;
    let asked = m.leaf(((start, argc), devtools, out), |vm, (place, devtools, out)| ask(vm, place, devtools).map_err(|f| land(vm, out, Err(f))));
    let (ask, deadline) = match asked {
        Ok(asked) => asked,
        Err(signalled) => return signalled,
    };
    let mut request = None;
    loop {
        let stepped = m.leaf((&ask, request.take(), deadline, out), |vm, (ask, request, deadline, out)| {
            step(vm, ask, request, deadline).map_err(|outcome| land(vm, out, outcome))
        });
        let (ticket, quittable) = match stepped {
            Ok(next) => next,
            Err(signalled) => return signalled,
        };
        let left = deadline.map(|end| end.saturating_duration_since(crate::host::monotonic()));
        let quit = if quittable { Quit::Due } else { Quit::Never };
        let record = WaitRecord::child(vec![(ticket.1.as_raw_fd(), libc::POLLIN)], left, quit, quittable).at("browser");
        if let Err(errno) = block(m, gc.by_ref(), &record) {
            return m.leaf((&ask, ticket.0, errno, out), |vm, (ask, id, errno, out)| {
                retire(vm, ask, id, true);
                let fault = Leaf::new(vm).file_errno("Waiting for the browser", &std::io::Error::from_raw_os_error(errno));
                land(vm, out, Err(fault))
            });
        }
        // A call waits on its request again; a load watches afresh.
        if ask.1.is_some() {
            request = Some(ticket);
        } else {
            m.leaf((&ask, ticket.0), |vm, (ask, id)| retire(vm, ask, id, false));
        }
    }
}

/// `romacs-browser--call` ID METHOD PARAMS-JSON &optional TIMEOUT.
pub(crate) fn browser_call(call: ReadCall<'_, '_, '_, '_>) -> bool { wait(call, true) }

/// `romacs-browser--wait` ID &optional TIMEOUT.
pub(crate) fn browser_wait(call: ReadCall<'_, '_, '_, '_>) -> bool { wait(call, false) }
