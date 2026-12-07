//! Deeply nested schema documents: every entry point that reads a schema from a value rejects
//! one nested past `SCHEMA_NESTING_LIMIT` with an error instead of overflowing the stack, and a
//! schema at the limit goes through every later pass. Each test runs on a 2 MiB thread, the
//! default for a spawned thread.

use json_schema_rs::{
    CodeGenSettings, CompiledSchema, JsonSchema, JsonSchemaSettings, Registry,
    SCHEMA_NESTING_LIMIT, Schema, generate_rust,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// Runs `f` on a thread with a 2 MiB stack and returns its result.
fn on_small_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(f)
        .expect("spawn")
        .join()
        .expect("no panic")
}

/// `levels` objects nested under `key`, around `leaf`, built without recursion.
fn nested(key: &str, levels: usize, leaf: Value) -> Value {
    let mut value: Value = leaf;
    for _ in 0..levels {
        let mut parent: Map<String, Value> = Map::new();
        parent.insert(key.to_string(), value);
        value = Value::Object(parent);
    }
    value
}

/// The issue's shape: each level a resource whose `properties` holds the next.
fn nested_properties(levels: usize) -> Value {
    let mut value: Value = json!({"type": "string"});
    for level in (0..levels).rev() {
        let mut properties: Map<String, Value> = Map::new();
        properties.insert("x".to_string(), value);
        let mut parent: Map<String, Value> = Map::new();
        parent.insert(
            "$id".to_string(),
            Value::String(format!("https://example.com/{level}.json")),
        );
        parent.insert("properties".to_string(), Value::Object(properties));
        value = Value::Object(parent);
    }
    value
}

/// `levels` arrays nested around `1`, built without recursion.
fn nested_arrays(levels: usize) -> Value {
    let mut value: Value = json!(1);
    for _ in 0..levels {
        value = Value::Array(vec![value]);
    }
    value
}

/// Drops a value without recursion (`Value`'s own `Drop` recurses once per level).
fn drop_iteratively(value: Value) {
    let mut stack: Vec<Value> = vec![value];
    while let Some(mut value) = stack.pop() {
        match &mut value {
            Value::Array(items) => stack.append(items),
            Value::Object(map) => stack.extend(std::mem::take(map).into_iter().map(|(_, v)| v)),
            _ => {}
        }
    }
}

/// The error message for a document whose first container past the limit is at `path`.
fn too_deep_at(path: &str) -> String {
    format!("nested deeper than {SCHEMA_NESTING_LIMIT} levels at {path}")
}

/// Parses `value` with [`Schema::new_from_serde_value`] and returns the error message.
fn parse_error(value: Value) -> Result<(), String> {
    let result: Result<(), String> =
        Schema::new_from_serde_value(&value, &JsonSchemaSettings::default())
            .map(drop)
            .map_err(|errors| errors.to_string());
    drop_iteratively(value);
    result
}

#[test]
fn new_from_serde_value_rejects_properties_nested_10k_deep() {
    let expected: Result<(), String> = Err(too_deep_at(&format!(
        "{}/properties",
        "/properties/x".repeat(63)
    )));
    let actual: Result<(), String> = on_small_stack(|| parse_error(nested_properties(10_000)));
    assert_eq!(expected, actual);
}

#[test]
fn new_from_serde_value_rejects_properties_nested_100k_deep() {
    let expected: Result<(), String> = Err(too_deep_at(&format!(
        "{}/properties",
        "/properties/x".repeat(63)
    )));
    let actual: Result<(), String> = on_small_stack(|| parse_error(nested_properties(100_000)));
    assert_eq!(expected, actual);
}

#[test]
fn new_from_serde_value_rejects_items_nested_100k_deep() {
    let expected: Result<(), String> = Err(too_deep_at(&"/items".repeat(127)));
    let actual: Result<(), String> =
        on_small_stack(|| parse_error(nested("items", 100_000, json!({}))));
    assert_eq!(expected, actual);
}

#[test]
fn new_from_serde_value_rejects_an_unknown_keyword_nested_100k_deep() {
    let expected: Result<(), String> = Err(too_deep_at(&"/not".repeat(127)));
    let actual: Result<(), String> =
        on_small_stack(|| parse_error(nested("not", 100_000, json!({}))));
    assert_eq!(expected, actual);
}

#[test]
fn new_from_serde_value_rejects_a_const_nested_100k_deep() {
    let expected: Result<(), String> = Err(too_deep_at(&format!("/const{}", "/0".repeat(126))));
    let actual: Result<(), String> = on_small_stack(|| {
        // Not `json!`: it serializes an interpolated value, which recurses.
        let mut schema: Map<String, Value> = Map::new();
        schema.insert("const".to_string(), nested_arrays(100_000));
        parse_error(Value::Object(schema))
    });
    assert_eq!(expected, actual);
}

#[test]
fn try_from_value_rejects_items_nested_100k_deep() {
    let expected: Result<(), String> = Err(too_deep_at(&"/items".repeat(127)));
    let actual: Result<(), String> = on_small_stack(|| {
        let value: Value = nested("items", 100_000, json!({}));
        let result: Result<(), String> = Schema::try_from(&value)
            .map(drop)
            .map_err(|errors| errors.to_string());
        drop_iteratively(value);
        result
    });
    assert_eq!(expected, actual);
}

