//! Document views' events as Lisp reads them (lisp/documents/documents.el):
//! the special event `(romacs-document ID TYPE PLIST)`, which
//! `special-event-map` runs at once, as a model's.
use crate::{Result, Value, Vm, data};
use romacs_display_protocol::document::{DocumentEvent, PageRect};

impl Vm {
    /// The render thread's EVENT about view ID as the special event Lisp
    /// reads: `(romacs-document ID TYPE PLIST)`.
    pub(crate) fn document_event_value(&mut self, id: u32, event: &DocumentEvent) -> Value {
        let kind = self.intern("romacs-document");
        let id = natural(id);
        let ty = self.intern(event.kind());
        let plist = self.document_event_plist(event);
        self.list_value(&[kind, id, ty, plist])
    }

    fn document_event_plist(&mut self, event: &DocumentEvent) -> Value {
        let mut items: Vec<(&str, Value)> = vec![];
        match event {
            DocumentEvent::Ready { pages } => items.push((":pages", natural(*pages))),
            DocumentEvent::Failed { error, password } => {
                items.push((":error", self.document_text(error)));
                items.push((":password", if *password { Value::TRUE } else { Value::NIL }));
            }
            DocumentEvent::Moved(place) => {
                items.push((":page", natural(place.page)));
                items.push((":top", self.allocate_object(data::Object::Float(f64::from(place.top)))));
                items.push((":scale", self.allocate_object(data::Object::Float(f64::from(place.scale)))));
            }
            DocumentEvent::Link { page, y, uri } => {
                items.push((":page", page.map_or(Value::NIL, natural)));
                items.push((":y", y.map_or(Value::NIL, |y| self.allocate_object(data::Object::Float(f64::from(y))))));
                items.push((":uri", uri.as_deref().map_or(Value::NIL, |uri| self.document_text(uri))));
            }
            DocumentEvent::Selected { page, text, rects } => {
                items.push((":page", natural(*page)));
                items.push((":text", self.document_text(text)));
                items.push((":rects", self.document_rects(rects)));
            }
        }
        let flat: Vec<Value> = items.into_iter().flat_map(|(key, value)| [self.intern(key), value]).collect();
        self.list_value(&flat)
    }

    fn document_text(&mut self, text: &str) -> Value {
        self.make_lisp_string(text.as_bytes().to_vec(), !text.is_ascii())
    }

    /// RECTS as a list of (X0 Y0 X1 Y1) lists of floats.
    pub(crate) fn document_rects(&mut self, rects: &[PageRect]) -> Value {
        let lists: Vec<Value> = rects.iter().map(|rect| {
            let numbers: Vec<Value> = rect.iter().map(|&n| self.allocate_object(data::Object::Float(f64::from(n)))).collect();
            self.list_value(&numbers)
        }).collect();
        self.list_value(&lists)
    }

    /// Run the render thread's EVENT about view ID as the special event it
    /// is, between commands, as [`Vm::run_model_event`] does a model's.
    ///
    /// # Errors
    /// What the binding signalled, or a quit.
    pub fn run_document_event(&mut self, id: u32, event: &DocumentEvent) -> Result<()> {
        let value = self.document_event_value(id, event);
        // REENTRY(call_prepared_source_raw, clean): the event list is only the call's argument; its value is discarded, and nothing heap from before it is used after
        self.call_prepared_source_raw("(lambda (event) (romacs--run-special-event event))", &[value])?;
        Ok(())
    }
}

fn natural(n: u32) -> Value {
    // Every u32 fits in a 62-bit fixnum.
    Value::fixnum(i64::from(n)).unwrap_or(Value::NIL)
}
