//! Integration test: a `#[serde(flatten)]` map reads every key that no field and no earlier
//! flattened field took, including the keys a later flattened field reads too, and every key of
//! a flattened field that takes none (an internally tagged or untagged enum). Its value schema
//! must hold for each of them. The agreement tests run the same instances through serde and
//! through the derived schema, on every target, for the model (`schema()`) and the target
//! document (`to_value()`) alike.

use json_schema_rs::{
    GeneratedSchema, JsonSchema, ReverseCodeGenError, ReverseCodeGenResult, ReverseCodeGenSettings,
    Schema, SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Every target whose documents the validator reads.
const EVERY_TARGET: [TargetDialect; 6] = [
    TargetDialect::Draft04,
    TargetDialect::Draft06,
    TargetDialect::Draft07,
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

/// The targets with `unevaluatedProperties`, which a flattened part beside a map's
/// `unevaluatedProperties` needs.
const UNEVALUATED_TARGETS: [TargetDialect; 3] = [
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

/// For every target, whether the model and then the document of `T` accept each instance.
fn schema_verdicts<T: ToJsonSchema>(instances: &[Value]) -> Vec<[Vec<bool>; 2]> {
    schema_verdicts_on::<T>(&EVERY_TARGET, instances)
}

/// For each of `targets`, whether the model and then the document of `T` accept each instance.
fn schema_verdicts_on<T: ToJsonSchema>(
    targets: &[TargetDialect],
    instances: &[Value],
) -> Vec<[Vec<bool>; 2]> {
    targets
        .iter()
        .copied()
        .map(|target: TargetDialect| {
            let generated: GeneratedSchema = SchemaGenerator::new(ReverseCodeGenSettings {
                dialect: Some(target),
                ..ReverseCodeGenSettings::default()
            })
            .into_root_schema_for::<T>()
            .expect("schema");
            let model: Schema = Schema::from(generated.schema().clone());
            let text: String = generated.to_value().to_string();
            let document: Schema = Schema::try_from(text.as_str()).expect("parse");
            [accepts(&model, instances), accepts(&document, instances)]
        })
        .collect()
}

/// Whether `schema` accepts each instance.
fn accepts(schema: &Schema, instances: &[Value]) -> Vec<bool> {
    instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(schema, instance).is_ok())
        .collect()
}

/// For every target, whether serde deserializes `T` from each instance, once for the model and
/// once for the document.
fn serde_verdicts<T: for<'de> Deserialize<'de>>(instances: &[Value]) -> Vec<[Vec<bool>; 2]> {
    serde_verdicts_on::<T>(&EVERY_TARGET, instances)
}

/// For each of `targets`, whether serde deserializes `T` from each instance, once for the model
/// and once for the document.
fn serde_verdicts_on<T: for<'de> Deserialize<'de>>(
    targets: &[TargetDialect],
    instances: &[Value],
) -> Vec<[Vec<bool>; 2]> {
    let verdicts: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| T::deserialize(instance).is_ok())
        .collect();
    vec![[verdicts.clone(), verdicts]; targets.len()]
}

/// Instances with the key `K`, `K` beside another key, and neither.
fn k_instances() -> [Value; 8] {
    [
        json!({"K": "s"}),
        json!({"K": 1}),
        json!({"K": null}),
        json!({"K": ["s", "t"]}),
        json!({"K": {"a": "s"}}),
        json!({"K": "s", "x": 1}),
        json!({"x": 1}),
        json!({}),
    ]
}

fn schema_from_json(value: Value) -> JsonSchema {
    serde_json::from_value::<JsonSchema>(value).expect("valid schema")
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum NewtypeK {
    K(String),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MapBeforeNewtypeK {
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
    #[serde(flatten)]
    e: NewtypeK,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeKBeforeMap {
    #[serde(flatten)]
    e: NewtypeK,
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
}

#[test]
fn a_map_before_a_single_variant_external_enum_agrees_with_serde() {
    let instances: [Value; 8] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<MapBeforeNewtypeK>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<MapBeforeNewtypeK>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_single_variant_external_enum_before_a_map_agrees_with_serde() {
    let instances: [Value; 8] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<NewtypeKBeforeMap>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<NewtypeKBeforeMap>(&instances);
    assert_eq!(expected, actual);
}

// The map reads `K` as a `u8` and the enum as a `String`: no object holds both, and without `K`
// the enum fails, so the map's value schema is a check of its own beside the enum's property.
#[test]
fn a_map_before_a_single_variant_external_enum_checks_the_enums_key() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"K": {"type": "string"}},
        "required": ["K"],
        "allOf": [{
            "additionalProperties": {"type": "integer", "minimum": 0, "maximum": 255}
        }]
    })));
    let actual: ReverseCodeGenResult = MapBeforeNewtypeK::json_schema();
    assert_eq!(expected, actual);
}

