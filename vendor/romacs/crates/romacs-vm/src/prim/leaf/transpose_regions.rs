//! editfns.c Ftranspose_regions: the two regions' text swapped in place.
//! The span from the first region's start to the second's end keeps its
//! length, so the swap is one overwrite of it (prims/transpose_regions.rs
//! runs modify_text's bracket around it).  Text properties travel with
//! their text, point and markers follow transpose_markers (or keep their
//! characters with LEAVE-MARKERS), and overlays keep their characters, as
//! GNU's overlay tree is not in the marker chain.
use super::*;
use romacs_store::AnchorId;
use crate::coordinates::{ByteOffset, CharOffset};

/// transpose_markers' move of the character position AT for regions
/// S1..E1 and S2..E2 (S1 <= E1 <= S2 <= E2).
fn transposed(at: i64, [s1, e1, s2, e2]: [i64; 4]) -> i64 {
    if at < s1 || at >= e2 { at }
    else if at < e1 { at + (e2 - s2) + (s2 - e1) }
    else if at < s2 { at + (e2 - s2) - (e1 - s1) }
    else { at - (e1 - s1) - (s2 - e1) }
}

/// A position inside the span to place again once the text is swapped:
/// a marker's anchor, an overlay's (its buffer, value and both ends), or
/// a sharing buffer's narrowing and point.
enum Place {
    Marker(AnchorId, romacs_store::Bias, i64),
    Overlay(Value, Value, i64, i64),
    /// A sharing buffer's narrowing and point, which GNU keeps in markers
    /// of the shared text (begv_marker, pt_marker, zv_marker): all three
    /// move as markers do.
    View(usize, [i64; 3]),
}

