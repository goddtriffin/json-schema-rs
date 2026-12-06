//! Integration test: `#[derive(ToJsonSchema)]` describes what serde deserializes: every enum
//! representation (external, internal, adjacent, untagged, per-variant `untagged`, `other`),
//! `flatten` of any type, `skip`, `default`, `alias`, `rename` / `rename_all` (including their
//! `deserialize = ...` forms), `rename_all_fields`, `deserialize_with`, `transparent`, `from`,
//! unit and tuple structs; and the field overrides `json_schema(with)` / `json_schema(schema_with)`.
//! The agreement tests run the same instances through serde and through the derived schema.

use json_schema_rs::{JsonSchema, ReverseCodeGenResult, SchemaGenerator, ToJsonSchema};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use std::collections::BTreeMap;

fn schema_from_json(value: serde_json::Value) -> JsonSchema {
    serde_json::from_value::<JsonSchema>(value).expect("valid schema")
}

/// Whether the derived schema of `T` accepts each instance.
fn schema_accepts<T: ToJsonSchema>(instances: &[serde_json::Value]) -> Vec<bool> {
    let schema: JsonSchema = T::json_schema().expect("schema");
    instances
        .iter()
        .map(|instance: &serde_json::Value| json_schema_rs::validate(&schema, instance).is_ok())
        .collect()
}

/// Whether serde deserializes `T` from each instance.
fn serde_accepts<T: for<'de> Deserialize<'de>>(instances: &[serde_json::Value]) -> Vec<bool> {
    instances
        .iter()
        .map(|instance: &serde_json::Value| T::deserialize(instance).is_ok())
        .collect()
}

#[derive(Deserialize, ToJsonSchema)]
struct Side {
    side: f64,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "type")]
#[expect(dead_code)]
enum Shape {
    Circle { radius: f64 },
    Square(Side),
    Empty,
}

#[test]
fn internally_tagged_enum_merges_the_tag_into_each_variant_object() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "oneOf": [
            {
                "type": "object",
                "properties": {
                    "type": { "type": "string", "const": "Circle" },
                    "radius": { "type": "number", "minimum": f64::MIN, "maximum": f64::MAX }
                },
                "required": ["type", "radius"]
            },
            {
                "type": "object",
                "properties": {
                    "type": { "type": "string", "const": "Square" },
                    "side": { "type": "number", "minimum": f64::MIN, "maximum": f64::MAX }
                },
                "required": ["type", "side"]
            },
            {
                "type": "object",
                "properties": { "type": { "type": "string", "const": "Empty" } },
                "required": ["type"]
            }
        ]
    })));
    let actual: ReverseCodeGenResult = Shape::json_schema();
    assert_eq!(expected, actual);
}

#[test]
fn internally_tagged_enum_schema_agrees_with_serde() {
    let instances: Vec<serde_json::Value> = vec![
        serde_json::json!({"type": "Circle", "radius": 1.5}),
        serde_json::json!({"type": "Square", "side": 2.0}),
        serde_json::json!({"type": "Empty"}),
        serde_json::json!({"type": "Circle"}),
        serde_json::json!({"type": "Triangle"}),
        serde_json::json!({"radius": 1.5}),
        serde_json::json!("Empty"),
    ];
    let expected: Vec<bool> = serde_accepts::<Shape>(&instances);
    let actual: Vec<bool> = schema_accepts::<Shape>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "c")]
#[expect(dead_code)]
enum Adjacent {
    A(String),
    B { x: i32 },
    C,
    D(i32, String),
}

#[test]
fn adjacently_tagged_enum_puts_the_payload_under_the_content_key() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "oneOf": [
            {
                "type": "object",
                "properties": { "t": { "type": "string", "const": "A" }, "c": { "type": "string" } },
                "required": ["t", "c"]
            },
            {
                "type": "object",
                "properties": {
                    "t": { "type": "string", "const": "B" },
                    "c": {
                        "type": "object",
                        "properties": { "x": { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX } },
                        "required": ["x"]
                    }
                },
                "required": ["t", "c"]
            },
            {
                "type": "object",
                "properties": { "t": { "type": "string", "const": "C" }, "c": { "type": "null" } },
                "required": ["t"]
            },
            {
                "type": "object",
                "properties": {
                    "t": { "type": "string", "const": "D" },
                    "c": {
                        "type": "array",
                        "prefixItems": [
                            { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX },
                            { "type": "string" }
                        ],
                        "minItems": 2,
                        "maxItems": 2
                    }
                },
                "required": ["t", "c"]
            }
        ]
    })));
    let actual: ReverseCodeGenResult = Adjacent::json_schema();
    assert_eq!(expected, actual);
}

