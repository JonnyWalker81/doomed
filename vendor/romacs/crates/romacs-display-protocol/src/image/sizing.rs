//! Image coordinate spaces, size limits, rotation, and GNU geometry resolution.

use std::marker::PhantomData;

/// Coordinate space carried by an [`ImageExtent`].
///
/// The marker never exists at runtime. It makes native decoder pixels,
/// logical layout pixels, GPU raster pixels, and GNU-reported image pixels
/// incompatible at compile time even though all four use the same integer
/// representation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageNativeSpace;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageLayoutSpace;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageRasterSpace;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageReportedSpace;

/// A two-dimensional image extent whose coordinate space is part of its type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageExtent<Space> {
    width: u32,
    height: u32,
    space: PhantomData<fn() -> Space>,
}

impl<Space> ImageExtent<Space> {
    #[must_use]
    pub const fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            space: PhantomData,
        }
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub const fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

pub type ImageNativeExtent = ImageExtent<ImageNativeSpace>;
pub type ImageLayoutExtent = ImageExtent<ImageLayoutSpace>;
pub type ImageRasterExtent = ImageExtent<ImageRasterSpace>;
pub type ImageReportedExtent = ImageExtent<ImageReportedSpace>;

/// Finite, positive source dimensions before conversion to integer pixels.
///
/// Vector documents may have fractional dimensions. Keep these distinct from
/// pixel extents: GNU truncates native dimensions before scaling, but uses
/// their full precision when a requested axis determines the aspect ratio.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageIntrinsicExtent {
    width: f64,
    height: f64,
}

impl ImageIntrinsicExtent {
    #[must_use]
    pub fn new(width: f64, height: f64) -> Option<Self> {
        (width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0)
            .then_some(Self { width, height })
    }

    #[must_use]
    pub const fn dimensions(self) -> (f64, f64) {
        (self.width, self.height)
    }

    /// The integer extent this source occupies once it is rasterized.
    ///
    /// GNU compares integer decoded dimensions, so a fractional extent is
    /// compared with its ceiling: a vector document that is over a limit after
    /// rounding is over the limit.
    #[must_use]
    pub fn native_ceiling(self) -> ImageNativeExtent {
        ImageNativeExtent::new(intrinsic_bound(self.width), intrinsic_bound(self.height))
    }
}

impl From<ImageNativeExtent> for ImageIntrinsicExtent {
    fn from(native: ImageNativeExtent) -> Self {
        Self {
            width: f64::from(native.width().max(1)),
            height: f64::from(native.height().max(1)),
        }
    }
}

/// GNU `max-image-size` resolved into the native-pixel bound it implies.
///
/// GNU refuses an image whose *native* extent — before `:width`, `:max-width`
/// and `:rotation` — exceeds the limit, and it does so before the loader has
/// allocated a single pixel (`check_image_size`, `src/image.c:1811-1836`):
///
/// - an integer limits both axes to that many pixels;
/// - a float limits each axis to that fraction of the frame's own pixel extent,
///   so the two axes carry *different* bounds;
/// - anything non-numeric is no limit at all.
///
/// Resolving a Lisp value plus a frame into this one value, on the frame the
/// image is being looked up on, is what lets the refusal happen at the load
/// rather than after it: the comparison at the decoder cannot disagree with the
/// comparison at the caller, and a loader cannot be in the state of "the limit
/// was never resolved".
///
/// The bound is stored as a native-pixel extent rather than as the raw float
/// because [`ImageNativeExtent`] saturates at `u32::MAX`: a ratio larger than
/// any representable image degenerates to [`Self::UNLIMITED`] instead of
/// becoming an "infinite but not really" special case every caller must
/// remember to handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageSizeLimit {
    maximum: ImageNativeExtent,
}

impl ImageSizeLimit {
    /// No limit: GNU's non-numeric `max-image-size`, and the saturation point
    /// of every bound wider than the extent type can represent.
    pub const UNLIMITED: Self = Self {
        maximum: ImageNativeExtent::new(u32::MAX, u32::MAX),
    };

