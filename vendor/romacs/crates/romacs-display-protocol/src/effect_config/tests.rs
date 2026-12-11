use crate::{CursorLookStyle, EffectOperation, EffectValue, VisualConfig};

#[test]
fn effect_updates_reject_unknown_properties_and_wrong_types() {
    let config = VisualConfig::default();

    let unknown = config
        .apply_effects(&[EffectOperation::set(
            "cursor-look",
            [("glo-reach", EffectValue::Number(12.0))],
        )])
        .unwrap_err();
    assert_eq!(
        unknown.to_string(),
        "effect `cursor-look` has no property `glo-reach`"
    );

    let wrong_type = config
        .apply_effects(&[EffectOperation::set(
            "cursor-look",
            [("glow-reach", EffectValue::Symbol("far".to_owned()))],
        )])
        .unwrap_err();
    assert_eq!(
        wrong_type.to_string(),
        "effect `cursor-look` property `glow-reach` expects a number"
    );
}

#[test]
fn operations_are_atomic() {
    let config = VisualConfig::default();
    let error = config
        .apply_effects(&[
            EffectOperation::set("cursor-look", [("glow-reach", EffectValue::Number(9.0))]),
            EffectOperation::set("missing-effect", [("enabled", EffectValue::Bool(true))]),
        ])
        .unwrap_err();
    assert_eq!(error.to_string(), "unknown effect `missing-effect`");
    assert_eq!(config, VisualConfig::default());
}

#[test]
fn one_registry_configures_the_cursor_look() {
    let configured = VisualConfig::default()
        .apply_effects(&[
            EffectOperation::set(
                "cursor-look",
                [
                    ("style", EffectValue::Symbol("plain".to_owned())),
                    ("glow-reach", EffectValue::Number(18.0)),
                ],
            ),
        ])
        .unwrap();

    assert_eq!(configured.cursor_look.glow_reach, 18.0);
    assert_eq!(configured.cursor_look.style, CursorLookStyle::Plain);
    assert!(
        configured
            .effect_names()
            .contains(&"cursor-look".to_owned())
    );
}

#[test]
fn registry_rejects_renderer_unsafe_numeric_ranges() {
    let config = VisualConfig::default();

    for (effect, property, value) in [
        ("cursor-look", "glow-reach", -1.0),
        ("cursor-look", "ghost-opacity", -0.1),
        ("cursor-look", "glow-opacity", 1.1),
    ] {
        let error = config
            .apply_effects(&[EffectOperation::set(
                effect,
                [(property, EffectValue::Number(value))],
            )])
            .unwrap_err();
        assert!(
            error.to_string().contains("expects"),
            "unexpected validation error for {effect}.{property}: {error}"
        );
    }
}

#[test]
fn every_effect_in_the_registry_can_report_its_values() {
    // The registry is pure serde reflection over `VisualConfig`, and a property
    // that serializes to an object (anything but the `Duration` special case)
    // makes `effect_values` fail for the *whole* effect — which takes
    // `romacs-effect-get` down for it and `romacs-effects-apply`, which walks
    // every effect, down entirely. That failure is invisible from the Rust side
    // until someone asks from Lisp, so it is asserted here instead.
    let config = VisualConfig::default();
    for name in config.effect_names() {
        assert!(
            config.effect_values(&name).is_ok(),
            "effect `{name}` has a property the registry cannot represent; \
             give it scalar fields and convert internally, as `child-frame-open` does"
        );
    }
}