#[test]
fn adjacently_tagged_enum_schema_agrees_with_serde() {
    let instances: Vec<serde_json::Value> = vec![
        serde_json::json!({"t": "A", "c": "s"}),
        serde_json::json!({"t": "B", "c": {"x": 1}}),
        serde_json::json!({"t": "C"}),
        serde_json::json!({"t": "C", "c": null}),
        serde_json::json!({"t": "D", "c": [1, "s"]}),
        serde_json::json!({"t": "D", "c": [1]}),
        serde_json::json!({"t": "A"}),
        serde_json::json!({"t": "E", "c": 1}),
    ];
    let expected: Vec<bool> = serde_accepts::<Adjacent>(&instances);
    let actual: Vec<bool> = schema_accepts::<Adjacent>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum External {
    A(String),
    B {
        x: i32,
    },
    C,
    D(i32, String),
    #[serde(rename = "e")]
    E,
}

#[test]
fn externally_tagged_enum_lists_unit_variants_as_strings_and_wraps_the_others() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "oneOf": [
            { "type": "string", "enum": ["C", "e"] },
            {
                "type": "object",
                "properties": { "C": { "type": "null" }, "e": { "type": "null" } },
                "additionalProperties": false,
                "minProperties": 1,
                "maxProperties": 1
            },
            {
                "type": "object",
                "properties": { "A": { "type": "string" } },
                "additionalProperties": false,
                "required": ["A"]
            },
            {
                "type": "object",
                "properties": {
                    "B": {
                        "type": "object",
                        "properties": { "x": { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX } },
                        "required": ["x"]
                    }
                },
                "additionalProperties": false,
                "required": ["B"]
            },
            {
                "type": "object",
                "properties": {
                    "D": {
                        "type": "array",
                        "prefixItems": [
                            { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX },
                            { "type": "string" }
                        ],
                        "minItems": 2,
                        "maxItems": 2
                    }
                },
                "additionalProperties": false,
                "required": ["D"]
            }
        ]
    })));
    let actual: ReverseCodeGenResult = External::json_schema();
    assert_eq!(expected, actual);
}

