//! Typed, name-based configuration protocol for renderer effects.
//!
//! `VisualConfig` is the complete control-plane snapshot. This module derives
//! its registry from its Serde shape, so a new config or property does not
//! require a second match table or positional argument decoder.

use crate::VisualConfig;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Number, Value as JsonValue};
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum EffectValue {
    Bool(bool),
    Integer(i64),
    Number(f64),
    Symbol(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EffectName(String);

impl EffectName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for EffectName {
    fn from(name: String) -> Self {
        Self(name)
    }
}

impl From<&str> for EffectName {
    fn from(name: &str) -> Self {
        Self(name.to_owned())
    }
}

impl fmt::Display for EffectName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EffectPropertyName(String);

impl EffectPropertyName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for EffectPropertyName {
    fn from(name: String) -> Self {
        Self(name)
    }
}

impl From<&str> for EffectPropertyName {
    fn from(name: &str) -> Self {
        Self(name.to_owned())
    }
}

impl fmt::Display for EffectPropertyName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EffectOperation {
    Set {
        effect: EffectName,
        properties: Vec<(EffectPropertyName, EffectValue)>,
    },
}

impl EffectOperation {
    pub fn set<E, P, I>(effect: E, properties: I) -> Self
    where
        E: Into<EffectName>,
        P: Into<EffectPropertyName>,
        I: IntoIterator<Item = (P, EffectValue)>,
    {
        Self::Set {
            effect: effect.into(),
            properties: properties
                .into_iter()
                .map(|(name, value)| (name.into(), value))
                .collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectConfigError {
    message: String,
}

impl EffectConfigError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for EffectConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for EffectConfigError {}

impl VisualConfig {
    /// Apply all operations to a new snapshot.  The receiver is never
    /// mutated, so callers publish only after every operation validates.
    pub fn apply_effects(&self, operations: &[EffectOperation]) -> Result<Self, EffectConfigError> {
        apply_effects(self, operations)
    }

    pub fn effect_names(&self) -> Vec<String> {
        effect_names(self)
    }

    pub fn effect_values(
        &self,
        effect: &str,
    ) -> Result<Vec<(String, EffectValue)>, EffectConfigError> {
        effect_values(self, effect)
    }
}

fn apply_effects<T>(config: &T, operations: &[EffectOperation]) -> Result<T, EffectConfigError>
where
    T: Serialize + DeserializeOwned,
{
    let mut current = config_json(config)?;
    for operation in operations {
        match operation {
            EffectOperation::Set { effect, properties } => {
                let effect_key = rust_name(effect.as_str());
                let config = effect_object_mut(&mut current, effect.as_str(), &effect_key)?;
                for (property, value) in properties {
                    let property_key = rust_name(property.as_str());
                    let Some(target) = config.get_mut(&property_key) else {
                        return Err(EffectConfigError::new(format!(
                            "effect `{effect}` has no property `{property}`"
                        )));
                    };
                    *target =
                        value_for_target(&property_key, value, target).map_err(|expected| {
                            EffectConfigError::new(format!(
                                "effect `{effect}` property `{property}` expects {expected}"
                            ))
                        })?;
                }
            }
        }
    }

    serde_json::from_value(current)
        .map_err(|error| EffectConfigError::new(format!("invalid effect configuration: {error}")))
}

fn effect_names(config: &impl Serialize) -> Vec<String> {
    config_json(config)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .map(|effects| effects.keys().map(|name| lisp_name(name)).collect())
        .unwrap_or_default()
}

fn effect_values(
    config: &impl Serialize,
    effect: &str,
) -> Result<Vec<(String, EffectValue)>, EffectConfigError> {
    let effects = config_json(config)?;
    let effect_key = rust_name(effect);
    let values = effect_object(&effects, effect, &effect_key)?;
    values
        .iter()
        .map(|(name, value)| {
            Ok((
                lisp_name(name),
                effect_value_from_json(value).map_err(|kind| {
                    EffectConfigError::new(format!(
                        "effect `{effect}` property `{}` has unsupported {kind} storage",
                        lisp_name(name)
                    ))
                })?,
            ))
        })
        .collect()
}

fn config_json(config: &impl Serialize) -> Result<JsonValue, EffectConfigError> {
    serde_json::to_value(config).map_err(|error| {
        EffectConfigError::new(format!("cannot encode effect configuration: {error}"))
    })
}

fn effect_object<'a>(
    effects: &'a JsonValue,
    public_name: &str,
    storage_name: &str,
) -> Result<&'a Map<String, JsonValue>, EffectConfigError> {
    effects
        .as_object()
        .and_then(|all| all.get(storage_name))
        .and_then(JsonValue::as_object)
        .ok_or_else(|| EffectConfigError::new(format!("unknown effect `{public_name}`")))
}

fn effect_object_mut<'a>(
    effects: &'a mut JsonValue,
    public_name: &str,
    storage_name: &str,
) -> Result<&'a mut Map<String, JsonValue>, EffectConfigError> {
    effects
        .as_object_mut()
        .and_then(|all| all.get_mut(storage_name))
        .and_then(JsonValue::as_object_mut)
        .ok_or_else(|| EffectConfigError::new(format!("unknown effect `{public_name}`")))
}

fn rust_name(name: &str) -> String {
    name.replace('-', "_")
}

fn lisp_name(name: &str) -> String {
    name.replace('_', "-")
}

fn value_for_target(
    property: &str,
    value: &EffectValue,
    target: &JsonValue,
) -> Result<JsonValue, &'static str> {
    match target {
        JsonValue::Bool(_) => match value {
            EffectValue::Bool(value) => Ok(JsonValue::Bool(*value)),
            _ => Err("a boolean"),
        },
        JsonValue::Number(number) => number_for_target(property, value, number),
        JsonValue::String(_) => match value {
            EffectValue::Symbol(value) => Ok(JsonValue::String(value.clone())),
            _ => Err("a symbol"),
        },
        JsonValue::Object(object) if is_duration(object) => match value {
            EffectValue::Number(seconds) if seconds.is_finite() && *seconds >= 0.0 => {
                let whole = seconds.trunc() as u64;
                let nanos = ((seconds.fract()) * 1_000_000_000.0).round() as u64;
                Ok(
                    serde_json::json!({ "secs": whole + nanos / 1_000_000_000, "nanos": nanos % 1_000_000_000 }),
                )
            }
            EffectValue::Integer(seconds) if *seconds >= 0 => Ok(serde_json::json!({
                "secs": *seconds as u64,
                "nanos": 0
            })),
            _ => Err("a non-negative number of seconds"),
        },
        JsonValue::Array(_) | JsonValue::Object(_) | JsonValue::Null => {
            Err("a value the renderer stores")
        }
    }
}

