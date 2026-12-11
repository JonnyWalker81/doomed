use super::*;

// =======================================================================
// MotionDuration: zero is unrepresentable so samplers cannot divide by it
// =======================================================================

#[test]
fn motion_duration_rejects_zero() {
    assert_eq!(
        MotionDuration::new(Duration::ZERO),
        Err(MotionSpecError::ZeroDuration)
    );
    assert_eq!(
        MotionDuration::from_secs_f32(0.0),
        Err(MotionSpecError::NotPositive)
    );
}

#[test]
fn motion_duration_rejects_negative_and_non_finite_seconds() {
    assert_eq!(
        MotionDuration::from_secs_f32(-0.25),
        Err(MotionSpecError::NotPositive)
    );
    assert_eq!(
        MotionDuration::from_secs_f32(f32::NAN),
        Err(MotionSpecError::NotFinite)
    );
    assert_eq!(
        MotionDuration::from_secs_f32(f32::INFINITY),
        Err(MotionSpecError::NotFinite)
    );
}

#[test]
fn motion_duration_round_trips_seconds() {
    let duration = MotionDuration::from_secs_f32(0.15).expect("positive");
    assert!((duration.as_secs_f32() - 0.15).abs() < 1e-6);
    assert_eq!(duration.get(), Duration::from_secs_f32(0.15));
}

// =======================================================================
// Spring parameters: a constructed spring always converges
// =======================================================================

#[test]
fn angular_frequency_and_damping_reject_non_positive_and_non_finite() {
    for bad in [0.0f32, -0.0, -1.0] {
        assert_eq!(
            AngularFrequency::new(bad),
            Err(MotionSpecError::NotPositive)
        );
        assert_eq!(DampingRatio::new(bad), Err(MotionSpecError::NotPositive));
    }
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(AngularFrequency::new(bad), Err(MotionSpecError::NotFinite));
        assert_eq!(DampingRatio::new(bad), Err(MotionSpecError::NotFinite));
    }
    assert_eq!(AngularFrequency::new(12.0).expect("positive").get(), 12.0);
    assert_eq!(DampingRatio::new(1.0).expect("positive").get(), 1.0);
}

// =======================================================================
// DevicePixels: a threshold may be zero but never negative
// =======================================================================

// =======================================================================
// MotionSpec
// =======================================================================

#[test]
fn motion_spec_defaults_to_instant_so_absent_config_never_animates() {
    assert_eq!(MotionSpec::default(), MotionSpec::Instant);
    assert!(MotionSpec::default().is_instant());
}

#[test]
fn only_the_instant_variant_reports_is_instant() {
    let tween = MotionSpec::Tween(TweenSpec {
        duration: MotionDuration::from_secs_f32(0.2).expect("positive"),
        easing: TransitionEasing::EaseOutQuad,
        bezier: None,
    });
    let spring = MotionSpec::Spring(SpringSpec {
        omega: AngularFrequency::new(20.0).expect("positive"),
        damping: DampingRatio::new(1.0).expect("positive"),
    });
    let decel = MotionSpec::Deceleration(DecelerationSpec {
        friction: AngularFrequency::new(4.0).expect("positive"),
    });
    assert!(!tween.is_instant());
    assert!(!spring.is_instant());
    assert!(!decel.is_instant());
    assert!(MotionSpec::Instant.is_instant());
}

#[test]
fn motion_spec_names_are_stable_for_diagnostics() {
    let name: &'static str = MotionSpec::Instant.into();
    assert_eq!(name, "instant");
    let name: &'static str = MotionSpec::Spring(SpringSpec {
        omega: AngularFrequency::new(1.0).expect("positive"),
        damping: DampingRatio::new(1.0).expect("positive"),
    })
    .into();
    assert_eq!(name, "spring");
}

// =======================================================================
// Serde: deserialization validates, so an invalid config cannot be loaded
// =======================================================================

