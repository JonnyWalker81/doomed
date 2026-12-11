//! Immutable image geometry shared by layout, async decoding, and rendering.

use crate::types::{ImageId, ImageLoadToken};
use std::collections::HashSet;
use std::sync::Arc;

mod animation;
mod sizing;

pub use animation::*;
pub use sizing::*;

/// One renderer-side image lifecycle fact.
///
/// A decode completion belongs to one particular load attempt, while eviction
/// belongs to the stable image identity. Encoding that distinction
/// in the variants makes stale completion handling mandatory and prevents an
/// impossible `DecodeCompleted` event without an attempt token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageStateEvent {
    DecodeCompleted(ImageLoadToken),
    Evicted(ImageId),
}

impl ImageStateEvent {
    #[must_use]
    pub const fn image(self) -> ImageId {
        match self {
            Self::DecodeCompleted(load) => load.image(),
            Self::Evicted(image) => image,
        }
    }
}

/// Image identities retained by accepted or queued render presentations.
///
/// The set is a lifetime fence, not a cache-lookup result: a logically
/// invalidated image remains here until every frame that can draw it has been
/// replaced or discarded. Renderer eviction and physical release must exclude
/// every member.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RetainedImageSet(HashSet<ImageId>);

impl RetainedImageSet {
    #[must_use]
    pub fn contains(&self, image: ImageId) -> bool {
        self.0.contains(&image)
    }

    pub fn insert(&mut self, image: ImageId) {
        self.0.insert(image);
    }

    pub fn extend(&mut self, images: impl IntoIterator<Item = ImageId>) {
        self.0.extend(images);
    }

    pub fn iter(&self) -> impl Iterator<Item = ImageId> + '_ {
        self.0.iter().copied()
    }
}

impl FromIterator<ImageId> for RetainedImageSet {
    fn from_iter<T: IntoIterator<Item = ImageId>>(iter: T) -> Self {
        Self(iter.into_iter().collect())
    }
}

/// The encoded bytes of one image source, handed around by handle.
///
/// One buffer, named by the Lisp side and read by the renderer, so the two are
/// the same bytes rather than two copies of them: a request's identity holds a
/// handle to what the decode job reads, and every hop between them — the load
/// command, the decode queue, the row-wise decoders, the whole-image fallback
/// an abandoned banded attempt takes — clones the handle instead of the image.
///
/// A handle to the [`Vec`] rather than an `Arc<[u8]>`, which is the tidier type
/// and is not reachable from an owned buffer without the copy this exists to
/// avoid: a slice's refcount header has to sit in front of its data, so
/// `Arc::from(vec)` reallocates and copies the whole buffer, while moving a
/// `Vec` into an `Arc` moves three words and leaves the bytes where they are.
///
/// Equality and hashing are the bytes': two handles to the same contents are
/// one source, which is what a request keyed by them means.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct EncodedBytes(Arc<Vec<u8>>);

impl EncodedBytes {
    /// Take ownership of the bytes, without copying them.
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(Arc::new(bytes))
    }

    /// A handle to a copy of `bytes`.
    ///
    /// For a caller that has a slice and no buffer to hand over: it is a full
    /// copy of the source, so a path that owns its bytes uses [`Self::new`].
    #[must_use]
    pub fn copy_of(bytes: &[u8]) -> Self {
        Self::new(bytes.to_vec())
    }

    /// How many bytes the source is.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the source is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The bytes.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        self.0.as_slice()
    }
}

impl AsRef<[u8]> for EncodedBytes {
    /// The bytes, for a reader that is given a buffer to read from.
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

impl std::ops::Deref for EncodedBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

/// A normalized, non-empty rectangle sampled from an image texture.
///
/// Layout resolves GNU's pixel/fraction `(slice …)` operands once it knows the
/// realized image size. Rendering receives only this closed normalized form,
/// so it cannot reinterpret Lisp values or confuse crop geometry with window
/// clipping geometry.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ImageSourceRect {
    x_start: u16,
    y_start: u16,
    x_end: u16,
    y_end: u16,
}

impl ImageSourceRect {
    const NORMALIZED_MAX: f32 = u16::MAX as f32;

    pub const FULL: Self = Self {
        x_start: 0,
        y_start: 0,
        x_end: u16::MAX,
        y_end: u16::MAX,
    };