#[test]
fn externally_tagged_enum_schema_agrees_with_serde() {
    let instances: Vec<serde_json::Value> = vec![
        serde_json::json!("C"),
        serde_json::json!("e"),
        serde_json::json!("E"),
        serde_json::json!({"A": "s"}),
        serde_json::json!({"B": {"x": 1}}),
        serde_json::json!({"D": [1, "s"]}),
        serde_json::json!({"A": 1}),
        serde_json::json!({"A": "s", "B": {"x": 1}}),
    ];
    let expected: Vec<bool> = serde_accepts::<External>(&instances);
    let actual: Vec<bool> = schema_accepts::<External>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct RenamedTwice {
    #[serde(rename(deserialize = "a", deserialize = "b"))]
    x: i32,
}

#[test]
fn further_deserialize_renames_are_aliases_as_in_serde() {
    let instances: Vec<serde_json::Value> = vec![
        serde_json::json!({"a": 1}),
        serde_json::json!({"b": 1}),
        serde_json::json!({"x": 1}),
    ];
    let expected: Vec<bool> = serde_accepts::<RenamedTwice>(&instances);
    let actual: Vec<bool> = schema_accepts::<RenamedTwice>(&instances);
    assert_eq!(expected, actual);
}

/// Each field repeats its own name: written, from `rename_all`, or as an earlier alias.
#[derive(Deserialize, ToJsonSchema)]
#[serde(rename_all = "camelCase")]
#[expect(dead_code, clippy::duplicated_attributes)]
struct RepeatedFieldNames {
    #[serde(rename(deserialize = "a", deserialize = "a"))]
    renamed: u8,
    #[serde(alias = "byRule")]
    by_rule: u8,
    #[serde(alias = "c", alias = "c")]
    aliased: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensRepeatedFieldNames {
    #[serde(flatten)]
    fields: RepeatedFieldNames,
    #[serde(flatten)]
    rest: BTreeMap<String, u8>,
}

#[test]
fn repeated_field_names_count_once_as_in_serde() {
    let instances: Vec<serde_json::Value> = vec![
        serde_json::json!({"a": 1, "byRule": 1, "aliased": 1}),
        serde_json::json!({"a": 1, "byRule": 1, "c": 1}),
        serde_json::json!({"a": 1, "byRule": 1, "aliased": 1, "c": 1}),
        serde_json::json!({"a": 1, "by_rule": 1, "c": 1}),
        serde_json::json!({"byRule": 1, "c": 1}),
    ];
    let expected: [Vec<bool>; 2] = [
        serde_accepts::<RepeatedFieldNames>(&instances),
        serde_accepts::<FlattensRepeatedFieldNames>(&instances),
    ];
    let actual: [Vec<bool>; 2] = [
        schema_accepts::<RepeatedFieldNames>(&instances),
        schema_accepts::<FlattensRepeatedFieldNames>(&instances),
    ];
    assert_eq!(expected, actual);
}

/// Each variant, and the field of `ByRule`, repeats its own name.
#[derive(Deserialize, ToJsonSchema)]
#[serde(rename_all = "snake_case", rename_all_fields = "camelCase")]
#[expect(dead_code, clippy::duplicated_attributes)]
enum RepeatedVariantNames {
    #[serde(rename = "a", rename(deserialize = "a"))]
    Renamed(u8),
    #[serde(alias = "by_rule")]
    ByRule {
        #[serde(alias = "fieldName")]
        field_name: u8,
    },
    #[serde(alias = "c", alias = "c")]
    Aliased(u8),
    #[serde(alias = "unit")]
    Unit,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensRepeatedVariantNames {
    #[serde(flatten)]
    variant: RepeatedVariantNames,
}

#[test]
fn repeated_variant_names_count_once_as_in_serde() {
    let instances: Vec<serde_json::Value> = vec![
        serde_json::json!({"a": 1}),
        serde_json::json!({"by_rule": {"fieldName": 1}}),
        serde_json::json!({"by_rule": {"field_name": 1}}),
        serde_json::json!({"ByRule": {"fieldName": 1}}),
        serde_json::json!({"aliased": 1}),
        serde_json::json!({"c": 1}),
        serde_json::json!("unit"),
        serde_json::json!("Unit"),
    ];
    let expected: [Vec<bool>; 2] = [
        serde_accepts::<RepeatedVariantNames>(&instances),
        serde_accepts::<FlattensRepeatedVariantNames>(&instances),
    ];
    let actual: [Vec<bool>; 2] = [
        schema_accepts::<RepeatedVariantNames>(&instances),
        schema_accepts::<FlattensRepeatedVariantNames>(&instances),
    ];
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(rename_all = "lowercase")]
#[expect(clippy::duplicated_attributes)]
enum RepeatedUnitNames {
    #[serde(alias = "a", alias = "b", alias = "b")]
    A,
}

#[test]
fn repeated_value_enum_names_are_listed_once() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "oneOf": [
            { "type": "string", "enum": ["a", "b"] },
            {
                "type": "object",
                "properties": { "a": { "type": "null" }, "b": { "type": "null" } },
                "additionalProperties": false,
                "minProperties": 1,
                "maxProperties": 1
            }
        ]
    })));
    let actual: ReverseCodeGenResult = RepeatedUnitNames::json_schema();
    assert_eq!(expected, actual);
}

/// The derived code repeats the field's type, so the lint is off for the whole module.
#[expect(unused_parens)]
mod parenthesized {
    use super::{Deserialize, ToJsonSchema};

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct ParenthesizedOption {
        a: (Option<u8>),
    }
}

#[test]
fn a_parenthesized_option_is_an_optional_field() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": { "a": { "type": "integer", "minimum": 0, "maximum": 255 } }
    })));
    let actual: ReverseCodeGenResult = parenthesized::ParenthesizedOption::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "kind")]
#[expect(dead_code)]
enum WithOther {
    A {
        x: i32,
    },
    #[serde(other)]
    Unknown,
}