    /// GNU's `FIXNUMP (Vmax_image_size)` arm: one absolute pixel bound for both
    /// axes. A non-positive value permits nothing, which is the same verdict
    /// `width <= XFIXNUM (Vmax_image_size)` reaches for every real extent.
    #[must_use]
    pub fn from_axis_pixels(pixels: i64) -> Self {
        let bound = match u32::try_from(pixels) {
            Ok(bound) => bound,
            Err(_) if pixels < 0 => 0,
            Err(_) => u32::MAX,
        };
        Self {
            maximum: ImageNativeExtent::new(bound, bound),
        }
    }

    /// GNU's `FLOATP (Vmax_image_size)` arm: a fraction of this frame's pixel
    /// extent, per axis.
    ///
    /// `frame` is `None` for GNU's null-frame case, which compares against a
    /// fixed 1024x1024 (`src/image.c:1830`).
    #[must_use]
    pub fn from_frame_ratio(ratio: f64, frame: Option<ImageNativeExtent>) -> Self {
        let (frame_width, frame_height) = match frame {
            Some(frame) => (f64::from(frame.width()), f64::from(frame.height())),
            None => (1024.0, 1024.0),
        };
        Self {
            maximum: ImageNativeExtent::new(
                ratio_bound(ratio * frame_width),
                ratio_bound(ratio * frame_height),
            ),
        }
    }

    /// The largest native extent this limit admits.
    #[must_use]
    pub const fn maximum(self) -> ImageNativeExtent {
        self.maximum
    }

    /// GNU `check_image_size` for a decoded, integer-valued native extent.
    #[must_use]
    pub const fn permits(self, native: ImageNativeExtent) -> bool {
        // GNU's first arm: a non-positive extent is not a size at all
        // (`src/image.c:1816`). Header-derived extents are always positive, so
        // this only ever fires for a caller that invented one.
        if native.width() == 0 || native.height() == 0 {
            return false;
        }
        native.width() <= self.maximum.width() && native.height() <= self.maximum.height()
    }
}

impl Default for ImageSizeLimit {
    /// GNU's documented default: `MAX_IMAGE_SIZE 10.0` (`src/image.c:1740`)
    /// measured against GNU's own unknown-frame size.
    fn default() -> Self {
        Self::from_frame_ratio(10.0, None)
    }
}

/// `width <= X` for an integer width is `width <= floor (X)`.
///
/// A bound that is not a number, or not positive, admits nothing — which is
/// the verdict the comparison itself reaches, since every comparison against a
/// NaN is false. An infinite ratio is GNU's "no limit at all" and saturates to
/// the widest extent the type can hold.
fn ratio_bound(bound: f64) -> u32 {
    if bound.is_nan() || bound <= 0.0 {
        return 0;
    }
    if bound >= f64::from(u32::MAX) {
        return u32::MAX;
    }
    bound.floor() as u32
}

/// The integer extent a fractional source extent is compared as.
fn intrinsic_bound(dimension: f64) -> u32 {
    if dimension.is_nan() || dimension <= 0.0 {
        return 0;
    }
    if dimension >= f64::from(u32::MAX) {
        return u32::MAX;
    }
    dimension.ceil() as u32
}

/// An image the loader refuses because of [`ImageSizeLimit`].
///
/// GNU reports this through `image_size_error` (`src/image.c:1432`), which logs
/// [`Self::MESSAGE`] rather than signalling: redisplay must not be interrupted
/// by an image it cannot show, and the failed image keeps its placeholder slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OversizedImage {
    extent: ImageNativeExtent,
    limit: ImageSizeLimit,
}

impl OversizedImage {
    /// GNU's `image_size_error` text, verbatim.
    pub const MESSAGE: &'static str = "Invalid image size (see `max-image-size')";

    #[must_use]
    pub const fn new(extent: ImageNativeExtent, limit: ImageSizeLimit) -> Self {
        Self { extent, limit }
    }

    /// The native extent that was refused.
    #[must_use]
    pub const fn extent(self) -> ImageNativeExtent {
        self.extent
    }

    /// The limit that refused it.
    #[must_use]
    pub const fn limit(self) -> ImageSizeLimit {
        self.limit
    }
}

