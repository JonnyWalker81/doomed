//! Ordinary data calls. No allocation here is a collector safepoint: transient
//! Values live only inside this synchronous call; returned graphs use the
//! existing traced cons/object arenas and the caller's register roots.
use super::*;
#[path = "print_options.rs"]
mod print_options;
use print_options::PrintOption;

impl Vm {
    pub(super) fn eval_data_primitive(
        &mut self,
        p: Primitive,
        start: usize,
        n: usize,
    ) -> Result<Value> {
        use Primitive::*;
        match p {
            DeepEqual => {
                if n != 2 {
                    return Err("wrong primitive arity".into());
                }
                // Polled only inside its own call target's scope.
                let (a, b) = (self.mutator.stack[start], self.mutator.stack[start + 1]);
                let equal = if self.mutator.native_quit { self.equal_primitive(a, b)? } else { self.equal_text(a, b)? };
                Ok(if equal { Value::TRUE } else { Value::NIL })
            }
            Min => self.min_max::<false>(start, n, std::cmp::Ordering::Less),
            Append => self.append_values::<false>(start, n),
            _ => unreachable!("eval data dispatch"),
        }
    }

    /// `append` of the N arguments at START. Past a chunk, polled per chunk
    /// of each argument's walk and of the build (`Vm::kernel_poll`, SCOPED
    /// from its engine target).
    pub(super) fn append_values<const SCOPED: bool>(&mut self, start: usize, n: usize) -> Result<Value> {
        if n == 0 {
            return Ok(Value::NIL);
        }
        let mut prefix = Vec::new();
        for i in 0..n - 1 {
            let v = self.mutator.stack[start + i];
            if self.str_view(v).is_some() {
                self.append_string_codes::<SCOPED>(v, &mut prefix)?;
            } else {
                match self.object_if(v) {
                    Some(data::Object::Vector(values)) => prefix.extend_from_slice(values),
                    Some(data::Object::BoolVector(bits)) => {
                        // Its bits a chunk at a time, polled between:
                        // nothing is made from them yet.
                        let len = bits.len;
                        for start in (0..len).step_by(KERNEL_CHUNK) {
                            if start > 0 { self.kernel_poll::<SCOPED>()?; }
                            let Some(data::Object::BoolVector(bits)) = self.object_if(v) else { unreachable!("a bool-vector stays one") };
                            prefix.extend((start..(start + KERNEL_CHUNK).min(len))
                                .map(|i| if bits.get(i) == Some(true) { Value::TRUE } else { Value::NIL }));
                        }
                    }
                    _ => self.push_list_values::<SCOPED>(v, &mut prefix)?,
                }
            }
        }
        // The new list is the caller's only once it returns: a quit
        // between chunks drops it. One chunk polls not at all.
        let mut tail = self.mutator.stack[start + n - 1];
        for (i, chunk) in prefix.rchunks(KERNEL_CHUNK).enumerate() {
            if i > 0 { self.kernel_poll::<SCOPED>()?; }
            for &value in chunk.iter().rev() {
                tail = self.alloc_cons(value, tail);
            }
        }
        Ok(tail)
    }

    /// STRING's characters as fixnums, pushed onto PREFIX a part at a time,
    /// the quit probe asked between parts. Stopped, the poll quits, or, with
    /// nothing to quit for after all, the string's codes are taken again
    /// unpolled: nothing is made from them yet.
    fn append_string_codes<const SCOPED: bool>(&mut self, string: Value, prefix: &mut Vec<Value>) -> Result<()> {
        let before = prefix.len();
        let stopped = {
            let text = self.str_view(string).ok_or("string required")?;
            let mut stopped = false;
            for (n, part) in text.char_parts(KERNEL_CHUNK).enumerate() {
                if n > 0 && self.kernel_stop_due::<SCOPED>() { stopped = true; break; }
                for c in part { prefix.push(Value::integer(i64::from(c))?); }
            }
            stopped
        };
        if stopped {
            self.kernel_poll::<SCOPED>()?;
            prefix.truncate(before);
            let text = self.str_view(string).ok_or("string required")?;
            for c in text.chars() { prefix.push(Value::integer(i64::from(c))?); }
        }
        Ok(())
    }

    /// VALUE printed for a caller that cannot call Lisp: an unreadable
    /// object met while `print-unreadable-function' is set is an error.
    pub(super) fn print_render(&mut self, value: Value, quoted: bool, overrides: Value, buffer_output: bool) -> Result<String> {
        let unreadable = if self.print_unreadable_function()? == Value::NIL { Unreadable::Ignored } else { Unreadable::Refused };
        let target = if buffer_output { PrintTarget::Buffer } else { PrintTarget::Stream };
        self.print_render_as(value, quoted, overrides, target, unreadable).map(|(text, _)| text)
    }

    /// `print-unreadable-function', nil when unbound.
    pub(crate) fn print_unreadable_function(&mut self) -> Result<Value> {
        let slot = self.known_slot(Known::PrintUnreadableFunction);
        Ok(Some(self.variable_value(slot)?).filter(|&v| v != Value::UNBOUND).unwrap_or(Value::NIL))
    }

    /// The unreadable objects VALUE's print meets, in order: the calls of
    /// `print-unreadable-function' print.c's print_vectorlike_unreadable
    /// would make. The print's number-table state is left as it was.
    pub(crate) fn print_unreadables(&mut self, value: Value, quoted: bool, overrides: Value, target: PrintTarget) -> Result<Vec<Value>> {
        let index = self.print_number_index;
        let met = self.print_render_as(value, quoted, overrides, target, Unreadable::Met(Default::default()));
        self.print_number_index = index;
        match met?.1 { Unreadable::Met(objects) => Ok(objects.into_inner()), _ => unreachable!("the print keeps its mode") }
    }