#[test]
fn other_variant_accepts_every_tag_no_variant_names() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "oneOf": [
            {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "const": "A" },
                    "x": { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX }
                },
                "required": ["kind", "x"]
            },
            {
                "type": "object",
                "properties": { "kind": { "type": "string", "not": { "enum": ["A"] } } },
                "required": ["kind"]
            }
        ]
    })));
    let actual: ReverseCodeGenResult = WithOther::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum MixedUntagged {
    A(String),
    #[serde(untagged)]
    Raw(i64),
}

#[test]
fn untagged_variant_is_tried_as_its_bare_payload_after_the_tagged_ones() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "anyOf": [
            {
                "type": "object",
                "properties": { "A": { "type": "string" } },
                "additionalProperties": false,
                "required": ["A"]
            },
            { "type": "integer", "minimum": i64::MIN, "maximum": i64::MAX }
        ]
    })));
    let actual: ReverseCodeGenResult = MixedUntagged::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Default, Deserialize, ToJsonSchema)]
#[serde(rename_all(deserialize = "kebab-case"), default)]
struct Defaults {
    first_name: String,
    #[serde(skip)]
    cache: u8,
    #[serde(rename(deserialize = "LAST"))]
    last: String,
}

#[test]
fn container_default_skip_and_deserialize_renames_shape_the_object() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": { "first-name": { "type": "string" }, "LAST": { "type": "string" } }
    })));
    let actual: ReverseCodeGenResult = Defaults::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FieldDefaults {
    #[serde(default)]
    count: i32,
    #[serde(default, deserialize_with = "nullable")]
    defaulted: Option<i32>,
    #[serde(deserialize_with = "nullable")]
    custom: Option<i32>,
    #[serde(skip_deserializing)]
    computed: i32,
}

fn nullable<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<i32>, D::Error> {
    Option::deserialize(deserializer)
}

#[test]
fn field_default_is_optional_and_custom_deserializer_option_is_required_and_nullable() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "count": { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX },
            "defaulted": { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX },
            "custom": { "type": ["integer", "null"], "minimum": i32::MIN, "maximum": i32::MAX }
        },
        "required": ["custom"]
    })));
    let actual: ReverseCodeGenResult = FieldDefaults::json_schema();
    assert_eq!(expected, actual);
}

#[test]
fn field_defaults_schema_agrees_with_serde() {
    let instances: Vec<serde_json::Value> = vec![
        serde_json::json!({"custom": 1}),
        serde_json::json!({"custom": null}),
        serde_json::json!({"custom": 1, "count": 2, "defaulted": 3}),
        serde_json::json!({}),
        serde_json::json!({"count": 2}),
    ];
    let expected: Vec<bool> = serde_accepts::<FieldDefaults>(&instances);
    let actual: Vec<bool> = schema_accepts::<FieldDefaults>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Extra {
    y: bool,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattenStructs {
    id: u32,
    #[serde(flatten)]
    side: Side,
    #[serde(flatten)]
    extra: Option<Extra>,
}

#[test]
fn flattened_structs_merge_their_properties_and_an_optional_ones_take_any_value() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "id": { "type": "integer", "minimum": 0, "maximum": u32::MAX },
            "side": { "type": "number", "minimum": f64::MIN, "maximum": f64::MAX },
            "y": true
        },
        "required": ["id", "side"]
    })));
    let actual: ReverseCodeGenResult = FlattenStructs::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattenTagged {
    id: u8,
    #[serde(flatten)]
    shape: Shape,
}

#[test]
fn flattened_enum_is_an_all_of_part_closed_by_unevaluated_properties() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": { "id": { "type": "integer", "minimum": 0, "maximum": 255 } },
        "required": ["id"],
        "allOf": [{
            "oneOf": [
                {
                    "type": "object",
                    "properties": {
                        "type": { "type": "string", "const": "Circle" },
                        "radius": { "type": "number", "minimum": f64::MIN, "maximum": f64::MAX }
                    },
                    "required": ["type", "radius"]
                },
                {
                    "type": "object",
                    "properties": {
                        "type": { "type": "string", "const": "Square" },
                        "side": { "type": "number", "minimum": f64::MIN, "maximum": f64::MAX }
                    },
                    "required": ["type", "side"]
                },
                {
                    "type": "object",
                    "properties": { "type": { "type": "string", "const": "Empty" } },
                    "required": ["type"]
                }
            ]
        }]
    })));
    let actual: ReverseCodeGenResult = FlattenTagged::json_schema();
    assert_eq!(expected, actual);
}