/// All extents derived for one decoded image realization.
///
/// Keeping the spaces in one value gives bitmap and SVG decoders one sizing
/// operation and one rotation operation. Callers can no longer independently
/// recompute one of the three output extents with subtly different rounding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ResolvedImageGeometry {
    layout: ImageLayoutExtent,
    reported: ImageReportedExtent,
    raster: ImageRasterExtent,
}

impl ResolvedImageGeometry {
    #[must_use]
    pub const fn new(
        layout: ImageLayoutExtent,
        reported: ImageReportedExtent,
        raster: ImageRasterExtent,
    ) -> Self {
        Self {
            layout,
            reported,
            raster,
        }
    }

    #[must_use]
    pub const fn layout(self) -> ImageLayoutExtent {
        self.layout
    }

    #[must_use]
    pub const fn reported(self) -> ImageReportedExtent {
        self.reported
    }

    #[must_use]
    pub const fn raster(self) -> ImageRasterExtent {
        self.raster
    }

    #[must_use]
    pub const fn with_raster(self, raster: ImageRasterExtent) -> Self {
        Self { raster, ..self }
    }

    #[must_use]
    pub fn oriented(self, rotation: ImageRotation) -> Self {
        Self {
            layout: rotation.orient_extent(self.layout),
            reported: rotation.orient_extent(self.reported),
            raster: rotation.orient_extent(self.raster),
        }
    }
}

/// One resolved image realization for one frame presentation.
///
/// - `layout_scale` maps native/GNU image pixels into **logical** layout pixels
///   (same space as `frame-char-width`).
/// - `device_scale` maps those logical pixels to physical texture pixels.
/// - `report_scale` maps layout pixels back to **GNU `Fimage_size` / image-pixel**
///   space (`PIXELS` non-nil). For `:scale default` this is the frame device
///   scale (layout was divided by it); otherwise it is 1.
///
/// The three factors travel together so pending layout, decoded metadata, and
/// GPU upload cannot consult different scale-factor snapshots.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageRealization {
    layout_scale_bits: u32,
    device_scale_bits: u32,
    report_scale_bits: u32,
}

impl ImageRealization {
    #[must_use]
    pub fn new(layout_scale: f32, device_scale: f32, report_scale: f32) -> Self {
        let layout_scale = if layout_scale.is_finite() && layout_scale >= 0.0 {
            layout_scale
        } else {
            1.0
        };
        let device_scale = if device_scale.is_finite() && device_scale > 0.0 {
            device_scale
        } else {
            1.0
        };
        let report_scale = if report_scale.is_finite() && report_scale > 0.0 {
            report_scale
        } else {
            1.0
        };
        Self {
            // Normalize signed zero so equal numeric realizations have one
            // cache identity.
            layout_scale_bits: if layout_scale == 0.0 {
                0.0_f32.to_bits()
            } else {
                layout_scale.to_bits()
            },
            device_scale_bits: device_scale.to_bits(),
            report_scale_bits: report_scale.to_bits(),
        }
    }

    /// Convenience when layout already lives in GNU image-pixel space
    /// (`report_scale = 1`).
    #[must_use]
    pub fn with_device_scale(layout_scale: f32, device_scale: f32) -> Self {
        Self::new(layout_scale, device_scale, 1.0)
    }

    #[must_use]
    pub fn layout_scale(self) -> f32 {
        f32::from_bits(self.layout_scale_bits)
    }

    #[must_use]
    pub fn device_scale(self) -> f32 {
        f32::from_bits(self.device_scale_bits)
    }

    #[must_use]
    pub fn report_scale(self) -> f32 {
        f32::from_bits(self.report_scale_bits)
    }

    /// Convert a GNU image dimension to integer logical layout pixels.
    #[must_use]
    pub fn layout_dimension(self, dimension: u32) -> u32 {
        ((f64::from(dimension) * f64::from(self.layout_scale()))
            .round()
            .max(1.0)) as u32
    }

    /// Convert an integer logical extent to physical texture pixels.
    #[must_use]
    pub(crate) fn raster_dimension(self, layout_dimension: u32) -> u32 {
        ((f64::from(layout_dimension) * f64::from(self.device_scale()))
            .ceil()
            .max(1.0)) as u32
    }