#[test]
fn motion_spec_round_trips_through_json() {
    let spec = MotionSpec::Tween(TweenSpec {
        duration: MotionDuration::from_secs_f32(0.3).expect("positive"),
        easing: TransitionEasing::Spring,
        bezier: None,
    });
    let json = serde_json::to_string(&spec).expect("serialize");
    let back: MotionSpec = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(spec, back);
}

#[test]
fn newtypes_serialize_transparently_as_bare_numbers() {
    assert_eq!(
        serde_json::to_string(&AngularFrequency::new(12.5).expect("positive")).expect("serialize"),
        "12.5"
    );
    assert_eq!(
        serde_json::to_string(&DampingRatio::new(0.75).expect("positive")).expect("serialize"),
        "0.75"
    );
}

#[test]
fn spring_parameter_deserialization_preserves_validation_errors_and_positive_extremes() {
    use serde::Deserialize;
    use serde::de::value::{Error, F32Deserializer};

    // JSON cannot encode nonfinite floats, but other Serde formats can.
    for (value, expected) in [
        (0.0, MotionSpecError::NotPositive),
        (-0.0, MotionSpecError::NotPositive),
        (-1.0, MotionSpecError::NotPositive),
        (f32::NAN, MotionSpecError::NotFinite),
        (f32::INFINITY, MotionSpecError::NotFinite),
        (f32::NEG_INFINITY, MotionSpecError::NotFinite),
    ] {
        assert!(
            AngularFrequency::deserialize(F32Deserializer::<Error>::new(value))
                .unwrap_err()
                .to_string()
                .starts_with(&expected.to_string())
        );
        assert!(
            DampingRatio::deserialize(F32Deserializer::<Error>::new(value))
                .unwrap_err()
                .to_string()
                .starts_with(&expected.to_string())
        );
    }
    for value in [f32::from_bits(1), 1.0, f32::MAX] {
        assert_eq!(
            AngularFrequency::deserialize(F32Deserializer::<Error>::new(value))
                .unwrap()
                .get(),
            value
        );
        assert_eq!(
            DampingRatio::deserialize(F32Deserializer::<Error>::new(value))
                .unwrap()
                .get(),
            value
        );
    }
}

#[test]
fn deserializing_rejects_values_the_constructors_reject() {
    assert!(serde_json::from_str::<AngularFrequency>("0.0").is_err());
    assert!(serde_json::from_str::<AngularFrequency>("-3.0").is_err());
    assert!(serde_json::from_str::<DampingRatio>("0.0").is_err());
    assert!(serde_json::from_str::<AngularFrequency>("8.0").is_ok());
}

// =======================================================================
// TransitionEasing: the curves a tween is shaped by
// =======================================================================

#[test]
fn easing_apply() {
    // EaseOutQuad: starts fast, ends slow
    assert!(TransitionEasing::EaseOutQuad.apply(0.5) > 0.5);
    assert_eq!(TransitionEasing::EaseOutQuad.apply(0.0), 0.0);
    assert_eq!(TransitionEasing::EaseOutQuad.apply(1.0), 1.0);

    // Linear
    let v = TransitionEasing::Linear.apply(0.5);
    assert!((v - 0.5).abs() < 0.001);

    // Spring: should converge to 1.0
    assert!(TransitionEasing::Spring.apply(0.8) > 0.95);
}

#[test]
fn easing_default_is_ease_out_quad() {
    assert_eq!(TransitionEasing::default(), TransitionEasing::EaseOutQuad);
}

#[test]
fn easing_roundtrip() {
    let easings = [
        TransitionEasing::EaseOutQuad,
        TransitionEasing::EaseOutCubic,
        TransitionEasing::Spring,
        TransitionEasing::Linear,
        TransitionEasing::EaseInOutCubic,
    ];
    for easing in &easings {
        assert_eq!(
            easing.as_str().parse::<TransitionEasing>().unwrap(),
            *easing,
            "Roundtrip failed for {:?}",
            easing
        );
    }
}