impl Leaf<'_> {
    /// validate_region on both regions, then their order, the overlap
    /// error and the no-op: the regions as given, each ordered, and in
    /// buffer order [S1, E1, S2, E2]; None when nothing changes.
    pub fn transpose_regions_span(&mut self, startr1: Value, endr1: Value, startr2: Value, endr2: Value) -> std::result::Result<Option<([i64; 4], [i64; 4])>, Fault> {
        let (a1, b1) = self.validate_region(startr1, endr1)?;
        let (a2, b2) = self.validate_region(startr2, endr2)?;
        let [s1, e1, s2, e2] = if a2 < b1 { [a2, b2, a1, b1] } else { [a1, b1, a2, b2] };
        if s2 < e1 { return Err(Fault::Error("Transposed regions overlap".into())); }
        if (s1 == e1 || s2 == e2) && e1 == s2 { return Ok(None); }
        Ok(Some(([a1, b1, a2, b2], [s1, e1, s2, e2])))
    }

    /// The swap of S1..E1 with S2..E2, after modify_text's hooks: undo
    /// recorded as record_change does (one change of the span when the
    /// regions' lengths differ, else one per region), the text and its
    /// properties moved, then point, markers and overlays placed.
    /// ARGS are the regions as given: GNU clears their properties in that
    /// order, and over STARTR1..ENDR2 when the lengths differ.
    pub fn transpose_regions_swap(&mut self, args: [i64; 4], span: [i64; 4], leave_markers: bool) -> std::result::Result<(), Fault> {
        let [s1, e1, s2, e2] = span;
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        if e1 - s1 == e2 - s2 && e1 != s2 {
            self.vm.record_change_span(index, s1, e1 - s1).map_err(Fault::Error)?;
            self.vm.record_change_span(index, s2, e2 - s2).map_err(Fault::Error)?;
        } else {
            self.vm.record_change_span(index, s1, e2 - s1).map_err(Fault::Error)?;
        }
        self.record_regions_cleared(index, args, span)?;
        let places = self.transpose_places(index, span)?;
        let pinned = self.transpose_pinned(index, span).map_err(Fault::Error)?;
        let moved = |at: i64| if leave_markers { at } else { transposed(at, span) };
        let (offsets, swapped, point) = {
            let text = self.vm.text_at(index).map_err(Fault::Error)?;
            let mut offsets = [ByteOffset(0); 4];
            for (o, c) in offsets.iter_mut().zip(span) {
                *o = text.byte_of_char(CharOffset((c - 1) as usize)).map_err(Fault::Error)?;
            }
            let [b1, f1, b2, f2] = offsets;
            let parts = [b2..f2, f1..b2, b1..f1].map(|r| text.internal_bytes(r).map(std::borrow::Cow::into_owned));
            let swapped = parts.into_iter().collect::<crate::Result<Vec<_>>>().map_err(Fault::Error)?.concat();
            let point = text.position(text.point()).map_err(Fault::Error)?;
            (offsets, swapped, point)
        };
        let [b1, _, _, f2] = offsets;
        self.vm.text_at_mut(index).and_then(|mut t| t.overwrite_moving(b1..f2, &swapped)).map_err(Fault::Error)?;
        self.transpose_properties(index, offsets)?;
        // Point as a marker would move; LEAVE-MARKERS keeps its character.
        let new_pt = self.vm.text_at(index)
            .and_then(|t| t.byte_of_char(CharOffset((moved(point) - 1) as usize)))
            .map_err(Fault::Error)?;
        self.vm.text_at_mut(index).map_err(Fault::Error)?.set_point(new_pt);
        self.transpose_place(index, places, moved)?;
        self.transpose_pins(index, pinned, moved).map_err(Fault::Error)?;
        self.vm.display_state.version += 1;
        Ok(())
    }

    fn transpose_properties(&mut self, index: usize, [b1, f1, b2, f2]: [ByteOffset; 4]) -> std::result::Result<(), Fault> {
        let splice_runs = |store: &crate::text::StoreBuf| -> Option<romacs_store::Runs<romacs_store::PropSet<crate::store_val::StoreVal>>> {
            if store.props_is_empty() {
                return None;
            }
            let mut runs = Vec::new();
            for r in [b2.0..f2.0, f1.0..b2.0, b1.0..f1.0] {
                for (seg, set) in store.prop_runs(r) {
                    runs.push((seg.len(), set.clone()));
                }
            }
            Some(romacs_store::Runs::from_runs(runs))
        };
        match self.vm.objects.entry_mut(index) {
            data::Object::Buffer(b) => {
                if let Some(runs) = splice_runs(b.store()) {
                    let uninterned = b.has_uninterned_key;
                    b.prop_splice(b1.0..f2.0, runs, uninterned);
                }
                Ok(())
            }
            data::Object::ByteBuffer(b) => {
                if let Some(runs) = splice_runs(b.store()) {
                    b.store_mut().splice_props(b1.0..f2.0, runs);
                }
                Ok(())
            }
            _ => Err(Fault::Error("buffer required".into())),
        }
    }

    /// set_text_properties_1 clears the regions ARGS as given (from the
    /// first's start to the second's end when SPAN's lengths differ) before
    /// the graft: set_properties records each removed property of each run.
    fn record_regions_cleared(&mut self, index: usize, [a1, b1, a2, b2]: [i64; 4], [s1, e1, s2, e2]: [i64; 4]) -> std::result::Result<(), Fault> {
        if e1 - s1 == e2 - s2 {
            self.record_properties_cleared(index, a1, b1)?;
            self.record_properties_cleared(index, a2, b2)
        } else {
            self.record_properties_cleared(index, a1.min(b2), a1.max(b2))
        }
    }

    /// set_properties' undo records for clearing FROM..TO's properties:
    /// (nil PROP VALUE BEG . END) for each property of each run, in order.
    fn record_properties_cleared(&mut self, index: usize, from: i64, to: i64) -> std::result::Result<(), Fault> {
        if from == to || self.vm.undo_list_of(index) == Value::TRUE { return Ok(()); }
        let pool = &self.vm.store_pool;
        let collect_runs = |store: &crate::text::StoreBuf, range: std::ops::Range<usize>, char_at: &dyn Fn(usize) -> crate::Result<i64>| -> crate::Result<Vec<(i64, i64, Vec<(crate::properties::Key, Value)>)>> {
            if store.props_is_empty() {
                return Ok(Vec::new());
            }
            store.prop_runs(range)
                .filter(|(_, set)| !set.is_empty())
                .map(|(r, set)| {
                    let ps = set.props().iter().map(|p| (crate::store_val::key_from_store(p.key), pool.resolve(&p.value))).collect();
                    Ok((char_at(r.start)?, char_at(r.end)?, ps))
                })
                .collect()
        };
        let runs: Vec<(i64, i64, Vec<(crate::properties::Key, Value)>)> = match &self.vm.objects[index] {
            data::Object::Buffer(b) => {
                let range = b.byte_of_char(CharOffset((from - 1) as usize)).map_err(Fault::Error)?.0
                    ..b.byte_of_char(CharOffset((to - 1) as usize)).map_err(Fault::Error)?.0;
                collect_runs(b.store(), range, &|p| b.char_of_byte(ByteOffset(p)).map(|c| c.0 as i64 + 1)).map_err(Fault::Error)?
            }
            data::Object::ByteBuffer(b) => {
                collect_runs(b.store(), (from - 1) as usize..(to - 1) as usize, &|p| Ok(p as i64 + 1)).map_err(Fault::Error)?
            }
            _ => return Err(Fault::Error("buffer required".into())),
        };
        for (beg, end, properties) in runs {
            for (key, value) in properties {
                self.vm.record_property_change(beg, end, key.symbol(), value).map_err(Fault::Error)?;
            }
        }
        Ok(())
    }

    /// The markers, overlay ends and sharing buffers' views inside the
    /// span, at their characters before the swap.
    fn transpose_places(&mut self, index: usize, [s1, _, _, e2]: [i64; 4]) -> std::result::Result<Vec<Place>, Fault> {
        let family = match self.vm.text_family(index) { f if f.is_empty() => vec![index], f => f };
        let buffers: Vec<Value> = family.iter().map(|&i| Value::reference(i + 1, 0)).collect();
        let mut members: Vec<usize> = family.iter().flat_map(|&i| self.vm.buffer_referrers(i)).collect();
        members.sort_unstable();
        members.dedup();
        let char_at = |vm: &Vm, byte: u32| -> crate::Result<i64> {
            Ok(match &vm.objects[index] {
                data::Object::Buffer(b) => b.char_of_byte(ByteOffset(byte as usize))?.0 as i64 + 1,
                _ => byte as i64 + 1,
            })
        };
        let resolve = |vm: &Vm, anchor: AnchorId| match &vm.objects[index] {
            data::Object::Buffer(b) => b.store().markers().resolve(anchor),
            data::Object::ByteBuffer(b) => b.store().markers().resolve(anchor),
            _ => None,
        };
        let inside = |c: i64| c > s1 && c < e2;
        let mut places = Vec::new();
        for i in members {
            match &self.vm.objects[i] {
                data::Object::Marker(m) if buffers.contains(&m.buffer) => {
                    let Some(anchor) = m.anchor else { continue };
                    let Some(byte) = resolve(self.vm, anchor) else { continue };
                    let at = char_at(self.vm, byte as u32).map_err(Fault::Error)?;
                    if at >= s1 && at < e2 { places.push(Place::Marker(anchor, m.bias, at)); }
                }
                data::Object::Overlay(o) if buffers.contains(&o.buffer) => {
                    let Some(id) = o.id else { continue };
                    let Some(store) = self.vm.overlay_store(o.buffer) else { continue };
                    let Some(r) = store.store().overlays().range(id) else { continue };
                    let at = |byte: usize| store.char_of_byte(ByteOffset(byte)).map(|c| c.0 as i64 + 1).map_err(Fault::Error);
                    let (a, z) = (at(r.start)?, at(r.end)?);
                    if inside(a) || inside(z) { places.push(Place::Overlay(o.buffer, Value::reference(i + 1, 0), a, z)); }
                }
                _ => {}
            }
        }
        for &other in family.iter().filter(|&&i| i != index) {
            let data::Object::Buffer(b) = &self.vm.objects[other] else { continue };
            let r = b.accessible();
            let view = [r.start, b.point, r.end].map(|p| b.char_of_byte(p).map(|c| c.0 as i64 + 1));
            let [begv, pt, zv] = view.into_iter().collect::<crate::Result<Vec<_>>>().map_err(Fault::Error)?[..] else { unreachable!() };
            if [begv, pt, zv].iter().any(|&c| c >= s1 && c < e2) { places.push(Place::View(other, [begv, pt, zv])); }
        }
        Ok(places)
    }

    /// The pins of buffer INDEX's text (`match_save.rs`) at their
    /// characters before the swap: those in the span.
    fn transpose_pinned(&self, index: usize, [s1, _, _, e2]: [i64; 4]) -> crate::Result<Vec<(AnchorId, i64)>> {
        let char_at = |byte: usize| -> crate::Result<i64> {
            Ok(match &self.vm.objects[index] {
                data::Object::Buffer(b) => b.char_of_byte(ByteOffset(byte))?.0 as i64 + 1,
                _ => byte as i64 + 1,
            })
        };
        let (markers, len) = match &self.vm.objects[index] {
            data::Object::Buffer(b) => (b.store().markers(), b.len_bytes()),
            data::Object::ByteBuffer(b) => (b.store().markers(), b.len_bytes()),
            _ => return Ok(Vec::new()),
        };
        let mut out = Vec::new();
        for (id, byte, _) in markers.between(0, len) {
            if id.origin == crate::match_save::PIN_ORIGIN {
                let at = char_at(byte)?;
                if at >= s1 && at < e2 {
                    out.push((id, at));
                }
            }
        }
        Ok(out)
    }

    /// PINNED at their characters after the swap, moved by MOVED, as
    /// GNU's transpose_markers moves the markers in the span.
    fn transpose_pins(&mut self, index: usize, pinned: Vec<(AnchorId, i64)>, moved: impl Fn(i64) -> i64) -> crate::Result<()> {
        for (id, at) in pinned {
            let to = match &self.vm.objects[index] {
                data::Object::Buffer(b) => b.byte_of_char(CharOffset((moved(at) - 1) as usize))?.0,
                _ => (moved(at) - 1) as usize,
            };
            match self.vm.objects.entry_mut(index) {
                data::Object::Buffer(b) => { crate::text::apply_store_marker(b.store_mut(), id, Some((to, romacs_store::Bias::Left)))?; }
                data::Object::ByteBuffer(b) => { crate::text::apply_store_marker(b.store_mut(), id, Some((to, romacs_store::Bias::Left)))?; }
                _ => {}
            }
        }
        Ok(())
    }

    /// PLACES at their characters after the swap: markers and sharing
    /// buffers' views moved by MOVED, overlays where they were.
    fn transpose_place(&mut self, index: usize, places: Vec<Place>, moved: impl Fn(i64) -> i64) -> std::result::Result<(), Fault> {
        let byte = |vm: &Vm, c: i64| -> crate::Result<u32> {
            Ok(match &vm.objects[index] {
                data::Object::Buffer(b) => b.byte_of_char(CharOffset((c - 1) as usize))?.0 as u32,
                _ => (c - 1) as u32,
            })
        };
        for place in places {
            match place {
                Place::Marker(anchor, bias, at) => {
                    let to = byte(self.vm, moved(at)).map_err(Fault::Error)? as usize;
                    match self.vm.objects.entry_mut(index) {
                        data::Object::Buffer(b) => { crate::text::apply_store_marker(b.store_mut(), anchor, Some((to, bias))).map_err(Fault::Error)?; }
                        data::Object::ByteBuffer(b) => { crate::text::apply_store_marker(b.store_mut(), anchor, Some((to, bias))).map_err(Fault::Error)?; }
                        _ => {}
                    }
                }
                Place::Overlay(buffer, overlay, a, z) => {
                    let Some(data::Object::Overlay(o)) = self.vm.object_if(overlay) else { continue };
                    let Some(id) = o.id else { continue };
                    let target = self.vm.overlay_store_mut(buffer).map_err(Fault::Error)?;
                    let at = |t: &crate::annotations::AnnotatedBuffer, c: i64| t.byte_of_char(CharOffset((c - 1) as usize)).map(|b| b.0).map_err(Fault::Error);
                    let (a, z) = (at(target, a)?, at(target, z)?);
                    let _ = crate::text::apply_store_overlay(
                        target.store_mut(),
                        id,
                        romacs_store::OverlayEdit::Move { range: a..z },
                    )
                    .map_err(Fault::Error)?;
                }
                Place::View(other, [begv, pt, zv]) => {
                    let [begv, pt, zv] = [begv, pt, zv].map(|c| byte(self.vm, moved(c)).map(|b| ByteOffset(b as usize)));
                    let (begv, pt, zv) = (begv.map_err(Fault::Error)?, pt.map_err(Fault::Error)?, zv.map_err(Fault::Error)?);
                    // Moved apart, they still make a view: point inside its
                    // narrowing.  GNU fetches the three markers as they are,
                    // which can leave BEGV after ZV; Romacs keeps a view.
                    let (begv, zv) = (begv.min(zv), begv.max(zv));
                    if let data::Object::Buffer(b) = self.vm.objects.entry_mut(other) { b.set_view(begv..zv, pt.clamp(begv, zv)); }
                }
            }
        }
        Ok(())
    }
}
