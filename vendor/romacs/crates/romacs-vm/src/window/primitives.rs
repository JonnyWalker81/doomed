//! Legacy `Primitive` window dispatch (`Vm::window_primitive`), split into
//! focused helpers so every function stays small and legible.
use romacs_core::window_geometry;

use super::SELECTED;
use crate::{Primitive, Result, Value, Vm, data::Object};

fn window_primitive_arity_ok(p: Primitive, n: usize) -> bool {
    match p {
        Primitive::SelectedWindow => n == 0,
        Primitive::SetWindowPoint | Primitive::WindowParameter => n == 2,
        Primitive::SetWindowStart | Primitive::SetWindowMargins | Primitive::SetWindowNewPixel => (2..=3).contains(&n),
        Primitive::SetWindowParameter => n == 3,
        Primitive::SplitWindowInternal => n == 4 || n == 5,
        Primitive::WindowTotalHeight | Primitive::WindowTotalWidth | Primitive::WindowResizeApply => n <= 2,
        Primitive::DeleteWindowInternal | Primitive::Windowp | Primitive::WindowLiveP => n == 1,
        _ => n <= 1,
    }
}

impl Vm {
    pub(crate) fn window_primitive(&mut self, p: Primitive, start: usize, n: usize) -> Result<Value> {
        if !window_primitive_arity_ok(p, n) {
            return Err("wrong primitive arity".into());
        }
        let arg = |i: usize| if i < n { self.mutator.stack[start + i] } else { Value::NIL };
        let args = [arg(0), arg(1), arg(2), arg(3), arg(4)];
        if matches!(p, Primitive::Windowp | Primitive::WindowLiveP) {
            let ok = matches!(self.object_if(args[0]), Some(Object::Window(w)) if p == Primitive::Windowp || w.live());
            return Ok(if ok { Value::TRUE } else { Value::NIL });
        }
        self.ensure_windows()?;
        if matches!(p, Primitive::SelectedWindow | Primitive::FrameSelectedWindow | Primitive::MinibufferWindow | Primitive::FrameRootWindow) {
            return self.prim_frame_window_slot(p, args[0]);
        }
        if p == Primitive::WindowResizeApply {
            return self.prim_window_resize_apply(args[0], args[1]);
        }
        let live = matches!(
            p,
            Primitive::SetWindowPoint
                | Primitive::SetWindowStart
                | Primitive::WindowPoint
                | Primitive::WindowStart
                | Primitive::SetWindowMargins
                | Primitive::WindowMargins
        );
        let dead_ok = matches!(
            p,
            Primitive::DeleteWindowInternal
                | Primitive::WindowParameter
                | Primitive::SetWindowParameter
                | Primitive::WindowBuffer
        );
        let v = self.decode_window(args[0], live, dead_ok)?;
        let value = self.dispatch_window_primitive(p, v, args)?;
        if matches!(
            p,
            Primitive::DeleteWindowInternal
                | Primitive::SplitWindowInternal
                | Primitive::SetWindowPoint
                | Primitive::SetWindowStart
                | Primitive::SetWindowParameter
                | Primitive::SetWindowMargins
        ) {
            self.display_state.version += 1;
        }
        Ok(value)
    }

    fn prim_frame_window_slot(&mut self, p: Primitive, a: Value) -> Result<Value> {
        // `frame-root-window` and `frame-selected-window` take FRAME-OR-WINDOW:
        // a valid window stands for its frame (window.c WINDOW_VALID_P).
        let frame = match self.window(a) {
            Ok(w) if !w.dead && matches!(p, Primitive::FrameSelectedWindow | Primitive::FrameRootWindow) => w.frame,
            _ if p == Primitive::SelectedWindow => self.frame_value_peek(),
            _ => self.frame_arg(a)?,
        };
        let f = self.frame(frame)?;
        Ok(match p {
            Primitive::MinibufferWindow => f.minibuffer,
            Primitive::FrameRootWindow => f.root,
            _ => f.selected,
        })
    }

    fn prim_window_resize_apply(&mut self, a: Value, b: Value) -> Result<Value> {
        let frame = self.frame_arg(a)?;
        let root = self.frame(frame)?.root;
        let horizontal = b != Value::NIL;
        let size = if horizontal { self.window(root)?.width } else { self.window(root)?.height };
        if !self.apply_prepared_size(root, horizontal, size, 0)? {
            return Ok(Value::NIL);
        }
        Ok(Value::TRUE)
    }

