//! Integration test: `SchemaGenerator::new(ReverseCodeGenSettings { .. })` writes the schema of a
//! derived type in the target dialect and document layout: the dialect conversions, the
//! definitions path, inlined subschemas, the meta schema and the number formats.

use json_schema_rs::{
    GeneratedSchema, MetaSchema, NumberFormats, ReverseCodeGenError, ReverseCodeGenResult,
    ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect, ToJsonSchema, meta,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Address {
    city: String,
}

#[derive(ToJsonSchema)]
#[json_schema(title = "Order")]
#[expect(dead_code)]
struct Order {
    #[json_schema(exclusive_minimum = 0)]
    quantity: u8,
    nicknames: Vec<Option<String>>,
    buyer: Address,
    #[json_schema(deprecated = true)]
    backup: Address,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
enum Mode {
    Fast,
    Slow,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
enum Only {
    Single,
}

#[derive(ToJsonSchema, Deserialize)]
#[expect(dead_code)]
enum Shape {
    Circle(f64),
    Square { side: f64 },
}

/// A type that uses most of what the dialect conversions rewrite.
#[derive(ToJsonSchema)]
#[json_schema(title = "Everything")]
#[expect(dead_code)]
struct Everything {
    id: u8,
    #[json_schema(exclusive_minimum = 0, exclusive_maximum = 10)]
    ratio: f64,
    #[json_schema(minimum = 1, exclusive_maximum = 9)]
    mixed: f64,
    nicknames: Vec<Option<String>>,
    buyer: Address,
    #[json_schema(deprecated = true)]
    backup: Address,
    mode: Mode,
    only: Only,
    shape: Shape,
    tags: HashSet<String>,
    #[json_schema(min_items = 1, max_items = 3)]
    triple: Vec<u8>,
    #[json_schema(default = 5)]
    limit: u32,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Node {
    next: Option<Box<Node>>,
    address: Address,
}

#[derive(ToJsonSchema)]
#[json_schema(id = "https://example.com/leaf.json")]
#[expect(dead_code)]
struct Leaf {
    v: u8,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Tree {
    leaf: Leaf,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Orchard {
    pickers: Vec<Option<Address>>,
}

#[derive(ToJsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct Flat {
    a: u8,
    #[serde(flatten)]
    shape: Shape,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Numbers {
    small: i8,
    wide: i64,
    unsigned: u64,
    single: f32,
    double: f64,
}

fn settings_for(dialect: TargetDialect) -> ReverseCodeGenSettings {
    ReverseCodeGenSettings {
        dialect: Some(dialect),
        ..ReverseCodeGenSettings::default()
    }
}

/// The schema of `T` written as `settings` say, as JSON.
fn written<T: ToJsonSchema>(
    settings: ReverseCodeGenSettings,
) -> Result<Value, Vec<ReverseCodeGenError>> {
    SchemaGenerator::new(settings)
        .into_root_schema_for::<T>()
        .map(|schema| serde_json::to_value(&schema).expect("serialize"))
}

fn written_in<T: ToJsonSchema>(dialect: TargetDialect) -> Result<Value, Vec<ReverseCodeGenError>> {
    written::<T>(settings_for(dialect))
}

fn address_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"city": {"type": "string"}},
        "required": ["city"]
    })
}

#[test]
fn default_settings_write_the_same_schema_as_json_schema() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> =
        Order::json_schema().map(|schema| serde_json::to_value(&schema).expect("serialize"));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written::<Order>(ReverseCodeGenSettings::default());
    assert_eq!(expected, actual);
}

#[test]
fn order_in_2020_12() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Order",
        "type": "object",
        "$defs": {"Address": address_schema()},
        "properties": {
            "quantity": {"type": "integer", "minimum": 0, "maximum": 255, "exclusiveMinimum": 0},
            "nicknames": {"type": "array", "items": {"type": ["null", "string"]}},
            "buyer": {"$ref": "#/$defs/Address"},
            "backup": {"$ref": "#/$defs/Address", "deprecated": true}
        },
        "required": ["quantity", "nicknames", "buyer", "backup"]
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<Order>(TargetDialect::Draft202012);
    assert_eq!(expected, actual);
}

#[test]
fn order_in_2019_09() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "title": "Order",
        "type": "object",
        "$defs": {"Address": address_schema()},
        "properties": {
            "quantity": {"type": "integer", "minimum": 0, "maximum": 255, "exclusiveMinimum": 0},
            "nicknames": {"type": "array", "items": {"type": ["null", "string"]}},
            "buyer": {"$ref": "#/$defs/Address"},
            "backup": {"$ref": "#/$defs/Address", "deprecated": true}
        },
        "required": ["quantity", "nicknames", "buyer", "backup"]
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<Order>(TargetDialect::Draft201909);
    assert_eq!(expected, actual);
}

#[test]
fn order_in_draft_07() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "title": "Order",
        "type": "object",
        "definitions": {"Address": address_schema()},
        "properties": {
            "quantity": {"type": "integer", "minimum": 0, "maximum": 255, "exclusiveMinimum": 0},
            "nicknames": {"type": "array", "items": {"type": ["null", "string"]}},
            "buyer": {"$ref": "#/definitions/Address"},
            "backup": {"deprecated": true, "allOf": [{"$ref": "#/definitions/Address"}]}
        },
        "required": ["quantity", "nicknames", "buyer", "backup"]
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<Order>(TargetDialect::Draft07);
    assert_eq!(expected, actual);
}