#[test]
fn deserialize_from_borrowed_value_rejects_items_nested_100k_deep() {
    let expected: Result<(), String> = Err(format!(
        "schema objects nested deeper than {SCHEMA_NESTING_LIMIT} levels"
    ));
    let actual: Result<(), String> = on_small_stack(|| {
        let value: Value = nested("items", 100_000, json!({}));
        let result: Result<(), String> = Schema::deserialize(&value)
            .map(drop)
            .map_err(|error| error.to_string());
        drop_iteratively(value);
        result
    });
    assert_eq!(expected, actual);
}

#[test]
fn json_schema_deserialize_from_borrowed_value_rejects_properties_nested_100k_deep() {
    let expected: Result<(), String> = Err(format!(
        "schema objects nested deeper than {SCHEMA_NESTING_LIMIT} levels"
    ));
    let actual: Result<(), String> = on_small_stack(|| {
        let value: Value = nested_properties(100_000);
        let result: Result<(), String> = JsonSchema::deserialize(&value)
            .map(drop)
            .map_err(|error| error.to_string());
        drop_iteratively(value);
        result
    });
    assert_eq!(expected, actual);
}

#[test]
fn from_owned_value_rejects_items_nested_1k_deep() {
    // `serde_json::from_value` drops the rest of the value itself, recursively, so the depth is
    // one that `Value`'s own `Drop` survives on this stack.
    let expected: Result<(), String> = Err(format!(
        "schema objects nested deeper than {SCHEMA_NESTING_LIMIT} levels"
    ));
    let actual: Result<(), String> = on_small_stack(|| {
        serde_json::from_value::<Schema>(nested("items", 1_000, json!({})))
            .map(drop)
            .map_err(|error| error.to_string())
    });
    assert_eq!(expected, actual);
}

#[test]
fn registry_rejects_a_referenced_document_nested_100k_deep() {
    let expected: Result<(), String> = Err(format!(
        "$ref \"https://example.com/deep.json\" at root (\"https://example.com/deep.json\") does not \
         resolve: \"https://example.com/deep.json\" is not a valid schema: {}",
        too_deep_at(&"/items".repeat(127))
    ));
    let actual: Result<(), String> = on_small_stack(|| {
        let root: Schema = Schema::try_from(&json!({"$ref": "https://example.com/deep.json"}))
            .expect("root parses");
        Registry::builder()
            .document(
                "https://example.com/deep.json",
                nested("items", 100_000, json!({})),
            )
            .build(&root)
            .map(drop)
            .map_err(|errors| errors.to_string())
    });
    assert_eq!(expected, actual);
}

#[test]
fn registry_rejects_a_ref_into_an_unknown_keyword_nested_10k_deep() {
    let expected: bool = true;
    let actual: bool = on_small_stack(|| {
        // Built in code: a document this deep cannot be parsed, by design.
        let mut schema: JsonSchema = JsonSchema {
            ref_: Some("#/x".to_string()),
            ..JsonSchema::default()
        };
        schema
            .extensions
            .insert("x".to_string(), nested("items", 10_000, json!({})));
        let rejected: bool = Registry::new(&schema)
            .map(drop)
            .map_err(|errors| errors.to_string())
            .is_err_and(|message| message.ends_with(&too_deep_at(&"/items".repeat(127))));
        if let Some(x) = schema.extensions.remove("x") {
            drop_iteratively(x);
        }
        rejected
    });
    assert_eq!(expected, actual);
}

#[test]
fn a_document_at_the_limit_goes_through_every_pass() {
    let expected: (bool, bool, bool, bool) = (true, false, true, true);
    let actual: (bool, bool, bool, bool) = on_small_stack(|| {
        let document: Value = nested(
            "items",
            SCHEMA_NESTING_LIMIT - 1,
            json!({"type": "integer"}),
        );
        let schema: Schema = Schema::try_from(&document).expect("parses at the limit");
        let registry: Registry<'_> = Registry::new(&schema).expect("registry");
        let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compiles");
        let valid: bool = compiled.is_valid(&nested_arrays(SCHEMA_NESTING_LIMIT - 1));
        let mut wrong: Value = json!("x");
        for _ in 0..SCHEMA_NESTING_LIMIT - 1 {
            wrong = Value::Array(vec![wrong]);
        }
        let invalid: bool = compiled.is_valid(&wrong);
        let generated: bool =
            generate_rust(&[schema.clone()][..], &CodeGenSettings::default()).is_ok();
        let round_trip: bool = serde_json::to_value(&schema).expect("serializes") == document;
        drop(registry);
        (valid, invalid, generated, round_trip)
    });
    assert_eq!(expected, actual);
}

#[test]
fn text_and_value_accept_the_same_depth() {
    let expected: (bool, bool, bool, bool) = (true, true, false, false);
    let actual: (bool, bool, bool, bool) = on_small_stack(|| {
        let settings: JsonSchemaSettings = JsonSchemaSettings::default();
        let at: Value = nested("items", SCHEMA_NESTING_LIMIT - 1, json!({}));
        let past: Value = nested("items", SCHEMA_NESTING_LIMIT, json!({}));
        (
            Schema::new_from_str(&at.to_string(), &settings).is_ok(),
            Schema::new_from_serde_value(&at, &settings).is_ok(),
            Schema::new_from_str(&past.to_string(), &settings).is_ok(),
            Schema::new_from_serde_value(&past, &settings).is_ok(),
        )
    });
    assert_eq!(expected, actual);
}
