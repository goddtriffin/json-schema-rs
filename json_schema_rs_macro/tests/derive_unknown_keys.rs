//! Integration test: a derived schema accepts the keys a type does not name exactly when serde
//! does. serde ignores them unless the type is `#[serde(deny_unknown_fields)]`, and ignores that
//! attribute on a struct read under `#[serde(flatten)]`. The agreement tests run the same
//! instances through serde and through the derived schema, on every target the validator reads,
//! for the 2020-12 model (`schema()`) and the target document (`to_value()`) alike.

use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Every target whose documents the validator reads.
const EVERY_TARGET: [TargetDialect; 6] = [
    TargetDialect::Draft04,
    TargetDialect::Draft06,
    TargetDialect::Draft07,
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

/// The document `T` generates for `target`.
fn generated<T: ToJsonSchema>(target: TargetDialect) -> GeneratedSchema {
    SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(target),
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<T>()
    .expect("schema")
}

/// Whether `schema` accepts each instance.
fn accepts(schema: &Schema, instances: &[Value]) -> Vec<bool> {
    instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(schema, instance).is_ok())
        .collect()
}

/// For every target, whether the model and then the document of `T` accept each instance.
fn schema_verdicts<T: ToJsonSchema>(instances: &[Value]) -> Vec<[Vec<bool>; 2]> {
    EVERY_TARGET
        .into_iter()
        .map(|target: TargetDialect| {
            let generated: GeneratedSchema = generated::<T>(target);
            let model: Schema = Schema::from(generated.schema().clone());
            let text: String = generated.to_value().to_string();
            let document: Schema = Schema::try_from(text.as_str()).expect("parse");
            [accepts(&model, instances), accepts(&document, instances)]
        })
        .collect()
}

/// For every target, whether serde deserializes `T` from each instance, once for the model and
/// once for the document.
fn serde_verdicts<T: for<'de> Deserialize<'de>>(instances: &[Value]) -> Vec<[Vec<bool>; 2]> {
    let verdicts: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| T::deserialize(instance).is_ok())
        .collect();
    vec![[verdicts.clone(), verdicts]; EVERY_TARGET.len()]
}

