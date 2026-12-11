//! A frame's glyphs, shared by every copy of the frame until one of them
//! changes its glyphs: copying a frame copies two counts, and the copy that
//! edits its glyphs takes them for its own then (copy on write). A layout
//! engine keeps the frame it sends to the renderer, for a blink or a moved
//! cursor; neither copy pays for the thousands of glyphs it shares.
//!
//! The glyphs are the windows' and then the bars' (the tab bar and the
//! pane headers), each in its own share: a moved cursor paints the bars again and
//! leaves the windows' glyphs shared. Read, they are one sequence.
use super::FrameGlyph;
use std::sync::Arc;

/// The glyphs in order.
pub type Iter<'a> = std::iter::Chain<std::slice::Iter<'a, FrameGlyph>, std::slice::Iter<'a, FrameGlyph>>;
/// Some glyphs in order (`Glyphs::range`).
pub type Range<'a> = std::iter::Take<std::iter::Skip<Iter<'a>>>;

/// Room for a tab bar's and a few pane headers' glyphs, so painting them
/// grows no vector.
const BARS_ROOM: usize = 512;

/// The glyphs of a `FrameGlyphBuffer`, read as one sequence: the windows',
/// then the bars'. A mutable use copies the part it changes first, when
/// another frame shares it.
#[derive(Default, Clone)]
pub struct Glyphs {
    body: Arc<Vec<FrameGlyph>>,
    bars: Arc<Vec<FrameGlyph>>,
    /// Whether a glyph added now is a bar's.
    at_bars: bool,
}

impl Glyphs {
    /// No glyphs, with room for CAPACITY.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self { body: Arc::new(Vec::with_capacity(capacity)), ..Self::default() }
    }

    /// Whether these are OTHER's very glyphs, not a copy, the bars aside.
    #[must_use]
    pub fn shares(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.body, &other.body)
    }

    /// From here on, the glyphs added are the bars'.
    pub fn begin_bars(&mut self) {
        self.at_bars = true;
        if self.bars.is_empty() { Arc::make_mut(&mut self.bars).reserve(BARS_ROOM); }
    }

    /// The glyphs as they were before `begin_bars`: the bars' are gone and
    /// the windows' stay shared.
    pub fn drop_bars(&mut self) {
        (self.bars, self.at_bars) = (Arc::default(), false);
    }

    /// The bars' glyphs alone.
    #[must_use]
    pub fn bars(&self) -> &[FrameGlyph] {
        &self.bars
    }

    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.body.len() + self.bars.len()
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&FrameGlyph> {
        self.body.get(index).or_else(|| self.bars.get(index - self.body.len()))
    }

    /// The glyphs RANGE covers.
    ///
    /// # Panics
    ///
    /// Past the end, as a slice's index.
    pub fn range(&self, range: std::ops::Range<usize>) -> Range<'_> {
        assert!(range.start <= range.end && range.end <= self.len(), "glyph range {range:?} past {}", self.len());
        self.iter().skip(range.start).take(range.end - range.start)
    }

    #[inline]
    pub fn get_mut(&mut self, index: usize) -> Option<&mut FrameGlyph> {
        let body = self.body.len();
        if index < body { Arc::make_mut(&mut self.body).get_mut(index) } else { Arc::make_mut(&mut self.bars).get_mut(index - body) }
    }

    #[inline]
    #[must_use]
    pub fn first(&self) -> Option<&FrameGlyph> {
        self.get(0)
    }

    #[inline]
    #[must_use]
    pub fn last(&self) -> Option<&FrameGlyph> {
        self.bars.last().or_else(|| self.body.last())
    }

    #[inline]
    pub fn iter(&self) -> Iter<'_> {
        self.body.iter().chain(self.bars.iter())
    }

    #[inline]
    pub fn iter_mut(&mut self) -> std::iter::Chain<std::slice::IterMut<'_, FrameGlyph>, std::slice::IterMut<'_, FrameGlyph>> {
        Arc::make_mut(&mut self.body).iter_mut().chain(Arc::make_mut(&mut self.bars).iter_mut())
    }

    #[expect(clippy::inline_always, reason = "the push's own part, inlined with it")]
    #[inline(always)]
    fn adding(&mut self) -> &mut Vec<FrameGlyph> {
        Arc::make_mut(if self.at_bars { &mut self.bars } else { &mut self.body })
    }

    /// The last glyph.
    #[inline]
    pub fn last_mut(&mut self) -> Option<&mut FrameGlyph> {
        if self.bars.is_empty() { Arc::make_mut(&mut self.body).last_mut() } else { Arc::make_mut(&mut self.bars).last_mut() }
    }

    /// Take the glyph at INDEX out.
    ///
    /// # Panics
    ///
    /// Past the end, as a vector's `remove`.
    pub fn remove(&mut self, index: usize) -> FrameGlyph {
        let body = self.body.len();
        if index < body { Arc::make_mut(&mut self.body).remove(index) } else { Arc::make_mut(&mut self.bars).remove(index - body) }
    }

    #[expect(clippy::inline_always, reason = "a layout pushes thousands of glyphs a frame: each is built in place only where the push is inlined into its builder")]
    #[inline(always)]
    pub fn push(&mut self, glyph: FrameGlyph) {
        self.adding().push(glyph);
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&FrameGlyph) -> bool) {
        Arc::make_mut(&mut self.body).retain(&mut keep);
        Arc::make_mut(&mut self.bars).retain(keep);
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The glyphs as one vector.
    #[must_use]
    pub fn to_vec(&self) -> Vec<FrameGlyph> {
        self.iter().cloned().collect()
    }

    /// The glyphs as one vector, taken without a copy where none shares them.
    #[must_use]
    pub fn into_vec(self) -> Vec<FrameGlyph> {
        let mut body = Arc::unwrap_or_clone(self.body);
        body.extend(Arc::unwrap_or_clone(self.bars));
        body
    }
}

impl std::fmt::Debug for Glyphs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl std::ops::Index<usize> for Glyphs {
    type Output = FrameGlyph;
    #[inline]
    fn index(&self, index: usize) -> &FrameGlyph {
        let body = self.body.len();
        if index < body { &self.body[index] } else { &self.bars[index - body] }
    }
}

impl std::ops::IndexMut<usize> for Glyphs {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut FrameGlyph {
        let body = self.body.len();
        if index < body { &mut Arc::make_mut(&mut self.body)[index] } else { &mut Arc::make_mut(&mut self.bars)[index - body] }
    }
}

impl Extend<FrameGlyph> for Glyphs {
    fn extend<I: IntoIterator<Item = FrameGlyph>>(&mut self, glyphs: I) {
        self.adding().extend(glyphs);
    }
}

impl PartialEq for Glyphs {
    fn eq(&self, other: &Self) -> bool {
        (self.shares(other) && Arc::ptr_eq(&self.bars, &other.bars))
            || (self.len() == other.len() && self.iter().eq(other.iter()))
    }
}

impl From<Vec<FrameGlyph>> for Glyphs {
    fn from(glyphs: Vec<FrameGlyph>) -> Self {
        Self { body: Arc::new(glyphs), ..Self::default() }
    }
}

impl<'a> IntoIterator for &'a Glyphs {
    type Item = &'a FrameGlyph;
    type IntoIter = Iter<'a>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &'a mut Glyphs {
    type Item = &'a mut FrameGlyph;
    type IntoIter = std::iter::Chain<std::slice::IterMut<'a, FrameGlyph>, std::slice::IterMut<'a, FrameGlyph>>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl PartialEq<Glyphs> for Vec<FrameGlyph> {
    fn eq(&self, other: &Glyphs) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}