#[test]
fn order_in_draft_06() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "http://json-schema.org/draft-06/schema#",
        "title": "Order",
        "type": "object",
        "definitions": {"Address": address_schema()},
        "properties": {
            "quantity": {"type": "integer", "minimum": 0, "maximum": 255, "exclusiveMinimum": 0},
            "nicknames": {"type": "array", "items": {"type": ["null", "string"]}},
            "buyer": {"$ref": "#/definitions/Address"},
            "backup": {"deprecated": true, "allOf": [{"$ref": "#/definitions/Address"}]}
        },
        "required": ["quantity", "nicknames", "buyer", "backup"]
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<Order>(TargetDialect::Draft06);
    assert_eq!(expected, actual);
}

#[test]
fn order_in_draft_04() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "title": "Order",
        "type": "object",
        "definitions": {"Address": address_schema()},
        "properties": {
            "quantity": {
                "type": "number",
                "multipleOf": 1,
                "minimum": 0,
                "maximum": 255,
                "exclusiveMinimum": true
            },
            "nicknames": {"type": "array", "items": {"type": ["null", "string"]}},
            "buyer": {"$ref": "#/definitions/Address"},
            "backup": {"deprecated": true, "allOf": [{"$ref": "#/definitions/Address"}]}
        },
        "required": ["quantity", "nicknames", "buyer", "backup"]
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<Order>(TargetDialect::Draft04);
    assert_eq!(expected, actual);
}

#[test]
fn order_in_openapi_30() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "title": "Order",
        "type": "object",
        "properties": {
            "quantity": {"type": "integer", "minimum": 0, "maximum": 255, "exclusiveMinimum": true},
            "nicknames": {"type": "array", "items": {"type": "string", "nullable": true}},
            "buyer": {"$ref": "#/components/schemas/Address"},
            "backup": {"deprecated": true, "allOf": [{"$ref": "#/components/schemas/Address"}]}
        },
        "required": ["quantity", "nicknames", "buyer", "backup"],
        "components": {"schemas": {"Address": address_schema()}}
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<Order>(TargetDialect::OpenApi30);
    assert_eq!(expected, actual);
}

#[test]
fn order_in_openapi_31() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "title": "Order",
        "type": "object",
        "properties": {
            "quantity": {"type": "integer", "minimum": 0, "maximum": 255, "exclusiveMinimum": 0},
            "nicknames": {"type": "array", "items": {"type": ["null", "string"]}},
            "buyer": {"$ref": "#/components/schemas/Address"},
            "backup": {"$ref": "#/components/schemas/Address", "deprecated": true}
        },
        "required": ["quantity", "nicknames", "buyer", "backup"],
        "components": {"schemas": {"Address": address_schema()}}
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<Order>(TargetDialect::OpenApi31);
    assert_eq!(expected, actual);
}

#[test]
fn a_single_variant_enum_is_const_from_draft_06_and_enum_in_draft_04_and_openapi_30() {
    let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
        Ok(
            json!({"$schema": "http://json-schema.org/draft-04/schema#", "type": "string", "enum": ["Single"]}),
        ),
        Ok(
            json!({"$schema": "http://json-schema.org/draft-06/schema#", "type": "string", "const": "Single"}),
        ),
        Ok(json!({"type": "string", "enum": ["Single"]})),
        Ok(json!({"type": "string", "const": "Single"})),
    ];
    let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
        written_in::<Only>(TargetDialect::Draft04),
        written_in::<Only>(TargetDialect::Draft06),
        written_in::<Only>(TargetDialect::OpenApi30),
        written_in::<Only>(TargetDialect::OpenApi31),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn an_inclusive_and_an_exclusive_bound_keep_the_tighter_one_in_draft_04() {
    let expected: Value =
        json!({"type": "number", "minimum": 1, "maximum": 9, "exclusiveMaximum": true});
    let schema: Value = written_in::<Everything>(TargetDialect::Draft04).expect("draft-04 schema");
    let actual: Value = schema["properties"]["mixed"].clone();
    assert_eq!(expected, actual);
}

#[test]
fn both_exclusive_bounds_become_boolean_modifiers_in_draft_04() {
    let expected: Value = json!({
        "type": "number",
        "minimum": 0,
        "maximum": 10,
        "exclusiveMinimum": true,
        "exclusiveMaximum": true
    });
    let schema: Value = written_in::<Everything>(TargetDialect::Draft04).expect("draft-04 schema");
    let actual: Value = schema["properties"]["ratio"].clone();
    assert_eq!(expected, actual);
}

// --- every draft's output is valid against its own metaschema ---

/// Whether `Everything` written as `dialect` conforms to its draft's metaschema.
fn conforms(dialect: TargetDialect) -> bool {
    let schema: Value = written_in::<Everything>(dialect).expect("schema");
    meta::is_valid(&schema)
}

#[test]
fn draft_04_output_conforms_to_the_draft_04_metaschema() {
    let expected: bool = true;
    let actual: bool = conforms(TargetDialect::Draft04);
    assert_eq!(expected, actual);
}

#[test]
fn draft_06_output_conforms_to_the_draft_06_metaschema() {
    let expected: bool = true;
    let actual: bool = conforms(TargetDialect::Draft06);
    assert_eq!(expected, actual);
}

#[test]
fn draft_07_output_conforms_to_the_draft_07_metaschema() {
    let expected: bool = true;
    let actual: bool = conforms(TargetDialect::Draft07);
    assert_eq!(expected, actual);
}

