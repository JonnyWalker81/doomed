//! A char table's values as flat rows, for what reads one character after
//! another: case conversion and comparison, syntax scans, regexp syntax.
//!
//! A view holds what `Vm::char_table_get` gives for each character: the
//! table's own value, its default for nil, a parent's where it has none.
//! Its ASCII row is read when it is made, a page of 256 characters when one
//! of them is first read. The VM keeps a few (`VIEWS`), the tables read
//! last. A view holds while each table it read, the table and its parents,
//! is the version it read (`CharTable::edits`, which every write renews):
//! nodes are immutable, so no write elsewhere changes what a table holds.
//! A collection drops them all, since they hold Values. A view is made by
//! the first read under its table, so a table set for one call costs its
//! row then, and nothing before.
use super::{CharTable, CharTableNode, CharTableSlot, Result, Value, Version, Vm, data, row_read};
use std::cell::{Cell, OnceCell};

/// The characters a page holds.
const PAGE: usize = 256;
type Page = [Value; PAGE];
/// The pages of 65,536 characters, each read on first use.
// CELL(Passing)
type Plane = [OnceCell<Box<Page>>; 256];
/// The views a VM keeps, the one least recently made current replaced first.
const VIEWS: usize = 8;
/// The pages a view reads; a character of a page past them is read node
/// by node. With `VIEWS`, what the views hold stays near 2 MiB at most,
/// however many tables a session reads and however much text under them.
const PAGES: usize = 64;

pub(crate) struct FlatTable {
    /// The table read; the VM's views do not outlive a collection.
    table: Value,
    /// The versions it read: each table of the chain's, TABLE's first, and
    /// what each was then.
    chain: Box<[(Version, u64)]>,
    ascii: [Value; 128],
    // CELL(Passing): A char table's view, filled under a shared borrow with copies of the table's
    // entries; the VM drops its views as every collection starts (`clear_collection_caches`), so
    // no mark ever finds one.
    planes: [OnceCell<Box<Plane>>; CharTable::LEN >> 16],
    /// The pages read so far.
    pages: Cell<usize>,
    /// When it was last made current (`FlatTables::clock`).
    used: u64,
}

impl FlatTable {
    /// `Vm::char_table_get` of CODE in VM's table this is the view of.
    #[inline]
    pub(crate) fn get(&self, vm: &Vm, code: u32) -> Result<Value> {
        match self.ascii.get(code as usize) {
            Some(&value) => Ok(value),
            None => self.paged(vm, code as usize),
        }
    }

    fn paged(&self, vm: &Vm, code: usize) -> Result<Value> {
        let plane = self.planes.get(code >> 16).ok_or("index out of range")?;
        if let Some(page) = plane.get().and_then(|plane| plane[(code >> 8) & 0xff].get()) {
            return Ok(page[code & (PAGE - 1)]);
        }
        if self.pages.get() == PAGES { return vm.char_table_get(self.table, code); }
        let mut page = Box::new([Value::NIL; PAGE]);
        // A page whose other characters a table cannot give (a literal's
        // malformed subdivision, read for a neighbour's nil) is not kept:
        // CODE is read alone, as it would be without a view.
        if vm.char_table_fill(self.table, code & !(PAGE - 1), &mut page[..]).is_err() {
            return vm.char_table_get(self.table, code);
        }
        self.pages.set(self.pages.get() + 1);
        let plane = plane.get_or_init(|| Box::new([const { OnceCell::new() }; 256]));
        Ok(plane[(code >> 8) & 0xff].get_or_init(|| page)[code & (PAGE - 1)])
    }
}

/// The views a VM keeps: at most `VIEWS`, each where it was made.
/// Dropping them at a collection costs those few, whatever number of
/// tables were read before.
#[derive(Default)]
pub(crate) struct FlatTables {
    /// The VM's char table writes (`Vm::char_table_writes`) when every view's
    /// chain was last found current: while none is made since, all are.
    writes: u64,
    /// Counts the times a view was made current.
    clock: u64,
    /// The view found last: the one a run of reads asks for again.
    // CELL(Plain): an index into `views`.
    last: Cell<usize>,
    views: Vec<FlatTable>,
}

