//! A property change planned over a region already checked: the common
//! half of `property_plan` and of [`Vm::property_plan_whole`], which a
//! buffer's owner uses over its own text whatever the narrowing.

use super::{Change, Pairs, PropertyEdit, PropertyPlan, Region};
use crate::coordinates::ByteOffset;
use crate::data::Object;
use crate::properties::Key;
use crate::{Value, Vm};

impl Vm {
    /// EDIT over BYTES of BUFFER whatever its restriction, with no change
    /// hooks: how a buffer's owner (a terminal) decorates its own text, as
    /// it edits that text in full-buffer coordinates.
    pub(crate) fn property_plan_whole(
        &mut self,
        edit: &PropertyEdit,
        buffer: Value,
        bytes: std::ops::Range<ByteOffset>,
    ) -> std::result::Result<Option<PropertyPlan>, crate::prim::Fault> {
        use crate::prim::Fault;
        let plist = match edit {
            PropertyEdit::Add(plist) | PropertyEdit::Set(plist) => self.text_property_pairs(*plist)?,
            _ => Vec::new(),
        };
        let Some(Object::Buffer(text)) = self.object_if(buffer) else { return Err(Fault::Wrong("bufferp", buffer)) };
        if bytes.is_empty() || bytes.end > ByteOffset(text.len_bytes()) {
            return Ok(None);
        }
        let char_of = |at| text.char_of_byte(at).map(|c| i64::try_from(c.0).unwrap_or(i64::MAX) + 1).map_err(Fault::Error);
        let chars = (char_of(bytes.start)?, char_of(bytes.end)?);
        let region = Region { range: bytes, chars, buffer: true, has_intervals: text.has_intervals(), whole: false };
        self.plan_over_region(edit, &plist, buffer, &region, false)
    }

    /// The plan of EDIT, its pairs PLIST, over REGION of OBJECT.
    pub(super) fn plan_over_region(
        &mut self,
        edit: &PropertyEdit,
        plist: &[(Value, Value)],
        object: Value,
        region: &Region,
        force: bool,
    ) -> std::result::Result<Option<PropertyPlan>, crate::prim::Fault> {
        use crate::prim::Fault;
        let range = region.range.clone();
        let buffer = region.buffer;
        let (start, end) = if buffer { region.chars } else { (0, 0) };
        if matches!(edit, PropertyEdit::Set(_)) && plist.is_empty() {
            // A nil plist over a whole string drops its intervals; text
            // that never had any is left alone (nil).
            if !region.has_intervals && !force { return Ok(None); }
            if region.whole && !buffer {
                return Ok(Some(PropertyPlan { object, start, end, first: range.start, range, change: Change::Reset }));
            }
        }
        let keyed = |vm: &Self, pairs: &[(Value, Value)]| pairs.iter().map(|&(k, v)| Ok((vm.text_property_key(k)?, v))).collect::<std::result::Result<Vec<_>, Fault>>();
        let change = match edit {
            PropertyEdit::Add(_) => Change::Add(Pairs::Many(keyed(self, plist)?)),
            PropertyEdit::Put(property, value) => Change::Add(Pairs::One([(self.text_property_key(*property)?, *value)])),
            PropertyEdit::Set(_) => Change::Set(Pairs::Many(keyed(self, plist)?)),
            PropertyEdit::Remove(names) => Change::Remove(names.iter().map(|&name| self.text_property_key(name)).collect::<std::result::Result<_, _>>()?),
            PropertyEdit::Face { face, append } => Change::Face { face: *face, append: *append },
        };
        // Where the text first differs from what CHANGE leaves: there GNU's
        // walk starts changing intervals.  Each key's search passes over
        // the stretches that already read its value.
        let unlike = |key: Key, value: Option<Value>| self.runs_first_unlike(object, range.clone(), key, value);
        let first = match &change {
            Change::Add(pairs) => pairs.iter().filter_map(|&(key, value)| unlike(key, Some(value))).min(),
            Change::Remove(keys) => keys.iter().filter_map(|&key| unlike(key, None)).min(),
            Change::Face { face, .. } => unlike(Key::FACE, Some(*face)),
            Change::Set(_) | Change::Reset => Some(range.start),
        };
        let Some(first) = first.or(force.then_some(range.start)) else { return Ok(None) };
        Ok(Some(PropertyPlan { object, start, end, range, first, change }))
    }
}