    /// VALUE printed, each unreadable object it meets taking the next of
    /// ANSWERS, the values of `print-unreadable-function' for the objects
    /// [`Self::print_unreadables'] listed: nil prints the object as usual,
    /// a string prints as `princ' would, and anything else prints nothing.
    pub(crate) fn print_render_answered(&mut self, value: Value, quoted: bool, overrides: Value, target: PrintTarget, answers: Vec<Value>) -> Result<String> {
        let unreadable = Unreadable::Answered(answers, Default::default());
        self.print_render_as(value, quoted, overrides, target, unreadable).map(|(text, _)| text)
    }

    fn print_options(&mut self, unreadable: Unreadable) -> Result<PrintOptions> {
        for known in [Known::FloatOutputFormat, Known::PrintIntegersAsCharacters, Known::PrintCharsetTextProperty] {
            let slot = self.known_slot(known);
            let v = self.variable_value(slot)?;
            // Text properties print unpruned, which is GNU's `t'.
            let supported = v == Value::UNBOUND || v == Value::NIL || (known == Known::PrintCharsetTextProperty && v == Value::TRUE);
            if !supported { return Err(format!("printing {} is not supported", self.symbol_names[slot])); }
        }
        let mut options = PrintOptions { unreadable, ..PrintOptions::default() };
        for (option, known) in PrintOption::VARIABLES {
            let slot = self.known_slot(known);
            let v = self.variable_value(slot)?;
            if v != Value::UNBOUND { options.set(option, v); }
        }
        Ok(options)
    }

    fn print_render_as(&mut self, value: Value, quoted: bool, overrides: Value, target: PrintTarget, unreadable: Unreadable) -> Result<(String, Unreadable)> {
        let mut options = self.print_options(unreadable)?;
        let continuous = self.known_slot(Known::PrintContinuousNumbering);
        let mut continuous = !matches!(self.variable_value(continuous)?, Value::NIL | Value::UNBOUND);
        // An overriding number table is bound for this call only, as
        // print_bind_overrides binds it; `t' binds every default.
        let mut bound_table = None;
        let settings = if overrides == Value::TRUE { vec![overrides] } else { self.list_values(overrides)? };
        for setting in settings {
            if setting == Value::TRUE {
                let unreadable = std::mem::replace(&mut options.unreadable, Unreadable::Ignored);
                (options, continuous, bound_table) = (PrintOptions { unreadable, ..PrintOptions::default() }, false, Some(Value::NIL));
                continue;
            }
            let (key, v) = self.cons_pair(setting)?;
            let key = key.index_if(7).and_then(|n| n.checked_sub(1)).and_then(|n| self.symbol_names.get(n)).ok_or("symbol required")?.clone();
            match key.as_str() {
                "continuous-numbering" => continuous = v != Value::NIL,
                "number-table" => bound_table = Some(v),
                // Its calls are made before the print (prims/printing.rs).
                "unreadable-function" | "unreadeable-function" => {}
                _ if let Some(option) = PrintOption::named(&key) => options.set(option, v),
                _ => return Err("unsupported printing override".into()),
            }
        }
        // print_prepare: a multibyte buffer escapes raw bytes.
        if target == PrintTarget::Buffer { options.nonascii = true; }
        options.target = target;
        // print.c print: the number table and its index survive between
        // calls only while print-continuous-numbering and the table are set.
        let table_slot = self.known_slot(Known::PrintNumberTable);
        let mut table = match bound_table { Some(table) => table, None => self.variable_value(table_slot)? };
        if !continuous || matches!(table, Value::NIL | Value::UNBOUND) {
            self.print_number_index = 0;
            table = Value::NIL;
            if bound_table.is_none() { self.set_print_number_table(table_slot, table)?; }
        }
        if !options.circle { return Ok((self.print_object(value, quoted, &options, 0)?, options.unreadable)); }
        let index = self.print_number_index;
        self.print_preprocess(value, quoted, &mut options, continuous, table)?;
        let printed = self.print_object(value, quoted, &options, 0);
        // A render stopped for a quit poll returned no text, so it publishes
        // none of its labels: the numbering is as it was, for the render that
        // follows or for none.
        if printed.as_ref().is_err_and(|error| error == PRINT_STOPPED) {
            self.print_number_index = index;
            return Err(PRINT_STOPPED.into());
        }
        // Listing the unreadable objects is not the print itself.
        if !matches!(options.unreadable, Unreadable::Met(_)) {
            let slot = if bound_table.is_none() { Some(table_slot) } else { None };
            self.publish_print_number_table(slot, table, options.graph.get_mut(), false)?;
        }
        Ok((printed?, options.unreadable))
    }

    /// Fprint_preprocess: under print-circle, fill print-number-table with
    /// OBJECT's circle candidates, keeping those seen once as t, for
    /// cl-print's own printing.
    pub(super) fn print_preprocess_only(&mut self, object: Value) -> Result<()> {
        let mut options = PrintOptions::default();
        for (option, known) in [(PrintOption::Circle, Known::PrintCircle), (PrintOption::Gensym, Known::PrintGensym)] {
            let slot = self.known_slot(known);
            let v = self.variable_value(slot)?;
            if v != Value::UNBOUND { options.set(option, v); }
        }
        if !options.circle { return Ok(()); }
        self.print_number_index = 0;
        let slot = self.known_slot(Known::PrintNumberTable);
        let table = self.variable_value(slot)?;
        let continuous = self.known_slot(Known::PrintContinuousNumbering);
        let continuous = !matches!(self.variable_value(continuous)?, Value::NIL | Value::UNBOUND);
        self.print_preprocess(object, true, &mut options, continuous, table)?;
        self.publish_print_number_table(Some(slot), table, options.graph.get_mut(), true)
    }