#[test]
fn flattened_enum_schema_agrees_with_serde() {
    let instances: Vec<serde_json::Value> = vec![
        serde_json::json!({"id": 1, "type": "Circle", "radius": 1.0}),
        serde_json::json!({"id": 1, "type": "Empty"}),
        serde_json::json!({"id": 1}),
        serde_json::json!({"type": "Empty"}),
        serde_json::json!({"id": 1, "type": "Square"}),
    ];
    let expected: Vec<bool> = serde_accepts::<FlattenTagged>(&instances);
    let actual: Vec<bool> = schema_accepts::<FlattenTagged>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum NamedPart {
    Named { name: Option<u8> },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattenNamedPart {
    name: String,
    #[serde(flatten)]
    part: NamedPart,
}

#[test]
fn flattened_enum_typing_a_parent_key_agrees_with_serde() {
    let instances: Vec<serde_json::Value> = vec![
        serde_json::json!({"name": "n"}),
        serde_json::json!({"name": 5}),
        serde_json::json!({}),
    ];
    let expected: Vec<bool> = serde_accepts::<FlattenNamedPart>(&instances);
    let actual: Vec<bool> = schema_accepts::<FlattenNamedPart>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattenOptionalEnum {
    id: u8,
    #[serde(flatten)]
    shape: Option<Shape>,
}

#[test]
fn optional_flattened_enum_also_accepts_none_of_its_variants() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": { "id": { "type": "integer", "minimum": 0, "maximum": 255 } },
        "required": ["id"],
        "allOf": [{
            "anyOf": [
                {
                    "oneOf": [
                        {
                            "type": "object",
                            "properties": {
                                "type": { "type": "string", "const": "Circle" },
                                "radius": { "type": "number", "minimum": f64::MIN, "maximum": f64::MAX }
                            },
                            "required": ["type", "radius"]
                        },
                        {
                            "type": "object",
                            "properties": {
                                "type": { "type": "string", "const": "Square" },
                                "side": { "type": "number", "minimum": f64::MIN, "maximum": f64::MAX }
                            },
                            "required": ["type", "side"]
                        },
                        {
                            "type": "object",
                            "properties": { "type": { "type": "string", "const": "Empty" } },
                            "required": ["type"]
                        }
                    ]
                },
                true
            ]
        }]
    })));
    let actual: ReverseCodeGenResult = FlattenOptionalEnum::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattenExternal {
    #[serde(flatten)]
    value: External,
}

#[test]
fn flattened_externally_tagged_enum_reads_unit_variants_as_keys_with_null_or_an_empty_object() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "allOf": [{
            "type": "object",
            "properties": {
                "A": { "type": "string" },
                "B": {
                    "anyOf": [
                        {
                            "type": "object",
                            "properties": { "x": { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX } },
                            "required": ["x"]
                        },
                        {
                            "type": "array",
                            "prefixItems": [{ "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX }],
                            "minItems": 1,
                            "maxItems": 1
                        }
                    ]
                },
                "C": { "type": ["null", "object"], "additionalProperties": false },
                "D": {
                    "type": "array",
                    "prefixItems": [
                        { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX },
                        { "type": "string" }
                    ],
                    "minItems": 2,
                    "maxItems": 2
                },
                "e": { "type": ["null", "object"], "additionalProperties": false }
            },
            "anyOf": [
                { "required": ["A"] },
                { "required": ["B"] },
                { "required": ["C"] },
                { "required": ["D"] },
                { "required": ["e"] }
            ]
        }]
    })));
    let actual: ReverseCodeGenResult = FlattenExternal::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum Units {
    /// The first.
    A,
    #[serde(skip_deserializing)]
    B,
    C,
}

#[test]
fn unit_enum_leaves_out_variants_serde_never_reads() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "oneOf": [
            { "type": "string", "enum": ["A", "C"] },
            {
                "type": "object",
                "properties": { "A": { "type": "null" }, "C": { "type": "null" } },
                "additionalProperties": false,
                "minProperties": 1,
                "maxProperties": 1
            }
        ]
    })));
    let actual: ReverseCodeGenResult = Units::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattenUnits {
    #[serde(flatten)]
    units: Units,
}

