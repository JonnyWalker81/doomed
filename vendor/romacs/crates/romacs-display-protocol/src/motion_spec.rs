//! Validated motion parameters shared by every temporal effect.
//!
//! This module holds only *descriptions* of motion: how long, how stiff, how
//! damped. It holds no clock, no mutable animation state and no sampling. A
//! [`MotionSpec`] says what a motion is; the compositor's private motion kernel
//! samples it against an injected frame tick.
//!
//! Every numeric parameter is a validated newtype whose only constructor
//! rejects the values that would make a sampler produce `NaN` or diverge. That
//! is what lets the sampler be total: once a `SpringSpec` exists, there is no
//! frequency of zero and no non-finite damping to defend against.

use std::fmt;
use std::time::Duration;

use strum::{EnumString, IntoStaticStr};

/// How a tween's progress `t` is shaped over its duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
#[derive(strum::VariantNames)]
pub enum TransitionEasing {
    /// Standard ease-out quadratic (current default).
    #[strum(
        to_string = "ease-out-quad",
        serialize = "ease-out",
        serialize = "quad"
    )]
    #[default]
    EaseOutQuad,

    /// Ease-out cubic (stronger deceleration).
    #[strum(to_string = "ease-out-cubic", serialize = "cubic")]
    EaseOutCubic,

    /// Critically damped spring (Neovide-style, natural feel).
    #[strum(to_string = "spring", serialize = "damped")]
    Spring,

    /// Linear interpolation.
    Linear,

    /// Ease-in-out cubic (smooth S-curve).
    #[strum(to_string = "ease-in-out-cubic", serialize = "ease-in-out")]
    EaseInOutCubic,

    /// A cubic Bézier given by control points stored beside this symbol.
    ///
    /// Fieldless on purpose. This type is a registry field on four configs and
    /// the registry can only carry scalars, so the control points live on the
    /// config that selects this — see [`crate::motion_spec::UnitBezier`].
    ///
    /// [`Self::apply`] therefore cannot evaluate the curve and answers
    /// linearly. That is not a fallback for a broken state: it is what
    /// `cubic-bezier` means on a config with nowhere to put control points, and
    /// a straight line is the only honest reading of "a Bézier I cannot see".
    /// Where the points *are* available the sampler uses them and never calls
    /// this.
    #[strum(to_string = "cubic-bezier", serialize = "bezier")]
    CubicBezier,

    /// Ease-out exponential: very fast start, long tail.
    ///
    /// niri's default for opening a window, which is what it is here for. The
    /// implementation is [`crate::types::ease_out_expo`], which pins `t >= 1.0`
    /// to exactly 1.0 -- the bare curve `1 - 2^(-10t)` reaches only 0.999 at
    /// t = 1, and niri gets away with that because it forces the endpoint from
    /// outside the curve.
    #[strum(to_string = "ease-out-expo", serialize = "expo")]
    EaseOutExpo,
}

impl TransitionEasing {
    /// Apply easing to a normalized time parameter t ∈ [0, 1].
    ///
    /// For non-spring easings this is a simple function.
    /// Spring easing requires a separate simulation (see [`SpringState`]).
    pub fn apply(&self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::EaseOutQuad => 1.0 - (1.0 - t).powi(2),
            Self::EaseOutCubic => 1.0 - (1.0 - t).powi(3),
            Self::Linear => t,
            Self::EaseOutExpo => crate::types::ease_out_expo(t),
            Self::CubicBezier => t,
            Self::EaseInOutCubic => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
                }
            }
            Self::Spring => {
                // Analytical critically-damped spring approximation.
                // x(t) = 1 - (1 + ωt) * e^(-ωt)  where ω ≈ 8 for 150ms settle
                let omega = 8.0;
                let et = (-omega * t).exp();
                1.0 - (1.0 + omega * t) * et
            }
        }
    }

    pub fn as_str(&self) -> &'static str {
        (*self).into()
    }
}

/// Why a motion parameter was rejected.
///
/// Deliberately coarse: these are configuration errors surfaced once, at the
/// Elisp/config boundary, never on a sampling path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum MotionSpecError {
    /// A duration was zero. Instantaneous motion is [`MotionSpec::Instant`],
    /// which is a distinct variant rather than a degenerate tween.
    ZeroDuration,
    /// A value was `NaN` or infinite.
    NotFinite,
    /// A value that must be strictly positive was zero or negative.
    NotPositive,
}