    /// print_string for princ of a plain string to TARGET, a multibyte
    /// buffer or the stream: the printer's own escaping (octal under
    /// NONASCII), without print's numbering state.
    pub(super) fn print_plain_string(&self, value: Value, target: PrintTarget, nonascii: bool) -> Result<String> {
        let options = PrintOptions { nonascii: nonascii || target == PrintTarget::Buffer, target, ..PrintOptions::default() };
        self.print_body(value, false, &options, 0)
    }

    /// GNU print_preprocess: mark each circle candidate in OBJECT's
    /// traversal order, numbering one when it is reached a second time.
    fn print_preprocess(&mut self, value: Value, quoted: bool, options: &mut PrintOptions, continuous: bool, table: Value) -> Result<()> {
        use char_table::CharTableSlot;
        let gensym = options.gensym;
        let graph = options.graph.get_mut();
        if let Some(data::Object::HashTable(t)) = self.object_if(table) {
            for (_, key, mark) in t.entries() {
                let mark = if mark == Value::TRUE { CircleMark::Once }
                    else if let Some(n) = mark.integer_value() { if n < 0 { CircleMark::Pending(-n) } else { CircleMark::Printed(n) } }
                    else if mark == Value::NIL { continue }
                    else { CircleMark::Other(mark) };
                // print_object consults the table only for candidates.
                if self.circle_candidate(key, gensym) { graph.marks.insert((0, key.0), mark); }
            }
        }
        let mut pending = vec![CharTableSlot::value(value)];
        // Polled as the print is (`PRINT_STOPPED`, its caller polling and
        // printing again), the numbering it advanced given back.
        let (index, mut objects) = (self.print_number_index, 0u32);
        while let Some(slot) = pending.pop() {
            objects = objects.wrapping_add(1);
            if objects.is_multiple_of(PRINT_POLL) && self.native_stop_due() {
                self.print_number_index = index;
                return Err(PRINT_STOPPED.into());
            }
            let v = match slot {
                CharTableSlot::Node(node) => {
                    let key = (1, char_table::char_table_node_id(&node) as u64);
                    match graph.marks.get(&key) {
                        None => {
                            graph.marks.insert(key, CircleMark::Once);
                            pending.extend(node.slots().iter().rev().cloned());
                        }
                        Some(CircleMark::Once) => {
                            self.print_number_index += 1;
                            graph.marks.insert(key, CircleMark::Pending(self.print_number_index as i64));
                        }
                        Some(_) => {}
                    }
                    continue;
                }
                CharTableSlot::Value(v) => v.get(),
            };
            if let Some(data::Object::SubCharTable(node)) = self.object_if(v) {
                pending.push(CharTableSlot::Node(std::sync::Arc::clone(node)));
                continue;
            }
            if !self.circle_candidate(v, gensym) { continue; }
            let key = (0, v.0);
            let mark = graph.marks.get(&key).copied();
            // A gensym under continuous numbering is always numbered, for
            // bytecomp's byte-compile-output-docform.
            if mark.is_some() || (continuous && v.tag() == 7) {
                if matches!(mark, None | Some(CircleMark::Once)) || matches!(mark, Some(CircleMark::Other(m)) if m.tag() == 7) {
                    if mark.is_none() { graph.inserted.push(v); }
                    self.print_number_index += 1;
                    graph.marks.insert(key, CircleMark::Pending(self.print_number_index as i64));
                }
                continue;
            }
            graph.marks.insert(key, CircleMark::Once);
            graph.inserted.push(v);
            self.push_print_children(v, quoted, &mut pending)?;
        }
        // Objects seen once never take a label.
        graph.marks.retain(|_, mark| *mark != CircleMark::Once);
        Ok(())
    }

    fn push_print_children(&self, v: Value, quoted: bool, pending: &mut Vec<char_table::CharTableSlot>) -> Result<()> {
        use char_table::CharTableSlot;
        // The stack pops children left to right, as print.c's does.
        if v.tag() == 3 { let (a, d) = self.cons_pair(v)?; pending.extend([CharTableSlot::value(d), CharTableSlot::value(a)]); }
        else if let Some(data::Object::Vector(v) | data::Object::Record(v)) = self.object_if(v) { pending.extend(v.iter().rev().copied().map(CharTableSlot::value)); }
        else if let Some(data::Object::CharTable(t)) = self.object_if(v) {
            pending.extend(t.print_slots().into_iter().rev());
        }
        else if let Some(data::Object::HashTable(t)) = self.object_if(v) {
            let entries: Vec<Value> = t.entries().flat_map(|(_, k, v)| [k, v]).collect();
            pending.extend(entries.into_iter().rev().map(CharTableSlot::value));
        }
        else if quoted {
            for (_, _, properties) in self.print_string_properties(v).into_iter().rev() {
                pending.extend(properties.into_iter().rev().map(|(_, value)| CharTableSlot::value(value)));
            }
        }
        Ok(())
    }

    /// print_circle_candidate_p: conses, nonempty strings and arrays, and
    /// under print-gensym uninterned symbols.
    fn circle_candidate(&self, v: Value, gensym: bool) -> bool {
        v.tag() == 3
            || (gensym && self.printed_as_gensym(v) && self.in_no_obarray(v.payload() as usize - 1))
            || matches!(self.object_if(v), Some(data::Object::Record(_) | data::Object::CharTable(_) | data::Object::HashTable(_)))
            || matches!(self.object_if(v), Some(data::Object::Vector(v)) if !v.is_empty())
            || self.str_view(v).is_some_and(|s| !s.bytes().is_empty())
    }