#[test]
fn draft_2019_09_output_conforms_to_the_2019_09_metaschema() {
    let expected: bool = true;
    let actual: bool = conforms(TargetDialect::Draft201909);
    assert_eq!(expected, actual);
}

#[test]
fn draft_2020_12_output_conforms_to_the_2020_12_metaschema() {
    let expected: bool = true;
    let actual: bool = conforms(TargetDialect::Draft202012);
    assert_eq!(expected, actual);
}

#[test]
fn openapi_31_output_conforms_to_the_2020_12_metaschema() {
    let expected: bool = true;
    let actual: bool = conforms(TargetDialect::OpenApi31);
    assert_eq!(expected, actual);
}

#[test]
fn a_dialect_with_resources_conforms_to_its_metaschema() {
    let schema: Value = written_in::<Tree>(TargetDialect::Draft04).expect("schema");
    let expected: bool = true;
    let actual: bool = meta::is_valid(&schema);
    assert_eq!(expected, actual);
}

const EVERY_DIALECT: [TargetDialect; 6] = [
    TargetDialect::Draft04,
    TargetDialect::Draft06,
    TargetDialect::Draft07,
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

/// The document `T` generates as `dialect`.
fn generated<T: ToJsonSchema>(dialect: TargetDialect) -> GeneratedSchema {
    SchemaGenerator::new(settings_for(dialect))
        .into_root_schema_for::<T>()
        .expect("schema")
}

/// Whether the in-memory 2020-12 model of `T` generated for `dialect` accepts `instance`.
fn model_accepts<T: ToJsonSchema>(dialect: TargetDialect, instance: &Value) -> bool {
    let schema: Schema = Schema::from(generated::<T>(dialect).into_schema());
    json_schema_rs::validate(&schema, instance).is_ok()
}

/// Whether the serialized target-dialect JSON of `T` generated for `dialect`, read back under the
/// draft its `$schema` names, accepts `instance`.
fn target_accepts<T: ToJsonSchema>(dialect: TargetDialect, instance: &Value) -> bool {
    let text: String = serde_json::to_string(&generated::<T>(dialect)).expect("serialize");
    let schema: Schema = Schema::try_from(text).expect("parse");
    json_schema_rs::validate(&schema, instance).is_ok()
}

/// The verdict of `accepts` on `instance` for every dialect.
fn verdicts(accepts: fn(TargetDialect, &Value) -> bool, instance: &Value) -> Vec<bool> {
    EVERY_DIALECT
        .into_iter()
        .map(|dialect: TargetDialect| accepts(dialect, instance))
        .collect()
}

/// An instance of `Everything` that every bound accepts.
fn valid_everything() -> Value {
    json!({
        "id": 1, "ratio": 5, "mixed": 2, "nicknames": [null, "a"],
        "buyer": {"city": "X"}, "backup": {"city": "Y"}, "mode": "Fast", "only": "Single",
        "shape": {"Circle": 1.5}, "tags": ["a"], "triple": [1], "limit": 5
    })
}

/// `valid_everything` with `field` set to `value`.
fn everything_with(field: &str, value: Value) -> Value {
    let mut instance: Value = valid_everything();
    instance[field] = value;
    instance
}

#[test]
fn every_dialect_model_accepts_the_instances_the_derived_schema_accepts() {
    let expected: Vec<bool> = vec![true; 6];
    let actual: Vec<bool> = verdicts(model_accepts::<Everything>, &valid_everything());
    assert_eq!(expected, actual);
}

#[test]
fn every_dialect_target_json_accepts_the_instances_the_derived_schema_accepts() {
    let expected: Vec<bool> = vec![true; 6];
    let actual: Vec<bool> = verdicts(target_accepts::<Everything>, &valid_everything());
    assert_eq!(expected, actual);
}

#[test]
fn every_dialect_model_rejects_a_number_at_its_exclusive_minimum() {
    let expected: Vec<bool> = vec![false; 6];
    let actual: Vec<bool> = verdicts(
        model_accepts::<Everything>,
        &everything_with("ratio", json!(0)),
    );
    assert_eq!(expected, actual);
}

#[test]
fn every_dialect_target_json_rejects_a_number_at_its_exclusive_minimum() {
    let expected: Vec<bool> = vec![false; 6];
    let actual: Vec<bool> = verdicts(
        target_accepts::<Everything>,
        &everything_with("ratio", json!(0)),
    );
    assert_eq!(expected, actual);
}

#[test]
fn every_dialect_model_rejects_a_number_at_its_exclusive_maximum() {
    let expected: Vec<bool> = vec![false; 6];
    let actual: Vec<bool> = verdicts(
        model_accepts::<Everything>,
        &everything_with("ratio", json!(10)),
    );
    assert_eq!(expected, actual);
}

#[test]
fn every_dialect_target_json_rejects_a_number_at_its_exclusive_maximum() {
    let expected: Vec<bool> = vec![false; 6];
    let actual: Vec<bool> = verdicts(
        target_accepts::<Everything>,
        &everything_with("ratio", json!(10)),
    );
    assert_eq!(expected, actual);
}

#[test]
fn every_dialect_model_rejects_a_number_below_a_tighter_inclusive_minimum() {
    let expected: Vec<bool> = vec![false; 6];
    let actual: Vec<bool> = verdicts(
        model_accepts::<Everything>,
        &everything_with("mixed", json!(0.5)),
    );
    assert_eq!(expected, actual);
}

#[test]
fn every_dialect_target_json_rejects_a_number_below_a_tighter_inclusive_minimum() {
    let expected: Vec<bool> = vec![false; 6];
    let actual: Vec<bool> = verdicts(
        target_accepts::<Everything>,
        &everything_with("mixed", json!(0.5)),
    );
    assert_eq!(expected, actual);
}

#[test]
fn every_dialect_model_rejects_a_number_at_an_exclusive_maximum_beside_a_minimum() {
    let expected: Vec<bool> = vec![false; 6];
    let actual: Vec<bool> = verdicts(
        model_accepts::<Everything>,
        &everything_with("mixed", json!(9)),
    );
    assert_eq!(expected, actual);
}

#[test]
fn every_dialect_target_json_rejects_a_number_at_an_exclusive_maximum_beside_a_minimum() {
    let expected: Vec<bool> = vec![false; 6];
    let actual: Vec<bool> = verdicts(
        target_accepts::<Everything>,
        &everything_with("mixed", json!(9)),
    );
    assert_eq!(expected, actual);
}

// --- the in-memory model is 2020-12, whatever the target ---

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Bounded {
    #[json_schema(exclusive_minimum = 5)]
    n: f64,
}

#[test]
fn the_draft_04_model_rejects_a_number_at_its_exclusive_minimum_in_memory() {
    let expected: bool = false;
    let actual: bool = model_accepts::<Bounded>(TargetDialect::Draft04, &json!({"n": 5}));
    assert_eq!(expected, actual);
}

#[test]
fn the_draft_04_target_json_rejects_a_number_at_its_exclusive_minimum() {
    let expected: bool = false;
    let actual: bool = target_accepts::<Bounded>(TargetDialect::Draft04, &json!({"n": 5}));
    assert_eq!(expected, actual);
}

#[test]
fn the_draft_04_model_accepts_a_number_above_its_exclusive_minimum_in_memory() {
    let expected: bool = true;
    let actual: bool = model_accepts::<Bounded>(TargetDialect::Draft04, &json!({"n": 5.5}));
    assert_eq!(expected, actual);
}

#[test]
fn the_draft_04_model_schema_uri_is_2020_12() {
    let expected: Option<String> = Some("https://json-schema.org/draft/2020-12/schema".to_string());
    let actual: Option<String> = generated::<Bounded>(TargetDialect::Draft04)
        .into_schema()
        .schema;
    assert_eq!(expected, actual);
}

#[test]
fn the_draft_04_target_json_has_the_draft_04_schema_uri() {
    let expected: Value = json!("http://json-schema.org/draft-04/schema#");
    let actual: Value = generated::<Bounded>(TargetDialect::Draft04).to_value()["$schema"].clone();
    assert_eq!(expected, actual);
}

// --- a root `$ref` before 2019-09 ---

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Wrapper(Address);

#[test]
fn a_root_ref_is_wrapped_in_all_of_beside_the_schema_uri_and_definitions_in_draft_07() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "allOf": [{"$ref": "#/definitions/Address"}],
        "definitions": {"Address": address_schema()}
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<Wrapper>(TargetDialect::Draft07);
    assert_eq!(expected, actual);
}