impl fmt::Display for MotionSpecError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::ZeroDuration => "motion duration must be non-zero (use MotionSpec::Instant)",
            Self::NotFinite => "motion parameter must be finite",
            Self::NotPositive => "motion parameter must be strictly positive",
        })
    }
}

impl std::error::Error for MotionSpecError {}

/// A strictly positive animation duration.
///
/// Zero is not representable: a motion that takes no time is
/// [`MotionSpec::Instant`], so a sampler never divides by a zero duration.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, serde::Serialize)]
#[serde(transparent)]
pub struct MotionDuration(Duration);

impl MotionDuration {
    /// # Errors
    /// [`MotionSpecError::ZeroDuration`] if `value` is zero.
    pub const fn new(value: Duration) -> Result<Self, MotionSpecError> {
        if value.is_zero() {
            Err(MotionSpecError::ZeroDuration)
        } else {
            Ok(Self(value))
        }
    }

    /// Build from seconds, the unit the Elisp surface uses.
    ///
    /// # Errors
    /// [`MotionSpecError::NotFinite`] if `secs` is `NaN` or infinite,
    /// [`MotionSpecError::NotPositive`] if it is zero or negative.
    pub fn from_secs_f32(secs: f32) -> Result<Self, MotionSpecError> {
        if !secs.is_finite() {
            return Err(MotionSpecError::NotFinite);
        }
        if secs <= 0.0 {
            return Err(MotionSpecError::NotPositive);
        }
        Self::new(Duration::from_secs_f32(secs))
    }

    #[must_use]
    pub const fn get(self) -> Duration {
        self.0
    }

    #[must_use]
    pub fn as_secs_f32(self) -> f32 {
        self.0.as_secs_f32()
    }
}

/// Undamped angular frequency of a spring, in radians per second.
///
/// Strictly positive: a spring with zero frequency never converges.
#[repr(transparent)]
#[nutype::nutype(
    const_fn,
    validate(with = validate_positive_motion_parameter, error = MotionSpecError),
    derive(Clone, Copy, Debug, PartialEq, PartialOrd, Serialize, Deserialize)
)]
#[serde(transparent)]
pub struct AngularFrequency(f32);

/// Damping ratio of a spring. `1.0` is critical damping.
///
/// Strictly positive: a spring with zero damping oscillates forever, so no
/// completion time can be computed for it.
#[repr(transparent)]
#[nutype::nutype(
    const_fn,
    validate(with = validate_positive_motion_parameter, error = MotionSpecError),
    derive(Clone, Copy, Debug, PartialEq, PartialOrd, Serialize, Deserialize)
)]
#[serde(transparent)]
pub struct DampingRatio(f32);

const fn validate_positive_motion_parameter(value: &f32) -> Result<(), MotionSpecError> {
    if !value.is_finite() {
        Err(MotionSpecError::NotFinite)
    } else if *value <= 0.0 {
        Err(MotionSpecError::NotPositive)
    } else {
        Ok(())
    }
}

impl AngularFrequency {
    /// # Errors
    /// [`MotionSpecError::NotFinite`] if `value` is `NaN` or infinite,
    /// [`MotionSpecError::NotPositive`] if it is zero or negative.
    pub fn new(value: f32) -> Result<Self, MotionSpecError> {
        Self::try_new(value)
    }

    #[must_use]
    pub const fn get(self) -> f32 {
        self.into_inner()
    }
}

impl DampingRatio {
    /// # Errors
    /// [`MotionSpecError::NotFinite`] if `value` is `NaN` or infinite,
    /// [`MotionSpecError::NotPositive`] if it is zero or negative.
    pub fn new(value: f32) -> Result<Self, MotionSpecError> {
        Self::try_new(value)
    }

    #[must_use]
    pub const fn get(self) -> f32 {
        self.into_inner()
    }
}

