//! Window tree mutations: split, delete, recombine, prepared-size adapters
//! to `romacs_core::window_geometry`, and `delete-other-windows` subtree
//! expansion.
use romacs_core::window_geometry::{
    self, AxisPlacement, CellSize, PreparedNode, SplitAxis,
};

use super::{Out, SELECTED, Windows, internal};
use crate::{Result, Value, Vm, data::Object, prim::Fault};

impl Vm {
    fn cell_size(&self) -> CellSize {
        CellSize { line: self.window_state.line, column: self.window_state.column }
    }

    fn build_prepared_node(&self, v: Value, values: &mut Vec<Value>) -> Result<PreparedNode> {
        let index = values.len();
        values.push(v);
        let w = self.window(v)?;
        let mut children = Vec::with_capacity(w.children.len());
        for &c in &w.children {
            children.push(self.build_prepared_node(c, values)?);
        }
        Ok(PreparedNode {
            index,
            new_pixel: w.new_pixel,
            axis: SplitAxis::from_horizontal(w.horizontal),
            children,
        })
    }

    pub(super) fn prepared_check(&self, v: Value, horizontal: bool, omit: Value) -> Result<bool> {
        let mut values = Vec::new();
        let tree = self.build_prepared_node(v, &mut values)?;
        let omit_idx = (omit != Value::NIL).then(|| values.iter().position(|&x| x == omit)).flatten();
        Ok(window_geometry::validate_prepared(
            &tree,
            SplitAxis::from_horizontal(horizontal),
            self.cell_size(),
            omit_idx,
        ))
    }

    pub(super) fn prepared_size_valid(&self, root: Value, horizontal: bool, size: u32) -> Result<bool> {
        let mut values = Vec::new();
        let tree = self.build_prepared_node(root, &mut values)?;
        Ok(window_geometry::validate_prepared_root(
            &tree,
            SplitAxis::from_horizontal(horizontal),
            size,
            self.cell_size(),
            None,
        ))
    }

    pub(super) fn apply_prepared(&mut self, v: Value, horizontal: bool, edge: u32) -> Result<()> {
        let mut values = Vec::new();
        let tree = self.build_prepared_node(v, &mut values)?;
        let mut placements: Vec<AxisPlacement> = Vec::with_capacity(values.len());
        window_geometry::plan_prepared_edges(&tree, SplitAxis::from_horizontal(horizontal), edge, &mut placements);
        for place in placements {
            let win = values[place.index];
            let numeric = self.numberp(self.window(win)?.new_normal);
            let w = self.window_mut(win)?;
            if horizontal {
                w.width = place.extent;
                w.x = place.edge;
                if numeric {
                    w.normal_cols = w.new_normal;
                }
            } else {
                w.height = place.extent;
                w.y = place.edge;
                if numeric {
                    w.normal_lines = w.new_normal;
                }
            }
            w.end_valid = false;
        }
        Ok(())
    }

    pub(super) fn apply_prepared_size(&mut self, root: Value, horizontal: bool, size: u32, edge: u32) -> Result<bool> {
        if !self.prepared_size_valid(root, horizontal, size)? {
            return Ok(false);
        }
        self.apply_prepared(root, horizontal, edge)?;
        Ok(true)
    }

    pub(super) fn replace_tree_node(&mut self, old: Value, new: Value) -> Result<()> {
        let parent = self.window(old)?.parent;
        if parent == Value::NIL {
            let frame = self.window(old)?.frame;
            self.frame_mut(frame)?.root = new;
        } else {
            let p = self.window_mut(parent)?;
            let at = p
                .children
                .iter()
                .position(|v| *v == old)
                .ok_or("broken window parent")?;
            p.children[at] = new;
        }
        self.window_mut(new)?.parent = parent;
        Ok(())
    }

    pub(crate) fn retire_window(&mut self, v: Value) -> Result<()> {
        let children = self.window(v)?.children.clone();
        for c in children {
            self.retire_window(c)?;
        }
        // Prune here, not at the deletion site: this is the function that
        // recurses, so a descendant leaf retired as part of a subtree would
        // otherwise keep its published snapshot forever. Window ids are
        // monotonic and never reused, so the map would grow for the life of the
        // VM and hold that window's owned text with it.
        let retired_id = self.window(v)?.id;
        self.display_state.forget_window(retired_id);
        let (point, start, old) = (self.window(v)?.point, self.window(v)?.start, self.window(v)?.old_point);
        for marker in [point, start, old] {
            if marker != Value::NIL {
                self.set_marker_object(marker, Value::NIL, Value::NIL)?;
            }
        }
        let w = self.window_mut(v)?;
        w.dead = true;
        w.buffer = Value::NIL;
        w.point = Value::NIL;
        w.start = Value::NIL;
        w.old_point = Value::NIL;
        w.parent = Value::NIL;
        w.children = vec![];
        w.end_valid = false;
        Ok(())
    }