#[test]
fn a_wrapped_root_ref_conforms_to_the_draft_07_metaschema() {
    let schema: Value = written_in::<Wrapper>(TargetDialect::Draft07).expect("schema");
    let expected: bool = true;
    let actual: bool = meta::is_valid(&schema);
    assert_eq!(expected, actual);
}

#[test]
fn a_wrapped_root_ref_model_rejects_what_the_type_rejects() {
    let expected: bool = false;
    let actual: bool = model_accepts::<Wrapper>(TargetDialect::Draft07, &json!({"city": 1}));
    assert_eq!(expected, actual);
}

#[test]
fn a_wrapped_root_ref_target_json_accepts_what_the_type_accepts() {
    let expected: bool = true;
    let actual: bool = target_accepts::<Wrapper>(TargetDialect::Draft07, &json!({"city": "X"}));
    assert_eq!(expected, actual);
}

#[test]
fn a_wrapped_root_ref_target_json_rejects_what_the_type_rejects() {
    let expected: bool = false;
    let actual: bool = target_accepts::<Wrapper>(TargetDialect::Draft07, &json!({"city": 1}));
    assert_eq!(expected, actual);
}

// --- what a target cannot express is an error ---

#[test]
fn a_nullable_ref_is_a_nullable_null_enum_branch_in_openapi_30() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "type": "object",
        "properties": {
            "pickers": {
                "type": "array",
                "items": {
                    "anyOf": [
                        {"$ref": "#/components/schemas/Address"},
                        {"nullable": true, "enum": [null]}
                    ]
                }
            }
        },
        "required": ["pickers"],
        "components": {"schemas": {"Address": address_schema()}}
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<Orchard>(TargetDialect::OpenApi30);
    assert_eq!(expected, actual);
}

#[test]
fn a_nullable_ref_is_fine_in_draft_07() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "definitions": {"Address": address_schema()},
        "properties": {
            "pickers": {
                "type": "array",
                "items": {"anyOf": [{"$ref": "#/definitions/Address"}, {"type": "null"}]}
            }
        },
        "required": ["pickers"]
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<Orchard>(TargetDialect::Draft07);
    assert_eq!(expected, actual);
}