/// The `OpenAPI` 3.0 document of `T` (the validator does not read 3.0).
fn openapi_30<T: ToJsonSchema>() -> Value {
    generated::<T>(TargetDialect::OpenApi30).to_value()
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Open {
    a: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct Denying {
    b: u8,
}

/// `a`, `a` beside an unknown key, `a` of the wrong type, and nothing.
fn open_instances() -> [Value; 4] {
    [
        json!({"a": 1}),
        json!({"a": 1, "x": 1}),
        json!({"a": "s"}),
        json!({}),
    ]
}

/// `b`, `b` beside an unknown key, `b` of the wrong type, and nothing.
fn denying_instances() -> [Value; 4] {
    [
        json!({"b": 1}),
        json!({"b": 1, "x": 1}),
        json!({"b": "s"}),
        json!({}),
    ]
}

#[test]
fn a_struct_accepts_unknown_keys_as_serde_does() {
    let instances: [Value; 4] = open_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<Open>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<Open>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_struct_accepts_an_unknown_key() {
    let expected: bool = true;
    let actual: bool = schema_verdicts::<Open>(&[json!({"a": 1, "x": 1})])
        .into_iter()
        .flatten()
        .flatten()
        .all(|accepted: bool| accepted);
    assert_eq!(expected, actual);
}

#[test]
fn a_deny_unknown_fields_struct_rejects_unknown_keys_as_serde_does() {
    let instances: [Value; 4] = denying_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<Denying>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<Denying>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_deny_unknown_fields_struct_rejects_an_unknown_key() {
    let expected: bool = false;
    let actual: bool = schema_verdicts::<Denying>(&[json!({"b": 1, "x": 1})])
        .into_iter()
        .flatten()
        .flatten()
        .any(|accepted: bool| accepted);
    assert_eq!(expected, actual);
}

#[test]
fn a_struct_on_openapi_30_has_no_additional_properties() {
    let expected: Value = json!({
        "type": "object",
        "properties": {"a": {"type": "number", "multipleOf": 1, "minimum": 0, "maximum": 255}},
        "required": ["a"]
    });
    let actual: Value = openapi_30::<Open>();
    assert_eq!(expected, actual);
}

#[test]
fn a_deny_unknown_fields_struct_on_openapi_30_has_additional_properties_false() {
    let expected: Value = json!({
        "type": "object",
        "properties": {"b": {"type": "number", "multipleOf": 1, "minimum": 0, "maximum": 255}},
        "additionalProperties": false,
        "required": ["b"]
    });
    let actual: Value = openapi_30::<Denying>();
    assert_eq!(expected, actual);
}

/// The struct of issue 376: serde ignores `Denying`'s `deny_unknown_fields` under flatten.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningDenying {
    name: String,
    #[serde(flatten)]
    denying: Denying,
}

/// Instances of a parent with `name` flattening [`Denying`].
fn flattening_denying_instances() -> [Value; 4] {
    [
        json!({"name": "n", "b": 1}),
        json!({"name": "n", "b": 1, "z": 1}),
        json!({"name": "n", "b": "s"}),
        json!({"name": "n"}),
    ]
}

#[test]
fn a_flattened_deny_unknown_fields_struct_agrees_with_serde() {
    let instances: [Value; 4] = flattening_denying_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<FlatteningDenying>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<FlatteningDenying>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_deny_unknown_fields_struct_accepts_the_parents_unknown_key() {
    let expected: bool = true;
    let actual: bool =
        schema_verdicts::<FlatteningDenying>(&[json!({"name": "n", "b": 1, "z": 1})])
            .into_iter()
            .flatten()
            .flatten()
            .all(|accepted: bool| accepted);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DenyingFlatteningDenying {
    name: String,
    #[serde(flatten)]
    denying: Denying,
}

#[test]
fn a_deny_unknown_fields_parent_flattening_a_deny_unknown_fields_struct_agrees_with_serde() {
    let instances: [Value; 4] = flattening_denying_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<DenyingFlatteningDenying>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<DenyingFlatteningDenying>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DenyingFlatteningOpen {
    name: String,
    #[serde(flatten)]
    open: Open,
}

#[test]
fn a_deny_unknown_fields_parent_flattening_an_open_struct_agrees_with_serde() {
    let instances: [Value; 4] = [
        json!({"name": "n", "a": 1}),
        json!({"name": "n", "a": 1, "z": 1}),
        json!({"name": "n", "a": "s"}),
        json!({"name": "n"}),
    ];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<DenyingFlatteningOpen>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<DenyingFlatteningOpen>(&instances);
    assert_eq!(expected, actual);
}

/// An open struct flattened beside a `deny_unknown_fields` one.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OpenBesideDenying {
    #[serde(flatten)]
    open: Open,
    #[serde(flatten)]
    denying: Denying,
}

/// Instances of [`OpenBesideDenying`] and [`DenyingOpenBesideDenying`].
fn open_beside_denying_instances() -> [Value; 5] {
    [
        json!({"a": 1, "b": 2}),
        json!({"a": 1, "b": 2, "x": 3}),
        json!({"a": 1}),
        json!({"a": 1, "b": "s"}),
        json!({"a": "s", "b": 2}),
    ]
}

#[test]
fn an_open_struct_flattened_beside_a_deny_unknown_fields_struct_agrees_with_serde() {
    let instances: [Value; 5] = open_beside_denying_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<OpenBesideDenying>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<OpenBesideDenying>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DenyingOpenBesideDenying {
    #[serde(flatten)]
    open: Open,
    #[serde(flatten)]
    denying: Denying,
}

#[test]
fn a_deny_unknown_fields_parent_of_an_open_and_a_denying_struct_agrees_with_serde() {
    let instances: [Value; 5] = open_beside_denying_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<DenyingOpenBesideDenying>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<DenyingOpenBesideDenying>(&instances);
    assert_eq!(expected, actual);
}

/// A struct with a catch-all map of integers.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct CatchAll {
    a: u8,
    #[serde(flatten)]
    rest: BTreeMap<String, u8>,
}

#[test]
fn a_catch_all_map_agrees_with_serde() {
    let instances: [Value; 4] = [
        json!({"a": 1}),
        json!({"a": 1, "x": 2}),
        json!({"a": 1, "x": "s"}),
        json!({"x": 2}),
    ];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<CatchAll>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<CatchAll>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum Internal {
    S { a: u8 },
    U,
    N(Open),
    D(Denying),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", deny_unknown_fields)]
#[expect(dead_code)]
enum InternalDenying {
    S { a: u8 },
    U,
    N(Open),
}

/// Instances of an internally tagged (`t`) enum: each variant with and without an unknown key,
/// the struct variant's field of the wrong type, and an unknown tag.
fn internal_instances() -> [Value; 10] {
    [
        json!({"t": "S", "a": 1}),
        json!({"t": "S", "a": 1, "x": 1}),
        json!({"t": "S", "a": "s"}),
        json!({"t": "U"}),
        json!({"t": "U", "x": 1}),
        json!({"t": "N", "a": 1}),
        json!({"t": "N", "a": 1, "x": 1}),
        json!({"t": "D", "b": 1}),
        json!({"t": "D", "b": 1, "x": 1}),
        json!({"t": "Q"}),
    ]
}

#[test]
fn an_internally_tagged_enum_agrees_with_serde() {
    let instances: [Value; 10] = internal_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<Internal>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<Internal>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_deny_unknown_fields_internally_tagged_enum_agrees_with_serde() {
    let instances: [Value; 10] = internal_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<InternalDenying>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<InternalDenying>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_deny_unknown_fields_internally_tagged_unit_variant_accepts_an_unknown_key() {
    let expected: bool = true;
    let actual: bool = schema_verdicts::<InternalDenying>(&[json!({"t": "U", "x": 1})])
        .into_iter()
        .flatten()
        .flatten()
        .all(|accepted: bool| accepted);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "c")]
#[expect(dead_code)]
enum Adjacent {
    S { a: u8 },
    U,
    N(Open),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "c", deny_unknown_fields)]
#[expect(dead_code)]
enum AdjacentDenying {
    S { a: u8 },
    U,
    N(Open),
}

/// Instances of an adjacently tagged (`t`, `c`) enum: unknown keys beside the tag, inside the
/// content of a struct variant and of a newtype variant.
fn adjacent_instances() -> [Value; 8] {
    [
        json!({"t": "S", "c": {"a": 1}}),
        json!({"t": "S", "c": {"a": 1}, "x": 1}),
        json!({"t": "S", "c": {"a": 1, "x": 1}}),
        json!({"t": "U"}),
        json!({"t": "U", "x": 1}),
        json!({"t": "N", "c": {"a": 1, "x": 1}}),
        json!({"t": "N", "c": {"a": 1}, "x": 1}),
        json!({"t": "S", "c": {"a": "s"}}),
    ]
}

#[test]
fn an_adjacently_tagged_enum_agrees_with_serde() {
    let instances: [Value; 8] = adjacent_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<Adjacent>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<Adjacent>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_deny_unknown_fields_adjacently_tagged_enum_agrees_with_serde() {
    let instances: [Value; 8] = adjacent_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<AdjacentDenying>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<AdjacentDenying>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum External {
    S { a: u8 },
    N(Open),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
enum ExternalDenying {
    S { a: u8 },
    N(Open),
}

/// Instances of an externally tagged enum: unknown keys inside a variant's payload, and a second
/// key beside the variant's (`serde_json` reads only a one-key object).
fn external_instances() -> [Value; 5] {
    [
        json!({"S": {"a": 1}}),
        json!({"S": {"a": 1, "x": 1}}),
        json!({"S": {"a": 1}, "x": 1}),
        json!({"N": {"a": 1, "x": 1}}),
        json!({"S": {"a": "s"}}),
    ]
}

#[test]
fn an_externally_tagged_enum_agrees_with_serde() {
    let instances: [Value; 5] = external_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<External>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<External>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_deny_unknown_fields_externally_tagged_enum_agrees_with_serde() {
    let instances: [Value; 5] = external_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<ExternalDenying>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<ExternalDenying>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum Untagged {
    S { a: u8 },
    N(Denying),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged, deny_unknown_fields)]
#[expect(dead_code)]
enum UntaggedDenying {
    S { a: u8 },
    N(Open),
}

/// Instances of an untagged enum of a struct variant reading `a` and a newtype variant.
fn untagged_instances() -> [Value; 6] {
    [
        json!({"a": 1}),
        json!({"a": 1, "x": 1}),
        json!({"b": 1}),
        json!({"b": 1, "x": 1}),
        json!({"a": "s"}),
        json!({}),
    ]
}

#[test]
fn an_untagged_enum_agrees_with_serde() {
    let instances: [Value; 6] = untagged_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<Untagged>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<Untagged>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_deny_unknown_fields_untagged_enum_agrees_with_serde() {
    let instances: [Value; 6] = untagged_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<UntaggedDenying>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<UntaggedDenying>(&instances);
    assert_eq!(expected, actual);
}

/// A parent flattening [`Internal`] beside its own `p`.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningInternal {
    p: u8,
    #[serde(flatten)]
    internal: Internal,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DenyingFlatteningInternal {
    p: u8,
    #[serde(flatten)]
    internal: InternalDenying,
}

/// [`internal_instances`] beside the parent's `p`.
fn flattening_internal_instances() -> Vec<Value> {
    internal_instances()
        .into_iter()
        .map(|mut instance: Value| {
            instance["p"] = json!(1);
            instance
        })
        .collect()
}

#[test]
fn a_flattened_internally_tagged_enum_agrees_with_serde() {
    let instances: Vec<Value> = flattening_internal_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<FlatteningInternal>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<FlatteningInternal>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_deny_unknown_fields_parent_flattening_an_internally_tagged_enum_agrees_with_serde() {
    let instances: Vec<Value> = flattening_internal_instances();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<DenyingFlatteningInternal>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<DenyingFlatteningInternal>(&instances);
    assert_eq!(expected, actual);
}

/// A parent flattening [`Untagged`] beside its own `p`.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningUntagged {
    p: u8,
    #[serde(flatten)]
    untagged: Untagged,
}

#[test]
fn a_flattened_untagged_enum_agrees_with_serde() {
    let instances: Vec<Value> = untagged_instances()
        .into_iter()
        .map(|mut instance: Value| {
            instance["p"] = json!(1);
            instance
        })
        .collect();
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<FlatteningUntagged>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<FlatteningUntagged>(&instances);
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum Kind {
    A(u8),
    B(String),
}

/// A parent flattening the externally tagged [`Kind`] beside its own `p`.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningKind {
    p: u8,
    #[serde(flatten)]
    kind: Kind,
}

#[test]
fn a_flattened_externally_tagged_enum_agrees_with_serde_on_one_variant_key() {
    let instances: [Value; 5] = [
        json!({"p": 1, "A": 1}),
        json!({"p": 1, "A": 1, "x": 1}),
        json!({"p": 1, "B": "s", "x": 1}),
        json!({"p": 1, "A": "s"}),
        json!({"p": 1}),
    ];
    let expected: Vec<[Vec<bool>; 2]> = serde_verdicts::<FlatteningKind>(&instances);
    let actual: Vec<[Vec<bool>; 2]> = schema_verdicts::<FlatteningKind>(&instances);
    assert_eq!(expected, actual);
}

/// Every order of `instance`'s top-level keys, as JSON text (its values as `serde_json` writes them,
/// so nested objects keep their own key order).
fn every_key_order(instance: &Value) -> Vec<String> {
    let entries: Vec<(&String, &Value)> = instance.as_object().expect("object").iter().collect();
    let mut order: Vec<usize> = (0..entries.len()).collect();
    let mut texts: Vec<String> = Vec::new();
    loop {
        let members: Vec<String> = order
            .iter()
            .map(|&index: &usize| {
                let (key, value): (&String, &Value) = entries[index];
                format!("{}:{value}", Value::String(key.clone()))
            })
            .collect();
        texts.push(format!("{{{}}}", members.join(",")));
        // The next permutation in lexicographic order, until the last.
        let Some(pivot) = (1..order.len())
            .rev()
            .find(|&at: &usize| order[at - 1] < order[at])
        else {
            return texts;
        };
        let swap: usize = (pivot..order.len())
            .rev()
            .find(|&at: &usize| order[at] > order[pivot - 1])
            .expect("a larger index after the pivot");
        order.swap(pivot - 1, swap);
        order[pivot..].reverse();
    }
}

/// The targets with `unevaluatedProperties`, which a `deny_unknown_fields` parent flattening an
/// externally tagged enum needs (the older drafts report it as unrepresentable).
const UNEVALUATED_TARGETS: [TargetDialect; 3] = [
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

/// For each of `targets`, the verdicts serde gives `T` from the text of each instance in every
/// order of its keys, once for the model and once for the document.
fn serde_verdicts_in_every_order<T: for<'de> Deserialize<'de>>(
    targets: &[TargetDialect],
    instances: &[Value],
) -> Vec<[Vec<BTreeSet<bool>>; 2]> {
    let verdicts: Vec<BTreeSet<bool>> = instances
        .iter()
        .map(|instance: &Value| {
            every_key_order(instance)
                .iter()
                .map(|text: &String| serde_json::from_str::<T>(text).is_ok())
                .collect()
        })
        .collect();
    vec![[verdicts.clone(), verdicts]; targets.len()]
}

/// For each of `targets`, whether the model and then the document of `T` accept each instance,
/// each verdict alone in a set, to compare with [`serde_verdicts_in_every_order`].
fn schema_verdict_sets<T: ToJsonSchema>(
    targets: &[TargetDialect],
    instances: &[Value],
) -> Vec<[Vec<BTreeSet<bool>>; 2]> {
    targets
        .iter()
        .map(|&target: &TargetDialect| {
            let generated: GeneratedSchema = generated::<T>(target);
            let model: Schema = Schema::from(generated.schema().clone());
            let text: String = generated.to_value().to_string();
            let document: Schema = Schema::try_from(text.as_str()).expect("parse");
            [&model, &document].map(|schema: &Schema| {
                accepts(schema, instances)
                    .into_iter()
                    .map(|verdict: bool| BTreeSet::from([verdict]))
                    .collect()
            })
        })
        .collect()
}

/// An externally tagged enum with a newtype, an aliased, a unit and a struct variant.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum Variants {
    A(u8),
    #[serde(alias = "b")]
    B(String),
    C,
    D {
        q: u8,
    },
}

/// A parent flattening [`Variants`] beside its own `p`.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningVariants {
    p: u8,
    #[serde(flatten)]
    variants: Variants,
}

/// [`FlatteningVariants`], `deny_unknown_fields`.
#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DenyingFlatteningVariants {
    p: u8,
    #[serde(flatten)]
    variants: Variants,
}

/// A parent flattening an `Option` of [`Variants`] beside its own `p`.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningOptionalVariants {
    p: u8,
    #[serde(flatten)]
    variants: Option<Variants>,
}

/// A parent whose own field takes the key `A` before the flattened [`Variants`] sees it.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TakingVariantA {
    #[serde(rename = "A")]
    a: u8,
    #[serde(flatten)]
    variants: Variants,
}

/// A parent flattening [`FlatteningVariants`], which flattens [`Variants`] in turn.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningFlatteningVariants {
    r: u8,
    #[serde(flatten)]
    inner: FlatteningVariants,
}

/// An internally tagged enum whose newtype variant holds [`Variants`]: serde reads the payload
/// from the object less the tag, which must then hold exactly one key.
#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum HoldingVariants {
    V(Variants),
}

/// Objects holding `p` and two or more variant keys (or none) on which serde gives the same
/// verdict in every key order: every variant key valid, a name beside its alias, every variant
/// key invalid, beside an unknown key, and none.
fn order_free_variant_instances() -> Vec<Value> {
    vec![
        json!({"p": 1, "A": 1, "B": "s"}),
        json!({"p": 1, "B": "s", "b": "t"}),
        json!({"p": 1, "A": 1, "C": null, "D": {"q": 1}}),
        json!({"p": 1, "A": "s", "B": 1}),
        json!({"p": 1, "C": 1, "D": {}}),
        json!({"p": 1, "A": 1, "B": "s", "x": 1}),
        json!({"p": 1, "C": null}),
        json!({"p": 1, "x": 1}),
    ]
}

/// Objects holding `p` and two variant keys, one valid and one not, on which serde's verdict
/// depends on which key comes first.
fn order_bound_variant_instances() -> Vec<Value> {
    vec![
        json!({"p": 1, "A": 1, "B": 1}),
        json!({"p": 1, "C": null, "D": {"q": "s"}}),
        json!({"p": 1, "B": "s", "b": 1}),
    ]
}

#[test]
fn a_flattened_externally_tagged_enum_agrees_with_serde_on_two_variant_keys_in_every_order() {
    let instances: Vec<Value> = order_free_variant_instances();
    let expected: Vec<[Vec<BTreeSet<bool>>; 2]> =
        serde_verdicts_in_every_order::<FlatteningVariants>(&EVERY_TARGET, &instances);
    let actual: Vec<[Vec<BTreeSet<bool>>; 2]> =
        schema_verdict_sets::<FlatteningVariants>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_externally_tagged_enum_accepts_two_valid_variant_keys() {
    let expected: bool = true;
    let actual: bool = schema_verdicts::<FlatteningVariants>(&[json!({"p": 1, "A": 1, "B": "s"})])
        .into_iter()
        .flatten()
        .flatten()
        .all(|accepted: bool| accepted);
    assert_eq!(expected, actual);
}

#[test]
fn a_deny_unknown_fields_parent_flattening_an_externally_tagged_enum_rejects_two_valid_variant_keys()
 {
    let expected: bool = false;
    let actual: bool = UNEVALUATED_TARGETS
        .into_iter()
        .map(generated::<DenyingFlatteningVariants>)
        .map(|generated: GeneratedSchema| Schema::from(generated.schema().clone()))
        .any(|schema: Schema| accepts(&schema, &[json!({"p": 1, "A": 1, "B": "s"})])[0]);
    assert_eq!(expected, actual);
}

/// serde reads the first variant key in key order and ignores the rest, so it accepts these in
/// some orders only. A schema cannot see key order: it rejects them.
#[test]
fn a_flattened_externally_tagged_enum_rejects_two_variant_keys_that_serde_reads_in_some_orders() {
    let instances: Vec<Value> = order_bound_variant_instances();
    let expected: (Vec<BTreeSet<bool>>, bool) =
        (vec![BTreeSet::from([false, true]); instances.len()], false);
    let actual: (Vec<BTreeSet<bool>>, bool) = (
        serde_verdicts_in_every_order::<FlatteningVariants>(&EVERY_TARGET, &instances)[0][0]
            .clone(),
        schema_verdicts::<FlatteningVariants>(&instances)
            .into_iter()
            .flatten()
            .flatten()
            .any(|accepted: bool| accepted),
    );
    assert_eq!(expected, actual);
}

#[test]
fn a_deny_unknown_fields_parent_flattening_an_externally_tagged_enum_agrees_with_serde_in_every_order()
 {
    let instances: Vec<Value> = order_free_variant_instances()
        .into_iter()
        .chain(order_bound_variant_instances())
        .collect();
    let expected: Vec<[Vec<BTreeSet<bool>>; 2]> = serde_verdicts_in_every_order::<
        DenyingFlatteningVariants,
    >(&UNEVALUATED_TARGETS, &instances);
    let actual: Vec<[Vec<BTreeSet<bool>>; 2]> =
        schema_verdict_sets::<DenyingFlatteningVariants>(&UNEVALUATED_TARGETS, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_optional_externally_tagged_enum_agrees_with_serde_in_every_order() {
    let instances: Vec<Value> = order_free_variant_instances()
        .into_iter()
        .chain(order_bound_variant_instances())
        .collect();
    let expected: Vec<[Vec<BTreeSet<bool>>; 2]> =
        serde_verdicts_in_every_order::<FlatteningOptionalVariants>(&EVERY_TARGET, &instances);
    let actual: Vec<[Vec<BTreeSet<bool>>; 2]> =
        schema_verdict_sets::<FlatteningOptionalVariants>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_externally_tagged_enum_ignores_a_variant_key_its_parent_takes_in_every_order() {
    let instances: Vec<Value> = vec![
        json!({"A": 1, "B": "s"}),
        json!({"A": 1, "B": "s", "C": null}),
        json!({"A": "s", "B": "s"}),
        json!({"A": 1, "B": 1, "C": 1}),
        json!({"A": 1}),
    ];
    let expected: Vec<[Vec<BTreeSet<bool>>; 2]> =
        serde_verdicts_in_every_order::<TakingVariantA>(&EVERY_TARGET, &instances);
    let actual: Vec<[Vec<BTreeSet<bool>>; 2]> =
        schema_verdict_sets::<TakingVariantA>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn an_externally_tagged_enum_flattened_in_a_flattened_struct_agrees_with_serde_in_every_order() {
    let instances: Vec<Value> = order_free_variant_instances()
        .into_iter()
        .map(|mut instance: Value| {
            instance["r"] = json!(1);
            instance
        })
        .collect();
    let expected: Vec<[Vec<BTreeSet<bool>>; 2]> =
        serde_verdicts_in_every_order::<FlatteningFlatteningVariants>(&EVERY_TARGET, &instances);
    let actual: Vec<[Vec<BTreeSet<bool>>; 2]> =
        schema_verdict_sets::<FlatteningFlatteningVariants>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn an_externally_tagged_internally_tagged_payload_agrees_with_serde_in_every_order() {
    let instances: Vec<Value> = vec![
        json!({"t": "V", "A": 1}),
        json!({"t": "V", "C": null}),
        json!({"t": "V", "A": 1, "B": "s"}),
        json!({"t": "V", "B": "s", "b": "t"}),
        json!({"t": "V", "A": 1, "x": 1}),
        json!({"t": "V"}),
    ];
    let expected: Vec<[Vec<BTreeSet<bool>>; 2]> =
        serde_verdicts_in_every_order::<HoldingVariants>(&EVERY_TARGET, &instances);
    let actual: Vec<[Vec<BTreeSet<bool>>; 2]> =
        schema_verdict_sets::<HoldingVariants>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

// A parent's keys reach no closure of a flattened type that ignores unknown keys.

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsFlattened {
    a: Vec<HoldsFlattened>,
    b: Vec<FlattensHolder>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensHolder {
    x: u8,
    #[serde(flatten)]
    u: HolderOrQ,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum HolderOrQ {
    V(HoldsFlattened),
    W { q: u8 },
}

#[test]
fn a_flattened_untagged_payload_that_is_the_type_being_generated_allows_the_parents_keys() {
    let instance: Value = json!({"a": [], "b": [{"x": 1, "a": [], "b": []}]});
    let schema: Schema = Schema::from(HoldsFlattened::json_schema().expect("schema"));
    let expected: bool = HoldsFlattened::deserialize(&instance).is_ok();
    let actual: bool = json_schema_rs::validate(&schema, &instance).is_ok();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AnyKeys {
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum AnyKeysOrQ {
    A(AnyKeys),
    B { q: u8 },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensAnyKeys {
    #[serde(flatten)]
    u: AnyKeysOrQ,
}

#[test]
fn a_flattened_payload_with_a_map_of_any_value_reads_any_key() {
    let instance: Value = json!({"x": 1});
    let schema: Schema = Schema::from(FlattensAnyKeys::json_schema().expect("schema"));
    let expected: bool = FlattensAnyKeys::deserialize(&instance).is_ok();
    let actual: bool = json_schema_rs::validate(&schema, &instance).is_ok();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsEntries {
    entries: Vec<FlattensHoldsEntries>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensHoldsEntries {
    name: String,
    #[serde(flatten)]
    folder: Box<HoldsEntries>,
}

#[test]
fn a_flattened_struct_that_is_the_type_being_generated_allows_the_parents_keys() {
    let instance: Value = json!({"entries": [{"name": "a", "entries": []}]});
    let schema: Schema = Schema::from(HoldsEntries::json_schema().expect("schema"));
    let expected: bool = HoldsEntries::deserialize(&instance).is_ok();
    let actual: bool = json_schema_rs::validate(&schema, &instance).is_ok();
    assert_eq!(expected, actual);
}