    /// Store the marks in print-number-table as print.c does: entries keep
    /// the insertion order of the traversal, and objects seen once are
    /// removed, unless KEEP_ONCE. Sub-char-tables have no Lisp key and stay
    /// private. A new table goes to the variable's SLOT; without one (an
    /// overriding binding) nothing outlives the call to see it.
    fn publish_print_number_table(&mut self, slot: Option<usize>, mut table: Value, graph: &PrintGraph, keep_once: bool) -> Result<()> {
        if !matches!(self.object_if(table), Some(data::Object::HashTable(_))) {
            let Some(slot) = slot.filter(|_| !graph.inserted.is_empty()) else { return Ok(()) };
            table = self.allocate_object(data::Object::HashTable(Box::new(hash::HashTable::new(hash::Test::Eq, hash::Weakness::None, 0))));
            self.set_print_number_table(slot, table)?;
        }
        for &key in &graph.inserted { self.declaration_hash_put(table, key, Value::TRUE)?; }
        let Some(data::Object::HashTable(t)) = self.object_if(table) else { unreachable!() };
        let entries: Vec<(Value, Value)> = t.entries().map(|(_, key, mark)| (key, mark)).collect();
        for (key, mark) in entries {
            match graph.marks.get(&(0, key.0)) {
                Some(CircleMark::Pending(n)) => self.declaration_hash_put(table, key, Value::integer(-n)?)?,
                Some(CircleMark::Printed(n)) => self.declaration_hash_put(table, key, Value::integer(*n)?)?,
                Some(CircleMark::Other(_)) => {}
                Some(CircleMark::Once) | None => if mark == Value::TRUE && !keep_once { self.declaration_hash_remove(table, key)? },
            }
        }
        Ok(())
    }

    /// print.c assigns Vprint_number_table directly, without watchers.
    fn set_print_number_table(&mut self, slot: usize, value: Value) -> Result<()> {
        let base = self.indirect_variable(slot);
        match self.binding(base, true)? {
            crate::variable_runtime::Binding::Local(local) => if self.local_value(local) != value { self.store_local(local.buffer, base, Ok(local.at), crate::variable_runtime::LocalStore::Set(value)) },
            crate::variable_runtime::Binding::Default => if self.var(base) != value { self.set_var(base, value) },
        }
        Ok(())
    }

    fn print_char_table_slots(&self, prefix: &str, slots: &[char_table::CharTableSlot], quoted: bool, options: &PrintOptions, depth: usize) -> Result<String> {
        use char_table::CharTableSlot;
        if depth > 100 { return Err("print nesting limit exceeded".into()); }
        let limit = if prefix == "#^^" { options.length.map(|n| n.saturating_sub(1).saturating_add(2)) } else { options.length };
        let n = limit.unwrap_or(slots.len()).min(slots.len());
        let mut parts = Vec::with_capacity(n);
        for slot in &slots[..n] {
            parts.push(match slot {
                CharTableSlot::Value(v) => self.print_object(v.get(), quoted, options, depth + 1)?,
                CharTableSlot::Node(node) => {
                    let key = (1, char_table::char_table_node_id(node) as u64);
                    let label = options.graph.borrow_mut().label(key);
                    let prefix = match label {
                        Label::Refer(id) => { parts.push(format!("#{id}#")); continue; }
                        Label::Define(id) => format!("#{id}="),
                        Label::Plain | Label::Text(_) => String::new(),
                    };
                    prefix + &self.print_sub_char_table_body(node, quoted, options, depth + 1)?
                }
            });
        }
        if n < slots.len() { parts.push("...".into()); }
        Ok(format!("{prefix}[{}]", parts.join(" ")))
    }

    fn print_sub_char_table_body(&self, node: &char_table::CharTableNodeHandle, quoted: bool, options: &PrintOptions, depth: usize) -> Result<String> {
        let slots = {
            let mut slots = vec![char_table::CharTableSlot::value(Value::integer(node.depth() as i64)?),
                char_table::CharTableSlot::value(Value::integer(node.min_char() as i64)?)];
            slots.extend(node.slots().iter().cloned());
            slots
        };
        self.print_char_table_slots("#^^", &slots, quoted, options, depth)
    }

    // Properties use byte coordinates; printed intervals use Lisp characters.
    // This snapshot copies keys and Values without allocating Lisp data.
    fn print_string_properties(&self, value: Value) -> Vec<(usize, usize, Vec<(crate::properties::Key, Value)>)> {
        let Some(data::Object::String(s) | data::Object::RawString(s)) = self.object_if(value) else { return Vec::new(); };
        if s.properties.is_empty() { return Vec::new(); }
        let offsets: Vec<_> = (0..=s.len()).map(|i| s.byte_offset(coordinates::CharOffset(i)).unwrap()).collect();
        let mut runs = Vec::new();
        for (range, set) in s.properties.runs().iter(0..s.bytes().len()) {
            if set.is_empty() { continue; }
            let start = offsets.partition_point(|&b| b < range.start);
            let end = offsets.partition_point(|&b| b < range.end).max(start + 1).min(s.len());
            let properties = set.props().iter().map(|p| (crate::store_val::key_from_store(p.key), self.store_pool.resolve(&p.value))).collect();
            runs.push((start, end, properties));
        }
        runs
    }

    /// A symbol print-gensym marks with `#:': one not interned in the
    /// initial obarray.
    fn printed_as_gensym(&self, value: Value) -> bool {
        value.index_if(7).and_then(|n| n.checked_sub(1))
            .is_some_and(|slot| self.symbol_names.get(slot).is_some_and(|name| self.names.get(name) != Some(&slot)))
    }