#[test]
fn a_deny_unknown_fields_struct_flattening_an_enum_closes_over_the_variant_that_passes_in_draft_07()
{
    let number: Value = json!({
        "type": "number",
        "minimum": -1.797_693_134_862_315_7e308,
        "maximum": 1.797_693_134_862_315_7e308
    });
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {
            "a": {"type": "integer", "minimum": 0, "maximum": 255},
            "Circle": true,
            "Square": true
        },
        "required": ["a"],
        "allOf": [
            {
                "oneOf": [
                    {
                        "type": "object",
                        "properties": {"Circle": number, "Square": false},
                        "required": ["Circle"]
                    },
                    {
                        "type": "object",
                        "properties": {
                            "Circle": false,
                            "Square": {
                                "anyOf": [
                                    {
                                        "type": "object",
                                        "properties": {"side": number},
                                        "required": ["side"]
                                    },
                                    {
                                        "type": "array",
                                        "items": [number],
                                        "minItems": 1,
                                        "maxItems": 1
                                    }
                                ]
                            }
                        },
                        "required": ["Square"]
                    }
                ]
            },
            {
                "anyOf": [
                    {"$ref": "#/allOf/0/oneOf/0"},
                    {"$ref": "#/allOf/0/oneOf/1"},
                    {"properties": {"Circle": false, "Square": false}}
                ]
            }
        ],
        "additionalProperties": false
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<Flat>(TargetDialect::Draft07);
    assert_eq!(expected, actual);
}

#[test]
fn a_deny_unknown_fields_struct_flattening_an_enum_needs_unevaluated_properties_which_openapi_3_0_lacks()
 {
    let expected: Result<Value, Vec<ReverseCodeGenError>> =
        Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
            dialect: TargetDialect::OpenApi30,
            keyword: "unevaluatedProperties".to_string(),
            pointer: String::new(),
        }]);
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<Flat>(TargetDialect::OpenApi30);
    assert_eq!(expected, actual);
}

#[test]
fn a_deny_unknown_fields_struct_flattening_an_enum_keeps_unevaluated_properties_in_2019_09() {
    let schema: Value = written_in::<Flat>(TargetDialect::Draft201909).expect("2019-09 schema");
    let expected: Value = json!(false);
    let actual: Value = schema["unevaluatedProperties"].clone();
    assert_eq!(expected, actual);
}

// --- schema resources ---

#[test]
fn a_resource_id_is_id_in_draft_04_and_dollar_id_in_draft_07() {
    let leaf = |id_keyword: &str, v: Value| -> Value {
        json!({
            "type": "object",
            "properties": {"v": v},
            "required": ["v"],
            id_keyword: "https://example.com/leaf.json"
        })
    };
    let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
        Ok(json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "type": "object",
            "definitions": {"Leaf": leaf("id", json!({"type": "number", "multipleOf": 1, "minimum": 0, "maximum": 255}))},
            "properties": {"leaf": {"$ref": "#/definitions/Leaf"}},
            "required": ["leaf"]
        })),
        Ok(json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "definitions": {"Leaf": leaf("$id", json!({"type": "integer", "minimum": 0, "maximum": 255}))},
            "properties": {"leaf": {"$ref": "#/definitions/Leaf"}},
            "required": ["leaf"]
        })),
    ];
    let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
        written_in::<Tree>(TargetDialect::Draft04),
        written_in::<Tree>(TargetDialect::Draft07),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn a_resource_id_is_unrepresentable_in_openapi_30() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> =
        Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
            dialect: TargetDialect::OpenApi30,
            keyword: "$id".to_string(),
            pointer: "/components/schemas/Leaf".to_string(),
        }]);
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<Tree>(TargetDialect::OpenApi30);
    assert_eq!(expected, actual);
}

#[test]
fn a_resource_cannot_sit_under_a_custom_definitions_path() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> =
        Err(vec![ReverseCodeGenError::ResourceOutsideDefinitions {
            path: "/schemas".to_string(),
            schema_id: format!("{}::Leaf", module_path!()),
        }]);
    let actual: Result<Value, Vec<ReverseCodeGenError>> = written::<Tree>(ReverseCodeGenSettings {
        definitions_path: Some("/schemas".to_string()),
        ..ReverseCodeGenSettings::default()
    });
    assert_eq!(expected, actual);
}

// --- document layout and number formats ---

#[test]
fn inline_subschemas_writes_nested_types_in_place() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Order",
        "type": "object",
        "properties": {
            "quantity": {"type": "integer", "minimum": 0, "maximum": 255, "exclusiveMinimum": 0},
            "nicknames": {"type": "array", "items": {"type": ["null", "string"]}},
            "buyer": address_schema(),
            "backup": {
                "type": "object",
                "properties": {"city": {"type": "string"}},
                "required": ["city"],
                "deprecated": true
            }
        },
        "required": ["quantity", "nicknames", "buyer", "backup"]
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written::<Order>(ReverseCodeGenSettings {
            inline_subschemas: true,
            ..ReverseCodeGenSettings::default()
        });
    assert_eq!(expected, actual);
}

#[test]
fn inline_subschemas_keeps_a_definition_for_a_recursive_type() {
    let node: Value = json!({
        "type": "object",
        "properties": {
            "next": {"$ref": "#/$defs/Node"},
            "address": address_schema()
        },
        "required": ["address"]
    });
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "$defs": {"Node": node},
        "properties": {
            "next": {"$ref": "#/$defs/Node"},
            "address": address_schema()
        },
        "required": ["address"]
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> = written::<Node>(ReverseCodeGenSettings {
        inline_subschemas: true,
        ..ReverseCodeGenSettings::default()
    });
    assert_eq!(expected, actual);
}