    #[must_use]
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Option<Self> {
        let values = [x, y, width, height];
        if values.iter().any(|value| !value.is_finite())
            || x < 0.0
            || y < 0.0
            || width <= 0.0
            || height <= 0.0
            || x + width > 1.0 + f32::EPSILON
            || y + height > 1.0 + f32::EPSILON
        {
            return None;
        }
        let encode = |value: f32| (value.clamp(0.0, 1.0) * Self::NORMALIZED_MAX).round() as u16;
        let x_start = encode(x);
        let y_start = encode(y);
        let x_end = encode((x + width).min(1.0));
        let y_end = encode((y + height).min(1.0));
        (x_end > x_start && y_end > y_start).then_some(Self {
            x_start,
            y_start,
            x_end,
            y_end,
        })
    }

    #[must_use]
    pub fn x(self) -> f32 {
        f32::from(self.x_start) / Self::NORMALIZED_MAX
    }

    #[must_use]
    pub fn y(self) -> f32 {
        f32::from(self.y_start) / Self::NORMALIZED_MAX
    }

    #[must_use]
    pub fn width(self) -> f32 {
        f32::from(self.x_end - self.x_start) / Self::NORMALIZED_MAX
    }

    #[must_use]
    pub fn height(self) -> f32 {
        f32::from(self.y_end - self.y_start) / Self::NORMALIZED_MAX
    }

    /// Map UV coordinates produced by frame/window clipping into this image
    /// sample. Keeping this composition beside the crop type prevents the GPU
    /// path from accidentally treating a clipped slice as a full texture.
    #[must_use]
    pub fn map_uv(self, u: f32, v: f32) -> (f32, f32) {
        (self.x() + u * self.width(), self.y() + v * self.height())
    }
}

/// GNU image margins are non-negative integer pixels. Store them in that
/// domain instead of two `f32`s so adding crop state does not enlarge every
/// glyph in every text row.
#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize,
)]
pub struct ImageMargins {
    left: u16,
    right: u16,
    top: u16,
    bottom: u16,
}

impl ImageMargins {
    #[must_use]
    pub fn new(horizontal: f32, vertical: f32) -> Self {
        let encode = |value: f32| {
            if value.is_finite() {
                value.round().clamp(0.0, f32::from(u16::MAX)) as u16
            } else {
                0
            }
        };
        let horizontal = encode(horizontal);
        let vertical = encode(vertical);
        Self {
            left: horizontal,
            right: horizontal,
            top: vertical,
            bottom: vertical,
        }
    }

    #[must_use]
    pub const fn left(self) -> f32 {
        self.left as f32
    }

    #[must_use]
    pub const fn right(self) -> f32 {
        self.right as f32
    }

    #[must_use]
    pub const fn top(self) -> f32 {
        self.top as f32
    }

    #[must_use]
    pub const fn bottom(self) -> f32 {
        self.bottom as f32
    }
}

/// Optional opaque image background packed into one word. Decoded image
/// backgrounds are RGB24, leaving `0x01000000` as an impossible sentinel.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ImageOpaqueBackground(u32);

impl ImageOpaqueBackground {
    const NONE: u32 = 0x0100_0000;

    #[must_use]
    pub const fn new(color: Option<u32>) -> Self {
        match color {
            Some(color) => Self(color & 0x00ff_ffff),
            None => Self(Self::NONE),
        }
    }

    #[must_use]
    pub const fn get(self) -> Option<u32> {
        if self.0 == Self::NONE {
            None
        } else {
            Some(self.0)
        }
    }
}

impl Default for ImageOpaqueBackground {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Default for ImageSourceRect {
    fn default() -> Self {
        Self::FULL
    }
}

/// One opaque sRGB color used while materializing a face-sensitive image.
///
/// GNU image colors are frame pixel values, but only their RGB24 payload is
/// meaningful to the cross-platform decoders.  Keeping that invariant in a
/// type makes black (`0x000000`) a real color instead of an accidental
/// "unspecified" sentinel.
#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize,
)]
pub struct ImageRgb(u32);

impl ImageRgb {
    #[must_use]
    pub const fn from_pixel(pixel: u32) -> Self {
        Self(pixel & 0x00ff_ffff)
    }

    #[must_use]
    pub const fn rgb24(self) -> u32 {
        self.0
    }

    /// The three channels, for the consumers GNU treats as opaque -- XPM
    /// paints an unresolvable color key with the frame foreground pixel and no
    /// alpha of its own (`src/image.c:6518-6538`), so no alpha travels here.
    #[must_use]
    pub const fn rgb8(self) -> [u8; 3] {
        [
            ((self.0 >> 16) & 0xff) as u8,
            ((self.0 >> 8) & 0xff) as u8,
            (self.0 & 0xff) as u8,
        ]
    }

    #[must_use]
    pub const fn rgba8(self) -> [u8; 4] {
        let [red, green, blue] = self.rgb8();
        [red, green, blue, 0xff]
    }
}

