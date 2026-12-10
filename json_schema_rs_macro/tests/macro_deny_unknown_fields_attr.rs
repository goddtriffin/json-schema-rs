//! Integration test: `#[serde(deny_unknown_fields)]` given through `extra_attrs` (the CLI's
//! `--cgs-attr`) or a patch leaves every generated type compiling and reading what its schema
//! allows. A closed object already denies unknown keys and an open one keeps them in its
//! `#[serde(flatten)]` field, so the attribute is left off both; an open object under
//! `UnknownProperties::Drop` has no such field and keeps it. Covered for a closed object, an open
//! one, one with an `additionalProperties` schema, one with `patternProperties`, objects nested
//! in each other, an object holding a flattened union, a string enum, a value enum, a union and a
//! constrained newtype; under `Drop` and `Capture`; inside a `cfg_attr`; plus patches that give
//! the attribute beside another serde argument, on a value enum too.

use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenSettings, Schema, SchemaGenerator, ToJsonSchema,
};
use serde_json::{Value, json};

/// Every kind of generated type, with `deny_unknown_fields` on each through `extra_attrs`.
mod every {
    json_schema_rs_macro::json_schema_to_rust!(
        r##"{"title":"Order","type":"object","properties":{
            "closed":{"$ref":"#/$defs/Closed"},
            "open":{"type":"object","properties":{"b":{"type":"integer"}}},
            "typed":{"type":"object","properties":{"c":{"type":"integer"}},"additionalProperties":{"type":"string"}},
            "patterned":{"type":"object","properties":{"d":{"type":"integer"}},"patternProperties":{"^x-":{"type":"integer"}}},
            "kind":{"enum":["x","y"]},
            "mixed":{"enum":["a",1]},
            "choice":{"oneOf":[{"type":"string"},{"type":"integer"}]},
            "code":{"type":"string","minLength":2},
            "shaped":{"type":"object","properties":{"id":{"type":"string"}},"allOf":[{"$ref":"#/$defs/Shape"}]}
        },"required":["closed"],
        "$defs":{
            "Closed":{"type":"object","properties":{"name":{"type":"string"},"meta":{"type":"object","properties":{"note":{"type":"string"},"inner":{"type":"object","properties":{"z":{"type":"integer"}},"additionalProperties":false}}}},"additionalProperties":false},
            "Shape":{"oneOf":[
                {"type":"object","properties":{"radius":{"type":"number"}},"required":["radius"]},
                {"type":"object","properties":{"side":{"type":"number"}},"required":["side"]}
            ]}
        }}"##,
        extra_attrs = [serde(deny_unknown_fields)]
    );
}

/// `deny_unknown_fields` through patches: alone on a closed struct, beside another serde
/// argument on an open one, and in its own attribute twice on another.
mod patched {
    json_schema_rs_macro::json_schema_to_rust!(
        r#"{"title":"Pack","type":"object","properties":{
            "shut":{"type":"object","properties":{"a":{"type":"string"}},"additionalProperties":false},
            "loose":{"type":"object","properties":{"b":{"type":"string"}}}
        },"required":["shut","loose"]}"#,
        patch = {
            Shut = { attrs = [serde(deny_unknown_fields)] },
            Loose = { attrs = [serde(deny_unknown_fields, rename_all = "lowercase")] },
            Pack = { attrs = [serde(deny_unknown_fields), serde(deny_unknown_fields)] }
        }
    );
}

/// `UnknownProperties::Drop`: the open object has no map, so it honours the user's
/// `deny_unknown_fields`; the closed one has its own.
mod dropped {
    json_schema_rs_macro::json_schema_to_rust!(
        r#"{"title":"Loose","type":"object","properties":{
            "b":{"type":"string"},
            "shut":{"type":"object","properties":{"a":{"type":"string"}},"additionalProperties":false}
        }}"#,
        unknown_properties = Drop,
        extra_attrs = [serde(deny_unknown_fields)]
    );
}

/// `UnknownProperties::Capture`: the closed object keeps its unknown keys in a map too.
mod captured {
    json_schema_rs_macro::json_schema_to_rust!(
        r#"{"title":"Held","type":"object","properties":{
            "shut":{"type":"object","properties":{"a":{"type":"string"}},"additionalProperties":false}
        }}"#,
        unknown_properties = Capture,
        extra_attrs = [serde(deny_unknown_fields)]
    );
}