    fn print_object(&self, value: Value, quoted: bool, options: &PrintOptions, depth: usize) -> Result<String> {
        let objects = options.objects.get().wrapping_add(1);
        options.objects.set(objects);
        if objects.is_multiple_of(PRINT_POLL) && self.native_stop_due() { return Err(PRINT_STOPPED.into()); }
        let key = match self.object_if(value) {
            Some(data::Object::SubCharTable(node)) => (1, char_table::char_table_node_id(node) as u64),
            _ => (0, value.0),
        };
        let container = value.tag() == 3 || matches!(self.object_if(value),
            Some(data::Object::Vector(_) | data::Object::Record(_) | data::Object::HashTable(_)));
        let prefix = {
            let mut graph = options.graph.borrow_mut();
            if graph.nesting + graph.quotes >= 100 { return Err("print nesting limit exceeded".into()); }
            if !options.circle && container && let Some(depth) = graph.path.iter().position(|&p| p == value.0) {
                return Ok(format!("#{depth}"));
            }
            match graph.label(key) {
                Label::Refer(id) => return Ok(format!("#{id}#")),
                Label::Define(id) => format!("#{id}="),
                // A caller's string entry prints in place of the object.
                Label::Text(text) if self.str_view(text).is_some() => {
                    drop(graph);
                    return self.print_body(text, false, options, depth);
                }
                Label::Plain | Label::Text(_) => String::new(),
            }
        };
        {
            let mut graph = options.graph.borrow_mut();
            graph.nesting += 1;
            graph.path.push(value.0);
        }
        let body = self.print_body(value, quoted, options, depth);
        {
            let mut graph = options.graph.borrow_mut();
            graph.nesting -= 1;
            graph.path.pop();
        }
        body.map(|body| prefix + &body)
    }

    fn print_string_text(&self, view: lstring::StrView<'_>, quoted: bool, options: &PrintOptions) -> Result<String> {
        use std::fmt::Write;
        let mut out = if quoted { String::from("\"") } else { String::new() };
        let mut codes = view.chars().peekable();
        let mut hex = false;
        // Only an octal escape needs the next code, even across a poll.
        for start in (0..view.len()).step_by(KERNEL_CHUNK) {
            if start != 0 && self.native_stop_due() { return Err(PRINT_STOPPED.into()); }
            for _ in 0..KERNEL_CHUNK {
                let Some(code) = codes.next() else { break };
                // print.c: a unibyte string's raw byte is an octal escape
                // under print-escape-nonascii, else its raw-byte character;
                // princ to a function passes the byte itself (print_string_1).
                let raw = !view.is_multibyte() && code >= 128 && (quoted || options.target != PrintTarget::Callback);
                if code > lstring::MAX_5_BYTE_CHAR || (raw && options.nonascii) {
                    let byte = if code > lstring::MAX_5_BYTE_CHAR { code - lstring::BYTE8_OFFSET } else { code };
                    write!(out, "\\{byte:03o}").unwrap();
                    hex = false;
                } else if raw {
                    crate::symkey::push_char(&mut out, lstring::BYTE8_OFFSET + code);
                    hex = false;
                } else if quoted && options.multibyte && code >= 128 {
                    write!(out, "\\x{code:04x}").unwrap(); hex = true;
                } else if let Some(c) = char::from_u32(code) {
                    if hex && c.is_ascii_hexdigit() { out.push_str("\\ "); }
                    hex = false;
                    match c {
                        '\"' | '\\' if quoted => { out.push('\\'); out.push(c); }
                        '\n' if quoted && options.newlines => out.push_str("\\n"),
                        '\u{c}' if quoted && options.newlines => out.push_str("\\f"),
                        _ if quoted && options.controls && (code < 32 || code == 127) => {
                            let width = if code > 63 || codes.peek().is_some_and(|c| (48..=55).contains(c)) { 3 } else if code > 7 { 2 } else { 1 };
                            write!(out, "\\{code:0width$o}").unwrap();
                        }
                        // Printed text is decoded as a symbol key (symkey.rs).
                        crate::symkey::ESC => { out.push(c); out.push(c); }
                        _ => out.push(c),
                    }
                } else { return Err("not-unicode-string: printer extended character".into()); }
            }
        }
        if quoted { out.push('\"'); }
        Ok(out)
    }

