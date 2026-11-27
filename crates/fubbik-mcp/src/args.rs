//! Argument helpers for tool calls: required/optional fields and query-string building.

use anyhow::{Context, Result};
use serde_json::Value;

pub(crate) fn required_string<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value
        .get(field)
        .and_then(Value::as_str)
        .with_context(|| format!("{field} must be a string"))
}

pub(crate) fn optional_string<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}

pub(crate) fn push_optional_query(
    query: &mut Vec<(&'static str, String)>,
    parameter: &'static str,
    value: Option<&str>,
) {
    if let Some(value) = value {
        query.push((parameter, value.to_string()));
    }
}

pub(crate) fn push_string_query(
    query: &mut Vec<(&'static str, String)>,
    arguments: &Value,
    argument: &str,
    parameter: &'static str,
) {
    if let Some(value) = arguments.get(argument).and_then(Value::as_str) {
        query.push((parameter, value.to_string()));
    }
}