#[test]
fn a_definitions_path_places_definitions_and_refs_like_pydantic_and_openapi_do() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Order",
        "type": "object",
        "properties": {
            "quantity": {"type": "integer", "minimum": 0, "maximum": 255, "exclusiveMinimum": 0},
            "nicknames": {"type": "array", "items": {"type": ["null", "string"]}},
            "buyer": {"$ref": "#/components/schemas/Address"},
            "backup": {"$ref": "#/components/schemas/Address", "deprecated": true}
        },
        "required": ["quantity", "nicknames", "buyer", "backup"],
        "components": {"schemas": {"Address": address_schema()}}
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written::<Order>(ReverseCodeGenSettings {
            definitions_path: Some("#/components/schemas/".to_string()),
            ..ReverseCodeGenSettings::default()
        });
    assert_eq!(expected, actual);
}

#[test]
fn the_meta_schema_can_be_omitted_or_replaced() {
    let expected: Vec<Option<Value>> = vec![None, Some(json!("https://example.com/meta"))];
    let actual: Vec<Option<Value>> = [
        MetaSchema::Omit,
        MetaSchema::Uri("https://example.com/meta".to_string()),
    ]
    .into_iter()
    .map(|meta_schema: MetaSchema| {
        written::<Address>(ReverseCodeGenSettings {
            meta_schema,
            ..ReverseCodeGenSettings::default()
        })
        .expect("schema")
        .get("$schema")
        .cloned()
    })
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn openapi_number_formats_are_written_on_number_fields() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "small": {"type": "integer", "minimum": -128, "maximum": 127, "format": "int32"},
            "wide": {
                "type": "integer",
                "minimum": -9_223_372_036_854_775_808_i64,
                "maximum": 9_223_372_036_854_775_807_i64,
                "format": "int64"
            },
            "unsigned": {"type": "integer", "minimum": 0, "maximum": 18_446_744_073_709_551_615_u64},
            "single": {
                "type": "number",
                "minimum": f64::from(f32::MIN),
                "maximum": f64::from(f32::MAX),
                "format": "float"
            },
            "double": {
                "type": "number",
                "minimum": f64::MIN,
                "maximum": f64::MAX,
                "format": "double"
            }
        },
        "required": ["small", "wide", "unsigned", "single", "double"]
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written::<Numbers>(ReverseCodeGenSettings {
            number_formats: Some(NumberFormats::OpenApi),
            ..ReverseCodeGenSettings::default()
        });
    assert_eq!(expected, actual);
}

/// Deliberate, though before 3.0.4 `OpenAPI`'s `integer` rejects `1.0`: client generators emit
/// `int` for it (DESIGN.md, *Conversions*, "`OpenAPI` 3.0 keeps `integer`").
#[test]
fn a_u32_field_stays_an_integer_with_its_format_in_openapi_30() {
    #[derive(ToJsonSchema)]
    #[expect(dead_code)]
    struct Counter {
        count: u32,
    }
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "type": "object",
        "properties": {
            "count": {"type": "integer", "minimum": 0, "maximum": u32::MAX, "format": "int64"}
        },
        "required": ["count"]
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written::<Counter>(ReverseCodeGenSettings {
            number_formats: Some(NumberFormats::OpenApi),
            ..settings_for(TargetDialect::OpenApi30)
        });
    assert_eq!(expected, actual);
}

#[test]
fn schemars_number_formats_are_written_on_number_fields() {
    let schema: Value = written::<Numbers>(ReverseCodeGenSettings {
        number_formats: Some(NumberFormats::Schemars),
        ..ReverseCodeGenSettings::default()
    })
    .expect("schema");
    let expected: Vec<Value> = vec![
        json!("int8"),
        json!("int64"),
        json!("uint64"),
        json!("float"),
        json!("double"),
    ];
    let actual: Vec<Value> = ["small", "wide", "unsigned", "single", "double"]
        .into_iter()
        .map(|field: &str| schema["properties"][field]["format"].clone())
        .collect();
    assert_eq!(expected, actual);
}

// --- schemars settings and their equivalents ---

#[test]
fn the_readme_migration_example_writes_a_draft_07_schema() {
    // The equivalent of schemars' `SchemaSettings::draft07()` generator.
    let schema: json_schema_rs::GeneratedSchemaResult =
        SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(TargetDialect::Draft07),
            ..Default::default()
        })
        .into_root_schema_for::<Address>();
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {"city": {"type": "string"}},
        "required": ["city"]
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        schema.map(|schema| serde_json::to_value(&schema).expect("serialize"));
    assert_eq!(expected, actual);
}

#[test]
fn the_readme_schemars_options_map_one_to_one() {
    // schemars' `definitions_path = "/components/schemas/"`, `inline_subschemas = true` and
    // `meta_schema = None`.
    let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
        definitions_path: Some("/components/schemas/".to_string()),
        inline_subschemas: true,
        meta_schema: MetaSchema::Omit,
        ..Default::default()
    };
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "type": "object",
        "properties": {"city": {"type": "string"}},
        "required": ["city"]
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> = written::<Address>(settings);
    assert_eq!(expected, actual);
}

#[derive(ToJsonSchema)]
#[json_schema(id = "https://example.com/wrapped.json")]
#[expect(dead_code)]
struct WrappedAddress(Address);

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct HoldsWrappedAddress {
    w: WrappedAddress,
}

