//! Multi-frame image sequence identity, cache usage, and animation metadata.

/// Zero-based frame selected from a multi-image source.
///
/// Keeping this distinct from dimensions and renderer IDs makes it impossible
/// to accidentally route GNU's `:index` into an unrelated integer field.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Eq,
    Hash,
    Ord,
    PartialEq,
    PartialOrd,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct ImageFrameIndex(u64);

impl ImageFrameIndex {
    #[must_use]
    pub const fn new(index: u64) -> Self {
        Self(index)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    #[must_use]
    pub const fn is_first(self) -> bool {
        self.0 == 0
    }
}

/// Stable identity of one encoded multi-frame source.
///
/// This is intentionally independent of [`ImageId`]: each animation frame has
/// its own texture identity, while all frames share one decoder/compositor
/// cache entry.
#[derive(
    Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize,
)]
pub struct ImageSequenceId(std::num::NonZeroU64);

impl ImageSequenceId {
    #[must_use]
    pub const fn new(id: u64) -> Option<Self> {
        match std::num::NonZeroU64::new(id) {
            Some(id) => Some(Self(id)),
            None => None,
        }
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Generation-qualified invalidation for the decoder-side sequence cache.
///
/// `AllocatedThrough` is a high-water fence: decoder jobs already in flight
/// for any older identity may finish for their caller, but cannot repopulate
/// the cache after a global clear.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ImageSequenceRetirement {
    One(ImageSequenceId),
    AllocatedThrough(ImageSequenceId),
}

/// Exact renderer-owned storage currently retained by the image subsystem.
///
/// Texture and decoded-sequence bytes have different lifetimes, so they stay
/// separate until the Lisp compatibility boundary asks for GNU's one-number
/// `image-cache-size` result.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ImageCacheUsage {
    texture_bytes: u64,
    decoded_sequence_bytes: u64,
}

impl ImageCacheUsage {
    #[must_use]
    pub const fn new(texture_bytes: u64, decoded_sequence_bytes: u64) -> Self {
        Self {
            texture_bytes,
            decoded_sequence_bytes,
        }
    }

    #[must_use]
    pub const fn texture_bytes(self) -> u64 {
        self.texture_bytes
    }

    #[must_use]
    pub const fn total_bytes(self) -> u64 {
        self.texture_bytes
            .saturating_add(self.decoded_sequence_bytes)
    }
}

/// Whether the renderer may materialize animation a source computes itself.
///
/// GNU rasterizes an SVG through librsvg, which renders one static frame and
/// has no document clock, so GNU reports no animation for SVG at all. A
/// port that synthesizes frames from an SMIL timeline therefore changes
/// observable behavior (`image-multi-frame-p`, `:index` walking) and must be
/// opt-in: the default stays the GNU-compatible static frame, and enabling
/// the policy is the documented divergence point.
///
/// The optional `fps` is a sampling ceiling that doubles as the memory
/// bound — it caps the distinct frames one loop can produce
/// ([`crate::animated_visual::SampleGrid`]).
#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize,
)]
pub struct ImageAnimationPolicy {
    enabled: bool,
    fps: Option<u32>,
}

impl ImageAnimationPolicy {
    /// The GNU-compatible default: animation is not materialized.
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            fps: None,
        }
    }

    /// Enable computed animation, optionally capping the sampling rate.
    ///
    /// A zero or negative rate cap is meaningless; it is dropped rather than
    /// carried, so the renderer's default ceiling applies.
    #[must_use]
    pub const fn enabled(fps: Option<u32>) -> Self {
        match fps {
            Some(fps) if fps > 0 => Self {
                enabled: true,
                fps: Some(fps),
            },
            _ => Self {
                enabled: true,
                fps: None,
            },
        }
    }

    /// Whether computed animation may run for this source.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// The sampling ceiling, when one was stated.
    #[must_use]
    pub const fn fps(&self) -> Option<u32> {
        self.fps
    }
}