    fn first_leaf(&self, mut v: Value) -> Result<Value> {
        while let Some(&c) = self.window(v)?.children.first() {
            v = c;
        }
        Ok(v)
    }

    pub(super) fn delete_window_value(&mut self, v: Value) -> Result<Value> {
        let w = self.window(v)?;
        if w.dead {
            return Ok(Value::NIL);
        }
        let parent = w.parent;
        if parent == Value::NIL {
            return Err("Attempt to delete minibuffer or sole ordinary window".into());
        }
        let horizontal = self.window(parent)?.horizontal;
        let root = self.root_of(v)?;
        let root_size = if horizontal { self.window(root)?.width } else { self.window(root)?.height };
        if !self.prepared_check(root, horizontal, v)? || self.window(root)?.new_pixel != root_size {
            return Err("Deletion failed".into());
        }
        // Validation precedes mutation: failure has exactly GNU's relinked state.
        self.unlink_and_resize_after_delete(v, parent, horizontal)?;
        self.finish_delete_window(v, parent)
    }

    fn unlink_and_resize_after_delete(&mut self, v: Value, parent: Value, horizontal: bool) -> Result<()> {
        self.window_mut(parent)?.children.retain(|c| *c != v);
        // `retain` removes elements but keeps the allocation, and the collector
        // forwards a surviving window without compacting its vectors. Shrink so
        // peak child counts do not stick on long-lived parents.
        self.window_mut(parent)?.children.shrink_to_fit();
        let edge = if horizontal { self.window(parent)?.x } else { self.window(parent)?.y };
        self.apply_prepared(parent, horizontal, edge)?;
        let selected = self.window_root_peek(SELECTED);
        let selected_point = self.window_point_value(selected)?;
        let selected_buffer = self.window(selected)?.buffer;
        self.set_marker_object(self.window(selected)?.point, selected_point, selected_buffer)?;
        self.retire_window(v)
    }

    fn finish_delete_window(&mut self, v: Value, parent: Value) -> Result<Value> {
        let selected = self.window_root_peek(SELECTED);
        if self.window(parent)?.children.len() == 1 {
            let sibling = self.window(parent)?.children[0];
            self.replace_tree_node(parent, sibling)?;
            // window.c:5810-5811: SIBLING inherits PARENT's normal sizes.
            let (cols, lines) = {
                let p = self.window(parent)?;
                (p.normal_cols, p.normal_lines)
            };
            let s = self.window_mut(sibling)?;
            s.normal_cols = cols;
            s.normal_lines = lines;
            self.window_mut(parent)?.children.clear();
            self.retire_window(parent)?;
            self.recombine_window(sibling)?;
        }
        let frame = self.window(v)?.frame;
        if !self.window(self.frame(frame)?.selected)?.live() {
            let next = self.first_leaf(self.frame(frame)?.root)?;
            self.set_frame_window_selection(frame, next)?;
            if self.window(selected)?.dead {
                self.set_buffer_cell(self.window(next)?.buffer);
                let point = self.marker_position_value(self.window(next)?.point)?;
                self.set_buffer_point_for_window(next, point)?;
            }
        }
        Ok(Value::NIL)
    }

    fn recombine_window(&mut self, v: Value) -> Result<()> {
        let w = self.window(v)?;
        let parent = w.parent;
        if parent == Value::NIL
            || w.children.is_empty()
            || w.combination_limit != Value::NIL
            || self.window(parent)?.horizontal != w.horizontal
        {
            return Ok(());
        }
        let children = w.children.clone();
        let p = self.window_mut(parent)?;
        let at = p
            .children
            .iter()
            .position(|c| *c == v)
            .ok_or("broken window parent")?;
        p.children.splice(at..at + 1, children.iter().copied());
        let (horizontal, extent) = (p.horizontal, if p.horizontal { p.width } else { p.height });
        for c in children {
            // window.c:2646-2653: a promoted child's normal size is its
            // share of its new parent.
            let size = {
                let w = self.window(c)?;
                if horizontal { w.width } else { w.height }
            };
            let share = window_geometry::recombine_normal_share(size, extent);
            let normal = self.allocate_object(Object::Float(share));
            let w = self.window_mut(c)?;
            w.parent = parent;
            if horizontal { w.normal_cols = normal; } else { w.normal_lines = normal; }
        }
        self.window_mut(v)?.children = vec![];
        self.retire_window(v)
    }