#[test]
fn flattened_unit_enum_reads_each_variant_as_a_key_with_null_or_an_empty_object() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "allOf": [{
            "type": "object",
            "properties": {
                "A": { "type": ["null", "object"], "additionalProperties": false },
                "C": { "type": ["null", "object"], "additionalProperties": false }
            },
            "anyOf": [
                { "description": "The first.", "required": ["A"] },
                { "required": ["C"] }
            ]
        }]
    })));
    let actual: ReverseCodeGenResult = FlattenUnits::json_schema();
    assert_eq!(expected, actual);
}

#[test]
fn flattened_unit_enum_schema_agrees_with_serde() {
    let instances: Vec<serde_json::Value> = vec![
        serde_json::json!({"A": null}),
        serde_json::json!({"C": null}),
        serde_json::json!({"B": null}),
        serde_json::json!({}),
    ];
    let expected: Vec<bool> = serde_accepts::<FlattenUnits>(&instances);
    let actual: Vec<bool> = schema_accepts::<FlattenUnits>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Chain {
    v: i32,
    #[serde(flatten)]
    next: Option<Box<Chain>>,
}

#[test]
fn self_flatten_refers_to_the_type_instead_of_inlining_forever() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": { "v": { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX } },
        "required": ["v"],
        "allOf": [{ "anyOf": [{ "$ref": "#/$defs/Chain" }, true] }],
        "$defs": {
            "Chain": {
                "type": "object",
                "properties": { "v": { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX } },
                "required": ["v"],
                "allOf": [{ "anyOf": [{ "$ref": "#/$defs/Chain" }, true] }]
            }
        }
    })));
    let actual: ReverseCodeGenResult = Chain::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(rename_all_fields = "camelCase")]
#[expect(dead_code)]
enum VariantFields {
    V {
        some_field: i32,
    },
    #[serde(rename_all = "UPPERCASE")]
    W {
        other_field: i32,
    },
}

#[test]
fn rename_all_fields_renames_variant_fields_unless_the_variant_has_its_own_rule() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "oneOf": [
            {
                "type": "object",
                "properties": {
                    "V": {
                        "type": "object",
                        "properties": { "someField": { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX } },
                        "required": ["someField"]
                    }
                },
                "additionalProperties": false,
                "required": ["V"]
            },
            {
                "type": "object",
                "properties": {
                    "W": {
                        "type": "object",
                        "properties": { "OTHER_FIELD": { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX } },
                        "required": ["OTHER_FIELD"]
                    }
                },
                "additionalProperties": false,
                "required": ["W"]
            }
        ]
    })));
    let actual: ReverseCodeGenResult = VariantFields::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct Transparent {
    inner: Side,
}

#[test]
fn transparent_struct_is_a_newtype_of_its_field() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "#/$defs/Side",
        "$defs": {
            "Side": {
                "type": "object",
                "properties": {
                    "side": {"type": "number", "minimum": f64::MIN, "maximum": f64::MAX}
                },
                "required": ["side"]
            }
        }
    })));
    let actual: ReverseCodeGenResult = Transparent::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(from = "Side")]
#[expect(dead_code)]
struct FromSide {
    length: f64,
}

impl From<Side> for FromSide {
    fn from(side: Side) -> Self {
        Self { length: side.side }
    }
}

#[test]
fn from_struct_has_the_source_type_schema() {
    let expected: ReverseCodeGenResult = Side::json_schema();
    let actual: ReverseCodeGenResult = FromSide::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
struct Unit;

#[test]
fn unit_struct_is_null() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "null"
    })));
    let actual: ReverseCodeGenResult = Unit::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Pair(i32, String);

#[test]
fn tuple_struct_is_a_fixed_length_array() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "array",
        "prefixItems": [
            { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX },
            { "type": "string" }
        ],
        "minItems": 2,
        "maxItems": 2
    })));
    let actual: ReverseCodeGenResult = Pair::json_schema();
    assert_eq!(expected, actual);
}

#[test]
fn unit_and_tuple_struct_schemas_agree_with_serde() {
    let instances: Vec<serde_json::Value> = vec![
        serde_json::json!(null),
        serde_json::json!([1, "s"]),
        serde_json::json!([1]),
        serde_json::json!([1, "s", 2]),
    ];
    let expected: Vec<bool> = serde_accepts::<Unit>(&instances)
        .into_iter()
        .chain(serde_accepts::<Pair>(&instances))
        .collect();
    let actual: Vec<bool> = schema_accepts::<Unit>(&instances)
        .into_iter()
        .chain(schema_accepts::<Pair>(&instances))
        .collect();
    assert_eq!(expected, actual);
}