impl FlatTables {
    /// Drop every view: a collection moves the Values they hold.
    pub(crate) fn forget(&mut self) {
        self.views.clear();
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.views.is_empty()
    }
    /// Where TABLE's view is, when it has one and no char table was
    /// written since the views were checked (`Vm::flatten_table`). Between
    /// collections a table keeps its Value and no other object takes it.
    #[inline]
    fn place(&self, table: Value, now: u64) -> Option<usize> {
        if self.writes != now { return None; }
        self.lookup(table)
    }
    #[inline]
    fn lookup(&self, table: Value) -> Option<usize> {
        if self.views.get(self.last.get()).is_some_and(|view| view.table == table) { return Some(self.last.get()); }
        let place = self.views.iter().position(|view| view.table == table)?;
        self.last.set(place);
        Some(place)
    }
    /// Drop the views some table of whose chain was written: the rest read
    /// what they did, and are current till the next write.
    #[inline(never)]
    fn drop_stale(&mut self, now: u64) {
        self.views.retain(current);
        self.writes = now;
    }
}

/// Whether no table VIEW read was written since.
fn current(view: &FlatTable) -> bool {
    view.chain.iter().all(|(version, read)| version.get() == *read)
}

/// A char table read for one borrow of the VM, which keeps it unwritten:
/// through its view when it has a current one, else node by node.
#[derive(Clone, Copy)]
pub(crate) struct TableReader<'a> {
    vm: &'a Vm,
    table: Value,
    flat: Option<&'a FlatTable>,
}

impl TableReader<'_> {
    /// `Vm::char_table_get` of CODE.
    #[inline]
    pub(crate) fn get(&self, code: u32) -> Result<Value> {
        match self.flat {
            Some(flat) => flat.get(self.vm, code),
            None => self.vm.char_table_get(self.table, code as usize),
        }
    }
}

impl CharTableNode {
    /// The values of this node of single characters from FROM into OUT.
    fn leaf_values(&self, from: usize, out: &mut [Value]) -> Option<()> {
        let slots = self.slots.get(from.checked_sub(self.min_char)?..)?.get(..out.len())?;
        for (value, slot) in out.iter_mut().zip(slots) {
            *value = slot.get()?;
        }
        Some(())
    }

    /// The raw values of the characters from FROM into OUT under this node,
    /// which is to be the node at DEPTH whose characters start at `min_char`:
    /// `checked_span`'s values and refusals, a node's slots read together.
    fn read(&self, depth: usize, min_char: usize, from: usize, out: &mut [Value]) -> Result<()> {
        const GEOMETRY: &str = "invalid sub-char-table geometry";
        let width = *Self::WIDTHS.get(depth).ok_or(GEOMETRY)?;
        let whole = |node: &Self| node.depth == depth && node.min_char == min_char;
        if !whole(self) { return Err(GEOMETRY.into()); }
        if width == 1 {
            return self.leaf_values(from, out).ok_or_else(|| GEOMETRY.into());
        }
        let end = from + out.len();
        let mut at = from;
        while at < end {
            let index = at.checked_sub(min_char).ok_or(GEOMETRY)? / width;
            let start = min_char + index * width;
            let stop = (start + width).min(end);
            let part = &mut out[at - from..stop - from];
            match self.slots.get(index).ok_or(GEOMETRY)? {
                CharTableSlot::Value(value) => part.fill(value.get()),
                CharTableSlot::Node(child) => child.read(depth + 1, start, at, part)?,
            }
            at = stop;
        }
        Ok(())
    }
}

