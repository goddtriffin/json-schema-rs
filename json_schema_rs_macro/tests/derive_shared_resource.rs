//! Integration test: a hand-written type whose schema is a resource of its own (a URI `$id`)
//! used at two places in one document is one shared definition, since two copies would declare
//! its URI twice (the registry's `DuplicateId`); used once it is written in place. The agreement
//! tests run the same instances through serde and through the derived schema, for the 2020-12
//! model (`schema()`) and the target document (`to_value()`) alike.

use json_schema_rs::{
    GeneratedSchema, JsonSchema, Registry, ReverseCodeGenResult, ReverseCodeGenSettings, Schema,
    SchemaGenerator, TargetDialect, ToJsonSchema,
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

/// A hand-written type whose schema is a resource: an object with a required string `k`.
#[derive(Deserialize)]
#[expect(dead_code)]
struct Resource {
    k: String,
}

impl ToJsonSchema for Resource {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(serde_json::from_value::<JsonSchema>(json!({
            "$id": "https://example.com/r.json",
            "type": "object",
            "properties": {"k": {"type": "string"}},
            "required": ["k"]
        }))
        .expect("valid schema"))
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Two {
    a: Resource,
    b: Resource,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct InTypeAndList {
    two: Two,
    list: Vec<Resource>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattenedAndField {
    #[serde(flatten)]
    flat: Resource,
    b: Resource,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattenedOnce {
    #[serde(flatten)]
    flat: Resource,
    x: Option<String>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct DocumentedOnce {
    /// The resource.
    #[json_schema(deprecated)]
    a: Resource,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct DocumentedTwice {
    /// First.
    a: Resource,
    /// Second.
    #[json_schema(deprecated)]
    b: Resource,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Aliased {
    #[serde(alias = "z")]
    a: Resource,
}

/// A hand-written type whose schema is a resource with its own `description` and `minLength`.
#[derive(Deserialize)]
#[serde(transparent)]
#[expect(dead_code)]
struct Code(String);

impl ToJsonSchema for Code {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(serde_json::from_value::<JsonSchema>(json!({
            "$id": "https://example.com/code.json",
            "description": "A code.",
            "type": "string",
            "minLength": 5
        }))
        .expect("valid schema"))
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct BoundedOnce {
    #[json_schema(min_length = 2)]
    a: Code,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct BoundedTwice {
    #[json_schema(min_length = 2)]
    a: Code,
    #[json_schema(min_length = 2)]
    b: Code,
}

/// [`Code`] in a schema that names 2020-12, where `$id` is an identifier on every target.
#[derive(Deserialize)]
#[serde(transparent)]
#[expect(dead_code)]
struct DeclaredCode(String);

impl ToJsonSchema for DeclaredCode {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(serde_json::from_value::<JsonSchema>(json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/code.json",
            "type": "string",
            "minLength": 5
        }))
        .expect("valid schema"))
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct DeclaredBoundedOnce {
    #[json_schema(min_length = 2)]
    a: DeclaredCode,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct CodeDocumentedOnce {
    /// The field.
    a: Code,
}

/// A derived type with a URI `$id`; its root schema also names 2020-12 in `$schema`.
#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "https://example.com/named.json")]
#[expect(dead_code)]
struct Named {
    name: String,
}

/// A hand-written list that embeds the root schema of [`Named`].
#[derive(Deserialize)]
#[serde(transparent)]
#[expect(dead_code)]
struct NamedList(Vec<Named>);

impl ToJsonSchema for NamedList {
    fn json_schema() -> ReverseCodeGenResult {
        let named: Value = serde_json::to_value(Named::json_schema()?).expect("json");
        Ok(
            serde_json::from_value::<JsonSchema>(json!({"type": "array", "items": named}))
                .expect("valid schema"),
        )
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsNamedList {
    list: NamedList,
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
fn schema_verdicts<T: ToJsonSchema>(
    targets: &[TargetDialect],
    instances: &[Value],
) -> Vec<[Result<Vec<bool>, String>; 2]> {
    targets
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

/// What serde reads, in the shape of [`schema_verdicts`].
fn serde_verdicts<T: for<'de> Deserialize<'de>>(
    targets: &[TargetDialect],
    instances: &[Value],
) -> Vec<[Result<Vec<bool>, String>; 2]> {
    let read: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| T::deserialize(instance).is_ok())
        .collect();
    vec![[Ok(read.clone()), Ok(read)]; 2 * targets.len()]
}

#[test]
fn a_resource_at_two_fields_agrees_with_serde() {
    let instances: [Value; 3] = [
        json!({"a": {"k": "s"}, "b": {"k": "t"}}),
        json!({"a": {"k": 1}, "b": {"k": "t"}}),
        json!({"a": {"k": "s"}, "b": {}}),
    ];
    let expected = serde_verdicts::<Two>(&EVERY_TARGET, &instances);
    let actual = schema_verdicts::<Two>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_resource_in_a_named_type_and_a_list_agrees_with_serde() {
    let instances: [Value; 2] = [
        json!({"two": {"a": {"k": "s"}, "b": {"k": "t"}}, "list": [{"k": "u"}]}),
        json!({"two": {"a": {"k": "s"}, "b": {"k": "t"}}, "list": [{"k": 1}]}),
    ];
    let expected = serde_verdicts::<InTypeAndList>(&EVERY_TARGET, &instances);
    let actual = schema_verdicts::<InTypeAndList>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_resource_flattened_and_at_a_field_agrees_with_serde() {
    // Unknown keys stay out: the derive closes every parent, stricter than serde (DESIGN.md).
    let instances: [Value; 3] = [
        json!({"k": "s", "b": {"k": "t"}}),
        json!({"b": {"k": "t"}}),
        json!({"k": "s", "b": {"k": 2}}),
    ];
    let expected = serde_verdicts::<FlattenedAndField>(&EVERY_TARGET, &instances);
    let actual = schema_verdicts::<FlattenedAndField>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_resource_at_two_fields_is_one_shared_definition() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "$defs": {"Inlined": {
            "$id": "https://example.com/r.json",
            "type": "object",
            "properties": {"k": {"type": "string"}},
            "required": ["k"]
        }},
        "properties": {
            "a": {"$ref": "#/$defs/Inlined"},
            "b": {"$ref": "#/$defs/Inlined"}
        },
        "required": ["a", "b"]
    });
    let [actual, _] = generated::<Two>(TargetDialect::Draft202012);
    assert_eq!(expected, actual.to_value());
}

#[test]
fn a_resource_flattened_once_is_applied_in_place() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "allOf": [{
            "$id": "https://example.com/r.json",
            "type": "object",
            "properties": {"k": {"type": "string"}},
            "required": ["k"]
        }],
        "properties": {"x": {"type": "string"}}
    });
    let [actual, _] = generated::<FlattenedOnce>(TargetDialect::Draft202012);
    assert_eq!(expected, actual.to_value());
}

#[test]
fn a_documented_resource_at_two_fields_agrees_with_serde() {
    let instances: [Value; 2] = [
        json!({"a": {"k": "s"}, "b": {"k": "t"}}),
        json!({"a": {"k": "s"}, "b": {"k": 1}}),
    ];
    let expected = serde_verdicts::<DocumentedTwice>(&EVERY_TARGET, &instances);
    let actual = schema_verdicts::<DocumentedTwice>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

/// An alias puts the field's schema under two keys, so the resource is used twice.
#[test]
fn a_resource_at_an_aliased_field_agrees_with_serde() {
    let instances: [Value; 4] = [
        json!({"a": {"k": "s"}}),
        json!({"z": {"k": "s"}}),
        json!({"z": {"k": 1}}),
        json!({"a": {"k": "s"}, "z": {"k": "t"}}),
    ];
    let expected = serde_verdicts::<Aliased>(&EVERY_TARGET, &instances);
    let actual = schema_verdicts::<Aliased>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_derived_root_schema_embedded_by_hand_agrees_with_serde() {
    let instances: [Value; 3] = [
        json!({"list": [{"name": "s"}]}),
        json!({"list": [{"name": 1}]}),
        json!({"list": [{}]}),
    ];
    let expected = serde_verdicts::<HoldsNamedList>(&EVERY_TARGET, &instances);
    let actual = schema_verdicts::<HoldsNamedList>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

/// The keys a field sets beside a resource used once are written on the resource in place. The
/// type names no `$schema`, so draft 4 reads its `$id` as an unknown keyword, kept as written.
#[test]
fn a_documented_resource_used_once_is_written_in_place_with_its_field_keys() {
    let expected: [Value; 2] = [
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"a": {
                "$id": "https://example.com/r.json",
                "description": "The resource.",
                "deprecated": true,
                "type": "object",
                "properties": {"k": {"type": "string"}},
                "required": ["k"]
            }},
            "required": ["a"]
        }),
        json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "type": "object",
            "properties": {"a": {
                "$id": "https://example.com/r.json",
                "description": "The resource.",
                "deprecated": true,
                "type": "object",
                "properties": {"k": {"type": "string"}},
                "required": ["k"]
            }},
            "required": ["a"]
        }),
    ];
    let actual: [Value; 2] =
        [TargetDialect::Draft202012, TargetDialect::Draft04].map(|target: TargetDialect| {
            let [document, _] = generated::<DocumentedOnce>(target);
            document.to_value()
        });
    assert_eq!(expected, actual);
}

/// Each use of a shared resource keeps its own field keys beside the `$ref`.
#[test]
fn a_documented_resource_at_two_fields_keeps_each_fields_keys() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "$defs": {"Inlined": {
            "$id": "https://example.com/r.json",
            "type": "object",
            "properties": {"k": {"type": "string"}},
            "required": ["k"]
        }},
        "properties": {
            "a": {"$ref": "#/$defs/Inlined", "description": "First."},
            "b": {"$ref": "#/$defs/Inlined", "description": "Second.", "deprecated": true}
        },
        "required": ["a", "b"]
    });
    let [actual, _] = generated::<DocumentedTwice>(TargetDialect::Draft202012);
    assert_eq!(expected, actual.to_value());
}

/// A field's `minLength: 2` and the resource's own `minLength: 5` both apply, whether the
/// resource is used once or twice: `"abc"` is rejected either way. Draft 4 is apart: [`Code`]
/// is no resource there.
#[test]
fn a_field_assertion_beside_a_resource_keeps_its_own_used_once_or_twice() {
    let targets: &[TargetDialect] = &EVERY_TARGET[1..];
    let expected: Vec<[Result<Vec<bool>, String>; 2]> =
        vec![[Ok(vec![false, true]), Ok(vec![false, true])]; 4 * targets.len()];
    let once: Vec<[Result<Vec<bool>, String>; 2]> =
        schema_verdicts::<BoundedOnce>(targets, &[json!({"a": "abc"}), json!({"a": "abcdef"})]);
    let twice: Vec<[Result<Vec<bool>, String>; 2]> = schema_verdicts::<BoundedTwice>(
        targets,
        &[
            json!({"a": "abc", "b": "abcdef"}),
            json!({"a": "abcdef", "b": "abcdef"}),
        ],
    );
    let actual: Vec<[Result<Vec<bool>, String>; 2]> = once.into_iter().chain(twice).collect();
    assert_eq!(expected, actual);
}

/// Draft 4 has no `$id`, so a type that names no `$schema` is no resource there, and the field's
/// `minLength` replaces the type's, as for any other type. One that names 2020-12 is a resource,
/// and both apply.
#[test]
fn a_field_assertion_beside_a_dollar_id_needs_a_schema_keyword_to_keep_the_types_own_on_draft_04() {
    let instances: [Value; 2] = [json!({"a": "abc"}), json!({"a": "abcdef"})];
    let expected: Vec<[Result<Vec<bool>, String>; 2]> = [[true, true], [false, true]]
        .into_iter()
        .flat_map(|read: [bool; 2]| vec![[Ok(read.to_vec()), Ok(read.to_vec())]; 2])
        .collect();
    let actual: Vec<[Result<Vec<bool>, String>; 2]> =
        schema_verdicts::<BoundedOnce>(&[TargetDialect::Draft04], &instances)
            .into_iter()
            .chain(schema_verdicts::<DeclaredBoundedOnce>(
                &[TargetDialect::Draft04],
                &instances,
            ))
            .collect();
    assert_eq!(expected, actual);
}

/// A field's assertion beside a resource used once leaves the resource a definition, as used
/// twice.
#[test]
fn a_field_assertion_beside_a_resource_used_once_is_a_definition() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "$defs": {"Inlined": {
            "$id": "https://example.com/code.json",
            "description": "A code.",
            "type": "string",
            "minLength": 5
        }},
        "properties": {"a": {"$ref": "#/$defs/Inlined", "minLength": 2}},
        "required": ["a"]
    });
    let [actual, _] = generated::<BoundedOnce>(TargetDialect::Draft202012);
    assert_eq!(expected, actual.to_value());
}

/// A field's doc comment no longer replaces the resource's own `description`.
#[test]
fn a_field_doc_comment_beside_a_described_resource_used_once_keeps_its_own() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "$defs": {"Inlined": {
            "$id": "https://example.com/code.json",
            "description": "A code.",
            "type": "string",
            "minLength": 5
        }},
        "properties": {"a": {"$ref": "#/$defs/Inlined", "description": "The field."}},
        "required": ["a"]
    });
    let [actual, _] = generated::<CodeDocumentedOnce>(TargetDialect::Draft202012);
    assert_eq!(expected, actual.to_value());
}
