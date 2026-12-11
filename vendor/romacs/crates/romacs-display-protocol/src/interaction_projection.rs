//! Where a surface point lands in the presentation the compositor is drawing.
//!
//! A glyph hit test takes a [`PresentationFramePoint`], and a
//! `PresentationFramePoint` can only be built by mapping a surface point through
//! a witness — a [`PresentMapping`](crate::present_mapping::PresentMapping) or
//! an [`InteractionProjection`]. There is no constructor that takes two `f32`s,
//! so a hit test always names the presentation its point belongs to.

use crate::PresentationId;
use crate::geometry::{FrameSpace, GeometryPoint, LogicalPixels, RootSurfaceSpace};

/// The coordinate space of one presentation's frame.
///
/// Which presentation is a runtime value, not a type parameter: the compositor
/// holds one presentation at a time and the answer must name it, so it rides in
/// [`PresentationFramePoint`] rather than in this marker.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PresentationFrameSpace {}

/// A point known to be in the frame space of `presentation`.
///
/// Only [`InteractionProjection`] and `PresentMapping` produce one, and both
/// produce it by applying the same transform the frame was drawn with. A point
/// that reached here therefore agrees with the pixels, which is the whole
/// property hit testing needs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresentationFramePoint {
    presentation: PresentationId,
    point: GeometryPoint<PresentationFrameSpace, LogicalPixels>,
}

impl PresentationFramePoint {
    /// The witnessed point, for a caller that already holds the transform.
    #[must_use]
    pub(crate) const fn from_witnessed(
        presentation: PresentationId,
        point: GeometryPoint<PresentationFrameSpace, LogicalPixels>,
    ) -> Self {
        Self {
            presentation,
            point,
        }
    }

    #[must_use]
    pub const fn presentation(self) -> PresentationId {
        self.presentation
    }

    #[must_use]
    pub fn x(self) -> f32 {
        self.point.x()
    }

    #[must_use]
    pub fn y(self) -> f32 {
        self.point.y()
    }

    /// The same point, named in the space the glyph buffer was laid out in.
    ///
    /// [`PresentationFrameSpace`] and [`FrameSpace`] are one space under two
    /// names: the projection maps into it, and the layout pass emits every
    /// glyph rect in it. Reconciling the names once, here, is what lets a hit
    /// test over glyphs demand a witnessed point instead of two `f32`s — each
    /// call site that instead rebuilt a `FrameSpace` point from coordinates
    /// would be a place raw ones could be substituted.
    #[must_use]
    pub fn in_frame_space(self) -> GeometryPoint<FrameSpace, LogicalPixels> {
        GeometryPoint::try_from_units(self.point.x_unit(), self.point.y_unit())
            .expect("a validated logical-pixel pair stays valid when its space is renamed")
    }
}

/// How a surface point maps into one presentation's frame: the compositor
/// draws every pane where the presentation puts it, so by identity.
#[derive(Clone, Debug, PartialEq)]
pub struct InteractionProjection {
    presentation: PresentationId,
}

impl InteractionProjection {
    /// The projection for PRESENTATION.
    #[must_use]
    pub fn settled(presentation: PresentationId) -> Self {
        Self { presentation }
    }

    #[must_use]
    pub const fn presentation(&self) -> PresentationId {
        self.presentation
    }

    /// Where `point` lands in the presentation, or `None` when it is outside
    /// representable geometry.
    #[must_use]
    pub fn map(
        &self,
        point: GeometryPoint<RootSurfaceSpace, LogicalPixels>,
    ) -> Option<PresentationFramePoint> {
        let mapped =
            GeometryPoint::<PresentationFrameSpace, LogicalPixels>::from_px(point.x(), point.y())
                .ok()?;
        Some(PresentationFramePoint::from_witnessed(
            self.presentation,
            mapped,
        ))
    }
}

#[cfg(test)]
mod tests;