    /// print.c PVEC_PROCESS: VALUE's name if it is a process, inside
    /// #<process ...> when QUOTED.
    fn printed_process(&self, value: Value, quoted: bool) -> Option<String> {
        let Some(data::Object::Process(process)) = self.object_if(value) else { return None };
        let name = crate::symkey::escape_text(&self.process_name_text(process)).into_owned();
        Some(if quoted { format!("#<process {name}>") } else { name })
    }
    fn print_body(&self, value: Value, quoted: bool, options: &PrintOptions, depth: usize) -> Result<String> {
        use std::fmt::Write;
        if depth > 100 { return Err("print nesting limit exceeded".into()); }
        if let Some(view) = self.str_view(value) {
            let properties = if quoted { self.print_string_properties(value) } else { Vec::new() };
            let mut out = self.print_string_text(view, quoted, options)?;
            if !properties.is_empty() {
                out.insert_str(0, "#(");
                for (start, end, plist) in properties {
                    let printed = if options.level.is_some_and(|n| depth as i64 + 2 > n) {
                        "...".to_owned()
                    } else {
                        let count = plist.len() * 2;
                        let limit = options.length.unwrap_or(count).min(count);
                        let mut parts = Vec::with_capacity(limit);
                        for (key, v) in plist {
                            if parts.len() >= limit { break; }
                            parts.push(self.print_object(key.symbol(), true, options, depth + 2)?);
                            if parts.len() >= limit { break; }
                            parts.push(self.print_object(v, true, options, depth + 2)?);
                        }
                        if limit < count { parts.push("...".into()); }
                        format!("({})", parts.join(" "))
                    };
                    write!(out, " {start} {end} {printed}").unwrap();
                }
                out.push(')');
            }
            return Ok(out);
        }
        if value.tag() == 3 {
            if options.level.is_some_and(|n| depth as i64 + 1 > n) { return Ok("...".into()); }
            let (car, cdr) = self.cons_pair(value)?;
            if options.quoted {
                if let Ok((arg, end)) = self.cons_pair(cdr) {
                    if end == Value::NIL {
                        // Only the interned `quote' and `function', not namesakes.
                        let interned = |name: &str| self.names.get(name).is_some_and(|&slot| car == Value::reference(slot + 1, 7));
                        let prefix = if interned("quote") { Some("'") } else if interned("function") { Some("#'") } else { None };
                        if let Some(prefix) = prefix {
                            // print.c's shorthand is tail recursion: the quoted
                            // object takes this list's depth, so it is not on
                            // the path, and a quote cycle is bounded by depth.
                            let own = {
                                let mut graph = options.graph.borrow_mut();
                                graph.nesting -= 1;
                                graph.quotes += 1;
                                graph.path.pop()
                            };
                            let printed = self.print_object(arg, quoted, options, depth);
                            let mut graph = options.graph.borrow_mut();
                            graph.nesting += 1;
                            graph.quotes -= 1;
                            graph.path.extend(own);
                            return Ok(format!("{prefix}{}", printed?));
                        }
                    }
                }
            }
            let mut parts = Vec::new();
            let mut tail = value;
            let mut seen = HashSet::default();
            while tail.tag() == 3 {
                if options.length.is_some_and(|n| parts.len() >= n) { parts.push("...".into()); return Ok(format!("({})", parts.join(" "))); }
                if !seen.insert(tail.0) { return Err("circular list printing requires print-circle".into()); }
                let (car, cdr) = self.cons_pair(tail)?;
                parts.push(self.print_object(car, quoted, options, depth + 1)?);
                tail = cdr;
                if tail.tag() == 3 && options.graph.borrow().shared((0, tail.0)) {
                    parts.push(format!(". {}", self.print_object(tail, quoted, options, depth + 1)?));
                    tail = Value::NIL;
                }
            }
            if tail != Value::NIL { parts.push(format!(". {}", self.print_object(tail, quoted, options, depth + 1)?)); }
            return Ok(format!("({})", parts.join(" ")));
        }
        if let Some(object @ (data::Object::Vector(values) | data::Object::Record(values))) = self.object_if(value) {
            let n = options.length.unwrap_or(values.len()).min(values.len());
            let mut parts = values[..n].iter().map(|&v| self.print_object(v, quoted, options, depth + 1)).collect::<Result<Vec<_>>>()?;
            if n < values.len() { parts.push("...".into()); }
            return Ok(if matches!(object, data::Object::Record(_)) {
                format!("#s({})", parts.join(" "))
            } else {
                format!("[{}]", parts.join(" "))
            });
        }
        if let Some(data::Object::HashTable(t)) = self.object_if(value) {
            let bytes = self.print_table(t, options.length, |vm, v| vm.print_object(v, quoted, options, depth + 1).map(String::into_bytes))?;
            return String::from_utf8(bytes).map_err(|e| e.to_string());
        }
        if let Some(data::Object::Float(n)) = self.object_if(value) {
            if n.is_nan() {
                return Ok(format!("{}{}.0e+NaN", if n.is_sign_negative() { "-" } else { "" }, n.to_bits() & 0x0007_ffff_ffff_ffff));
            }
        }
        if self.print_unreadable(value) {
            match &options.unreadable {
                Unreadable::Ignored => {}
                Unreadable::Met(objects) => objects.borrow_mut().push(value),
                Unreadable::Answered(answers, next) => {
                    let answer = answers.get(next.get()).copied().unwrap_or(Value::NIL);
                    next.set(next.get() + 1);
                    if self.str_view(answer).is_some() { return self.print_body(answer, false, options, depth); }
                    if answer != Value::NIL { return Ok(String::new()); }
                }
                Unreadable::Refused => return Err("VM2 print-unreadable-function from this printer is unsupported".into()),
            }
        }
        // Text from Lisp data joins output decoded as symbol keys (symkey.rs).
        if let Ok(state) = self.buffer_state(value) {
            return Ok(match &state.name {
                Some(name) if quoted => format!("#<buffer {}>", crate::symkey::escape_text(&crate::buffer::buffer_name_shown(name))),
                Some(name) => crate::symkey::escape_text(&crate::buffer::buffer_name_shown(name)).into_owned(),
                None => "#<killed buffer>".into(),
            });
        }
        if let Some(text) = self.marker_text(value, true) { return Ok(text); }
        if let Some(name) = value.index_if(7).and_then(|n| n.checked_sub(1)).and_then(|n| self.symbol_names.get(n)) {
            let prefix = if options.gensym && self.printed_as_gensym(value) { "#:" } else { "" };
            if name.is_empty() { return Ok(if prefix.is_empty() { "##" } else { prefix }.into()); }
            if !quoted { return Ok(format!("{prefix}{name}")); }
            let unsigned = name.strip_prefix(['+', '-']).unwrap_or(name);
            let numeric = unsigned.starts_with(|c: char| c.is_ascii_digit() || c == '.') && name.parse::<f64>().is_ok();
            let confusing = numeric || name.starts_with('?') || (name.starts_with('.') && !name.chars().nth(1).is_some_and(char::is_alphabetic));
            let mut text = String::from(prefix);
            for (i, c) in name.chars().enumerate() {
                if (i == 0 && confusing) || c <= ' ' || c == '\u{a0}' || "\"\\';#(),`[]".contains(c) { text.push('\\'); }
                text.push(c);
            }
            return Ok(text);
        }
        if let Some(data::Object::Obarray(table)) = self.object_if(value) {
            return Ok(format!("#<obarray n={}>", self.obarray_count(table)));
        }
        if let Some(text) = self.print_positioned(value, quoted, options, depth)? { return Ok(text); }
        if let Some(text) = self.printed_process(value, quoted) { return Ok(text); }
        if let Some(data::Object::CharTable(table)) = self.object_if(value) {
            return self.print_char_table_slots("#^", &table.print_slots(), quoted, options, depth);
        }
        if let Some(data::Object::SubCharTable(node)) = self.object_if(value) {
            return self.print_sub_char_table_body(node, quoted, options, depth);
        }
        if let Some(text) = self.print_display_object(value, options, depth)? { return Ok(text); }
        if matches!(self.object_if(value), Some(data::Object::SyntaxTable(_))) {
            return Err("printing this object representation is not supported".into());
        }
        self.display(value).map(|text| crate::symkey::escape_text(&text).into_owned())
    }