impl CharTable {
    /// This table's own values of the characters from FROM into OUT, its
    /// default for nil: `span`'s value of each, read a node at a time.
    fn read_own(&self, from: usize, out: &mut [Value]) -> Result<()> {
        row_read();
        if from + out.len() > Self::LEN { return Err("index out of range".into()); }
        // ASCII reads the table's own ASCII slot, which a literal may
        // detach from the root.
        let (low, high) = out.split_at_mut(128usize.saturating_sub(from).min(out.len()));
        match &self.ascii {
            _ if low.is_empty() => {}
            CharTableSlot::Value(value) => low.fill(value.get()),
            CharTableSlot::Node(node) => {
                (node.depth == 3 && node.min_char == 0).then(|| node.leaf_values(from, low)).flatten()
                    .ok_or("invalid ASCII sub-char-table")?;
            }
        }
        self.root.read(0, 0, from + low.len(), high)?;
        for value in out {
            if *value == Value::NIL { *value = self.default; }
        }
        Ok(())
    }
}

impl Vm {
    /// Whether TABLE's chain of char-table parents loops: Floyd's walk,
    /// which allocates nothing.
    pub(crate) fn char_table_parents_cycle(&self, table: Value) -> bool {
        let parent = |t: Value| match self.object_if(t) {
            Some(data::Object::CharTable(c)) => Some(c.parent()),
            _ => None,
        };
        let (mut slow, mut fast) = (table, table);
        loop {
            let Some(next) = parent(fast).and_then(parent) else { return false };
            fast = next;
            let Some(trail) = parent(slow) else { return false };
            slow = trail;
            if slow == fast {
                return true;
            }
        }
    }

    /// Whether TABLE reads flat: a char table whose parents do not loop,
    /// none of them a `char-code-property-table`, whose blocks may be the
    /// compressed strings `char_table_own` decodes.
    fn char_table_flattens(&self, table: Value) -> bool {
        if !matches!(self.object_if(table), Some(data::Object::CharTable(_))) || self.char_table_parents_cycle(table) {
            return false;
        }
        let mut at = table;
        while let Some(data::Object::CharTable(t)) = self.object_if(at) {
            if self.is_uniprop_table(t) { return false; }
            at = t.parent();
        }
        true
    }

    /// `char_table_get` of each character from FROM into OUT, at most a
    /// page, for a TABLE that `char_table_flattens`.
    fn char_table_fill(&self, table: Value, from: usize, out: &mut [Value]) -> Result<()> {
        let data::Object::CharTable(t) = self.object(table)? else { return Err("char-table required".into()) };
        t.read_own(from, out)?;
        let mut parent = t.parent();
        let mut inherited = [Value::NIL; PAGE];
        let inherited = &mut inherited[..out.len()];
        while out.contains(&Value::NIL) {
            let Some(data::Object::CharTable(t)) = self.object_if(parent) else { break };
            t.read_own(from, inherited)?;
            for (value, &theirs) in out.iter_mut().zip(inherited.iter()) {
                if *value == Value::NIL { *value = theirs; }
            }
            parent = t.parent();
        }
        Ok(())
    }

    /// TABLE's view, when it has a current one.
    #[inline]
    pub(crate) fn flat_table(&self, table: Value) -> Option<&FlatTable> {
        let flat = &self.flat_tables;
        flat.place(table, self.char_table_writes()).map(|place| &flat.views[place])
    }