fn described(_generator: &mut SchemaGenerator) -> JsonSchema {
    JsonSchema {
        description: Some("any value".to_string()),
        ..JsonSchema::default()
    }
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Overrides {
    #[json_schema(with = "String")]
    as_string: u8,
    #[json_schema(schema_with = "described")]
    custom: u8,
}

#[test]
fn field_with_and_schema_with_replace_the_field_schema() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "as_string": { "type": "string" },
            "custom": { "description": "any value" }
        },
        "required": ["as_string", "custom"]
    })));
    let actual: ReverseCodeGenResult = Overrides::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "type")]
#[expect(dead_code)]
enum Documented {
    /// A circle.
    Circle { radius: f64 },
}

#[test]
fn variant_doc_comment_describes_its_branch() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "description": "A circle.",
        "properties": {
            "type": { "type": "string", "const": "Circle" },
            "radius": { "type": "number", "minimum": f64::MIN, "maximum": f64::MAX }
        },
        "required": ["type", "radius"]
    })));
    let actual: ReverseCodeGenResult = Documented::json_schema();
    assert_eq!(expected, actual);
}

// A flattened map next to a flattened struct.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattenMapAndStruct {
    #[serde(flatten)]
    side: Side,
    #[serde(flatten)]
    rest: BTreeMap<String, i32>,
}

#[test]
fn flattened_struct_and_map_merge_into_one_object() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": { "side": { "type": "number", "minimum": f64::MIN, "maximum": f64::MAX } },
        "additionalProperties": { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX },
        "required": ["side"]
    })));
    let actual: ReverseCodeGenResult = FlattenMapAndStruct::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Sides(Side, Side);

#[test]
fn named_types_inside_prefix_items_are_shared_definitions() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "array",
        "prefixItems": [{ "$ref": "#/$defs/Side" }, { "$ref": "#/$defs/Side" }],
        "minItems": 2,
        "maxItems": 2,
        "$defs": {
            "Side": {
                "type": "object",
                "properties": { "side": { "type": "number", "minimum": f64::MIN, "maximum": f64::MAX } },
                "required": ["side"]
            }
        }
    })));
    let actual: ReverseCodeGenResult = Sides::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct Paint {
    #[serde(alias = "colour")]
    color: String,
    #[serde(default, alias = "hue", alias = "tint")]
    shade: Option<i32>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "kind")]
#[expect(dead_code)]
enum Pet {
    #[serde(alias = "Puppy")]
    Dog {
        name: String,
    },
    Cat,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum Signal {
    #[serde(alias = "R")]
    Red,
    #[serde(alias = "N")]
    Number(i32),
}

#[derive(Deserialize, ToJsonSchema)]
enum Level {
    #[serde(alias = "lo")]
    Low,
    High,
}

#[test]
fn field_alias_is_a_property_and_the_object_takes_one_name_per_field() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "color": { "type": "string" },
            "colour": { "type": "string" },
            "hue": { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX },
            "shade": { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX },
            "tint": { "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX }
        },
        "additionalProperties": false,
        "allOf": [
            { "oneOf": [{ "required": ["color"] }, { "required": ["colour"] }] },
            {
                "not": {
                    "anyOf": [
                        { "required": ["shade", "hue"] },
                        { "required": ["shade", "tint"] },
                        { "required": ["hue", "tint"] }
                    ]
                }
            }
        ]
    })));
    let actual: ReverseCodeGenResult = Paint::json_schema();
    assert_eq!(expected, actual);
}