    /// print.c's `PVEC_SYMBOL_WITH_POS`, whatever `symbols-with-pos-enabled`
    /// says: `#<symbol NAME at POS>`, or NAME under `print-symbols-bare`;
    /// None for another object.
    fn print_positioned(&self, value: Value, quoted: bool, options: &PrintOptions, depth: usize) -> Result<Option<String>> {
        let Some((symbol, pos)) = self.symbol_with_pos(value) else { return Ok(None) };
        let symbol = self.print_body(symbol, quoted, options, depth)?;
        Ok(Some(if options.symbols_bare { symbol } else { format!("#<symbol {symbol} at {}>", pos.integer_value().unwrap_or_default()) }))
    }

    /// print.c's PVEC_WINDOW, PVEC_FRAME, PVEC_TERMINAL and PVEC_OVERLAY,
    /// whose names print as `princ' prints them; None for another object.
    /// A frame's pointer is its record's address, as GNU's is.
    fn print_display_object(&self, value: Value, options: &PrintOptions, depth: usize) -> Result<Option<String>> {
        let buffer_name = |buffer: Value| self.buffer_state(buffer).ok()
            .and_then(|state| state.name.as_deref()).map(|name| crate::symkey::escape_text(name).into_owned());
        Ok(Some(match self.object_if(value) {
            Some(data::Object::Window(window)) => match buffer_name(window.buffer).filter(|_| !window.dead) {
                Some(name) => format!("#<window {} on {name}>", window.id),
                None => format!("#<window {}>", window.id),
            },
            Some(data::Object::Frame(frame)) => {
                let key = self.names.get("name").map(|&slot| Value::reference(slot + 1, 7));
                let name = frame.parameters.iter().find(|(k, _)| Some(*k) == key).map_or(Value::NIL, |&(_, v)| v);
                // A string, or a young frame's symbol, prints its name.
                let name = if self.str_view(name).is_some() || name.tag() == 7 || name == Value::NIL {
                    self.print_body(name, false, options, depth)?
                } else { "*INVALID*FRAME*NAME*".into() };
                let address = &**frame as *const crate::frame::Frame as usize;
                format!("#<{}frame {name} {address:#x}>", if frame.live { "" } else { "dead " })
            }
            // The VM's one terminal is GNU's initial terminal; a deleted
            // terminal has no name.
            Some(data::Object::Terminal(terminal)) => {
                if terminal.live { "#<terminal 0 on initial_terminal>".into() } else { "#<terminal 0>".into() }
            }
            // print.c PVEC_THREAD: a thread without a name, at its address.
            Some(data::Object::Backing(b)) => format!("#<frozen-backing {} bytes>", b.len()),
            Some(data::Object::Overlay(overlay)) => match (self.overlay_positions(value)?, buffer_name(overlay.buffer)) {
                (Some((start, end)), Some(name)) => format!("#<overlay from {start} to {end} in {name}>"),
                _ => "#<overlay in no buffer>".into(),
            },
            _ => return Ok(None),
        }))
    }

    /// Whether print.c prints VALUE through print_vectorlike_unreadable:
    /// a pseudovector other than a vector, record, closure, char-table,
    /// hash table, bignum or bool-vector, so a buffer, marker, window,
    /// frame, process, overlay, obarray, symbol with position or primitive.
    fn print_unreadable(&self, value: Value) -> bool {
        use data::Object::*;
        prim::name(value).is_some() || matches!(self.object_if(value), Some(Buffer(_) | ByteBuffer(_) | Marker(_) | Window(_) | Frame(_)
            | Terminal(_) | WindowConfiguration(_) | Process(_) | Overlay(_) | Obarray(_) | Sqlite(_) | Treesit(_) | SymbolWithPos(..)))
    }

    /// print.c PVEC_MARKER: `#<marker [(moves after insertion) ]at N in
    /// BUFFER>' or `in no buffer'; ESCAPED for printer output (symkey.rs).
    pub(crate) fn marker_text(&self, value: Value, escaped: bool) -> Option<String> {
        let Some(data::Object::Marker(marker)) = self.object_if(value) else { return None };
        let mut text = String::from("#<marker ");
        if marker.bias == romacs_store::Bias::Right { text.push_str("(moves after insertion) "); }
        let name = self.buffer_state(marker.buffer).ok().and_then(|state| state.name.clone());
        match (name, self.marker_position_value(value).ok().and_then(|p| p.as_integer().ok())) {
            (Some(name), Some(position)) => {
                let name = if escaped { crate::symkey::escape_text(&name).into_owned() } else { name };
                text.push_str(&format!("at {position} in {name}"));
            }
            _ => text.push_str("in no buffer"),
        }
        text.push('>');
        Some(text)
    }
}