    pub(super) fn split_window_value(
        &mut self,
        v: Value,
        pixels: u32,
        side: Value,
        normal: Value,
        refer: Value,
    ) -> Result<Value> {
        if refer != Value::NIL {
            return Err("VM2 split REFER resurrection is unsupported".into());
        }
        let side_name = self.display(side)?;
        let horizontal = side == Value::TRUE || side_name == "left" || side_name == "right";
        let before = side_name == "left" || side_name == "above";
        let w = self.window(v)?.clone();
        if w.mini {
            return Err("Attempt to split minibuffer window".into());
        }
        let axis = SplitAxis::from_horizontal(horizontal);
        let old_size = if horizontal { w.width } else { w.height };
        if !window_geometry::split_sizes_fit(old_size, w.new_pixel, pixels, axis, self.cell_size())
            || !self.prepared_check(v, horizontal, Value::NIL)?
        {
            return Err("Sum of sizes of old and new window don't fit".into());
        }
        let new = self.allocate_split_sibling(v, &w, pixels)?;
        let unit = self.cell_size().unit(axis);
        let parent = self.ensure_split_parent(v, &w, horizontal, old_size, unit)?;
        self.attach_split_child(parent, v, new, before, horizontal, unit, normal)?;
        let origin = if horizontal { w.x } else { w.y };
        let (old_edge, new_edge) = window_geometry::split_edges(origin, w.new_pixel, pixels, before);
        if before {
            self.apply_prepared(new, horizontal, new_edge)?;
            self.apply_prepared(v, horizontal, old_edge)?;
        } else {
            self.apply_prepared(v, horizontal, old_edge)?;
            self.apply_prepared(new, horizontal, new_edge)?;
        }
        // window_resize_apply (p, horflag) also installs every numeric new
        // normal size in PARENT's subtree along the split axis.
        self.install_normals(parent, horizontal)?;
        Ok(new)
    }

    fn allocate_split_sibling(&mut self, v: Value, w: &super::Window, pixels: u32) -> Result<Value> {
        let reference = if w.live() { v } else { self.window_root_peek(SELECTED) };
        let (buffer, left_margin, right_margin, fringes, outside) = {
            let reference = self.window(reference)?;
            (reference.buffer, reference.left_margin, reference.right_margin, reference.fringes, reference.fringes_outside_margins)
        };
        let new = self.allocate_window(buffer)?;
        {
            let n = self.window_mut(new)?;
            n.x = w.x;
            n.y = w.y;
            n.width = w.width;
            n.height = w.height;
            n.new_pixel = pixels;
            n.left_margin = left_margin;
            n.right_margin = right_margin;
            n.fringes = fringes;
            n.fringes_outside_margins = outside;
        }
        if w.live() {
            let point = self.window_point_value(v)?;
            self.set_marker_object(self.window(new)?.point, point, buffer)?;
            let start = self.marker_position_value(w.start)?;
            self.set_marker_object(self.window(new)?.start, start, buffer)?;
        }
        Ok(new)
    }

    fn ensure_split_parent(
        &mut self,
        v: Value,
        w: &super::Window,
        horizontal: bool,
        old_size: u32,
        unit: u32,
    ) -> Result<Value> {
        let limit_slot = self.slot("window-combination-limit");
        let limit = self.variable_value(limit_slot)? == Value::TRUE;
        if !limit && w.parent != Value::NIL && self.window(w.parent)?.horizontal == horizontal {
            return Ok(w.parent);
        }
        let p = self.allocate_window(Value::NIL)?;
        {
            // make_parent_window copies OLD (window.c:5142); then
            // Fsplit_window_internal gives the parent OLD's pixel and
            // total size and OLD's normal size as its new ones (window.c:5506-5511).
            let node = self.window_mut(p)?;
            node.combination_limit = if limit { Value::TRUE } else { Value::NIL };
            node.x = w.x;
            node.y = w.y;
            node.width = w.width;
            node.height = w.height;
            node.horizontal = horizontal;
            node.new_pixel = old_size;
            node.normal_lines = w.normal_lines;
            node.normal_cols = w.normal_cols;
            node.new_total = Value::integer(i64::from(old_size / unit))?;
            node.new_normal = if horizontal { w.normal_cols } else { w.normal_lines };
        }
        // replace_window (window.c:2571-2574, SETFLAG true) hands OLD's
        // normal sizes to the parent and resets OLD's own to 1.0.
        let lines = self.allocate_object(Object::Float(1.0));
        let cols = self.allocate_object(Object::Float(1.0));
        {
            let old = self.window_mut(v)?;
            old.normal_lines = lines;
            old.normal_cols = cols;
        }
        self.replace_tree_node(v, p)?;
        self.window_mut(p)?.children.push(v);
        self.window_mut(v)?.parent = p;
        Ok(p)
    }