    /// Make TABLE's view current: read its ASCII row unless it has one of
    /// the versions it reads now. Whether it had one.
    /// No view is made of what does not read flat
    /// (`char_table_flattens`), which is read node by node.
    pub(crate) fn flatten_table(&mut self, table: Value) -> bool {
        self.flat_tables.clock += 1;
        let used = self.flat_tables.clock;
        let now = self.char_table_writes();
        if self.flat_tables.writes != now { self.flat_tables.drop_stale(now); }
        if let Some(place) = self.flat_tables.lookup(table) {
            self.flat_tables.views[place].used = used;
            return true;
        }
        let mut ascii = [Value::NIL; 128];
        if !self.char_table_flattens(table) || self.char_table_fill(table, 0, &mut ascii).is_err() { return false; }
        let mut chain = Vec::new();
        let mut at = table;
        while let Some(data::Object::CharTable(t)) = self.object_if(at) {
            chain.push((t.edits.share(), t.edits.get()));
            at = t.parent();
        }
        let planes = [const { OnceCell::new() }; CharTable::LEN >> 16];
        let view = FlatTable { table, chain: chain.into_boxed_slice(), ascii, planes, pages: Cell::new(0), used };
        let views = &mut self.flat_tables.views;
        match views.iter().enumerate().min_by_key(|(_, view)| view.used) {
            Some((oldest, _)) if views.len() == VIEWS => views[oldest] = view,
            _ => views.push(view),
        }
        false
    }

    /// TABLE to read for this borrow of the VM (`TableReader`).
    #[inline]
    pub(crate) fn char_table_reader(&self, table: Value) -> TableReader<'_> {
        TableReader { vm: self, table, flat: self.flat_table(table) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::char_table::reads;

    /// CHECK's value.
    fn undisturbed<T>(vm: &mut Vm, mut check: impl FnMut(&mut Vm) -> T) -> T {
        check(vm)
    }

    /// Whether each of TABLES has a view once each was to be given one.
    fn flattened(vm: &mut Vm, tables: &[Value]) -> Vec<bool> {
        undisturbed(vm, |vm| {
            for &table in tables { vm.flatten_table(table); }
            tables.iter().map(|&table| vm.flat_table(table).is_some()).collect()
        })
    }

    /// A view gives `char_table_get` of every character read through it:
    /// own values, defaults, parents, whole-slot and single writes, at
    /// each level of the subdivision.
    #[test]
    fn a_view_gives_what_a_node_by_node_read_gives() {
        let mut vm = Vm::new();
        let int = |n: usize| Value::integer(i64::try_from(n).unwrap()).unwrap();
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            usize::try_from(seed % u64::try_from(bound).unwrap()).unwrap()
        };
        for round in 0..40 {
            let mut table = Value::NIL;
            for level in 0..=round % 3 {
                let mut child = CharTable::new(Value::NIL);
                if next(3) == 0 { child.set_default(int(900 + level)); }
                for _ in 0..next(12) {
                    let from = match next(4) { 0 => next(128), 1 => next(0x3000), 2 => next(0x30000), _ => next(CharTable::LEN) };
                    let to = (from + match next(4) { 0 => 0, 1 => next(40), 2 => next(5000), _ => next(200_000) }).min(CharTable::LEN - 1);
                    let value = if next(5) == 0 { Value::NIL } else { int(next(1000)) };
                    child.set_range(from, to, value).unwrap();
                }
                child.set_parent(table);
                table = vm.allocate_object(data::Object::CharTable(Box::new(child)));
            }
            let mut codes: Vec<usize> = (0..300).collect();
            codes.extend([0x3ff, 0x400, 0xffff, 0x10000, 0x10001, 0x3f_ff7f, 0x3f_ff80, CharTable::LEN - 1]);
            codes.extend((0..400).map(|_| next(CharTable::LEN)));
            codes.extend((0..200).map(|_| next(0x3000)));
            let flat = undisturbed(&mut vm, |vm| {
                vm.flatten_table(table);
                let reader = vm.char_table_reader(table);
                for &code in &codes {
                    assert_eq!(reader.get(u32::try_from(code).unwrap()), vm.char_table_get(table, code), "round {round}, character {code}");
                }
                assert!(reader.get(u32::try_from(CharTable::LEN).unwrap()).is_err());
                reader.flat.is_some()
            });
            assert!(flat, "round {round}: a plain table reads flat");
        }
    }