#[derive(Default)]
/// NESTING is the print depth; PATH the objects being printed at each depth
/// (print.c being_printed), which a container met again prints as #DEPTH
/// without print-circle; QUOTES counts the quote shorthands in progress,
/// which take no depth of their own but still bound the recursion.
/// MARKS is print.c's number table for print-circle; INSERTED lists the
/// Lisp keys preprocessing added to it, in order.
struct PrintGraph { marks: HashMap<(u8, u64), CircleMark>, inserted: Vec<Value>, nesting: usize, path: Vec<u64>, quotes: usize }
/// A Vprint_number_table value: `t' seen once, -N shared and unprinted,
/// N printed, or any other value a caller stored.
#[derive(Clone, Copy, PartialEq)]
enum CircleMark { Once, Pending(i64), Printed(i64), Other(Value) }
enum Label { Plain, Define(i64), Refer(i64), Text(Value) }
impl PrintGraph {
    /// print_object's table step: `#N=` the first time a shared object
    /// prints, `#N#` after.
    fn label(&mut self, key: (u8, u64)) -> Label {
        match self.marks.get(&key).copied() {
            Some(CircleMark::Pending(n)) => { self.marks.insert(key, CircleMark::Printed(n)); Label::Define(n) }
            Some(CircleMark::Printed(n)) => Label::Refer(n),
            Some(CircleMark::Other(v)) => Label::Text(v),
            Some(CircleMark::Once) | None => Label::Plain,
        }
    }
    /// A list tail with a table entry prints as a dotted cdr.
    fn shared(&self, key: (u8, u64)) -> bool {
        matches!(self.marks.get(&key), Some(CircleMark::Pending(_) | CircleMark::Printed(_) | CircleMark::Other(_)))
    }
}
/// What a print does with an unreadable object (print.c
/// print_vectorlike_unreadable) for `print-unreadable-function'.
// CELL(Held): The printer's state for one print, which can call Lisp.
enum Unreadable {
    /// The variable is nil: print it as usual.
    Ignored,
    /// List it, to call the function on later.
    Met(std::cell::RefCell<Vec<Value>>),
    /// Print the next of the function's answers, counted by the cell.
    Answered(Vec<Value>, std::cell::Cell<usize>),
    /// This print cannot call Lisp.
    Refused,
}
/// Where a print's text goes, as print.c's PRINTCHARFUN tells it apart.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrintTarget {
    /// A multibyte buffer (or the print buffer of `prin1-to-string').
    Buffer,
    /// stdout or the echo area (t), or a unibyte buffer.
    Stream,
    /// A function called with each character.
    Callback,
}
struct PrintOptions {
    // CELL(Held)
    graph: std::cell::RefCell<PrintGraph>,
    unreadable: Unreadable,
    length: Option<usize>, level: Option<i64>, quoted: bool, newlines: bool,
    nonascii: bool, multibyte: bool, controls: bool, circle: bool, gensym: bool, symbols_bare: bool,
    /// Where the output goes (print_string_1's cases).
    target: PrintTarget,
    /// Objects printed, for the quit probe (`print_object`).
    // CELL(Plain)
    objects: std::cell::Cell<u32>,
}
impl Default for PrintOptions {
    fn default() -> Self { Self { graph: std::cell::RefCell::default(), unreadable: Unreadable::Ignored, length: None, level: None, quoted: true, newlines: false, nonascii: false, multibyte: false, controls: false, circle: false, gensym: false, symbols_bare: false, target: PrintTarget::Stream, objects: std::cell::Cell::new(0) } }
}

use crate::quit::KERNEL_CHUNK;

/// A print a quit probe stopped (`print_object`): its caller polls.
pub(crate) const PRINT_STOPPED: &str = "print stopped for a quit poll";

/// Objects printed between two looks at the quit probe; GNU's
/// `print_object` looks at each (`maybe_quit` at `print_obj`).
const PRINT_POLL: u32 = 4096;

impl Vm {
    /// A process's name, for printing.
    pub(crate) fn process_name_text(&self, process: &crate::subprocess::Process) -> String {
        self.str_view(process.get(crate::subprocess::Slot::Name))
            .map(|view| String::from_utf8_lossy(view.bytes).into_owned())
            .unwrap_or_default()
    }
    /// data.c minmax_driver: markers become their positions, a later
    /// argument wins only when strictly better (ties keep the first, with
    /// its own type), and a NaN that does not win is returned at once.
    /// Past a chunk of arguments, polled between chunks (`Vm::kernel_poll`,
    /// SCOPED from their engine targets); a quit returns nothing.
    pub(super) fn minmax<const SCOPED: bool>(&mut self, args: &[Value], better: std::cmp::Ordering) -> Result<Value> {
        let accum = self.coerce_number(args[0], true)?;
        if args.len() > KERNEL_CHUNK + 1 {
            return self.minmax_polled::<SCOPED>(accum, &args[1..], better);
        }
        Ok(match self.minmax_fold(accum, &args[1..], better)? {
            std::ops::ControlFlow::Continue(accum) | std::ops::ControlFlow::Break(accum) => accum,
        })
    }
    /// `minmax` over more than a chunk of ARGS, ACCUM their first's value.
    #[cold]
    #[inline(never)]
    fn minmax_polled<const SCOPED: bool>(&mut self, mut accum: Value, args: &[Value], better: std::cmp::Ordering) -> Result<Value> {
        for (i, chunk) in args.chunks(KERNEL_CHUNK).enumerate() {
            if i > 0 { self.kernel_poll::<SCOPED>()?; }
            match self.minmax_fold(accum, chunk, better)? {
                std::ops::ControlFlow::Continue(next) => accum = next,
                std::ops::ControlFlow::Break(nan) => return Ok(nan),
            }
        }
        Ok(accum)
    }
    /// ACCUM folded over ARGS; Break with a NaN that did not win.
    #[inline]
    fn minmax_fold(&mut self, mut accum: Value, args: &[Value], better: std::cmp::Ordering) -> Result<std::ops::ControlFlow<Value, Value>> {
        for &arg in args {
            let value = self.coerce_number(arg, true)?;
            if self.numeric_cmp(value, accum)? == Some(better) {
                accum = value;
            } else if self.number(value)?.is_nan() {
                return Ok(std::ops::ControlFlow::Break(value));
            }
        }
        Ok(std::ops::ControlFlow::Continue(accum))
    }
    /// `min` (LESS) or `max` of the N arguments at START.
    pub(super) fn min_max<const SCOPED: bool>(&mut self, start: usize, n: usize, better: std::cmp::Ordering) -> Result<Value> {
        if n == 0 {
            return Err("wrong primitive arity".into());
        }
        let args = self.mutator.stack[start..start + n].to_vec();
        self.minmax::<SCOPED>(&args, better)
    }
}

