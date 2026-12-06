//! Integration test: a hand-written schema resource (a URI `$id`) that the document embeds
//! more than once, on its own and nested in another hand-written schema or in a derived
//! resource, is written once: every other copy is a `$ref` to its `$id`, since two copies would
//! declare its URI twice (the registry's `DuplicateId`). The agreement tests run the same
//! instances through serde and through the derived schema, for the 2020-12 model (`schema()`)
//! and the target document (`to_value()`) alike.

use json_schema_rs::{
    GeneratedSchema, JsonSchema, Registry, ReverseCodeGenError, ReverseCodeGenResult,
    ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

/// Every target whose documents the validator reads.
const EVERY_TARGET: [TargetDialect; 6] = [
    TargetDialect::Draft04,
    TargetDialect::Draft06,
    TargetDialect::Draft07,
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

/// The resource's schema: a string of at least two characters.
fn resource_schema() -> Value {
    json!({"$id": "https://example.com/r.json", "type": "string", "minLength": 2})
}

/// A hand-written type whose schema is [`resource_schema`].
#[derive(Deserialize)]
#[serde(transparent)]
#[expect(dead_code)]
struct Resource(String);

impl ToJsonSchema for Resource {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(serde_json::from_value::<JsonSchema>(resource_schema()).expect("valid schema"))
    }
}

/// A hand-written type whose schema holds [`resource_schema`] at its property `r`.
#[derive(Deserialize)]
#[expect(dead_code)]
struct Holder {
    r: String,
}

impl ToJsonSchema for Holder {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(serde_json::from_value::<JsonSchema>(json!({
            "type": "object",
            "properties": {"r": resource_schema()},
            "required": ["r"]
        }))
        .expect("valid schema"))
    }
}

/// Another hand-written type whose schema holds [`resource_schema`], at its property `t`.
#[derive(Deserialize)]
#[expect(dead_code)]
struct OtherHolder {
    t: String,
}

impl ToJsonSchema for OtherHolder {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(serde_json::from_value::<JsonSchema>(json!({
            "type": "object",
            "properties": {"t": resource_schema()},
            "required": ["t"]
        }))
        .expect("valid schema"))
    }
}

/// A hand-written type with the resource's `$id` but another schema: an integer.
#[derive(Deserialize)]
#[serde(transparent)]
#[expect(dead_code)]
struct Impostor(i64);

impl ToJsonSchema for Impostor {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(serde_json::from_value::<JsonSchema>(
            json!({"$id": "https://example.com/r.json", "type": "integer"}),
        )
        .expect("valid schema"))
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OnItsOwnAndHeld {
    a: Resource,
    h: Holder,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HeldTwice {
    h: Holder,
    o: OtherHolder,
}

#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "https://example.com/d.json")]
#[expect(dead_code)]
struct DerivedResource {
    r: Resource,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct InDocumentAndDerivedResource {
    a: Resource,
    d: DerivedResource,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct WithImpostor {
    a: Resource,
    b: Impostor,
}

/// The document `T` generates for `target`, with `inline_subschemas` off and on.
fn generated<T: ToJsonSchema>(target: TargetDialect) -> [GeneratedSchema; 2] {
    [false, true].map(|inline_subschemas: bool| {
        SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(target),
            inline_subschemas,
            ..ReverseCodeGenSettings::default()
        })
        .into_root_schema_for::<T>()
        .expect("schema")
    })
}

/// Whether `schema` accepts each instance, or why the registry rejects it.
fn verdicts(schema: &Schema, instances: &[Value]) -> Result<Vec<bool>, String> {
    Registry::new(schema).map_err(|errors| format!("{:?}", errors.into_vec()))?;
    Ok(instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(schema, instance).is_ok())
        .collect())
}

/// For each target (`inline_subschemas` off and on), the model's and the document's verdicts.
fn schema_verdicts<T: ToJsonSchema>(instances: &[Value]) -> Vec<[Result<Vec<bool>, String>; 2]> {
    EVERY_TARGET
        .iter()
        .flat_map(|target: &TargetDialect| generated::<T>(*target))
        .map(|generated: GeneratedSchema| {
            let model: Schema = Schema::from(generated.schema().clone());
            let text: String = generated.to_value().to_string();
            let document: Schema = Schema::try_from(text.as_str()).expect("parse");
            [verdicts(&model, instances), verdicts(&document, instances)]
        })
        .collect()
}

/// What serde reads (with the resource's `minLength` on top), in the shape of
/// [`schema_verdicts`].
fn expected_verdicts(read: &[bool]) -> Vec<[Result<Vec<bool>, String>; 2]> {
    vec![[Ok(read.to_vec()), Ok(read.to_vec())]; 2 * EVERY_TARGET.len()]
}

#[test]
fn a_resource_on_its_own_and_in_a_hand_written_schema_validates_on_every_target() {
    let expected = expected_verdicts(&[true, false, false, false]);
    let actual = schema_verdicts::<OnItsOwnAndHeld>(&[
        json!({"a": "ab", "h": {"r": "cd"}}),
        json!({"a": "a", "h": {"r": "cd"}}),
        json!({"a": "ab", "h": {"r": "c"}}),
        json!({"a": "ab", "h": {"r": 1}}),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn a_resource_in_two_hand_written_schemas_validates_on_every_target() {
    let expected = expected_verdicts(&[true, false, false]);
    let actual = schema_verdicts::<HeldTwice>(&[
        json!({"h": {"r": "ab"}, "o": {"t": "cd"}}),
        json!({"h": {"r": "a"}, "o": {"t": "cd"}}),
        json!({"h": {"r": "ab"}, "o": {"t": "c"}}),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn a_resource_in_the_document_and_in_a_derived_resource_validates_on_every_target() {
    let expected = expected_verdicts(&[true, false, false]);
    let actual = schema_verdicts::<InDocumentAndDerivedResource>(&[
        json!({"a": "ab", "d": {"r": "cd"}}),
        json!({"a": "a", "d": {"r": "cd"}}),
        json!({"a": "ab", "d": {"r": "c"}}),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn a_resource_in_two_hand_written_schemas_is_written_once() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "$defs": {
            "Inlined0": {
                "type": "object",
                "properties": {"r": resource_schema()},
                "required": ["r"]
            },
            "Inlined1": {
                "type": "object",
                "properties": {"t": {"$ref": "https://example.com/r.json"}},
                "required": ["t"]
            }
        },
        "properties": {
            "h": {"$ref": "#/$defs/Inlined0"},
            "o": {"$ref": "#/$defs/Inlined1"}
        },
        "required": ["h", "o"]
    });
    let [actual, _] = generated::<HeldTwice>(TargetDialect::Draft202012);
    assert_eq!(expected, actual.to_value());
}

#[test]
fn two_schemas_with_one_id_are_a_duplicate_resource_id() {
    let expected: Result<(), Vec<ReverseCodeGenError>> =
        Err(vec![ReverseCodeGenError::DuplicateResourceId {
            first: "#/properties/a".to_string(),
            first_id: "https://example.com/r.json".to_string(),
            second: "#/properties/b".to_string(),
            second_id: "https://example.com/r.json".to_string(),
        }]);
    let actual: Result<(), Vec<ReverseCodeGenError>> =
        SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(TargetDialect::Draft202012),
            ..ReverseCodeGenSettings::default()
        })
        .into_root_schema_for::<WithImpostor>()
        .map(|_| ());
    assert_eq!(expected, actual);
}