#[test]
fn number_property_kinds_match_the_rules_that_enforce_them() {
    use crate::effect_command::kind_for_number_property;
    use crate::effect_config::PropertyKind;

    // `kind_for_number_property` is what a widget is built from;
    // `value_for_target` is what actually checks an incoming value. They are
    // separate code because one is `const` and the other is not, so a widget
    // could promise a range the registry does not enforce — or worse, not
    // promise one it does, and refuse a user's value it never warned about.
    assert_eq!(
        kind_for_number_property("opacity"),
        PropertyKind::UnitInterval
    );
    assert_eq!(
        kind_for_number_property("glow_opacity"),
        PropertyKind::UnitInterval,
        "the rule is `contains`, not equality"
    );
    assert_eq!(kind_for_number_property("glow_reach"), PropertyKind::Number);

    // And the refinement is applied where a schema is read.
    let glow = crate::visual_config::CursorLookConfig::PROPERTIES
        .iter()
        .find(|property| property.property == "glow_opacity")
        .expect("cursor-look has a glow opacity");
    assert_eq!(glow.kind, PropertyKind::Number, "unrefined, from the type");
    assert_eq!(
        glow.refined().kind,
        PropertyKind::UnitInterval,
        "refined, from the name"
    );
}

#[test]
fn every_symbol_property_offers_names_the_registry_accepts() {
    use crate::effect_config::PropertyKind;

    // A symbol property's menu is built from `VariantNames`, and the registry
    // validates against serde's names. Those come from different attributes —
    // `strum(serialize_all)` and `serde(rename_all)` — so an enum can publish
    // `Easing` while the registry only accepts `easing`, and the user picks a
    // value from a menu that is then refused.
    //
    // Checked by round-tripping every published name through `apply_effects`,
    // which is the path a customization `:set` will take.
    let config = VisualConfig::default();
    for effect in config.effect_names() {
        let Some(schema) = crate::effect_config::schema_for(&effect) else {
            continue;
        };
        for property in schema {
            let PropertyKind::Symbol(allowed) = property.refined().kind else {
                continue;
            };
            let lisp_name = property.property.replace('_', "-");
            for name in allowed {
                assert!(
                    config
                        .apply_effects(&[EffectOperation::set(
                            effect.as_str(),
                            [(lisp_name.as_str(), EffectValue::Symbol((*name).into()))],
                        )])
                        .is_ok(),
                    "`{effect}` offers `{lisp_name} = {name}` but the registry refuses it"
                );
            }
        }
    }
}

#[test]
fn every_transition_easing_name_round_trips() {
    use crate::TransitionEasing;
    use strum::VariantNames;

    // The widget offers these names; the parser must accept every one, or a
    // user picks a value from a menu and the registry rejects it. `VARIANTS`
    // comes straight from the enum, so a new easing joins the menu without
    // anyone remembering to add it — and this proves the menu is parseable.
    for name in <TransitionEasing as VariantNames>::VARIANTS {
        let parsed: TransitionEasing = name.parse().expect("variant name must parse");
        let back: &'static str = parsed.into();
        assert_eq!(
            back, *name,
            "`{name}` did not round-trip; the published list has drifted from the enum"
        );
    }
}

#[test]
fn every_effect_name_has_a_schema_covering_exactly_its_properties() {
    // The one guarantee that makes a hand-maintained lookup table safe. Every
    // effect the registry will answer about must publish a schema, and that
    // schema must name exactly the properties the registry accepts — no more,
    // no fewer. A customization widget is built from this, so a missing entry
    // is an effect nobody can configure and a stale one is a widget for a
    // property that does not exist.
    let config = VisualConfig::default();
    let mut missing = Vec::new();
    for effect in config.effect_names() {
        let Some(schema) = crate::effect_config::schema_for(&effect) else {
            missing.push(effect);
            continue;
        };
        let mut published: Vec<String> = schema
            .iter()
            .map(|property| property.property.replace('_', "-"))
            .collect();
        published.sort();
        let mut accepted: Vec<String> = config
            .effect_values(&effect)
            .expect("a named effect answers")
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        accepted.sort();
        assert_eq!(published, accepted, "schema drifted for `{effect}`");
    }
    assert!(
        missing.is_empty(),
        "these effects publish no schema, so nothing can build a widget for \
         them: {missing:?}"
    );
}