/// GNU-compatible delay for the currently decoded animation frame.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ImageFrameDelay {
    /// The format supplied no positive duration. GNU publishes `t`, which
    /// `image-multi-frame-p` resolves through `image-default-frame-delay`.
    UseDefault,
    /// An exact rational number of milliseconds.
    Milliseconds {
        numerator: u32,
        denominator: std::num::NonZeroU32,
    },
}

impl ImageFrameDelay {
    #[must_use]
    pub const fn milliseconds(numerator: u32, denominator: u32) -> Option<Self> {
        let Some(denominator) = std::num::NonZeroU32::new(denominator) else {
            return None;
        };
        Some(if numerator == 0 {
            Self::UseDefault
        } else {
            Self::Milliseconds {
                numerator,
                denominator,
            }
        })
    }

    #[must_use]
    pub fn seconds(self) -> Option<f64> {
        match self {
            Self::UseDefault => None,
            Self::Milliseconds {
                numerator,
                denominator,
            } => Some(f64::from(numerator) / f64::from(denominator.get()) / 1_000.0),
        }
    }
}

/// Decoder-owned metadata exposed by GNU's `image-metadata`.
///
/// Geometry and renderer bookkeeping deliberately do not belong here. The
/// evaluator converts this closed, thread-safe representation to Lisp only at
/// the API boundary.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ImageEmbeddedMetadata {
    frame_count: Option<std::num::NonZeroU32>,
    frame_delay: Option<ImageFrameDelay>,
    /// Romacs computed sources can have a prefix played only once.
    #[serde(default)]
    introduction: Option<ImageSequenceIntroduction>,
}

/// A prefix and its repeating tail have independently quantized delays.
/// Keeping these fields together prevents partial playback descriptions.
#[derive(Clone, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
struct ImageSequenceIntroduction {
    loop_start: std::num::NonZeroU32,
    prefix_delay: ImageFrameDelay,
    loop_delay: ImageFrameDelay,
}

impl ImageEmbeddedMetadata {
    pub const EMPTY: Self = Self {
        frame_count: None,
        frame_delay: None,
        introduction: None,
    };

    #[must_use]
    pub fn animation(frame_count: u32, frame_delay: ImageFrameDelay) -> Self {
        Self {
            frame_count: std::num::NonZeroU32::new(frame_count).filter(|count| count.get() > 1),
            frame_delay: Some(frame_delay),
            introduction: None,
        }
    }

    /// Set the first repeatable frame, validating it against this sequence.
    #[must_use]
    pub fn with_introduction(
        mut self,
        start: ImageFrameIndex,
        prefix_delay: ImageFrameDelay,
        loop_delay: ImageFrameDelay,
    ) -> Option<Self> {
        let start = u32::try_from(start.get()).ok()?;
        if start >= self.frame_count()? {
            return None;
        }
        self.introduction =
            std::num::NonZeroU32::new(start).map(|loop_start| ImageSequenceIntroduction {
                loop_start,
                prefix_delay,
                loop_delay,
            });
        Some(self)
    }

    #[must_use]
    pub const fn loop_start(&self) -> Option<u32> {
        match &self.introduction {
            Some(intro) => Some(intro.loop_start.get()),
            None => None,
        }
    }

    #[must_use]
    pub const fn intro_delay(&self) -> Option<ImageFrameDelay> {
        match &self.introduction {
            Some(intro) => Some(intro.prefix_delay),
            None => None,
        }
    }

    #[must_use]
    pub const fn loop_delay(&self) -> Option<ImageFrameDelay> {
        match &self.introduction {
            Some(intro) => Some(intro.loop_delay),
            None => None,
        }
    }

    #[must_use]
    pub const fn frame_count(&self) -> Option<u32> {
        match self.frame_count {
            Some(count) => Some(count.get()),
            None => None,
        }
    }

    #[must_use]
    pub const fn frame_delay(&self) -> Option<ImageFrameDelay> {
        self.frame_delay
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.frame_count.is_none() && self.frame_delay.is_none()
    }
}