/// Resolved face colors that participate in image identity and decoding.
///
/// This is one value throughout layout, the evaluator-owned image catalog,
/// the render command, and the decoder.  Consequently a decoder cannot accept
/// an unlabelled `(u32, u32)` pair or mistake valid black for a missing color.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ImageColorContext {
    foreground: ImageRgb,
    background: ImageRgb,
    /// What a decoder paints a pixel whose key resolves to no color with: the
    /// frame's foreground, which GNU keeps equal to the `default` face's
    /// foreground (read as `FRAME_FOREGROUND_PIXEL` at src/image.c:6518 and
    /// used at :6537-6538; the frame-parameter sync is src/xfaces.c:4394-4404).
    ///
    /// Deliberately apart from `foreground`: an image is *displayed under* a
    /// face and may carry a `:foreground` of its own, and GNU reads neither for
    /// this (issue #550).
    #[serde(default)]
    frame_foreground: ImageRgb,
    #[serde(default)]
    background_policy: ImageBackgroundPolicy,
}

/// Editor images use GNU's face-colored wrapper; transparent images (the busy
/// logo) preserve alpha so whatever is behind them stays visible.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Eq,
    Hash,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    strum::EnumIter,
)]
pub enum ImageBackgroundPolicy {
    #[default]
    FaceColor,
    Transparent,
}

impl ImageColorContext {
    /// The face's colors, with the frame foreground defaulted to the face's own.
    #[must_use]
    pub const fn from_pixels(foreground: u32, background: u32) -> Self {
        Self {
            foreground: ImageRgb::from_pixel(foreground),
            background: ImageRgb::from_pixel(background),
            frame_foreground: ImageRgb::from_pixel(foreground),
            background_policy: ImageBackgroundPolicy::FaceColor,
        }
    }

    #[must_use]
    pub const fn foreground(self) -> ImageRgb {
        self.foreground
    }

    #[must_use]
    pub const fn background(self) -> ImageRgb {
        self.background
    }

    /// GNU's `FRAME_FOREGROUND_PIXEL` for the frame this image belongs to.
    #[must_use]
    pub const fn frame_foreground(self) -> ImageRgb {
        self.frame_foreground
    }

    #[must_use]
    pub const fn with_background_policy(mut self, policy: ImageBackgroundPolicy) -> Self {
        self.background_policy = policy;
        self
    }

    pub const fn background_policy(self) -> ImageBackgroundPolicy {
        self.background_policy
    }

    pub const fn background_rgba8(self) -> [u8; 4] {
        match self.background_policy {
            ImageBackgroundPolicy::FaceColor => self.background.rgba8(),
            ImageBackgroundPolicy::Transparent => [0; 4],
        }
    }
}

impl Default for ImageColorContext {
    /// Preserve the renderer's historical visible fallback for callers that
    /// have no Emacs face, such as raw pixels. Redisplay image requests carry
    /// their resolved face colors explicitly.
    fn default() -> Self {
        Self::from_pixels(0x00ff_ffff, 0x0000_0000)
    }
}

/// How GNU image postprocessing should derive or remove a clipping mask.
///
/// This is part of image realization identity and travels with the load. The
/// decoder therefore cannot accidentally render `:mask nil` or a heuristic
/// mask as if the property had been absent.
#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize,
)]
pub enum ImageMaskPolicy {
    /// Preserve transparency supplied by the image format.
    #[default]
    Preserve,
    /// GNU `:mask nil`: remove format-supplied clipping transparency.
    Suppress,
    /// GNU `:mask heuristic` / `:heuristic-mask`: chroma-key a background.
    Heuristic(ImageHeuristicMask),
}

/// Background selection for GNU's heuristic clipping-mask construction.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ImageHeuristicMask {
    /// Select the most frequent RGB value among the four corners.
    FourCorners,
    /// Explicit GNU 16-bit RGB components.
    Rgb16([u16; 3]),
}

/// Transparency representation produced by image decoding and postprocessing.
///
/// A clipping mask and continuous alpha can render through the same RGBA GPU
/// texture, but they are observably different to GNU's `image-mask-p` API.
#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize,
)]
pub enum ImageMaskKind {
    #[default]
    None,
    Clipping,
    AlphaChannel,
}

impl ImageMaskKind {
    #[must_use]
    pub const fn has_clipping_mask(self) -> bool {
        matches!(self, Self::Clipping)
    }
}

#[cfg(test)]
#[path = "image/tests/image_source_rect_test.rs"]
mod image_source_rect_tests;

#[cfg(test)]
#[path = "image/tests/image_size_limit_test.rs"]
mod image_size_limit_tests;

#[cfg(test)]
#[path = "image/tests/image_inline_test.rs"]
mod tests;