    #[expect(clippy::too_many_arguments, reason = "internal split helper wiring child into parent")]
    fn attach_split_child(
        &mut self,
        parent: Value,
        old: Value,
        new: Value,
        before: bool,
        horizontal: bool,
        unit: u32,
        normal: Value,
    ) -> Result<()> {
        let pos = self
            .window(parent)?
            .children
            .iter()
            .position(|c| *c == old)
            .ok_or("broken window parent")?;
        let at = pos + usize::from(!before);
        self.window_mut(parent)?.children.insert(at, new);
        self.window_mut(new)?.parent = parent;
        // window.c:5641-5653: the new window's new total is what its
        // siblings' new totals leave of the parent's total; its new normal
        // is NORMAL-SIZE.
        let parent_extent = {
            let p = self.window(parent)?;
            if horizontal { p.width } else { p.height }
        };
        let mut sum = 0i64;
        for &c in &self.window(parent)?.children {
            if c != new {
                sum = sum.saturating_add(self.window(c)?.new_total.as_integer().unwrap_or(0));
            }
        }
        let total = Value::integer(window_geometry::split_new_total(parent_extent, unit, sum))?;
        let n = self.window_mut(new)?;
        n.new_total = total;
        n.new_normal = normal;
        Ok(())
    }

    fn numberp(&self, v: Value) -> bool {
        v.as_integer().is_ok() || matches!(self.object_if(v), Some(Object::Float(_)))
    }

    /// The normal-size half of GNU `window_resize_apply` (window.c:4815).
    fn install_normals(&mut self, v: Value, horizontal: bool) -> Result<()> {
        if self.numberp(self.window(v)?.new_normal) {
            let w = self.window_mut(v)?;
            if horizontal {
                w.normal_cols = w.new_normal;
            } else {
                w.normal_lines = w.new_normal;
            }
        }
        for c in self.window(v)?.children.clone() {
            self.install_normals(c, horizontal)?;
        }
        Ok(())
    }
}

