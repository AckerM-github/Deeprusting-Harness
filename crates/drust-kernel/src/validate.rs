//! 插件配置需要的最小 JSON Schema 子集。
//!
//! 支持 `type`（字符串或数组）、`required`、`properties`、
//! `additionalProperties: false`、`enum`、`minimum`、`maximum`；其余关键字忽略，
//! 因此更丰富的 schema（比如设置页用的）不必依赖完整 JSON Schema crate。校验
//! 在第一个失败处停止并按 RFC 6901 报告 JSON Pointer，内核再前缀挂载位置；
//! `null` 配置按空对象处理（没写 config 段不等于显式 null）。本文件不做 IO。

use serde_json::Value;

/// 一次校验失败：JSON Pointer 加可读原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValidationError {
    /// 相对配置根的出错值 JSON Pointer。
    pub(crate) pointer: String,
    /// 期望什么、实际是什么。
    pub(crate) message: String,
}

/// 按支持的 schema 子集校验 `config`，返回第一个失败。
pub(crate) fn validate(schema: &Value, config: &Value) -> Option<ValidationError> {
    let empty = Value::Object(serde_json::Map::new());
    let config = if config.is_null() { &empty } else { config };
    check(schema, config, "")
}

fn check(schema: &Value, value: &Value, pointer: &str) -> Option<ValidationError> {
    let Some(schema) = schema.as_object() else {
        // 非对象 schema 表达不了任何约束，按“不做检查”处理。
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
        // 畸形的 `type` 关键字是 schema 的 bug，不是配置的 bug。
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
        // 未知类型名同理：忽略，而不是因此拒绝所有配置。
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

// `~` 与 `/` 必须按 RFC 6901 分别转义成 `~0`、`~1`，否则 pointer 无法解析。
fn child_pointer(pointer: &str, token: &str) -> String {
    let token = token.replace('~', "~0").replace('/', "~1");
    format!("{pointer}/{token}")
}