    /// Scale factor for GNU `compute_image_size` / Fimage_size pixel space.
    ///
    /// Equal to `layout_scale × report_scale`, with a near-1.0 snap so that
    /// `1/1.25 × 1.25` does not become `1.0000001` and ceil native extents
    /// by an extra pixel.
    #[must_use]
    pub(crate) fn image_pixel_scale(self) -> f64 {
        if (self.report_scale() - 1.0).abs() <= f32::EPSILON {
            return f64::from(self.layout_scale());
        }
        let product = f64::from(self.layout_scale()) * f64::from(self.report_scale());
        if (product - 1.0).abs() < 1e-4 {
            1.0
        } else {
            product
        }
    }

    /// Resolve all image geometry once, then apply GNU's post-sizing rotation
    /// to every coordinate space together.
    #[must_use]
    pub fn resolve_geometry(
        self,
        size: ImageSizeSpec,
        native: impl Into<ImageIntrinsicExtent>,
        rotation: ImageRotation,
    ) -> ResolvedImageGeometry {
        let native = native.into();
        let (layout_width, layout_height) =
            size.desired_intrinsic(native, f64::from(self.layout_scale()));
        let (reported_width, reported_height) =
            size.desired_intrinsic(native, self.image_pixel_scale());
        let raster_width = self.raster_dimension(layout_width);
        let raster_height = self.raster_dimension(layout_height);

        ResolvedImageGeometry::new(
            ImageLayoutExtent::new(layout_width, layout_height),
            ImageReportedExtent::new(reported_width, reported_height),
            ImageRasterExtent::new(raster_width, raster_height),
        )
        .oriented(rotation)
    }
}

impl Default for ImageRealization {
    fn default() -> Self {
        Self::new(1.0, 1.0, 1.0)
    }
}

/// What a spec asks for along one axis.
///
/// GNU resolves `:width` vs `:max-width` by precedence — ":width overrides
/// :max-width" (src/image.c:2767) — which means the two can never both apply.
/// Making that a sum type retires the bug this replaces: the old code kept one
/// `max_width` field that BOTH keys wrote into, so a target silently became a
/// clamp and the aspect ratio was computed against the wrong number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AxisSize {
    /// Nothing requested: the native extent, scaled.
    #[default]
    Native,
    /// `:width` / `:height` — an exact target, itself multiplied by the scale.
    Exact(u32),
    /// `:max-width` / `:max-height` — an upper bound; the other axis follows to
    /// preserve the aspect ratio.
    AtMost(u32),
}

impl AxisSize {
    /// Apply GNU's precedence once, at construction: a target wins over a clamp.
    #[must_use]
    pub fn resolve(target: Option<u32>, at_most: Option<u32>) -> Self {
        match (target, at_most) {
            (Some(target), _) => Self::Exact(target),
            (None, Some(at_most)) => Self::AtMost(at_most),
            (None, None) => Self::Native,
        }
    }

    fn target(self, scale: f64) -> Option<u32> {
        match self {
            // GNU scales the target too (src/image.c:2766).
            Self::Exact(size) => Some(scale_size(size, 1.0, scale)),
            _ => None,
        }
    }

    /// The extent this axis pins, if any. `Native` pins nothing — the answer
    /// is not knowable until the image is decoded.
    #[must_use]
    pub fn pinned(self) -> Option<u32> {
        match self {
            Self::Exact(size) | Self::AtMost(size) => Some(size),
            Self::Native => None,
        }
    }

    fn at_most(self) -> Option<u32> {
        match self {
            Self::AtMost(size) => Some(size),
            _ => None,
        }
    }
}

/// A quarter-turn rotation, the only kind native transforms perform.
///
/// GNU accepts any number for `:rotation` but only multiplies of 90 actually
/// turn the image; everything else is a no-op (src/image.c:2928-2958).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ImageRotation {
    #[default]
    None,
    Quarter,
    Half,
    ThreeQuarter,
}