impl<'de> serde::Deserialize<'de> for MotionDuration {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = <Duration as serde::Deserialize>::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// A cubic Bézier easing, given by its two control points.
///
/// The endpoints are fixed at (0,0) and (1,1), so only the middle two points
/// are free -- the same four numbers CSS and niri take.
///
/// This lives here rather than as a payload on [`TransitionEasing`] because
/// that type is a *registry* field on four different configs, and the effect
/// registry can only carry scalar property values. A data-carrying easing
/// variant would serialize to an object and break `romacs-effect-get` for
/// whichever slot selected it -- and `romacs-effects-apply`, which walks every
/// effect, along with it. Keeping `TransitionEasing` fieldless makes that
/// impossible by construction rather than by discipline.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct UnitBezier {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

impl UnitBezier {
    /// Control points clamped to the unit interval on x, as CSS requires.
    ///
    /// x outside `[0, 1]` makes the curve non-monotonic in time, so solving for
    /// `t` given `x` stops having a unique answer. y is deliberately *not*
    /// clamped: overshoot on y is the whole point of a curve like
    /// `cubic-bezier(0.34, 1.56, 0.64, 1.0)`.
    #[must_use]
    pub fn new(x1: f32, y1: f32, x2: f32, y2: f32) -> Self {
        Self {
            x1: x1.clamp(0.0, 1.0),
            y1,
            x2: x2.clamp(0.0, 1.0),
            y2,
        }
    }

    fn x_for_t(self, t: f64) -> f64 {
        let omt = 1.0 - t;
        3.0 * omt * omt * t * f64::from(self.x1)
            + 3.0 * omt * t * t * f64::from(self.x2)
            + t * t * t
    }

    fn y_for_t(self, t: f64) -> f64 {
        let omt = 1.0 - t;
        3.0 * omt * omt * t * f64::from(self.y1)
            + 3.0 * omt * t * t * f64::from(self.y2)
            + t * t * t
    }

    /// The curve's value at `x`.
    ///
    /// Bisection rather than Newton's method, and 30 iterations rather than a
    /// tolerance: this is libadwaita's algorithm, which niri also uses, so a
    /// curve transcribed from a niri config behaves identically here. Bisection
    /// cannot diverge on the near-vertical segments that a control point at the
    /// edge of the unit interval produces.
    #[must_use]
    pub fn apply(self, x: f32) -> f32 {
        if x <= f32::EPSILON {
            return 0.0;
        }
        if 1.0 - f32::EPSILON <= x {
            return 1.0;
        }
        let x = f64::from(x);
        let (mut low, mut high) = (0.0_f64, 1.0_f64);
        for _ in 0..=30 {
            let guess = f64::midpoint(low, high);
            if x < self.x_for_t(guess) {
                high = guess;
            } else {
                low = guess;
            }
        }
        self.y_for_t(f64::midpoint(low, high)) as f32
    }
}

/// A time-limited motion with a fixed duration and an easing curve.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TweenSpec {
    pub duration: MotionDuration,
    pub easing: TransitionEasing,
    /// The control points, when `easing` is [`TransitionEasing::CubicBezier`].
    ///
    /// `None` for every named curve, and also for a `cubic-bezier` that reached
    /// a config which has nowhere to store control points -- which is why
    /// `TransitionEasing::CubicBezier` has to mean something on its own.
    #[serde(default)]
    pub bezier: Option<UnitBezier>,
}

/// A second-order spring, sampled analytically rather than integrated.
///
/// Storing frequency and damping (instead of a running position/velocity pair)
/// is what makes the motion a *description*: the same spec sampled at the same
/// absolute time always yields the same value, regardless of how many frames
/// were drawn in between.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SpringSpec {
    pub omega: AngularFrequency,
    pub damping: DampingRatio,
}

/// Velocity decay with no target, used for flick/momentum gestures.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DecelerationSpec {
    pub friction: AngularFrequency,
}

/// How a value travels from one committed presentation to the next.
///
/// This is the only generic animation abstraction in the system. It carries no
/// target identity, no property name, no GPU resource and no clock — those
/// belong to the caller that owns the value being moved.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, IntoStaticStr, serde::Serialize, serde::Deserialize,
)]
#[strum(serialize_all = "kebab-case")]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum MotionSpec {
    /// No motion: the destination is displayed on the next frame.
    ///
    /// This is what a disabled or reduced-motion policy resolves to.
    #[default]
    Instant,
    Tween(TweenSpec),
    Spring(SpringSpec),
    Deceleration(DecelerationSpec),
}

impl MotionSpec {
    /// Whether sampling this spec can be skipped entirely.
    ///
    /// A caller that sees `true` must install the destination without
    /// allocating a snapshot, which is what keeps disabled motion free.
    #[must_use]
    pub const fn is_instant(self) -> bool {
        matches!(self, Self::Instant)
    }
}

#[cfg(test)]
mod tests;