#[test]
fn field_alias_schema_agrees_with_serde() {
    let instances: Vec<serde_json::Value> = vec![
        serde_json::json!({"color": "red"}),
        serde_json::json!({"colour": "red"}),
        serde_json::json!({"color": "red", "colour": "red"}),
        serde_json::json!({}),
        serde_json::json!({"color": "red", "hue": 1}),
        serde_json::json!({"color": "red", "tint": 1}),
        serde_json::json!({"color": "red", "shade": 1, "tint": 1}),
        serde_json::json!({"color": "red", "hue": 1, "tint": 1}),
        serde_json::json!({"colour": 1}),
        serde_json::json!({"color": "red", "tone": 1}),
    ];
    let expected: Vec<bool> = serde_accepts::<Paint>(&instances);
    let actual: Vec<bool> = schema_accepts::<Paint>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn variant_alias_joins_the_tag_values() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "oneOf": [
            {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["Dog", "Puppy"] },
                    "name": { "type": "string" }
                },
                "required": ["kind", "name"]
            },
            {
                "type": "object",
                "properties": { "kind": { "type": "string", "const": "Cat" } },
                "required": ["kind"]
            }
        ]
    })));
    let actual: ReverseCodeGenResult = Pet::json_schema();
    assert_eq!(expected, actual);
}

#[test]
fn variant_alias_tag_schema_agrees_with_serde() {
    let instances: Vec<serde_json::Value> = vec![
        serde_json::json!({"kind": "Dog", "name": "Rex"}),
        serde_json::json!({"kind": "Puppy", "name": "Rex"}),
        serde_json::json!({"kind": "Cat"}),
        serde_json::json!({"kind": "Kitten"}),
        serde_json::json!({"kind": "Puppy"}),
    ];
    let expected: Vec<bool> = serde_accepts::<Pet>(&instances);
    let actual: Vec<bool> = schema_accepts::<Pet>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn externally_tagged_variant_alias_is_another_name_or_key() {
    let number: serde_json::Value =
        serde_json::json!({ "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX });
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "oneOf": [
            { "type": "string", "enum": ["Red", "R"] },
            {
                "type": "object",
                "properties": { "R": { "type": "null" }, "Red": { "type": "null" } },
                "additionalProperties": false,
                "minProperties": 1,
                "maxProperties": 1
            },
            {
                "oneOf": [
                    {
                        "type": "object",
                        "properties": { "Number": number },
                        "additionalProperties": false,
                        "required": ["Number"]
                    },
                    {
                        "type": "object",
                        "properties": { "N": number },
                        "additionalProperties": false,
                        "required": ["N"]
                    }
                ]
            }
        ]
    })));
    let actual: ReverseCodeGenResult = Signal::json_schema();
    assert_eq!(expected, actual);
}

#[test]
fn externally_tagged_variant_alias_schema_agrees_with_serde() {
    let instances: Vec<serde_json::Value> = vec![
        serde_json::json!("Red"),
        serde_json::json!("R"),
        serde_json::json!({"Number": 1}),
        serde_json::json!({"N": 1}),
        serde_json::json!({"N": 1, "Number": 1}),
        serde_json::json!("N"),
        serde_json::json!("G"),
    ];
    let expected: Vec<bool> = serde_accepts::<Signal>(&instances);
    let actual: Vec<bool> = schema_accepts::<Signal>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn value_enum_alias_is_another_value() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "oneOf": [
            { "type": "string", "enum": ["Low", "lo", "High"] },
            {
                "type": "object",
                "properties": { "High": { "type": "null" }, "Low": { "type": "null" }, "lo": { "type": "null" } },
                "additionalProperties": false,
                "minProperties": 1,
                "maxProperties": 1
            }
        ]
    })));
    let actual: ReverseCodeGenResult = Level::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum WithVariant {
    Text(#[json_schema(with = "String")] u8),
    Pair(#[json_schema(with = "bool")] u8, u8),
}

#[test]
fn variant_field_with_replaces_its_schema() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "anyOf": [
            { "type": "string" },
            {
                "type": "array",
                "prefixItems": [
                    { "type": "boolean" },
                    { "type": "integer", "minimum": 0, "maximum": 255 }
                ],
                "minItems": 2,
                "maxItems": 2
            }
        ]
    })));
    let actual: ReverseCodeGenResult = WithVariant::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct WithFlatten {
    name: String,
    #[serde(flatten)]
    #[json_schema(with = "BTreeMap<String, String>")]
    rest: BTreeMap<String, u8>,
}

#[test]
fn flatten_field_with_replaces_the_additional_properties_schema() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": { "name": { "type": "string" } },
        "additionalProperties": { "type": "string" },
        "required": ["name"]
    })));
    let actual: ReverseCodeGenResult = WithFlatten::json_schema();
    assert_eq!(expected, actual);
}
