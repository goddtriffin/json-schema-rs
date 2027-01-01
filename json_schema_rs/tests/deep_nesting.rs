//! Deeply nested schema documents: every entry point that reads a schema from a value rejects
//! one nested past `SCHEMA_NESTING_LIMIT` with an error instead of overflowing the stack, and a
//! schema at the limit goes through every later pass. A schema built in code, which nothing
//! bounds, drops, clones, compares and formats without recursion, and every pass that recurses
//! over it rejects one past the limit. Each test runs on a 2 MiB thread, the default for a
//! spawned thread.

use json_schema_rs::json_schema::DEFAULT_BASE_URI;
use json_schema_rs::{
    CodeGenSettings, CompiledSchema, JsonSchema, JsonSchemaSettings, JsonType, Registry,
    SCHEMA_NESTING_LIMIT, Schema, TypeSet, generate_rust,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// The depth of the `serde_json::from_value` tests: `from_value` drops the rest of a rejected
/// value itself, recursively, so it is one that `Value`'s own `Drop` survives on a 2 MiB stack.
const OWNED_DEPTH: usize = 1_000;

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

/// The error message a Deserializer other than [`Schema::new_from_serde_value`] reports.
fn too_deep_from_serde() -> String {
    format!("arrays and objects nested deeper than {SCHEMA_NESTING_LIMIT} levels")
}

/// A schema object holding only `value` under `key`, built without recursion.
fn holding(key: &str, value: Value) -> Value {
    let mut schema: Map<String, Value> = Map::new();
    schema.insert(key.to_string(), value);
    Value::Object(schema)
}

/// Reads `value` with `Schema::deserialize(&value)` and returns the error message.
fn deserialize_error(value: Value) -> Result<(), String> {
    let result: Result<(), String> = Schema::deserialize(&value)
        .map(drop)
        .map_err(|error| error.to_string());
    drop_iteratively(value);
    result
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
    let expected: Result<(), String> = Err(too_deep_from_serde());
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
    let expected: Result<(), String> = Err(too_deep_from_serde());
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
fn from_owned_value_rejects_items_nested_deep() {
    let expected: Result<(), String> = Err(too_deep_from_serde());
    let actual: Result<(), String> = on_small_stack(|| {
        serde_json::from_value::<Schema>(nested("items", OWNED_DEPTH, json!({})))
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

/// Every data position (a value the model keeps as JSON) of a schema, each holding arrays nested
/// 100k deep.
fn deep_data_positions() -> Vec<Value> {
    vec![
        holding("const", nested_arrays(100_000)),
        holding("enum", Value::Array(vec![nested_arrays(100_000)])),
        holding("default", nested_arrays(100_000)),
        holding("examples", Value::Array(vec![nested_arrays(100_000)])),
        holding("x-unknown", nested_arrays(100_000)),
        holding("items", Value::Array(vec![nested_arrays(100_000)])),
    ]
}

#[test]
fn deserialize_from_borrowed_value_rejects_data_nested_100k_deep() {
    let expected: Vec<Result<(), String>> = vec![Err(too_deep_from_serde()); 6];
    let actual: Vec<Result<(), String>> = on_small_stack(|| {
        deep_data_positions()
            .into_iter()
            .map(deserialize_error)
            .collect()
    });
    assert_eq!(expected, actual);
}

#[test]
fn deserialize_from_borrowed_value_rejects_an_unknown_keyword_nested_100k_deep() {
    let expected: Result<(), String> = Err(too_deep_from_serde());
    let actual: Result<(), String> =
        on_small_stack(|| deserialize_error(nested("not", 100_000, json!({}))));
    assert_eq!(expected, actual);
}

#[test]
fn from_owned_value_rejects_an_unknown_keyword_nested_deep() {
    let expected: Result<(), String> = Err(too_deep_from_serde());
    let actual: Result<(), String> = on_small_stack(|| {
        serde_json::from_value::<Schema>(nested("not", OWNED_DEPTH, json!({})))
            .map(drop)
            .map_err(|error| error.to_string())
    });
    assert_eq!(expected, actual);
}

#[test]
fn from_owned_value_rejects_data_nested_deep() {
    let expected: Vec<Result<(), String>> = vec![Err(too_deep_from_serde()); 2];
    let actual: Vec<Result<(), String>> = on_small_stack(|| {
        [
            holding("const", nested_arrays(OWNED_DEPTH)),
            holding("x-unknown", nested_arrays(OWNED_DEPTH)),
        ]
        .into_iter()
        .map(|value: Value| {
            serde_json::from_value::<Schema>(value)
                .map(drop)
                .map_err(|error| error.to_string())
        })
        .collect()
    });
    assert_eq!(expected, actual);
}

/// The verdicts of text, [`Schema::new_from_serde_value`] and `Schema::deserialize(&value)` on
/// `value`.
fn verdicts(value: &Value) -> [bool; 3] {
    let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    [
        Schema::new_from_str(&value.to_string(), &settings).is_ok(),
        Schema::new_from_serde_value(value, &settings).is_ok(),
        Schema::deserialize(value).is_ok(),
    ]
}

#[test]
fn text_value_and_deserialize_count_every_array_and_object_alike() {
    // `allOf` nested `n` times around `{}` is `2n + 1` arrays and objects deep.
    let expected: Vec<[bool; 3]> = vec![[true; 3], [false; 3], [false; 3]];
    let actual: Vec<[bool; 3]> = on_small_stack(|| {
        [63, 64, 100]
            .into_iter()
            .map(|levels: usize| {
                let mut value: Value = json!({});
                for _ in 0..levels {
                    value = holding("allOf", Value::Array(vec![value]));
                }
                verdicts(&value)
            })
            .collect()
    });
    assert_eq!(expected, actual);
}

#[test]
fn text_value_and_deserialize_agree_at_the_limit_in_every_position() {
    // Each leaf at the limit, then one level past it: `items` nests one object per level.
    let leaves: [(usize, Value); 7] = [
        (125, json!({"required": ["a"]})),
        (125, json!({"type": ["string"]})),
        (125, json!({"enum": [1]})),
        (125, json!({"examples": [1]})),
        (124, json!({"const": [[]]})),
        (124, json!({"default": {"a": {}}})),
        (124, json!({"properties": {"a": {}}})),
    ];
    let expected: Vec<[[bool; 3]; 2]> = vec![[[true; 3], [false; 3]]; leaves.len() + 1];
    let actual: Vec<[[bool; 3]; 2]> = on_small_stack(move || {
        let mut actual: Vec<[[bool; 3]; 2]> = leaves
            .iter()
            .map(|(levels, leaf): &(usize, Value)| {
                [*levels, levels + 1]
                    .map(|levels: usize| verdicts(&nested("items", levels, leaf.clone())))
            })
            .collect();
        // An unknown keyword nests one object per level too.
        actual.push([126, 127].map(|levels: usize| verdicts(&nested("not", levels, json!({})))));
        actual
    });
    assert_eq!(expected, actual);
}

/// Without `arbitrary-precision`, an object whose only key is `serde_json`'s private number token
/// is an object like any other in every data position, through text, a borrowed value and an
/// owned value alike (`serde_json` hands numbers over as such maps only with that feature).
#[cfg(not(feature = "arbitrary-precision"))]
#[test]
fn a_number_token_key_stays_an_object_without_arbitrary_precision() {
    let token: &str = "$serde_json::private::Number";
    let schema: Value = json!({
        "const": {token: "1"},
        "default": {token: "2"},
        "enum": [{token: "3"}],
        "x-unknown": {token: "4"},
    });
    let expected: [Result<Value, String>; 3] =
        [Ok(schema.clone()), Ok(schema.clone()), Ok(schema.clone())];
    let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    let to_json = |schema: Schema| serde_json::to_value(&schema).map_err(|error| error.to_string());
    let actual: [Result<Value, String>; 3] = [
        Schema::new_from_str(&schema.to_string(), &settings)
            .map_err(|errors| errors.to_string())
            .and_then(to_json),
        Schema::deserialize(&schema)
            .map_err(|error| error.to_string())
            .and_then(to_json),
        serde_json::from_value::<Schema>(schema.clone())
            .map_err(|error| error.to_string())
            .and_then(to_json),
    ];
    assert_eq!(expected, actual);
}

/// With `arbitrary-precision`, a number past 64 bits in a data position keeps every digit, read
/// from text as `serde_json` hands it over: a one-entry map holding its text.
#[cfg(feature = "arbitrary-precision")]
#[test]
fn a_big_number_in_a_data_position_keeps_every_digit_with_arbitrary_precision() {
    let text: &str = r#"{"enum":[18446744073709551616],"const":123456789012345678901234567890,"default":1.00000000000000000000001,"x-unknown":-98765432109876543210}"#;
    let expected: Result<String, String> = Ok(text.to_string());
    let actual: Result<String, String> = Schema::new_from_str(text, &JsonSchemaSettings::default())
        .map_err(|errors| errors.to_string())
        .and_then(|schema: Schema| {
            serde_json::to_string(&schema).map_err(|error| error.to_string())
        });
    assert_eq!(expected, actual);
}

/// The depth of the model tests: far past what a 2 MiB stack survives with one frame per level.
const MODEL_DEPTH: usize = 100_000;

/// A schema built in code: `levels` schema objects nested under `items` around `leaf`.
fn model_items(levels: usize, leaf: Schema) -> Schema {
    let mut schema: Schema = leaf;
    for _ in 0..levels {
        schema = Schema::from(JsonSchema {
            items: Some(schema),
            ..JsonSchema::default()
        });
    }
    schema
}

/// A schema built in code holding a value `value()` builds in each data position:
/// `extensions`, `const`, `enum`, `default` and `examples`.
fn models_holding(value: impl Fn() -> Value) -> Vec<Schema> {
    let mut extension: JsonSchema = JsonSchema::default();
    extension.extensions.insert("not".to_string(), value());
    vec![
        Schema::from(extension),
        Schema::from(JsonSchema {
            const_value: Some(value()),
            ..JsonSchema::default()
        }),
        Schema::from(JsonSchema {
            enum_values: Some(vec![value()]),
            ..JsonSchema::default()
        }),
        Schema::from(JsonSchema {
            default_value: Some(value()),
            ..JsonSchema::default()
        }),
        Schema::from(JsonSchema {
            examples: Some(vec![value()]),
            ..JsonSchema::default()
        }),
    ]
}

/// [`models_holding`] a value `MODEL_DEPTH` objects deep, built without recursion.
fn models_holding_deep_values() -> Vec<Schema> {
    models_holding(|| nested("items", MODEL_DEPTH, json!({})))
}

/// The serialize error of each of [`models_holding_deep_values`]: the pointer to the first
/// container past the limit.
fn too_deep_in_each_data_position() -> Vec<Result<(), String>> {
    let items_after = |containers: usize| "/items".repeat(SCHEMA_NESTING_LIMIT - containers);
    vec![
        Err(too_deep_at(&format!("/not{}", items_after(1)))),
        Err(too_deep_at(&format!("/const{}", items_after(1)))),
        Err(too_deep_at(&format!("/enum/0{}", items_after(2)))),
        Err(too_deep_at(&format!("/default{}", items_after(1)))),
        Err(too_deep_at(&format!("/examples/0{}", items_after(2)))),
    ]
}

#[test]
fn dropping_a_model_nested_100k_deep_does_not_overflow() {
    let expected: bool = true;
    let actual: bool = on_small_stack(|| {
        drop(model_items(MODEL_DEPTH, Schema::Bool(true)));
        true
    });
    assert_eq!(expected, actual);
}

#[test]
fn dropping_a_model_holding_values_nested_100k_deep_does_not_overflow() {
    let expected: bool = true;
    let actual: bool = on_small_stack(|| {
        drop(models_holding_deep_values());
        true
    });
    assert_eq!(expected, actual);
}

#[test]
fn cloning_a_model_nested_100k_deep_gives_an_equal_model() {
    let expected: bool = true;
    let actual: bool = on_small_stack(|| {
        let schema: Schema = model_items(MODEL_DEPTH, Schema::Bool(false));
        schema.clone() == schema
    });
    assert_eq!(expected, actual);
}

#[test]
fn cloning_a_model_holding_values_nested_100k_deep_gives_equal_models() {
    let expected: bool = true;
    let actual: bool = on_small_stack(|| {
        let models: Vec<Schema> = models_holding_deep_values();
        models.clone() == models
    });
    assert_eq!(expected, actual);
}

#[test]
fn models_nested_100k_deep_that_differ_at_the_bottom_are_not_equal() {
    let expected: bool = false;
    let actual: bool = on_small_stack(|| {
        model_items(MODEL_DEPTH, Schema::Bool(true))
            == model_items(MODEL_DEPTH, Schema::Bool(false))
    });
    assert_eq!(expected, actual);
}

#[test]
fn models_holding_values_nested_100k_deep_that_differ_at_the_bottom_are_not_equal() {
    let expected: Vec<bool> = vec![false; 5];
    let actual: Vec<bool> = on_small_stack(|| {
        let others: Vec<Schema> = models_holding(|| nested("items", MODEL_DEPTH, json!({"a": 1})));
        models_holding_deep_values()
            .iter()
            .zip(&others)
            .map(|(a, b): (&Schema, &Schema)| a == b)
            .collect()
    });
    assert_eq!(expected, actual);
}

#[test]
fn debug_of_a_model_nested_100k_deep_is_cut_off_past_the_limit() {
    let expected: (usize, bool) = (SCHEMA_NESTING_LIMIT, true);
    let actual: (usize, bool) = on_small_stack(|| {
        let text: String = format!("{:?}", model_items(MODEL_DEPTH, Schema::Bool(true)));
        (
            text.matches("JsonSchema {").count(),
            text.contains("Object(..)"),
        )
    });
    assert_eq!(expected, actual);
}

#[test]
fn debug_of_a_model_holding_values_nested_100k_deep_is_cut_off_past_the_limit() {
    // One level is the schema object holding the value.
    let expected: Vec<usize> = vec![SCHEMA_NESTING_LIMIT - 1; 5];
    let actual: Vec<usize> = on_small_stack(|| {
        models_holding_deep_values()
            .iter()
            .map(|schema: &Schema| format!("{schema:?}").matches("Object {").count())
            .collect()
    });
    assert_eq!(expected, actual);
}

#[test]
fn debug_of_a_shallow_model_matches_the_derived_format() {
    let expected: String = "Object(JsonSchema { schema: None, id: None, ref_: None, type_: None, \
        defs: None, definitions: None, properties: {}, additional_properties: None, \
        required: None, title: Some(\"t\"), description: None, comment: None, \
        enum_values: Some([Array [Number(1)]]), const_value: Some(Object {\"a\": Null}), \
        items: Some(Bool(false)), unique_items: None, min_items: None, max_items: None, \
        minimum: None, maximum: None, exclusive_minimum: None, exclusive_maximum: None, \
        multiple_of: None, min_length: None, max_length: None, pattern: None, format: None, \
        default_value: None, deprecated: None, examples: None, all_of: None, any_of: None, \
        one_of: None, extensions: {\"x\": String(\"y\")}, draft3_forms: false, \
        draft3_numeric_bounds: false, dialect_settings: None, openapi: None })"
        .to_string();
    let mut schema: JsonSchema = JsonSchema {
        title: Some("t".to_string()),
        enum_values: Some(vec![json!([1])]),
        const_value: Some(json!({"a": null})),
        items: Some(Schema::Bool(false)),
        ..JsonSchema::default()
    };
    schema.extensions.insert("x".to_string(), json!("y"));
    let actual: String = format!("{:?}", Schema::from(schema));
    assert_eq!(expected, actual);
}

#[test]
fn serializing_a_model_nested_100k_deep_fails_past_the_limit() {
    let expected: Result<(), String> = Err(too_deep_at(&"/items".repeat(SCHEMA_NESTING_LIMIT)));
    let actual: Result<(), String> = on_small_stack(|| {
        serde_json::to_string(&model_items(MODEL_DEPTH, Schema::Bool(true)))
            .map(drop)
            .map_err(|error| error.to_string())
    });
    assert_eq!(expected, actual);
}

#[test]
fn serializing_a_model_holding_values_nested_100k_deep_fails_past_the_limit() {
    let expected: Vec<Result<(), String>> = too_deep_in_each_data_position();
    let actual: Vec<Result<(), String>> = on_small_stack(|| {
        models_holding_deep_values()
            .iter()
            .map(|schema: &Schema| {
                serde_json::to_string(schema)
                    .map(drop)
                    .map_err(|error| error.to_string())
            })
            .collect()
    });
    assert_eq!(expected, actual);
}

#[test]
fn serializing_a_model_inside_another_value_checks_it() {
    let expected: Result<(), String> = Err(too_deep_at(&"/items".repeat(SCHEMA_NESTING_LIMIT)));
    let actual: Result<(), String> = on_small_stack(|| {
        let schemas: Vec<Schema> = vec![
            Schema::Bool(true),
            model_items(MODEL_DEPTH, Schema::Bool(true)),
        ];
        serde_json::to_string(&schemas)
            .map(drop)
            .map_err(|error| error.to_string())
    });
    assert_eq!(expected, actual);
}

#[test]
fn generate_rust_rejects_a_model_nested_100k_deep() {
    let expected: Result<(), String> = Err(format!(
        "schema at index 0: \"{DEFAULT_BASE_URI}\" is not a valid schema: {}",
        too_deep_at(&"/items".repeat(SCHEMA_NESTING_LIMIT))
    ));
    let actual: Result<(), String> = on_small_stack(|| {
        generate_rust(
            &[model_items(MODEL_DEPTH, Schema::Bool(true))][..],
            &CodeGenSettings::default(),
        )
        .map(drop)
        .map_err(|error| error.to_string())
    });
    assert_eq!(expected, actual);
}

#[test]
fn generate_rust_rejects_a_model_holding_values_nested_100k_deep() {
    let expected: Vec<Result<(), String>> = too_deep_in_each_data_position()
        .into_iter()
        .map(|error: Result<(), String>| {
            error.map_err(|reason: String| {
                format!("schema at index 0: \"{DEFAULT_BASE_URI}\" is not a valid schema: {reason}")
            })
        })
        .collect();
    let actual: Vec<Result<(), String>> = on_small_stack(|| {
        models_holding_deep_values()
            .into_iter()
            .map(|schema: Schema| {
                generate_rust(&[schema][..], &CodeGenSettings::default())
                    .map(drop)
                    .map_err(|error| error.to_string())
            })
            .collect()
    });
    assert_eq!(expected, actual);
}

#[test]
fn registry_rejects_a_root_built_in_code_nested_100k_deep() {
    let expected: Result<(), String> = Err(format!(
        "\"{DEFAULT_BASE_URI}\" is not a valid schema: {}",
        too_deep_at(&"/items".repeat(SCHEMA_NESTING_LIMIT))
    ));
    let actual: Result<(), String> = on_small_stack(|| {
        let schema: Schema = model_items(MODEL_DEPTH, Schema::Bool(true));
        Registry::new(&schema)
            .map(drop)
            .map_err(|errors| errors.to_string())
    });
    assert_eq!(expected, actual);
}

#[test]
fn registry_rejects_an_owned_root_built_in_code_nested_100k_deep() {
    let expected: Result<(), String> = Err(format!(
        "\"{DEFAULT_BASE_URI}\" is not a valid schema: {}",
        too_deep_at(&"/items".repeat(SCHEMA_NESTING_LIMIT))
    ));
    let actual: Result<(), String> = on_small_stack(|| {
        Registry::builder()
            .build_owned(model_items(MODEL_DEPTH, Schema::Bool(true)))
            .map(drop)
            .map_err(|errors| errors.to_string())
    });
    assert_eq!(expected, actual);
}

#[test]
fn registry_rejects_a_ref_into_an_unknown_keyword_built_in_code_nested_100k_deep() {
    let expected: Result<(), String> = Err(format!(
        "\"{DEFAULT_BASE_URI}\" is not a valid schema: {}",
        too_deep_at(&format!("/x{}", "/items".repeat(SCHEMA_NESTING_LIMIT - 1)))
    ));
    let actual: Result<(), String> = on_small_stack(|| {
        let mut schema: JsonSchema = JsonSchema {
            ref_: Some("#/x".to_string()),
            ..JsonSchema::default()
        };
        schema
            .extensions
            .insert("x".to_string(), nested("items", MODEL_DEPTH, json!({})));
        let schema: Schema = Schema::from(schema);
        Registry::new(&schema)
            .map(drop)
            .map_err(|errors| errors.to_string())
    });
    assert_eq!(expected, actual);
}

#[test]
fn registry_rejects_a_parsed_document_built_in_code_nested_100k_deep() {
    let expected: Result<(), String> = Err(format!(
        "\"https://example.com/deep.json\" is not a valid schema: {}",
        too_deep_at(&"/items".repeat(SCHEMA_NESTING_LIMIT))
    ));
    let actual: Result<(), String> = on_small_stack(|| {
        let deep: Schema = model_items(MODEL_DEPTH, Schema::Bool(true));
        let root: Schema = Schema::try_from(&json!({"$ref": "https://example.com/deep.json"}))
            .expect("root parses");
        Registry::builder()
            .parsed_document("https://example.com/deep.json", &deep)
            .build(&root)
            .map(drop)
            .map_err(|errors| errors.to_string())
    });
    assert_eq!(expected, actual);
}

/// Each subschema and data position at the bottom of an `items` chain, as a model built in code
/// and as the document it serializes to.
fn model_leaves() -> Vec<(Schema, Value)> {
    let object = || Schema::from(JsonSchema::default());
    let one = || -> BTreeMap<String, Schema> { BTreeMap::from([("a".to_string(), object())]) };
    let with = |set: &dyn Fn(&mut JsonSchema)| -> Schema {
        let mut schema: JsonSchema = JsonSchema::default();
        set(&mut schema);
        Schema::from(schema)
    };
    vec![
        (
            with(&|s| s.properties = one()),
            json!({"properties": {"a": {}}}),
        ),
        (with(&|s| s.defs = Some(one())), json!({"$defs": {"a": {}}})),
        (
            with(&|s| s.definitions = Some(one())),
            json!({"definitions": {"a": {}}}),
        ),
        (
            with(&|s| s.additional_properties = Some(object())),
            json!({"additionalProperties": {}}),
        ),
        (
            with(&|s| s.all_of = Some(vec![object()])),
            json!({"allOf": [{}]}),
        ),
        (
            with(&|s| s.any_of = Some(vec![object()])),
            json!({"anyOf": [{}]}),
        ),
        (
            with(&|s| s.one_of = Some(vec![object()])),
            json!({"oneOf": [{}]}),
        ),
        (
            with(&|s| s.type_ = Some(TypeSet::from_iter([JsonType::String, JsonType::Null]))),
            json!({"type": ["null", "string"]}),
        ),
        (
            with(&|s| s.required = Some(vec!["a".to_string()])),
            json!({"required": ["a"]}),
        ),
        (
            with(&|s| s.enum_values = Some(vec![json!([])])),
            json!({"enum": [[]]}),
        ),
        (
            with(&|s| s.const_value = Some(json!({"a": []}))),
            json!({"const": {"a": []}}),
        ),
        (
            with(&|s| s.default_value = Some(json!([]))),
            json!({"default": []}),
        ),
        (
            with(&|s| s.examples = Some(vec![json!({})])),
            json!({"examples": [{}]}),
        ),
        (
            with(&|s| {
                s.extensions.insert("x-a".to_string(), json!([]));
            }),
            json!({"x-a": []}),
        ),
    ]
}

/// The arrays and objects `value` nests, counting itself.
fn containers_deep(value: &Value) -> usize {
    let mut deepest: usize = 0;
    let mut stack: Vec<(usize, &Value)> = vec![(1, value)];
    while let Some((depth, value)) = stack.pop() {
        let children: Vec<&Value> = match value {
            Value::Array(items) => items.iter().collect(),
            Value::Object(map) => map.values().collect(),
            _ => continue,
        };
        deepest = deepest.max(depth);
        stack.extend(children.into_iter().map(|child: &Value| (depth + 1, child)));
    }
    deepest
}

#[test]
fn serialize_and_parse_agree_at_the_limit_in_every_position() {
    // Each leaf under an `items` chain making it exactly as deep as the limit, then one level
    // deeper: serializing the model and parsing its document fail alike, at the same pointer.
    let leaves: usize = model_leaves().len();
    let expected: Vec<[bool; 2]> = vec![[true, true]; leaves];
    let actual: Vec<[bool; 2]> = on_small_stack(|| {
        model_leaves()
            .into_iter()
            .map(|(model, document): (Schema, Value)| {
                let base: usize = SCHEMA_NESTING_LIMIT - containers_deep(&document);
                [base, base + 1].map(|levels: usize| {
                    let model: Schema = model_items(levels, model.clone());
                    let document: Value = nested("items", levels, document.clone());
                    let serialized: Result<Value, String> =
                        serde_json::to_value(&model).map_err(|error| error.to_string());
                    let parsed: Result<Value, String> =
                        parse_error(document.clone()).map(|()| document).map_err(
                            |errors: String| errors.lines().next().unwrap_or_default().to_string(),
                        );
                    serialized == parsed
                })
            })
            .collect()
    });
    assert_eq!(expected, actual);
}

/// [`model_leaves`], and the positions only a registry tells apart: a boolean subschema, and
/// unknown keywords that hold subschemas in the draft (walked by the registry) or not, each with
/// values that are and are not subschemas. The last ones are read in draft 7.
fn registry_leaves() -> Vec<(Schema, Value, Option<&'static str>)> {
    let with = |key: &str, value: Value| -> Schema {
        let mut schema: JsonSchema = JsonSchema::default();
        schema.extensions.insert(key.to_string(), value);
        Schema::from(schema)
    };
    let draft7: &str = "http://json-schema.org/draft-07/schema#";
    let mut leaves: Vec<(Schema, Value, Option<&str>)> = model_leaves()
        .into_iter()
        .map(|(model, document): (Schema, Value)| (model, document, None))
        .collect();
    leaves.push((
        Schema::from(JsonSchema {
            properties: BTreeMap::from([("a".to_string(), Schema::Bool(true))]),
            ..JsonSchema::default()
        }),
        json!({"properties": {"a": true}}),
        None,
    ));
    let raw: [(&str, Value, Option<&str>); 9] = [
        ("not", json!({"not": {}}), None),
        ("not", json!([[]]), None),
        ("prefixItems", json!([{}, true, [[]]]), None),
        ("prefixItems", json!([]), None),
        (
            "patternProperties",
            json!({"a": {"b": {}}, "c": [[]]}),
            None,
        ),
        ("patternProperties", json!({}), None),
        (
            "dependencies",
            json!({"a": ["b"], "c": {"d": {}}}),
            Some(draft7),
        ),
        ("additionalItems", json!({"not": {}}), Some(draft7)),
        ("prefixItems", json!([[]]), Some(draft7)),
    ];
    leaves.extend(
        raw.into_iter()
            .map(|(key, value, draft)| (with(key, value.clone()), holding(key, value), draft)),
    );
    leaves
}

#[test]
fn registry_and_serialize_agree_at_the_limit_in_every_position() {
    // Each leaf under an `items` chain making it exactly as deep as the limit, then one level
    // deeper: the registry, which checks nesting as it discovers the model, accepts and rejects
    // it exactly as serializing does, at the same pointer.
    let leaves: usize = registry_leaves().len();
    let expected: Vec<[bool; 2]> = vec![[true, true]; leaves];
    let actual: Vec<[bool; 2]> = on_small_stack(|| {
        registry_leaves()
            .into_iter()
            .map(|(model, document, draft): (Schema, Value, Option<&str>)| {
                let base: usize = SCHEMA_NESTING_LIMIT - containers_deep(&document);
                [base, base + 1].map(|levels: usize| {
                    let mut model: Schema = model_items(levels, model.clone());
                    if let (Schema::Object(root), Some(draft)) = (&mut model, draft) {
                        root.schema = Some(draft.to_string());
                    }
                    let serialized: Result<(), String> =
                        serde_json::to_value(&model).map(drop).map_err(|error| {
                            format!("\"{DEFAULT_BASE_URI}\" is not a valid schema: {error}")
                        });
                    let registry: Result<(), String> = Registry::new(&model)
                        .map(drop)
                        .map_err(|errors| errors.to_string());
                    // Each fits at `base`; serializing passes there.
                    (levels == base) == serialized.is_ok() && serialized == registry
                })
            })
            .collect()
    });
    assert_eq!(expected, actual);
}

#[test]
fn a_registry_checks_only_the_parsed_documents_it_uses() {
    // A parsed document nested past the limit that no `$ref` loads is never walked, so it
    // does not fail the registry; once a `$ref` loads it, it does.
    let expected: [Result<(), String>; 2] = [
        Ok(()),
        Err(format!(
            "\"https://example.com/deep.json\" is not a valid schema: {}",
            too_deep_at(&"/items".repeat(SCHEMA_NESTING_LIMIT))
        )),
    ];
    let actual: [Result<(), String>; 2] = on_small_stack(|| {
        let deep: Schema = model_items(MODEL_DEPTH, Schema::Bool(true));
        [json!({}), json!({"$ref": "https://example.com/deep.json"})].map(|root: Value| {
            let root: Schema = Schema::try_from(&root).expect("root parses");
            Registry::builder()
                .parsed_document("https://example.com/deep.json", &deep)
                .build(&root)
                .map(drop)
                .map_err(|errors| errors.to_string())
        })
    });
    assert_eq!(expected, actual);
}

#[test]
fn a_model_at_the_limit_serializes_and_parses_back_equal() {
    let expected: Vec<bool> = vec![true; model_leaves().len()];
    let actual: Vec<bool> = on_small_stack(|| {
        model_leaves()
            .into_iter()
            .map(|(model, document): (Schema, Value)| {
                let model: Schema =
                    model_items(SCHEMA_NESTING_LIMIT - containers_deep(&document), model);
                let value: Value = serde_json::to_value(&model).expect("serializes");
                Schema::try_from(&value).is_ok_and(|parsed: Schema| parsed == model)
            })
            .collect()
    });
    assert_eq!(expected, actual);
}