impl ImageRotation {
    /// GNU's `image_compute_rotation` followed by its 90-degree dispatch.
    #[must_use]
    pub fn from_degrees(degrees: f64) -> Self {
        if !degrees.is_finite() {
            return Self::None;
        }
        // Emacs `mod` keeps the divisor's sign, so -90 → 270, not 90.
        let mut reduced = degrees % 360.0;
        if reduced < 0.0 {
            reduced += 360.0;
        }
        // Snap near-integers; non-multiples of 90 stay upright.
        let nearest = reduced.round();
        if (reduced - nearest).abs() > 1e-6 {
            return Self::None;
        }
        match nearest as i32 {
            0 | 360 => Self::None,
            90 => Self::Quarter,
            180 => Self::Half,
            270 => Self::ThreeQuarter,
            _ => Self::None,
        }
    }

    /// Swap width/height for 90° and 270° turns (GNU after sizing).
    #[must_use]
    pub(crate) fn orient(self, width: u32, height: u32) -> (u32, u32) {
        match self {
            Self::None | Self::Half => (width, height),
            Self::Quarter | Self::ThreeQuarter => (height, width),
        }
    }

    /// Apply the turn without erasing the extent's coordinate-space marker.
    #[must_use]
    pub(crate) fn orient_extent<Space>(self, extent: ImageExtent<Space>) -> ImageExtent<Space> {
        let (width, height) = self.orient(extent.width(), extent.height());
        ImageExtent::new(width, height)
    }
}

/// This is GNU's `compute_image_size` input set (src/image.c:2750). It travels
/// to the decoder because the native size it is resolved against is the
/// decoder's — but for every raster format that size is already in the encoded
/// header, so layout can resolve the same geometry from the header while the
/// decode is still running (see `romacs_renderer_wgpu::image_probe`). Both
/// resolutions must produce the identical extent: they are the same
/// [`ImageRealization::resolve_geometry`] call over the same native size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ImageSizeSpec {
    width: AxisSize,
    height: AxisSize,
}

impl ImageSizeSpec {
    #[must_use]
    pub fn new(width: AxisSize, height: AxisSize) -> Self {
        Self { width, height }
    }

    /// The size a `native_width` x `native_height` image should be drawn at.
    ///
    /// Mirrors GNU `compute_image_size` (src/image.c:2750) step for step.
    #[must_use]
    pub fn desired(self, native_width: u32, native_height: u32, scale: f64) -> (u32, u32) {
        self.desired_intrinsic(
            ImageNativeExtent::new(native_width, native_height).into(),
            scale,
        )
    }

    /// Resolve source dimensions without prematurely rounding vector geometry.
    #[must_use]
    pub(crate) fn desired_intrinsic(self, native: ImageIntrinsicExtent, scale: f64) -> (u32, u32) {
        let (native_width, native_height) = native.dimensions();

        let (mut width, mut height) = match (self.width.target(scale), self.height.target(scale)) {
            // Both given: GNU skips the aspect-preserving work entirely.
            (Some(width), Some(height)) => return (width.max(1), height.max(1)),
            (Some(width), None) => (width, ratio(width, native_width, native_height)),
            (None, Some(height)) => (ratio(height, native_height, native_width), height),
            (None, None) => (
                // GNU compute_image_size passes double dimensions to the
                // integer SIZE parameter of scale_image_size here only.
                scale_size(native_width as u32, 1.0, scale),
                scale_size(native_height as u32, 1.0, scale),
            ),
        };

        // Clamps, each preserving the aspect ratio (src/image.c:2798-2810).
        if let Some(max) = self.width.at_most().filter(|max| *max < width) {
            width = max;
            height = ratio(width, native_width, native_height);
        }
        if let Some(max) = self.height.at_most().filter(|max| *max < height) {
            height = max;
            width = ratio(height, native_height, native_width);
        }

        (width.max(1), height.max(1))
    }
}

/// GNU `scale_image_size` (src/image.c:2700): `size * multiplier / divisor`.
///
/// Uses `ceil` like GNU so fractional SVG/device pixels are never discarded.
fn scale_size(size: u32, divisor: f64, multiplier: f64) -> u32 {
    let scaled = f64::from(size) * multiplier / divisor;
    if scaled.is_finite() && scaled >= 1.0 {
        scaled.ceil() as u32
    } else {
        1
    }
}

/// Keep the aspect ratio: `size * to / from`.
fn ratio(size: u32, from: f64, to: f64) -> u32 {
    scale_size(size, from, to)
}
