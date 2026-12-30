//! Validating against a schema in every dialect.

use json_schema_rs::TargetDialect;
use serde_json::{Value, json};

/// The dialects `every_setting` leaves out.
pub const OLD_DRAFTS: [TargetDialect; 5] = [
    TargetDialect::Draft00,
    TargetDialect::Draft01,
    TargetDialect::Draft02,
    TargetDialect::Draft03,
    TargetDialect::Draft05,
];

/// `schema` with the `nullable` of `OpenAPI` 3.0 as a `type`, which the validator reads.
pub fn without_nullable(schema: &Value) -> Value {
    match schema {
        Value::Object(object) => {
            let mut object: serde_json::Map<String, Value> = object
                .iter()
                .map(|(key, value): (&String, &Value)| (key.clone(), without_nullable(value)))
                .collect();
            if object.get("nullable") == Some(&json!(true))
                && let Some(of) = object.remove("type")
            {
                object.insert("type".to_string(), json!([of, "null"]));
            }
            Value::Object(object)
        }
        Value::Array(items) => Value::Array(items.iter().map(without_nullable).collect()),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => schema.clone(),
    }
}

/// Whether the validator applies the rules of `dialect`: it reads drafts 00 to 02 as draft 03,
/// which lacks their `optional` and `requires`.
pub fn validates(dialect: Option<TargetDialect>) -> bool {
    !matches!(
        dialect,
        Some(TargetDialect::Draft00 | TargetDialect::Draft01 | TargetDialect::Draft02)
    )
}