/// `deny_unknown_fields` inside an always-on `cfg_attr`, on a closed and an open object.
mod configured {
    json_schema_rs_macro::json_schema_to_rust!(
        r#"{"title":"Gate","type":"object","properties":{
            "shut":{"type":"object","properties":{"a":{"type":"string"}},"additionalProperties":false}
        }}"#,
        extra_attrs = [cfg_attr(all(), serde(deny_unknown_fields))]
    );
}

/// A value enum, which has no serde derive, given a `serde(...)` with another argument.
mod valued {
    json_schema_rs_macro::json_schema_to_rust!(
        r#"{"title":"Mixed","enum":["a",1]}"#,
        patch = { Mixed = { attrs = [serde(deny_unknown_fields, rename_all = "lowercase")] } }
    );
}

/// Each result of reading `json` into `T`, as the value written back or the error's text.
fn read<T: serde::de::DeserializeOwned + serde::Serialize>(json: &Value) -> Result<Value, String> {
    serde_json::from_value::<T>(json.clone())
        .map(|value: T| serde_json::to_value(value).expect("serialize"))
        .map_err(|e: serde_json::Error| e.to_string())
}

/// Whether the schema `T` derives accepts `instance`.
fn derived_accepts<T: ToJsonSchema>(instance: &Value) -> bool {
    let generated: GeneratedSchema = SchemaGenerator::new(ReverseCodeGenSettings::default())
        .into_root_schema_for::<T>()
        .expect("schema");
    let schema: Schema = Schema::from(generated.schema().clone());
    json_schema_rs::validate(&schema, instance).is_ok()
}