/// A newtype with an `id` is a `$ref` beside an `$id` the generator wrote: on a draft 4-7
/// target it is still a resource, its `$ref` goes into an `allOf` and the definition it refers
/// to is written inside it.
#[test]
fn a_newtype_with_an_id_stays_a_resource_on_draft_07() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {"w": {"$ref": "#/definitions/WrappedAddress"}},
        "required": ["w"],
        "definitions": {"WrappedAddress": {
            "$id": "https://example.com/wrapped.json",
            "allOf": [{"$ref": "#/definitions/Address"}],
            "definitions": {"Address": address_schema()}
        }}
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<HoldsWrappedAddress>(TargetDialect::Draft07);
    assert_eq!(expected, actual);
}

/// A hand-written impl that returns the derived `WrappedAddress` schema, `$schema` 2020-12
/// included.
struct HandWrittenWrappedAddress;

impl ToJsonSchema for HandWrittenWrappedAddress {
    fn json_schema() -> ReverseCodeGenResult {
        WrappedAddress::json_schema()
    }
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct HoldsHandWrittenWrappedAddress {
    w: HandWrittenWrappedAddress,
}

/// A derived schema returned by a hand-written impl is read in its own `$schema` (2020-12),
/// where the `$id` beside its `$ref` starts a resource: on a draft 4-7 target that resource is
/// converted from 2020-12, its `$id` kept and its `$schema` dropped, since it reads as the
/// target's draft there.
#[test]
fn a_derived_schema_returned_by_a_hand_written_impl_keeps_its_id_on_draft_07() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {"w": {
            "$id": "https://example.com/wrapped.json",
            "allOf": [{"$ref": "#/definitions/Address"}],
            "definitions": {"Address": address_schema()}
        }},
        "required": ["w"]
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<HoldsHandWrittenWrappedAddress>(TargetDialect::Draft07);
    assert_eq!(expected, actual);
}

/// The schema of `Address` with the `$id` `id` beside its `$ref`, as a hand-written schema
/// returns it.
fn address_with_id(generator: &mut SchemaGenerator, id: &str) -> json_schema_rs::JsonSchema {
    let mut schema: json_schema_rs::JsonSchema = Address::json_schema_with(generator);
    schema.id = Some(id.to_string());
    schema
}

fn address_with_schema_with_id(generator: &mut SchemaGenerator) -> json_schema_rs::JsonSchema {
    address_with_id(generator, "https://example.com/a.json")
}

/// A type whose hand-written `json_schema_with` returns `Address`'s `$ref` with an `$id` beside
/// it.
struct HandWrittenAddressWithId;

impl ToJsonSchema for HandWrittenAddressWithId {
    fn json_schema() -> ReverseCodeGenResult {
        SchemaGenerator::default()
            .into_root_schema_for::<Self>()
            .map(GeneratedSchema::into_schema)
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> json_schema_rs::JsonSchema {
        address_with_id(generator, "https://example.com/b.json")
    }
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct HoldsIdsBesideRefs {
    #[json_schema(schema_with = "address_with_schema_with_id")]
    a: Address,
    b: HandWrittenAddressWithId,
}

/// The draft 4-7 targets, where the siblings of `$ref` are ignored.
const DRAFT_4_TO_7: [TargetDialect; 3] = [
    TargetDialect::Draft04,
    TargetDialect::Draft06,
    TargetDialect::Draft07,
];

/// The verdicts of the model and of the target document of `HoldsIdsBesideRefs` on a valid,
/// then an invalid, instance, on every draft 4-7 target.
fn ids_beside_refs_verdicts() -> Vec<bool> {
    let instances: [Value; 2] = [
        json!({"a": {"city": "x"}, "b": {"city": "y"}}),
        json!({"a": {"city": 5}, "b": {"city": "y"}}),
    ];
    DRAFT_4_TO_7
        .into_iter()
        .flat_map(|dialect: TargetDialect| {
            instances.iter().flat_map(move |instance: &Value| {
                [
                    model_accepts::<HoldsIdsBesideRefs>(dialect, instance),
                    target_accepts::<HoldsIdsBesideRefs>(dialect, instance),
                ]
            })
        })
        .collect()
}

/// A `schema_with` or hand-written `json_schema_with` result is read in the target's draft:
/// on draft 4-7 an `$id` beside its `$ref` means nothing and is dropped, so the `$ref` resolves
/// against the document.
#[test]
fn ids_beside_refs_from_schema_with_and_json_schema_with_are_dropped_on_draft_07() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {
            "a": {"$ref": "#/definitions/Address"},
            "b": {"$ref": "#/definitions/Address"}
        },
        "required": ["a", "b"],
        "definitions": {"Address": address_schema()}
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<HoldsIdsBesideRefs>(TargetDialect::Draft07);
    assert_eq!(expected, actual);
}

#[test]
fn the_model_and_the_document_agree_through_ids_beside_refs_from_schema_with_on_draft_4_to_7() {
    let expected: Vec<bool> = [true, true, false, false].repeat(3);
    let actual: Vec<bool> = ids_beside_refs_verdicts();
    assert_eq!(expected, actual);
}

/// On 2019-09 and later the siblings of `$ref` are read, so the `$id` is kept, and the `$ref`
/// resolves against it, as written.
#[test]
fn ids_beside_refs_from_schema_with_and_json_schema_with_are_kept_on_2020_12() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "a": {"$id": "https://example.com/a.json", "$ref": "#/$defs/Address"},
            "b": {"$id": "https://example.com/b.json", "$ref": "#/$defs/Address"}
        },
        "required": ["a", "b"],
        "$defs": {"Address": address_schema()}
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        written_in::<HoldsIdsBesideRefs>(TargetDialect::Draft202012);
    assert_eq!(expected, actual);
}