    /// A literal's ASCII slot may differ from its root's: ASCII reads it.
    #[test]
    fn a_view_reads_a_detached_ascii_slot() {
        let mut vm = Vm::new();
        let mut fields = vec![Value::NIL; 68];
        fields[3] = Value::integer(7).unwrap();
        fields[4] = Value::integer(8).unwrap();
        let table = vm.char_table_from_literal(&fields).unwrap();
        assert_eq!(flattened(&mut vm, &[table]), [true]);
        let read = undisturbed(&mut vm, |vm| {
            vm.flatten_table(table);
            let reader = vm.char_table_reader(table);
            [65, 128, 255, 65536].map(|code| (reader.get(code), vm.char_table_get(table, code as usize)))
        });
        for (flat, plain) in read { assert_eq!(flat, plain); }
    }

    /// A page is read once for all its characters, a table's parents
    /// with it; what does not read flat is read node by node.
    #[test]
    fn a_page_is_read_once() {
        let mut vm = Vm::new();
        let table = vm.eval_source_raw("(let ((p (make-char-table nil)) (c (make-char-table nil)))
              (set-char-table-range p '(900 . 1200) 'parent) (aset c 945 'own) (set-char-table-parent c p) c)").unwrap();
        let (read, descents) = undisturbed(&mut vm, |vm| {
            vm.flat_tables.forget();
            vm.flatten_table(table);
            let before = reads();
            let reader = vm.char_table_reader(table);
            let read = [945, 946, 1000, 899].map(|code| vm.display(reader.get(code).unwrap()).unwrap());
            for code in 768..1024 { reader.get(code).unwrap(); }
            let after = reads();
            (read, [after[0] - before[0], after[1] - before[1]])
        });
        assert_eq!(read, ["own", "parent", "parent", "nil"]);
        assert_eq!(descents, [0, 2], "no character alone; one page, of the table and of its parent");
        let uniprop = vm.eval_source_raw("(progn (put 'char-code-property-table 'char-table-extra-slots 5)
              (make-char-table 'char-code-property-table))").unwrap();
        assert_eq!(flattened(&mut vm, &[uniprop, Value::NIL]), [false, false]);
    }

    /// The VM keeps the views of the tables read last, however many were
    /// read, and a view reads at most `PAGES` pages, the rest node by node.
    #[test]
    fn the_views_and_their_pages_are_bounded() {
        let mut vm = Vm::new();
        let tables: Vec<Value> = (0..3 * VIEWS).map(|i| {
            let mut table = CharTable::new(Value::NIL);
            table.set_range(0, CharTable::LEN - 1, Value::integer(i64::try_from(i).unwrap()).unwrap()).unwrap();
            vm.allocate_object(data::Object::CharTable(Box::new(table)))
        }).collect();
        let (kept, oldest) = undisturbed(&mut vm, |vm| {
            for &table in &tables { vm.flatten_table(table); }
            (vm.flat_tables.views.len(), vm.flat_table(tables[0]).is_some())
        });
        assert_eq!((kept, oldest), (VIEWS, false));
        let last = *tables.last().unwrap();
        let (pages, read) = undisturbed(&mut vm, |vm| {
            vm.flatten_table(last);
            let reader = vm.char_table_reader(last);
            let read: Vec<Value> = (0..2 * PAGES).map(|page| reader.get(u32::try_from(1000 + page * PAGE).unwrap()).unwrap()).collect();
            (vm.flat_table(last).map(|view| view.pages.get()), read)
        });
        assert_eq!(pages, Some(PAGES));
        assert!(read.iter().all(|&value| value == Value::integer(i64::try_from(3 * VIEWS - 1).unwrap()).unwrap()));
    }

    /// A page a table cannot fill, here a parent's malformed subdivision
    /// read for the child's nil neighbours of its own entry, is not kept,
    /// and each of its characters reads as it would alone: before the page
    /// cap, past it, and after the view is replaced and made again.
    #[test]
    fn a_page_that_cannot_be_filled_reads_each_character_alone() {
        let mut vm = Vm::new();
        let int = |n: i64| Value::integer(n).unwrap();
        // Root slot 0 (characters 0..65535) holds a depth-1 node that
        // claims to start at 4096; the ASCII slot is a plain value.
        let mut node = vec![int(1), int(4096)];
        node.extend(std::iter::repeat_n(int(9), CharTableNode::SIZES[1]));
        let node = vm.sub_char_table_from_literal(&node).unwrap();
        let mut fields = vec![Value::NIL; 68];
        fields[3] = int(5);
        fields[4] = node;
        let parent = vm.char_table_from_literal(&fields).unwrap();
        let mut child = CharTable::new(Value::NIL);
        child.set(256, int(2)).unwrap();
        child.set_parent(parent);
        let child = vm.allocate_object(data::Object::CharTable(Box::new(child)));
        assert_eq!(vm.char_table_get(child, 256), Ok(int(2)));
        assert!(vm.char_table_get(child, 257).is_err(), "the fixture's parent is malformed past ASCII");
        let read = |vm: &mut Vm, fill: bool| undisturbed(vm, |vm| {
            vm.flatten_table(child);
            let reader = vm.char_table_reader(child);
            if fill { for page in 0..PAGES { reader.get(u32::try_from(65536 + page * PAGE).unwrap()).unwrap(); } }
            let pages = vm.flat_table(child).map(|view| view.pages.get());
            ([65, 256, 256, 257].map(|code| reader.get(code)), pages)
        });
        let expected = [Ok(int(5)), Ok(int(2)), Ok(int(2)), vm.char_table_get(child, 257)];
        assert_eq!(read(&mut vm, false), (expected.clone(), Some(0)), "before the cap");
        assert_eq!(read(&mut vm, true), (expected.clone(), Some(PAGES)), "past the cap");
        let replaced = undisturbed(&mut vm, |vm| {
            for _ in 0..VIEWS {
                let other = vm.allocate_object(data::Object::CharTable(Box::new(CharTable::new(Value::NIL))));
                vm.flatten_table(other);
            }
            vm.flat_table(child).is_none()
        });
        assert!(replaced, "eight other tables read replace the child's view");
        assert_eq!(read(&mut vm, false), (expected, Some(0)), "after the view was replaced");
    }

    /// A write to any char table, and a collection, leave no view to read.
    #[test]
    fn a_write_drops_the_views_that_read_the_table_and_a_collection_all() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(setq flat-a (make-char-table nil 1) flat-b (make-char-table nil 2) flat-c (make-char-table nil))
              (set-char-table-parent flat-c flat-b)").unwrap();
        let table = |vm: &Vm, name: &str| vm.var(vm.names[name]);
        let (a, b, c) = (table(&vm, "flat-a"), table(&vm, "flat-b"), table(&vm, "flat-c"));
        assert_eq!(flattened(&mut vm, &[a, b, c]), [true, true, true]);
        vm.eval_source_raw("(aset flat-b 65 3)").unwrap();
        assert!(undisturbed(&mut vm, |vm| vm.flatten_table(a)), "a write to another table keeps a view");
        assert!(!vm.flat_tables.views.iter().any(|view| view.table == b || view.table == c), "a write drops the table's view and its children's");
        assert_eq!(flattened(&mut vm, &[c]), [true]);
        assert_eq!(vm.char_table_reader(c).get(65).unwrap().integer_value(), Some(3));
        assert!(vm.flat_table(b).is_none(), "a view is made by a read, not by a write");
        assert_eq!(vm.flat_tables.views.iter().filter(|view| view.table == c).count(), 1, "a view made again replaces its stale one");
        vm.eval_source_raw("(set-char-table-parent flat-c nil)").unwrap();
        assert!(vm.flat_table(c).is_none(), "a new parent drops the view");
        vm.collect(&mut []);
        let a = table(&vm, "flat-a");
        assert!(vm.flat_table(a).is_none(), "a collection drops the views");
        assert_eq!(vm.char_table_reader(a).get(65).unwrap().integer_value(), Some(1));
    }
}