// The enum takes `K` before the map reads, so the parent's `additionalProperties` stays exact.
#[test]
fn a_single_variant_external_enum_before_a_map_keeps_additional_properties() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"K": {"type": "string"}},
        "required": ["K"],
        "additionalProperties": {"type": "integer", "minimum": 0, "maximum": 255}
    })));
    let actual: ReverseCodeGenResult = NewtypeKBeforeMap::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum NewtypeKU8 {
    K(u8),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MapBeforeNewtypeKU8 {
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
    #[serde(flatten)]
    e: NewtypeKU8,
}

// The map and the variant both accept a `u8`, so `{"K": 1}` reads.
#[test]
fn a_map_before_an_external_enum_of_its_value_type_agrees_with_serde() {
    let instances: [Value; 8] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<MapBeforeNewtypeKU8>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<MapBeforeNewtypeKU8>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
enum UnitK {
    K,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum TupleK {
    K(String, String),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum StructK {
    K { a: String },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MapBeforeUnitK {
    #[serde(flatten)]
    map: BTreeMap<String, Option<u8>>,
    #[serde(flatten)]
    e: UnitK,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct UnitKBeforeMap {
    #[serde(flatten)]
    e: UnitK,
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MapBeforeTupleK {
    #[serde(flatten)]
    map: BTreeMap<String, Vec<String>>,
    #[serde(flatten)]
    e: TupleK,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TupleKBeforeMap {
    #[serde(flatten)]
    e: TupleK,
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MapBeforeStructK {
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
    #[serde(flatten)]
    e: StructK,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct StructKBeforeMap {
    #[serde(flatten)]
    e: StructK,
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
}

// A unit variant reads `null`, which the `Option<u8>` map accepts too.
#[test]
fn a_map_before_a_unit_variant_agrees_with_serde() {
    let instances: [Value; 8] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<MapBeforeUnitK>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<MapBeforeUnitK>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_unit_variant_before_a_map_agrees_with_serde() {
    let instances: [Value; 8] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<UnitKBeforeMap>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<UnitKBeforeMap>(&instances);
    assert_eq!(expected, actual);
}

// A tuple variant reads an array, which the `Vec<String>` map accepts too.
#[test]
fn a_map_before_a_tuple_variant_agrees_with_serde() {
    let instances: [Value; 8] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<MapBeforeTupleK>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<MapBeforeTupleK>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_tuple_variant_before_a_map_agrees_with_serde() {
    let instances: [Value; 8] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<TupleKBeforeMap>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<TupleKBeforeMap>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_map_before_a_struct_variant_agrees_with_serde() {
    let instances: [Value; 8] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<MapBeforeStructK>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<MapBeforeStructK>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_struct_variant_before_a_map_agrees_with_serde() {
    let instances: [Value; 8] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<StructKBeforeMap>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<StructKBeforeMap>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum NewtypeKOrJ {
    K(String),
    J(String),
}

// The parent takes `J`, so the enum can see only `K`: no key order matters, and the map
// before it reads `K` too.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct JBesideMapBeforeNewtypeKOrJ {
    #[serde(rename = "J")]
    j: u8,
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
    #[serde(flatten)]
    e: NewtypeKOrJ,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct JBesideNewtypeKOrJBeforeMap {
    #[serde(rename = "J")]
    j: u8,
    #[serde(flatten)]
    e: NewtypeKOrJ,
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
}

fn j_instances() -> [Value; 6] {
    [
        json!({"J": 1, "K": "s"}),
        json!({"J": 1, "K": 1}),
        json!({"J": 1, "K": "s", "x": 1}),
        json!({"J": 1, "K": "s", "x": "t"}),
        json!({"J": "s", "K": "s"}),
        json!({"J": 1}),
    ]
}

#[test]
fn a_map_before_a_multi_variant_external_enum_seeing_one_key_agrees_with_serde() {
    let instances: [Value; 6] = j_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<JBesideMapBeforeNewtypeKOrJ>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<JBesideMapBeforeNewtypeKOrJ>(&instances);
    assert_eq!(expected, actual);
}

// The enum is a part that takes `K` before the map reads, so the map stays the parent's
// `unevaluatedProperties`.
#[test]
fn a_multi_variant_external_enum_seeing_one_key_before_a_map_agrees_with_serde() {
    let instances: [Value; 6] = j_instances();
    let expected: Vec<[Vec<bool>; 2]> =
        serde_verdicts_on::<JBesideNewtypeKOrJBeforeMap>(&UNEVALUATED_TARGETS, &instances);
    let actual: Vec<[Vec<bool>; 2]> =
        schema_verdicts_on::<JBesideNewtypeKOrJBeforeMap>(&UNEVALUATED_TARGETS, &instances);
    assert_eq!(expected, actual);
}

// The parent's own key `J` is never the map's: the check names it.
#[test]
fn a_map_before_a_multi_variant_external_enum_seeing_one_key_checks_all_but_the_parents_keys() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"J": {"type": "integer", "minimum": 0, "maximum": 255}},
        "required": ["J"],
        "allOf": [
            {
                "oneOf": [
                    {
                        "type": "object",
                        "properties": {"K": {"type": "string"}},
                        "required": ["K"]
                    },
                    {
                        "type": "object",
                        "properties": {"K": false},
                        "required": ["J"],
                        "allOf": [{"not": {}}]
                    }
                ]
            },
            {
                "properties": {"J": true},
                "additionalProperties": {"type": "integer", "minimum": 0, "maximum": 255}
            }
        ]
    })));
    let actual: ReverseCodeGenResult = JBesideMapBeforeNewtypeKOrJ::json_schema();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MapBeforeOptionalNewtypeK {
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
    #[serde(flatten)]
    e: Option<NewtypeK>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalNewtypeKBeforeMap {
    #[serde(flatten)]
    e: Option<NewtypeK>,
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
}

/// Instances where serde reads the `Option` as `Some` or with no `K` at all.
fn optional_k_instances() -> [Value; 5] {
    [
        json!({"K": "s"}),
        json!({"K": "s", "x": 1}),
        json!({"K": "s", "x": "t"}),
        json!({"x": 1}),
        json!({}),
    ]
}

#[test]
fn a_map_before_an_optional_external_enum_agrees_with_serde() {
    let instances: [Value; 5] = optional_k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<MapBeforeOptionalNewtypeK>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<MapBeforeOptionalNewtypeK>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn an_optional_external_enum_before_a_map_agrees_with_serde() {
    let instances: [Value; 5] = optional_k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<OptionalNewtypeKBeforeMap>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<OptionalNewtypeKBeforeMap>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct A {
    a: String,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MapBeforeStruct {
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
    #[serde(flatten)]
    s: A,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct StructBeforeMap {
    #[serde(flatten)]
    s: A,
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
}

fn a_instances() -> [Value; 5] {
    [
        json!({"a": "s"}),
        json!({"a": 1}),
        json!({"a": "s", "x": 1}),
        json!({"a": "s", "x": "t"}),
        json!({"x": 1}),
    ]
}

#[test]
fn a_map_before_a_struct_agrees_with_serde() {
    let instances: [Value; 5] = a_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<MapBeforeStruct>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<MapBeforeStruct>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_struct_before_a_map_agrees_with_serde() {
    let instances: [Value; 5] = a_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<StructBeforeMap>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<StructBeforeMap>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedA {
    V { a: u8 },
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedAOrB {
    V { a: u8 },
    W { b: u8 },
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedA {
    V { a: u8 },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MapBeforeTaggedA {
    #[serde(flatten)]
    map: BTreeMap<String, Value>,
    #[serde(flatten)]
    t: TaggedA,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TaggedABeforeMap {
    #[serde(flatten)]
    t: TaggedA,
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TaggedAOrBBeforeMap {
    #[serde(flatten)]
    t: TaggedAOrB,
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct UntaggedABeforeMap {
    #[serde(flatten)]
    u: UntaggedA,
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MapBeforeUntaggedA {
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
    #[serde(flatten)]
    u: UntaggedA,
}

fn tagged_instances() -> [Value; 6] {
    [
        json!({"t": "V", "a": 1}),
        json!({"t": "W", "b": 1}),
        json!({"t": "V", "a": 1, "x": 1}),
        json!({"a": 1}),
        json!({"a": 1, "x": 1}),
        json!({"a": "s"}),
    ]
}

// An open map of any value reads the tag and payload too, and accepts them.
#[test]
fn an_open_map_before_an_internally_tagged_enum_agrees_with_serde() {
    let instances: [Value; 6] = tagged_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<MapBeforeTaggedA>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<MapBeforeTaggedA>(&instances);
    assert_eq!(expected, actual);
}

// The internally tagged enum takes no key, so the `u8` map reads the tag `"V"` and rejects it,
// whichever comes first.
#[test]
fn an_internally_tagged_enum_before_a_map_agrees_with_serde() {
    let instances: [Value; 6] = tagged_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<TaggedABeforeMap>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<TaggedABeforeMap>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_multi_variant_internally_tagged_enum_before_a_map_agrees_with_serde() {
    let instances: [Value; 6] = tagged_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<TaggedAOrBBeforeMap>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<TaggedAOrBBeforeMap>(&instances);
    assert_eq!(expected, actual);
}

/// Instances with no key the untagged variant does not name: its branch is closed, so it
/// rejects a key only the map reads, which serde accepts.
fn untagged_instances() -> [Value; 4] {
    [
        json!({"a": 1}),
        json!({"a": "s"}),
        json!({"t": "V", "a": 1}),
        json!({}),
    ]
}

// The untagged enum takes no key either, so the map reads `a` in both orders.
#[test]
fn an_untagged_enum_before_a_map_agrees_with_serde() {
    let instances: [Value; 4] = untagged_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<UntaggedABeforeMap>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<UntaggedABeforeMap>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_map_before_an_untagged_enum_agrees_with_serde() {
    let instances: [Value; 4] = untagged_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<MapBeforeUntaggedA>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<MapBeforeUntaggedA>(&instances);
    assert_eq!(expected, actual);
}

// With every map a check of its own, no key is left for `unevaluatedProperties`, so drafts 4-7
// can carry the untagged part.
#[test]
fn a_map_before_an_untagged_enum_checks_every_key() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "allOf": [
            {
                "anyOf": [{
                    "type": "object",
                    "properties": {"a": {"type": "integer", "minimum": 0, "maximum": 255}},
                    "additionalProperties": false,
                    "required": ["a"]
                }]
            },
            {"additionalProperties": {"type": "integer", "minimum": 0, "maximum": 255}}
        ]
    })));
    let actual: ReverseCodeGenResult = MapBeforeUntaggedA::json_schema();
    assert_eq!(expected, actual);
}

// A struct flattening a map reads its own field first, then hands the map every other key.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct BesideMap {
    b: String,
    #[serde(flatten)]
    map: BTreeMap<String, u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct BesideMapBeforeNewtypeK {
    #[serde(flatten)]
    inner: BesideMap,
    #[serde(flatten)]
    e: NewtypeK,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TwoMapsBeforeNewtypeK {
    #[serde(flatten)]
    first: BTreeMap<String, u8>,
    #[serde(flatten)]
    e: NewtypeK,
    #[serde(flatten)]
    second: BTreeMap<String, u16>,
}

#[test]
fn a_struct_flattening_a_map_before_an_external_enum_agrees_with_serde() {
    let instances: [Value; 5] = [
        json!({"b": "s", "K": "s"}),
        json!({"b": "s", "K": 1}),
        json!({"b": "s", "K": "s", "x": 1}),
        json!({"b": 1, "K": "s"}),
        json!({"K": "s"}),
    ];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<BesideMapBeforeNewtypeK>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<BesideMapBeforeNewtypeK>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn two_maps_around_an_external_enum_agree_with_serde() {
    let instances: [Value; 8] = k_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<TwoMapsBeforeNewtypeK>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<TwoMapsBeforeNewtypeK>(&instances);
    assert_eq!(expected, actual);
}

// No such reader, so this needs no `FlattenKeyOrder` either.
#[test]
fn a_map_before_a_single_variant_external_enum_is_no_error_on_any_target() {
    let expected: Vec<Vec<ReverseCodeGenError>> = vec![Vec::new(); EVERY_TARGET.len()];
    let actual: Vec<Vec<ReverseCodeGenError>> = EVERY_TARGET
        .into_iter()
        .map(|target: TargetDialect| {
            SchemaGenerator::new(ReverseCodeGenSettings {
                dialect: Some(target),
                ..ReverseCodeGenSettings::default()
            })
            .into_root_schema_for::<MapBeforeNewtypeK>()
            .err()
            .unwrap_or_default()
        })
        .collect();
    assert_eq!(expected, actual);
}

// A struct whose own map is a check of its own, flattened into another struct: its checks move
// up into the parent (with the parent's own keys hidden from the map, as serde hides them), so
// it merges as a plain object and needs no `unevaluatedProperties` on drafts 4-7.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AU8 {
    a: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MapBeforeAU8 {
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
    #[serde(flatten)]
    s: AU8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AU8BeforeMap {
    #[serde(flatten)]
    s: AU8,
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct XBesideMapBeforeAU8 {
    x: String,
    #[serde(flatten)]
    p: MapBeforeAU8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct XBesideAU8BeforeMap {
    x: String,
    #[serde(flatten)]
    p: AU8BeforeMap,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct XBesideMapBeforeA {
    x: String,
    #[serde(flatten)]
    p: MapBeforeStruct,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct XBesideABeforeMap {
    x: String,
    #[serde(flatten)]
    p: StructBeforeMap,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MapBeforeAU8BeforeNewtypeKU8 {
    #[serde(flatten)]
    p: MapBeforeAU8,
    #[serde(flatten)]
    e: NewtypeKU8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeKU8BeforeMapBeforeAU8 {
    #[serde(flatten)]
    e: NewtypeKU8,
    #[serde(flatten)]
    p: MapBeforeAU8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MapBeforeABeforeNewtypeK {
    #[serde(flatten)]
    p: MapBeforeStruct,
    #[serde(flatten)]
    e: NewtypeK,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeKBeforeMapBeforeA {
    #[serde(flatten)]
    e: NewtypeK,
    #[serde(flatten)]
    p: MapBeforeStruct,
}

// Every map beside a moved check is a check too: the moved check evaluates every key it sees,
// so the parent's `additionalProperties` (or `unevaluatedProperties`) would judge none of them.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeKBeforeMapBeforeAU8BeforeStringMap {
    #[serde(flatten)]
    e: NewtypeK,
    #[serde(flatten)]
    p: MapBeforeAU8,
    #[serde(flatten)]
    m: BTreeMap<String, String>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct U16MapBeforeMapBeforeAU8 {
    #[serde(flatten)]
    m: BTreeMap<String, u16>,
    #[serde(flatten)]
    p: MapBeforeAU8,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedMapBeforeAU8 {
    V(MapBeforeAU8),
}

/// Instances with the outer key `x` of either type beside the inner `a`, `y` and `K`.
fn x_instances() -> [Value; 14] {
    [
        json!({"x": "s", "a": 1}),
        json!({"x": "s", "a": "s"}),
        json!({"x": "s", "a": 300}),
        json!({"x": "s", "a": 1, "y": 2}),
        json!({"x": "s", "a": 1, "y": "t"}),
        json!({"x": "s", "a": "s", "y": 2}),
        json!({"x": 1, "a": 1}),
        json!({"a": 1}),
        json!({"x": "s"}),
        json!({"x": "s", "a": 1, "K": 1}),
        json!({"x": "s", "a": 1, "K": "s"}),
        json!({"a": 1, "K": 1}),
        json!({"a": "s", "K": "s"}),
        json!({"a": 1, "K": 1, "y": 2}),
    ]
}

/// Whether serde and the schema agree on [`x_instances`] for `T`, on every target.
fn agrees_on_x_instances<T: ToJsonSchema + for<'de> Deserialize<'de>>() {
    let instances: [Value; 14] = x_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<T>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<T>(&instances);
    assert_eq!(expected, actual);
}

/// The errors each target reports for `T`, none expected.
fn errors_on_every_target<T: ToJsonSchema>() -> Vec<Vec<ReverseCodeGenError>> {
    EVERY_TARGET
        .into_iter()
        .map(|target: TargetDialect| {
            SchemaGenerator::new(ReverseCodeGenSettings {
                dialect: Some(target),
                ..ReverseCodeGenSettings::default()
            })
            .into_root_schema_for::<T>()
            .err()
            .unwrap_or_default()
        })
        .collect()
}

#[test]
fn a_map_before_a_u8_struct_agrees_with_serde() {
    agrees_on_x_instances::<MapBeforeAU8>();
}

#[test]
fn a_u8_struct_before_a_map_agrees_with_serde() {
    agrees_on_x_instances::<AU8BeforeMap>();
}

#[test]
fn a_field_beside_a_struct_with_a_map_before_a_u8_struct_agrees_with_serde() {
    agrees_on_x_instances::<XBesideMapBeforeAU8>();
}

#[test]
fn a_field_beside_a_struct_with_a_u8_struct_before_a_map_agrees_with_serde() {
    agrees_on_x_instances::<XBesideAU8BeforeMap>();
}

#[test]
fn a_field_beside_a_struct_with_a_map_before_a_string_struct_agrees_with_serde() {
    agrees_on_x_instances::<XBesideMapBeforeA>();
}

#[test]
fn a_field_beside_a_struct_with_a_string_struct_before_a_map_agrees_with_serde() {
    agrees_on_x_instances::<XBesideABeforeMap>();
}

#[test]
fn a_struct_with_a_map_before_a_u8_struct_before_an_enum_agrees_with_serde() {
    agrees_on_x_instances::<MapBeforeAU8BeforeNewtypeKU8>();
}

#[test]
fn an_enum_before_a_struct_with_a_map_before_a_u8_struct_agrees_with_serde() {
    agrees_on_x_instances::<NewtypeKU8BeforeMapBeforeAU8>();
}

#[test]
fn a_struct_with_a_map_before_a_string_struct_before_an_enum_agrees_with_serde() {
    agrees_on_x_instances::<MapBeforeABeforeNewtypeK>();
}

#[test]
fn an_enum_before_a_struct_with_a_map_before_a_string_struct_agrees_with_serde() {
    agrees_on_x_instances::<NewtypeKBeforeMapBeforeA>();
}

// The outer field `x` is taken before the inner map reads, so the map never judges it: the
// parent's own key joins the moved-up check's `properties`.
#[test]
fn a_field_beside_a_struct_with_a_map_before_a_u8_struct_hides_the_field_from_the_map() {
    let expected: ReverseCodeGenResult = Ok(schema_from_json(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "a": {"type": "integer", "minimum": 0, "maximum": 255},
            "x": {"type": "string"}
        },
        "required": ["x", "a"],
        "allOf": [{
            "properties": {"x": true},
            "additionalProperties": {"type": "integer", "minimum": 0, "maximum": 255}
        }]
    })));
    let actual: ReverseCodeGenResult = XBesideMapBeforeAU8::json_schema();
    assert_eq!(expected, actual);
}

#[test]
fn an_enum_a_struct_with_a_map_check_and_a_string_map_agree_with_serde() {
    agrees_on_x_instances::<NewtypeKBeforeMapBeforeAU8BeforeStringMap>();
}

#[test]
fn a_map_before_a_struct_with_a_map_check_agrees_with_serde() {
    agrees_on_x_instances::<U16MapBeforeMapBeforeAU8>();
}

#[test]
fn an_internally_tagged_struct_with_a_map_check_agrees_with_serde() {
    let instances: [Value; 6] = [
        json!({"t": "V", "a": 1}),
        json!({"t": "V", "a": "s"}),
        json!({"t": "V", "a": 1, "y": 2}),
        json!({"t": "V", "a": 1, "y": "s"}),
        json!({"t": "W", "a": 1}),
        json!({"a": 1}),
    ];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<TaggedMapBeforeAU8>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<TaggedMapBeforeAU8>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_struct_with_a_map_check_flattened_into_another_is_no_error_on_any_target() {
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> =
        vec![vec![Vec::new(); EVERY_TARGET.len()]; 13];
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = vec![
        errors_on_every_target::<MapBeforeAU8>(),
        errors_on_every_target::<AU8BeforeMap>(),
        errors_on_every_target::<XBesideMapBeforeAU8>(),
        errors_on_every_target::<XBesideAU8BeforeMap>(),
        errors_on_every_target::<XBesideMapBeforeA>(),
        errors_on_every_target::<XBesideABeforeMap>(),
        errors_on_every_target::<MapBeforeAU8BeforeNewtypeKU8>(),
        errors_on_every_target::<NewtypeKU8BeforeMapBeforeAU8>(),
        errors_on_every_target::<MapBeforeABeforeNewtypeK>(),
        errors_on_every_target::<NewtypeKBeforeMapBeforeA>(),
        errors_on_every_target::<NewtypeKBeforeMapBeforeAU8BeforeStringMap>(),
        errors_on_every_target::<U16MapBeforeMapBeforeAU8>(),
        errors_on_every_target::<TaggedMapBeforeAU8>(),
    ];
    assert_eq!(expected, actual);
}