#[test]
fn easing_clamps_input() {
    // Negative values should clamp to 0
    assert_eq!(TransitionEasing::Linear.apply(-1.0), 0.0);
    assert_eq!(TransitionEasing::EaseOutQuad.apply(-0.5), 0.0);
    // Values > 1 should clamp to 1
    assert_eq!(TransitionEasing::Linear.apply(2.0), 1.0);
    assert_eq!(TransitionEasing::EaseOutCubic.apply(1.5), 1.0);
    // Spring at clamped t=1 is very close to 1.0 but uses exponential decay
    let spring_at_max = TransitionEasing::Spring.apply(10.0);
    assert!(
        (spring_at_max - 1.0).abs() < 0.01,
        "Spring at clamped max should be ~1.0, got {}",
        spring_at_max
    );
}

#[test]
fn easing_all_boundaries() {
    let easings = [
        TransitionEasing::EaseOutQuad,
        TransitionEasing::EaseOutCubic,
        TransitionEasing::Spring,
        TransitionEasing::Linear,
        TransitionEasing::EaseInOutCubic,
    ];
    for easing in &easings {
        let at_zero = easing.apply(0.0);
        let at_one = easing.apply(1.0);
        assert!(
            at_zero.abs() < 0.001,
            "{:?} at t=0 should be ~0, got {}",
            easing,
            at_zero
        );
        // Spring uses exponential decay: 1-(1+w)*e^(-w) which doesn't
        // reach exactly 1.0 at t=1.0 for finite omega. Use wider tolerance.
        let tolerance = if *easing == TransitionEasing::Spring {
            0.01
        } else {
            0.001
        };
        assert!(
            (at_one - 1.0).abs() < tolerance,
            "{:?} at t=1 should be ~1, got {}",
            easing,
            at_one
        );
    }
}

#[test]
fn easing_monotonicity() {
    let easings = [
        TransitionEasing::EaseOutQuad,
        TransitionEasing::EaseOutCubic,
        TransitionEasing::Spring,
        TransitionEasing::Linear,
        TransitionEasing::EaseInOutCubic,
    ];
    for easing in &easings {
        let mut prev = easing.apply(0.0);
        for i in 1..=100 {
            let t = i as f32 / 100.0;
            let val = easing.apply(t);
            assert!(
                val >= prev - 0.001,
                "{:?} not monotonic at t={}: {} < {}",
                easing,
                t,
                val,
                prev
            );
            prev = val;
        }
    }
}

#[test]
fn easing_ease_out_cubic_deceleration() {
    // Ease-out cubic should produce > 0.5 at t=0.5 (front-loaded)
    let mid = TransitionEasing::EaseOutCubic.apply(0.5);
    assert!(
        mid > 0.5,
        "EaseOutCubic at 0.5 should be > 0.5, got {}",
        mid
    );
    // And it should be larger than EaseOutQuad at the same point
    let quad_mid = TransitionEasing::EaseOutQuad.apply(0.5);
    assert!(
        mid > quad_mid,
        "EaseOutCubic({}) should > EaseOutQuad({}) at t=0.5",
        mid,
        quad_mid
    );
}

#[test]
fn easing_ease_in_out_cubic_symmetry() {
    // EaseInOutCubic should be symmetric: f(0.5-x) + f(0.5+x) ≈ 1.0
    for i in 0..=10 {
        let x = i as f32 / 20.0; // 0.0, 0.05, ..., 0.5
        let left = TransitionEasing::EaseInOutCubic.apply(0.5 - x);
        let right = TransitionEasing::EaseInOutCubic.apply(0.5 + x);
        assert!(
            (left + right - 1.0).abs() < 0.01,
            "Symmetry broken at offset {}: f({})={}, f({})={}, sum={}",
            x,
            0.5 - x,
            left,
            0.5 + x,
            right,
            left + right
        );
    }
}