fn number_for_target(
    property: &str,
    value: &EffectValue,
    target: &Number,
) -> Result<JsonValue, &'static str> {
    let value = match value {
        EffectValue::Number(value) => *value,
        EffectValue::Integer(value) => *value as f64,
        _ => {
            return Err(if target.is_f64() {
                "a number"
            } else {
                "an integer"
            });
        }
    };
    if !value.is_finite() {
        return Err("a finite number");
    }
    if target.is_f64() && value.abs() > f64::from(f32::MAX) {
        return Err("a number representable by the renderer");
    }
    if is_unit_interval(property) && !(0.0..=1.0).contains(&value) {
        return Err("a number between 0 and 1");
    }
    if value < 0.0 {
        return Err("a non-negative number");
    }
    if target.is_u64() {
        if value.fract() != 0.0 || value > u64::MAX as f64 {
            return Err("a non-negative integer");
        }
        return Ok(JsonValue::Number(Number::from(value as u64)));
    }
    Number::from_f64(value)
        .map(JsonValue::Number)
        .ok_or("a finite number")
}

/// What a numeric property's own name says about it.
///
/// The single place the registry's name-keyed number rules are *published*
/// rather than merely enforced. `value_for_target` applies the same predicates
/// when a value arrives; this states them ahead of time so a customization
/// widget can be built with the right bounds instead of discovering them by
/// having a value clamped underneath it.
#[must_use]
pub const fn kind_for_number_property(property: &str) -> crate::effect_config::PropertyKind {
    use crate::effect_config::PropertyKind;
    // `const fn` cannot call `is_unit_interval` (`contains` is not const), so
    // the two are kept in step by
    // `number_property_kinds_match_the_rules_that_enforce_them` rather than
    // by sharing code.
    if konst_contains(property, b"opacity") {
        PropertyKind::UnitInterval
    } else {
        PropertyKind::Number
    }
}

const fn konst_contains(haystack: &str, needle: &[u8]) -> bool {
    let hay = haystack.as_bytes();
    if needle.len() > hay.len() {
        return false;
    }
    let mut start = 0;
    while start + needle.len() <= hay.len() {
        let mut i = 0;
        let mut same = true;
        while i < needle.len() {
            if hay[start + i] != needle[i] {
                same = false;
                break;
            }
            i += 1;
        }
        if same {
            return true;
        }
        start += 1;
    }
    false
}

fn is_unit_interval(property: &str) -> bool {
    property.contains("opacity")
}

fn is_duration(object: &Map<String, JsonValue>) -> bool {
    object.len() == 2 && object.contains_key("secs") && object.contains_key("nanos")
}

fn effect_value_from_json(value: &JsonValue) -> Result<EffectValue, &'static str> {
    match value {
        JsonValue::Bool(value) => Ok(EffectValue::Bool(*value)),
        JsonValue::Number(value) if value.is_i64() => {
            value.as_i64().map(EffectValue::Integer).ok_or("integer")
        }
        JsonValue::Number(value) if value.is_u64() => value
            .as_u64()
            .and_then(|value| i64::try_from(value).ok())
            .map(EffectValue::Integer)
            .ok_or("integer"),
        JsonValue::Number(value) => value.as_f64().map(EffectValue::Number).ok_or("number"),
        JsonValue::String(value) => Ok(EffectValue::Symbol(value.clone())),
        JsonValue::Object(object) if is_duration(object) => {
            let secs = object
                .get("secs")
                .and_then(JsonValue::as_f64)
                .ok_or("duration")?;
            let nanos = object
                .get("nanos")
                .and_then(JsonValue::as_f64)
                .ok_or("duration")?;
            Ok(EffectValue::Number(secs + nanos / 1_000_000_000.0))
        }
        JsonValue::Array(_) => Err("list"),
        JsonValue::Object(_) => Err("object"),
        JsonValue::Null => Err("null"),
    }
}
