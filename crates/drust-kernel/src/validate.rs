//! A small JSON Schema subset, just enough for plugin configuration.
//!
//! Supported keywords: `type` (a string or an array of strings), `required`,
//! `properties`, `additionalProperties: false`, `enum`, `minimum`, and
//! `maximum`. Anything else in a schema is ignored, so a richer schema (for a
//! settings page) stays usable without depending on a full JSON Schema crate.
//!
//! Validation stops at the first failure and reports the JSON Pointer of the
//! offending value, with `~` and `/` escaped as RFC 6901 requires. The kernel
//! prefixes that pointer with the mount position, producing messages such as
//! `/plugins/0/config/approval`.
//!
//! A `null` configuration is validated as an empty object: a bundle row with
//! no `[plugins.config]` table is absent configuration, not an explicit null.

use serde_json::Value;

/// One failed validation: a JSON Pointer and a human-readable reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValidationError {
    /// JSON Pointer of the offending value, relative to the config root.
    pub(crate) pointer: String,
    /// What was expected and what was found.
    pub(crate) message: String,
}

/// Validate `config` against the supported JSON Schema subset.
///
/// Returns the first failure, if any.
pub(crate) fn validate(schema: &Value, config: &Value) -> Option<ValidationError> {
    let empty = Value::Object(serde_json::Map::new());
    let config = if config.is_null() { &empty } else { config };
    check(schema, config, "")
}

fn check(schema: &Value, value: &Value, pointer: &str) -> Option<ValidationError> {
    let Some(schema) = schema.as_object() else {
        // A non-object schema cannot mean anything; treat it as "no checks".
        return None;
    };

    if let Some(expected) = schema.get("type") {
        if !type_matches(expected, value) {
            return Some(ValidationError {
                pointer: pointer.to_string(),
                message: format!(
                    "expected type {}, found {}",
                    describe_type(expected),
                    describe_value(value)
                ),
            });
        }
    }

    if let Some(options) = schema.get("enum").and_then(Value::as_array) {
        if !options.iter().any(|option| option == value) {
            return Some(ValidationError {
                pointer: pointer.to_string(),
                message: format!("expected one of {options:?}"),
            });
        }
    }

    if let Some(number) = value.as_f64() {
        if let Some(minimum) = schema.get("minimum").and_then(Value::as_f64) {
            if number < minimum {
                return Some(ValidationError {
                    pointer: pointer.to_string(),
                    message: format!("expected a number greater than or equal to {minimum}"),
                });
            }
        }
        if let Some(maximum) = schema.get("maximum").and_then(Value::as_f64) {
            if number > maximum {
                return Some(ValidationError {
                    pointer: pointer.to_string(),
                    message: format!("expected a number less than or equal to {maximum}"),
                });
            }
        }
    }

    let object = value.as_object()?;

    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for name in required.iter().filter_map(Value::as_str) {
            if !object.contains_key(name) {
                return Some(ValidationError {
                    pointer: child_pointer(pointer, name),
                    message: "required property is missing".to_string(),
                });
            }
        }
    }

    let properties = schema.get("properties").and_then(Value::as_object);
    let deny_additional = schema.get("additionalProperties") == Some(&Value::Bool(false));
    for (name, item) in object {
        if let Some(property_schema) = properties.and_then(|properties| properties.get(name)) {
            let child = child_pointer(pointer, name);
            if let Some(error) = check(property_schema, item, &child) {
                return Some(error);
            }
        } else if deny_additional {
            return Some(ValidationError {
                pointer: child_pointer(pointer, name),
                message: "additional properties are not allowed".to_string(),
            });
        }
    }

    None
}

fn type_matches(expected: &Value, value: &Value) -> bool {
    match expected {
        Value::String(name) => matches_type(name, value),
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .any(|name| matches_type(name, value)),
        // A malformed `type` keyword is a schema bug, not a config bug.
        _ => true,
    }
}

fn matches_type(name: &str, value: &Value) -> bool {
    match name {
        "object" => value.is_object(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => {
            value.is_i64()
                || value.is_u64()
                || value.as_f64().is_some_and(|number| number.fract() == 0.0)
        }
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "null" => value.is_null(),
        // An unknown type name is a schema bug, not a config bug: ignore it
        // rather than rejecting every configuration.
        other => {
            tracing::warn!(keyword = other, "unknown JSON Schema type");
            true
        }
    }
}

fn describe_type(expected: &Value) -> String {
    match expected {
        Value::String(name) => name.clone(),
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" or "),
        _ => "any".to_string(),
    }
}

fn describe_value(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn child_pointer(pointer: &str, token: &str) -> String {
    let token = token.replace('~', "~0").replace('/', "~1");
    format!("{pointer}/{token}")
}