#[test]
fn closed_object_rejects_an_unknown_key() {
    let expected: Vec<Result<Value, String>> = vec![
        Ok(json!({"name": "n"})),
        Err("unknown field `extra`, expected `meta` or `name`".to_string()),
    ];
    let actual: Vec<Result<Value, String>> = vec![
        read::<every::schema_0::Closed>(&json!({"name": "n"})),
        read::<every::schema_0::Closed>(&json!({"name": "n", "extra": 1})),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn open_objects_keep_unknown_keys() {
    let expected: Vec<Result<Value, String>> = vec![
        Ok(json!({"b": 1, "extra": true})),
        Ok(json!({"c": 1, "extra": "s"})),
        Ok(json!({"d": 1, "x-a": 2, "extra": "s"})),
    ];
    let actual: Vec<Result<Value, String>> = vec![
        read::<every::schema_0::Open>(&json!({"b": 1, "extra": true})),
        read::<every::schema_0::Typed>(&json!({"c": 1, "extra": "s"})),
        read::<every::schema_0::Patterned>(&json!({"d": 1, "x-a": 2, "extra": "s"})),
    ];
    assert_eq!(expected, actual);
}

/// An `additionalProperties` schema still types the unknown keys.
#[test]
fn open_object_with_an_additional_schema_rejects_a_wrong_value() {
    let expected: bool = true;
    let actual: bool = read::<every::schema_0::Typed>(&json!({"c": 1, "extra": 2})).is_err();
    assert_eq!(expected, actual);
}

/// A closed object inside an open one inside a closed one: each level follows its own schema.
#[test]
fn nested_objects_each_follow_their_schema() {
    let expected: Vec<Result<Value, String>> = vec![
        Ok(json!({"closed": {"meta": {"inner": {"z": 1}, "extra": 1}}})),
        Err("unknown field `extra`, expected `z`".to_string()),
        Err("unknown field `extra`, expected `meta` or `name`".to_string()),
        Ok(json!({"closed": {}, "extra": 1})),
    ];
    let actual: Vec<Result<Value, String>> = vec![
        read::<every::schema_0::Order>(
            &json!({"closed": {"meta": {"inner": {"z": 1}, "extra": 1}}}),
        ),
        read::<every::schema_0::Order>(
            &json!({"closed": {"meta": {"inner": {"z": 1, "extra": 1}}}}),
        ),
        read::<every::schema_0::Order>(&json!({"closed": {"extra": 1}})),
        read::<every::schema_0::Order>(&json!({"closed": {}, "extra": 1})),
    ];
    assert_eq!(expected, actual);
}

/// The struct holding a flattened union passes it the keys it does not name.
#[test]
fn object_with_a_flattened_union_reads_the_union_keys() {
    let expected: Vec<Result<Value, String>> = vec![
        Ok(json!({"id": "i", "radius": 1.0})),
        Ok(json!({"side": 2.0, "extra": true})),
    ];
    let actual: Vec<Result<Value, String>> = vec![
        read::<every::schema_0::Shaped>(&json!({"id": "i", "radius": 1.0})),
        read::<every::schema_0::Shaped>(&json!({"side": 2.0, "extra": true})),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn enums_unions_and_newtypes_read_their_values() {
    let expected: Vec<Result<Value, String>> = vec![
        Ok(json!("x")),
        Ok(json!(1)),
        Ok(json!("a")),
        Ok(json!(7)),
        Ok(json!("ab")),
    ];
    let actual: Vec<Result<Value, String>> = vec![
        read::<every::schema_0::Kind>(&json!("x")),
        read::<every::schema_0::Mixed>(&json!(1)),
        read::<every::schema_0::ChoiceOneOf>(&json!("a")),
        read::<every::schema_0::ChoiceOneOf>(&json!(7)),
        read::<every::schema_0::Code>(&json!("ab")),
    ];
    assert_eq!(expected, actual);
}

/// The derived schema of an open struct still allows unknown keys, and a closed one still denies
/// them, so the generated types describe the schema they came from.
#[test]
fn derived_schemas_keep_each_objects_unknown_keys() {
    let expected: Vec<bool> = vec![false, true];
    let actual: Vec<bool> = vec![
        derived_accepts::<every::schema_0::Closed>(&json!({"name": "n", "extra": 1})),
        derived_accepts::<every::schema_0::Open>(&json!({"b": 1, "extra": true})),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn patched_types_follow_their_schema() {
    let expected: Vec<Result<Value, String>> = vec![
        Ok(json!({"shut": {"a": "s"}, "loose": {"b": "t", "extra": 1}, "more": 2})),
        Err("unknown field `extra`, expected `a`".to_string()),
    ];
    let actual: Vec<Result<Value, String>> = vec![
        read::<patched::schema_0::Pack>(
            &json!({"shut": {"a": "s"}, "loose": {"b": "t", "extra": 1}, "more": 2}),
        ),
        read::<patched::schema_0::Pack>(&json!({"shut": {"a": "s", "extra": 1}, "loose": {}})),
    ];
    assert_eq!(expected, actual);
}

/// The open object under `Drop` rejects an unknown key, as `deny_unknown_fields` asks.
#[test]
fn drop_open_object_honours_deny_unknown_fields() {
    let expected: Vec<Result<Value, String>> = vec![
        Ok(json!({"b": "x"})),
        Err("unknown field `zzz`, expected `b` or `shut`".to_string()),
        Err("unknown field `zzz`, expected `a`".to_string()),
    ];
    let actual: Vec<Result<Value, String>> = vec![
        read::<dropped::schema_0::Loose>(&json!({"b": "x"})),
        read::<dropped::schema_0::Loose>(&json!({"b": "x", "zzz": 1})),
        read::<dropped::schema_0::Shut>(&json!({"a": "s", "zzz": 1})),
    ];
    assert_eq!(expected, actual);
}

/// Under `Capture` both objects keep their unknown keys.
#[test]
fn capture_objects_keep_unknown_keys() {
    let expected: Vec<Result<Value, String>> = vec![
        Ok(json!({"a": "s", "zzz": 1})),
        Ok(json!({"shut": {"a": "s"}, "zzz": 1})),
    ];
    let actual: Vec<Result<Value, String>> = vec![
        read::<captured::schema_0::Shut>(&json!({"a": "s", "zzz": 1})),
        read::<captured::schema_0::Held>(&json!({"shut": {"a": "s"}, "zzz": 1})),
    ];
    assert_eq!(expected, actual);
}

/// The `cfg_attr` loses its `deny_unknown_fields` on both objects, which follow their schema.
#[test]
fn cfg_attr_objects_follow_their_schema() {
    let expected: Vec<Result<Value, String>> = vec![
        Err("unknown field `zzz`, expected `a`".to_string()),
        Ok(json!({"shut": {"a": "s"}, "zzz": 1})),
    ];
    let actual: Vec<Result<Value, String>> = vec![
        read::<configured::schema_0::Shut>(&json!({"a": "s", "zzz": 1})),
        read::<configured::schema_0::Gate>(&json!({"shut": {"a": "s"}, "zzz": 1})),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn value_enum_with_a_serde_patch_reads_its_values() {
    let expected: Vec<Result<Value, String>> = vec![Ok(json!("a")), Ok(json!(1))];
    let actual: Vec<Result<Value, String>> = vec![
        read::<valued::schema_0::Mixed>(&json!("a")),
        read::<valued::schema_0::Mixed>(&json!(1)),
    ];
    assert_eq!(expected, actual);
}
