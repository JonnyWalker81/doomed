//! Document views and the document engine (Romacs only), over
//! `prim/leaf/document.rs`. lisp/documents/documents.el is what uses them.
use super::Value;
use romacs_display_protocol::document::DocumentChange;

// Show the document in PATH, opened with PASSWORD (nil for none), in a new
// view WIDTH x HEIGHT logical pixels: the view's surface id, shown by a
// `(surface :id ID :width W :height H)' display spec and freed by
// `romacs-surface-destroy'.  It opens asynchronously: its events come as
// `(romacs-document ID TYPE PLIST)' special events.
defsubr! { name = "romacs-document--create", gnu = "romacs:documents", effect = Global,
fn romacs_document_create(cx, path: Value, password: Value, width: Value, height: Value) { cx.document_create(path, password, width, height) }}

// Scroll view ID by LINES lines and PAGES windowfuls (negative up), smoothly.
defsubr! { name = "romacs-document--scroll", gnu = "romacs:documents", effect = Global,
fn romacs_document_scroll(cx, id: Value, lines: Value, pages: Value) { cx.document_scroll(id, lines, pages) }}

// Show PAGE in view ID with point Y of it (nil: the page's top) at the top,
// or a third of the way down when CENTER.
defsubr! { name = "romacs-document--goto", gnu = "romacs:documents", effect = Global,
fn romacs_document_goto(cx, id: Value, page: Value, y: Value, center: Value) { cx.document_goto(id, page, y, center) }}

// Show view ID's pages to fit FIT: `width', `page', or a scale in logical
// pixels per point.
defsubr! { name = "romacs-document--fit", gnu = "romacs:documents", effect = Global,
fn romacs_document_fit(cx, id: Value, fit: Value) { cx.document_fit(id, fit) }}

// Zoom view ID by FACTOR.
defsubr! { name = "romacs-document--zoom", gnu = "romacs:documents", effect = Global,
fn romacs_document_zoom(cx, id: Value, factor: Value) { cx.document_zoom(id, factor) }}

// Show view ID's pages inverted when FLAG.
defsubr! { name = "romacs-document--invert", gnu = "romacs:documents", effect = Global,
fn romacs_document_invert(cx, id: Value, flag: Value) { cx.document_update(id, DocumentChange::Invert(flag != Value::NIL)) }}

// Tint view ID's MARKS, each (PAGE (X0 Y0 X1 Y1) (R G B A)), replacing its others.
defsubr! { name = "romacs-document--marks", gnu = "romacs:documents", effect = Global,
fn romacs_document_marks(cx, id: Value, marks: Value) { cx.document_marks(id, marks) }}

// Make view ID WIDTH x HEIGHT logical pixels.
defsubr! { name = "romacs-document--resize", gnu = "romacs:documents", effect = Global,
fn romacs_document_resize(cx, id: Value, width: Value, height: Value) { cx.document_resize(id, width, height) }}

// Show view ID's pages on COLOR, (R G B) in 0..1.
defsubr! { name = "romacs-document--background", gnu = "romacs:documents", effect = Global,
fn romacs_document_background(cx, id: Value, color: Value) { cx.document_background(id, color) }}

// Drop view ID's text selection.
defsubr! { name = "romacs-document--unselect", gnu = "romacs:documents", effect = Global,
fn romacs_document_unselect(cx, id: Value) { cx.document_update(id, DocumentChange::Unselect) }}

// Ask the document engine QUERY about the document in PATH (PASSWORD nil
// for none), without showing it.  QUERY and its answer: (info) gives
// (:pages N :title TITLE); (labels) every page's label; (outline) the
// headings, each (:level N :title TITLE :page PAGE); (text PAGE) its text;
// (links PAGE) each ((X0 Y0 X1 Y1) :page N :y Y) or (RECT :uri URI);
// (search FIRST LAST TEXT) each (PAGE RECT HIT) where TEXT is, any case,
// one per line a hit covers, HIT counting hits from 0; (select PAGE X0 Y0
// X1 Y1) (:text TEXT :rects RECTS); (picture PAGE WIDTH FILE [RECT])
// writes a PNG of the page or of RECT of it, (:width W :height H :area
// RECT); (words PAGE [RECT]) (:words WORDS :lines LINES), each (TEXT RECT),
// the words centred in RECT and the same joined into lines.  A RECT is
// (X0 Y0 X1 Y1), points from the page's top left; pages from 1.  Signals
// `document-error'.
defsubr! { name = "romacs-document-query", gnu = "romacs:documents", effect = Global,
fn romacs_document_query(cx, path: Value, password: Value, query: Value) { cx.document_query(path, password, query) }}