impl Windows<'_> {
    /// Decode the surviving subtree and the ancestor it will replace.
    pub(crate) fn delete_other_windows_target(&mut self, window: Value, root: Value) -> std::result::Result<(Value, Value), Fault> {
        let w = self.valid(window)?;
        let frame_root = self.vm.root_of(w).map_err(internal)?;
        let root = if root == Value::NIL {
            frame_root
        } else {
            let r = self.valid(root)?;
            let mut p = self.get(w)?.parent;
            while p != Value::NIL && p != r {
                p = self.get(p)?.parent;
            }
            if p != r {
                return Err(Fault::Error("Specified root is not an ancestor of specified window".into()));
            }
            r
        };
        if w != root && self.get(w)?.mini {
            return Err(Fault::Error("Can\u{2019}t expand minibuffer to full frame".into()));
        }
        Ok((w, root))
    }

    /// Keep the selection in the surviving subtree before the expansion.
    pub(crate) fn select_in_subtree(&mut self, w: Value) -> Out {
        let selected = self.vm.window_root_peek(SELECTED);
        if self.get(w)?.live() {
            if w != selected {
                self.vm.select_window_value(w, true).map_err(internal)?;
            }
            return Ok(w);
        }
        let lambda = self.vm.intern("lambda");
        let mut s = selected;
        loop {
            let mut p = s;
            while p != Value::NIL && p != w {
                p = self.get(p)?.parent;
            }
            if p == w {
                break;
            }
            s = self.next_window(s, lambda, Value::NIL, false)?;
        }
        if s != selected {
            self.vm.select_window_value(s, true).map_err(internal)?;
        }
        Ok(s)
    }

    pub(crate) fn subtree_expansion(&self, w: Value, root: Value, horizontal: bool) -> Out {
        let size = |v| self.get(v).map(|w| if horizontal { w.width } else { w.height });
        Self::int(i64::from(size(root)?) - i64::from(size(w)?))
    }

    pub(crate) fn subtree_expansion_prepared(&mut self, w: Value, root: Value, horizontal: bool) -> std::result::Result<bool, Fault> {
        self.delete_other_windows_target(w, root)?;
        let r = self.get(root)?;
        let size = if horizontal { r.width } else { r.height };
        self.vm.prepared_size_valid(w, horizontal, size).map_err(internal)
    }

    /// Pack the prepared sizes as `(window, pixels, normal size)` triples so
    /// both axes can be prepared before changing the live window geometry.
    pub(crate) fn subtree_prepared_sizes(&self, root: Value) -> std::result::Result<Vec<Value>, Fault> {
        let mut sizes = Vec::new();
        let mut pending = vec![root];
        while let Some(v) = pending.pop() {
            let w = self.get(v)?;
            sizes.extend([v, Self::int(i64::from(w.new_pixel))?, w.new_normal]);
            pending.extend(w.children.iter().rev());
        }
        Ok(sizes)
    }

    fn restore_subtree_prepared_sizes(&mut self, sizes: &[Value]) -> std::result::Result<(), Fault> {
        for size in sizes.chunks_exact(3) {
            let w = self.get_mut(size[0])?;
            w.new_pixel = size[1].integer_value().and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| Fault::Wrong("natnump", size[1]))?;
            w.new_normal = size[2];
        }
        Ok(())
    }

    pub(crate) fn keep_resized_subtree(&mut self, w: Value, root: Value, heights: &[Value]) -> Out {
        let widths = self.subtree_prepared_sizes(w)?;
        if !heights.iter().step_by(3).eq(widths.iter().step_by(3)) {
            return Err(Fault::Error("Window subtree changed during resize".into()));
        }
        let r = self.get(root)?;
        let (x, y, height) = (r.x, r.y, r.height);
        self.restore_subtree_prepared_sizes(heights)?;
        if !self.vm.prepared_size_valid(w, false, height).map_err(internal)? {
            self.restore_subtree_prepared_sizes(&widths)?;
            return Err(Fault::Error("Prepared window heights no longer fit".into()));
        }
        self.vm.apply_prepared(w, false, y).map_err(internal)?;
        self.restore_subtree_prepared_sizes(&widths)?;
        self.vm.apply_prepared(w, true, x).map_err(internal)?;
        self.keep_window_subtree(w, root, true)
    }

    /// Replace ROOT with W. A leaf, or a bare VM without window.el, still
    /// needs its geometry assigned. A prepared subtree already tiles ROOT.
    pub(crate) fn keep_window_subtree(&mut self, w: Value, root: Value, prepared: bool) -> Out {
        if !prepared {
            self.fit_window_subtree(w, root)?;
        }
        let parent = self.get(w)?.parent;
        self.get_mut(parent)?.children.retain(|c| *c != w);
        // replace_window (root, window, true) (window.c:3667, 2571-2574):
        // WINDOW inherits ROOT's normal sizes; ROOT is retired below.
        let (normal_lines, normal_cols) = {
            let r = self.get(root)?;
            (r.normal_lines, r.normal_cols)
        };
        {
            let x = self.get_mut(w)?;
            x.normal_lines = normal_lines;
            x.normal_cols = normal_cols;
        }
        self.vm.replace_tree_node(root, w).map_err(internal)?;
        self.vm.retire_window(root).map_err(internal)?;
        self.vm.display_state.version += 1;
        Ok(Value::NIL)
    }

    fn fit_window_subtree(&mut self, w: Value, root: Value) -> std::result::Result<(), Fault> {
        let r = self.get(root)?;
        let (x, y, width, height) = (r.x, r.y, r.width, r.height);
        let (line, column) = (self.vm.window_state.line, self.vm.window_state.column);
        let mut geometry = vec![];
        self.vm
            .plan_window_geometry(w, x, y, width, height, (0, 0), line, column, &mut geometry)
            .map_err(internal)?;
        // Live-window start is intentionally unchanged: GNU's vmotion-based
        // scroll preservation is deferred (ledger/divergences VM2-WIN4).
        for (v, x, y, wd, ht) in geometry {
            let window = self.get_mut(v)?;
            window.x = x;
            window.y = y;
            window.width = wd;
            window.height = ht;
            window.end_valid = false;
        }
        Ok(())
    }
}