    fn dispatch_window_primitive(&mut self, p: Primitive, v: Value, args: [Value; 5]) -> Result<Value> {
        let [_, b, c, d, e] = args;
        match p {
            Primitive::DeleteWindowInternal => self.delete_window_value(v),
            Primitive::SplitWindowInternal => self.split_window_value(
                v,
                u32::try_from(b.as_integer()?).map_err(|_| "positive size required")?,
                c,
                d,
                e,
            ),
            Primitive::WindowBuffer => Ok(self.window(v)?.buffer),
            Primitive::WindowPoint => self.window_point_value(v),
            Primitive::SetWindowPoint => self.prim_set_window_point(v, b),
            Primitive::WindowStart => self.marker_position_value(self.window(v)?.start),
            Primitive::SetWindowStart => self.set_window_start(v, b, c != Value::NIL),
            Primitive::WindowParent => Ok(self.window(v)?.parent),
            Primitive::WindowChild => Ok(self.window(v)?.children.first().copied().unwrap_or(Value::NIL)),
            Primitive::WindowNextSibling | Primitive::WindowPrevSibling => self.prim_window_sibling(v, p == Primitive::WindowNextSibling),
            Primitive::SetWindowNewPixel => self.prim_set_window_new_pixel(v, b, c != Value::NIL),
            Primitive::WindowNewPixel => Value::integer(i64::from(self.window(v)?.new_pixel)),
            Primitive::WindowPixelHeight => Value::integer(i64::from(self.window(v)?.height)),
            Primitive::WindowPixelWidth => Value::integer(i64::from(self.window(v)?.width)),
            Primitive::WindowTotalHeight | Primitive::WindowTotalWidth => self.prim_window_total_size(v, b, p == Primitive::WindowTotalHeight),
            Primitive::WindowParameter => Ok(self.window(v)?.parameters.iter().find(|(k, _)| *k == b).map_or(Value::NIL, |(_, v)| *v)),
            Primitive::SetWindowParameter => self.prim_set_window_parameter(v, b, c),
            Primitive::WindowParameters => self.prim_window_parameters(v),
            Primitive::WindowMargins => self.prim_window_margins(v),
            Primitive::SetWindowMargins => self.prim_set_window_margins(v, b, c),
            _ => Err("unknown window primitive".into()),
        }
    }

    fn prim_set_window_point(&mut self, v: Value, b: Value) -> Result<Value> {
        if v == self.window_root_peek(SELECTED) {
            // CHECK_FIXNUM_COERCE_MARKER replaces POS when the window's buffer
            // is not current, so that POS is returned.
            let coerced = self.window(v)?.buffer != self.buffer_cell();
            let pos = if coerced && matches!(self.object_if(b), Some(Object::Marker(_))) {
                self.marker_position_value(b)?
            } else {
                b
            };
            self.set_buffer_point_for_window(v, pos)?;
            Ok(if coerced { pos } else { b })
        } else {
            self.set_marker_object(self.window(v)?.point, b, self.window(v)?.buffer)?;
            Ok(b)
        }
    }

    fn prim_window_sibling(&self, v: Value, next: bool) -> Result<Value> {
        let parent = self.window(v)?.parent;
        if parent == Value::NIL {
            return Ok(Value::NIL);
        }
        let children = &self.window(parent)?.children;
        let at = children.iter().position(|c| *c == v).ok_or("broken window parent")?;
        let target = if next { at.checked_add(1) } else { at.checked_sub(1) };
        Ok(target.and_then(|i| children.get(i)).copied().unwrap_or(Value::NIL))
    }

    fn prim_set_window_new_pixel(&mut self, v: Value, delta: Value, add: bool) -> Result<Value> {
        let current = self.window(v)?.new_pixel;
        let pixels = window_geometry::compute_new_pixel(current, delta.as_integer()?, add)
            .ok_or("new pixel size out of range")?;
        self.window_mut(v)?.new_pixel = pixels;
        Value::integer(i64::from(pixels))
    }

    fn prim_window_total_size(&mut self, v: Value, round: Value, height: bool) -> Result<Value> {
        let w = self.window(v)?;
        let (pixels, unit) = if height {
            (w.height, self.window_state.line)
        } else {
            (w.width, self.window_state.column)
        };
        let ceiling = self.display(round)? == "ceiling";
        Value::integer(window_geometry::total_cells(pixels, unit, ceiling))
    }

    fn prim_set_window_parameter(&mut self, v: Value, key: Value, value: Value) -> Result<Value> {
        self.note_window_parameter(key, value);
        let w = self.window_mut(v)?;
        if let Some((_, slot)) = w.parameters.iter_mut().find(|(k, _)| *k == key) {
            *slot = value;
        } else {
            w.parameters.insert(0, (key, value));
        }
        Ok(value)
    }

    fn prim_window_parameters(&mut self, v: Value) -> Result<Value> {
        let params = self.window(v)?.parameters.clone();
        let pairs: Vec<Value> = params.iter().map(|&(k, v)| self.alloc_cons(k, v)).collect();
        Ok(self.list_value(&pairs))
    }

    fn prim_window_margins(&mut self, v: Value) -> Result<Value> {
        let (left, right) = { let w = self.window(v)?; (w.left_margin, w.right_margin) };
        let l = if left == 0 { Value::NIL } else { Value::integer(i64::from(left))? };
        let r = if right == 0 { Value::NIL } else { Value::integer(i64::from(right))? };
        Ok(self.alloc_cons(l, r))
    }

    fn prim_set_window_margins(&mut self, v: Value, left: Value, right: Value) -> Result<Value> {
        let dim = |val: Value| -> Result<u32> {
            if val == Value::NIL {
                Ok(0)
            } else {
                u32::try_from(val.as_integer()?)
                    .ok()
                    .filter(|&n| i32::try_from(n).is_ok())
                    .ok_or_else(|| "margin out of range".into())
            }
        };
        let new = [dim(left)?, dim(right)?];
        let col = self.window_state.column;
        let fringes = self.window_fringe_widths(v)?;
        let w = self.window_mut(v)?;
        if !window_geometry::margins_update_allowed(w.width, [w.left_margin, w.right_margin], new, fringes, col) {
            return Ok(Value::NIL);
        }
        w.left_margin = new[0];
        w.right_margin = new[1];
        w.end_valid = false;
        Ok(Value::TRUE)
    }
}