/// A type whose schema comes as JSON without `$schema`, holding keywords drafts 4 to 7 do not
/// define, one of them named by a `$ref`.
struct UndefinedKeywords;

/// The schema of [`UndefinedKeywords`], whose `$ref` names `reference`.
fn undefined_keywords_schema(reference: &str) -> Value {
    json!({
        "dependentSchemas": {"b": {"type": "string"}},
        "dependentRequired": {"c": ["d"]},
        "properties": {
            "c": {"$ref": reference},
            "n": {"dependentSchemas": {"k": {"dependentRequired": {"a": ["b"]}}}}
        }
    })
}

impl ToJsonSchema for UndefinedKeywords {
    fn json_schema() -> ReverseCodeGenResult {
        let text: String = undefined_keywords_schema("#/dependentSchemas/b").to_string();
        let schema: Schema = Schema::try_from(text.as_str()).expect("a schema");
        Ok(schema.as_object().expect("an object schema").clone())
    }
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct HoldsUndefinedKeywords {
    f: UndefinedKeywords,
}

/// The draft ignores the keywords, so the document holds them as written, and the model under
/// names of its own that never reach the document.
#[test]
fn keywords_the_draft_does_not_define_in_an_inlined_schema_are_kept_as_written_on_draft_4_to_7() {
    let instances: [Value; 2] = [
        json!({"f": {"c": "x", "n": {"k": 1, "a": 1}}}),
        json!({"f": {"c": 1}}),
    ];
    let expected: Vec<(Option<Value>, Vec<bool>)> = vec![
        (
            Some(undefined_keywords_schema(
                "#/definitions/Inlined/dependentSchemas/b",
            )),
            vec![true, true, false, false],
        );
        DRAFT_4_TO_7.len()
    ];
    let actual: Vec<(Option<Value>, Vec<bool>)> = DRAFT_4_TO_7
        .into_iter()
        .map(|dialect: TargetDialect| {
            let document: Value =
                written_in::<HoldsUndefinedKeywords>(dialect).expect("a document");
            let verdicts: Vec<bool> = instances
                .iter()
                .flat_map(|instance: &Value| {
                    [
                        model_accepts::<HoldsUndefinedKeywords>(dialect, instance),
                        target_accepts::<HoldsUndefinedKeywords>(dialect, instance),
                    ]
                })
                .collect();
            let body: Option<Value> = document.pointer("/definitions/Inlined").cloned();
            (body, verdicts)
        })
        .collect();
    assert_eq!(expected, actual);
}

// --- draft-05: draft-04's document under its own name ---

/// What `T` writes as draft-05, and as draft-04.
fn draft_05_and_draft_04<T: ToJsonSchema>() -> Vec<Result<Value, Vec<ReverseCodeGenError>>> {
    vec![
        written_in::<T>(TargetDialect::Draft05),
        written_in::<T>(TargetDialect::Draft04),
    ]
}

#[test]
fn order_in_draft_05_is_order_in_draft_04() {
    let both: Vec<Result<Value, Vec<ReverseCodeGenError>>> = draft_05_and_draft_04::<Order>();
    let expected: Result<Value, Vec<ReverseCodeGenError>> = both[1].clone();
    let actual: Result<Value, Vec<ReverseCodeGenError>> = both[0].clone();
    assert_eq!(expected, actual);
}

#[test]
fn everything_in_draft_05_is_everything_in_draft_04() {
    let both: Vec<Result<Value, Vec<ReverseCodeGenError>>> = draft_05_and_draft_04::<Everything>();
    let expected: Result<Value, Vec<ReverseCodeGenError>> = both[1].clone();
    let actual: Result<Value, Vec<ReverseCodeGenError>> = both[0].clone();
    assert_eq!(expected, actual);
}

#[test]
fn a_resource_in_draft_05_is_a_resource_in_draft_04() {
    let both: Vec<Result<Value, Vec<ReverseCodeGenError>>> = draft_05_and_draft_04::<Tree>();
    let expected: Result<Value, Vec<ReverseCodeGenError>> = both[1].clone();
    let actual: Result<Value, Vec<ReverseCodeGenError>> = both[0].clone();
    assert_eq!(expected, actual);
}

/// Draft-05 published no metaschema of its own: its documents name draft-04's.
#[test]
fn the_draft_05_document_names_the_draft_04_metaschema() {
    let expected: Value = json!("http://json-schema.org/draft-04/schema#");
    let schema: Value = written_in::<Order>(TargetDialect::Draft05).expect("draft-05 schema");
    let actual: Value = schema["$schema"].clone();
    assert_eq!(expected, actual);
}

#[test]
fn draft_05_output_conforms_to_the_draft_04_metaschema() {
    let expected: bool = true;
    let actual: bool = conforms(TargetDialect::Draft05);
    assert_eq!(expected, actual);
}

#[test]
fn the_draft_05_target_json_accepts_and_rejects_as_the_model_does() {
    let instances: Vec<Value> = vec![
        valid_everything(),
        everything_with("ratio", json!(0)),
        everything_with("ratio", json!(10)),
        everything_with("mixed", json!(0.5)),
        everything_with("id", json!(1.5)),
    ];
    let expected: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| model_accepts::<Everything>(TargetDialect::Draft05, instance))
        .collect();
    let actual: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| target_accepts::<Everything>(TargetDialect::Draft05, instance))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn draft_05_displays_as_draft_05() {
    let expected: String = "draft-05".to_string();
    let actual: String = TargetDialect::Draft05.to_string();
    assert_eq!(expected, actual);
}
