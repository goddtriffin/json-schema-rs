//! Integration test: the keys a flattened `Option` struct leaves in serde's buffer when it fails.
//! serde takes each of the struct's keys out of the buffer as it reads it and stops at the
//! first value it rejects, so that key and the ones before it are gone, whatever the outcome,
//! and the ones after it stay for a `deny_unknown_fields` parent or a later flattened field to
//! judge. The agreement tests run each instance through serde (from its text, in every order
//! of its keys, accepted when every order reads) and through the derived schema, on every
//! target the validator reads, for the model (`schema()`) and the document (`to_value()`), with
//! `inline_subschemas` off and on, and check that every `$ref` resolves.

use json_schema_rs::{
    GeneratedSchema, Registry, ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect,
    ToJsonSchema,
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

/// The document `T` generates for `target`.
fn generated<T: ToJsonSchema>(target: TargetDialect, inline_subschemas: bool) -> GeneratedSchema {
    SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(target),
        inline_subschemas,
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<T>()
    .expect("schema")
}

/// Every order of `instance`'s keys, as JSON text (its values as `serde_json` writes them).
fn every_key_order(instance: &Value) -> Vec<String> {
    let Some(object) = instance.as_object() else {
        return vec![instance.to_string()];
    };
    let entries: Vec<(&String, &Value)> = object.iter().collect();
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

/// Whether serde reads each instance into `T` in every order of its keys.
fn serde_verdicts<T: for<'de> Deserialize<'de>>(instances: &[Value]) -> Vec<bool> {
    instances
        .iter()
        .map(|instance: &Value| {
            every_key_order(instance)
                .iter()
                .all(|text: &String| serde_json::from_str::<T>(text).is_ok())
        })
        .collect()
}

/// For `inline_subschemas` off and on, each target's model and document: whether the registry
/// resolves every ref, then whether each instance is accepted.
fn schema_verdicts<T: ToJsonSchema>(instances: &[Value]) -> Vec<[Result<Vec<bool>, String>; 2]> {
    let mut verdicts: Vec<[Result<Vec<bool>, String>; 2]> = Vec::new();
    for inline_subschemas in [false, true] {
        for target in EVERY_TARGET {
            let generated: GeneratedSchema = generated::<T>(target, inline_subschemas);
            let model: Schema = Schema::from(generated.schema().clone());
            let text: String = generated.to_value().to_string();
            let document: Schema = Schema::try_from(text.as_str()).expect("parse");
            verdicts.push([&model, &document].map(|schema: &Schema| {
                Registry::new(schema).map_err(|errors| format!("{:?}", errors.into_vec()))?;
                Ok(instances
                    .iter()
                    .map(|instance: &Value| json_schema_rs::validate(schema, instance).is_ok())
                    .collect())
            }));
        }
    }
    verdicts
}

/// Whether the schema of `T` accepts exactly the instances serde reads in every key order, with
/// every ref resolved, on every target, model and document, `inline_subschemas` off and on, and
/// in the `OpenAPI` 3.0 model.
fn assert_agrees<T: for<'de> Deserialize<'de> + ToJsonSchema>(instances: &[Value]) {
    assert_schema_accepts::<T>(&serde_verdicts::<T>(instances), instances);
}

/// Whether the schema of `T` (as [`assert_agrees`] runs it) gives `verdicts` on `instances`.
fn assert_schema_accepts<T: ToJsonSchema>(verdicts: &[bool], instances: &[Value]) {
    let expected: Vec<[Result<Vec<bool>, String>; 2]> =
        vec![[Ok(verdicts.to_vec()), Ok(verdicts.to_vec())]; 2 * EVERY_TARGET.len()];
    let actual: Vec<[Result<Vec<bool>, String>; 2]> = schema_verdicts::<T>(instances);
    assert_eq!(expected, actual);
    let openapi_30: Schema = Schema::from(
        generated::<T>(TargetDialect::OpenApi30, false)
            .schema()
            .clone(),
    );
    let actual: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(&openapi_30, instance).is_ok())
        .collect();
    assert_eq!(verdicts.to_vec(), actual);
}

/// The 2020-12 document of `T`, without `$schema` and the description its doc comment gives.
fn document<T: ToJsonSchema>() -> Value {
    let mut document: Value = generated::<T>(TargetDialect::Draft202012, false).to_value();
    let object: &mut serde_json::Map<String, Value> = document.as_object_mut().expect("an object");
    object.remove("$schema");
    object.remove("description");
    document
}

/// `{"type": "integer", "minimum": 0, "maximum": 255}`, a `u8`'s schema.
fn byte() -> Value {
    json!({"type": "integer", "minimum": 0, "maximum": 255})
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ReadsB {
    #[serde(rename = "B")]
    b: String,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum AOrB {
    A(u8),
    B(String),
}

/// An `Option` struct reading one of the enum's variant keys, before the enum.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HidesVariantKey {
    #[serde(flatten)]
    s: Option<ReadsB>,
    #[serde(flatten)]
    v: AOrB,
}

#[test]
fn an_option_struct_failing_on_an_enum_variant_key_still_hides_it_from_the_enum() {
    let instances: Vec<Value> = vec![
        json!({"A": 1, "B": 1}),
        json!({"A": 1, "B": "x"}),
        json!({"A": 1}),
        json!({"A": "x", "B": 1}),
        json!({"A": "x", "B": "x"}),
        json!({"B": 1}),
        json!({"B": "x"}),
        json!({}),
    ];
    let expected: Vec<bool> = vec![true, true, true, false, false, false, false, false];
    assert_eq!(expected, serde_verdicts::<HidesVariantKey>(&instances));
    assert_agrees::<HidesVariantKey>(&instances);
}

#[test]
fn an_option_struct_of_one_key_constrains_nothing_beside_a_later_reader_of_it() {
    let expected: Value = json!({
        "type": "object",
        "properties": {"B": true},
        "allOf": [{
            "type": "object",
            "properties": {"A": byte()},
            "anyOf": [{"required": ["A"]}, {"required": ["B"], "allOf": [{"not": {}}]}],
        }],
    });
    assert_eq!(expected, document::<HidesVariantKey>());
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ReadsC {
    c: u8,
}

/// A closed parent of an `Option` struct of one key.
#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct ClosedOverOneKey {
    x: Option<u8>,
    #[serde(flatten)]
    s: Option<ReadsC>,
}

#[test]
fn a_closed_parent_accepts_any_value_of_an_option_struct_of_one_key() {
    let instances: Vec<Value> = vec![
        json!({"c": "x"}),
        json!({"c": 1}),
        json!({"c": "x", "x": 1}),
        json!({"c": "x", "x": "y"}),
        json!({"c": "x", "q": 1}),
        json!({}),
    ];
    let expected: Vec<bool> = vec![true, true, true, false, false, true];
    assert_eq!(expected, serde_verdicts::<ClosedOverOneKey>(&instances));
    assert_agrees::<ClosedOverOneKey>(&instances);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ReadsAC {
    a: u8,
    c: u8,
}

/// A closed parent of an `Option` struct of two keys: one rejected key alone is taken, but beside
/// another it may leave that one behind.
#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct ClosedOverTwoKeys {
    x: Option<u8>,
    #[serde(flatten)]
    s: Option<ReadsAC>,
}

#[test]
fn a_closed_parent_rejects_a_key_an_option_struct_may_leave_behind() {
    let instances: Vec<Value> = vec![
        json!({"a": "x"}),
        json!({"c": "y", "x": 2}),
        json!({"a": 1}),
        json!({"a": 1, "c": 1}),
        json!({"a": 1, "c": "x"}),
        json!({"a": "x", "c": 1}),
        json!({"a": "x", "c": "y"}),
        json!({"a": 1, "c": 1, "x": "y"}),
        json!({"a": "x", "q": 1}),
    ];
    let expected: Vec<bool> = vec![true, true, true, true, false, false, false, false, false];
    assert_eq!(expected, serde_verdicts::<ClosedOverTwoKeys>(&instances));
    assert_agrees::<ClosedOverTwoKeys>(&instances);
}

#[test]
fn a_closed_parent_checks_that_the_option_struct_leaves_no_key() {
    let each: Value = json!([{"required": ["a"]}, {"required": ["c"]}]);
    let expected: Value = json!({
        "type": "object",
        "properties": {"a": true, "c": true, "x": byte()},
        "additionalProperties": false,
        "allOf": [{
            "anyOf": [
                {"not": {"anyOf": each}},
                {"anyOf": [{"properties": {"a": byte(), "c": byte()}}, {"oneOf": each}]},
            ],
        }],
    });
    assert_eq!(expected, document::<ClosedOverTwoKeys>());
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum AOrZ {
    #[serde(rename = "a")]
    A(u8),
    #[serde(rename = "z")]
    Z(u8),
}

/// An `Option` struct of two keys, one of which a later enum reads.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct SharesOneKey {
    #[serde(flatten)]
    s: Option<ReadsAC>,
    #[serde(flatten)]
    e: AOrZ,
}

#[test]
fn an_option_struct_may_fail_on_any_key_that_leaves_no_shared_key_behind() {
    let instances: Vec<Value> = vec![
        json!({"a": "x", "c": 1, "z": 1}),
        json!({"a": "x", "z": 1}),
        json!({"c": "x", "z": 1}),
        json!({"a": 1, "c": 1, "z": 1}),
        json!({"a": 1, "c": 1}),
        json!({"a": "x", "c": 1}),
        json!({"a": 1, "c": "x"}),
        json!({"a": "x", "c": "y", "z": 1}),
    ];
    let expected: Vec<bool> = vec![true, true, true, true, false, false, false, false];
    assert_eq!(expected, serde_verdicts::<SharesOneKey>(&instances));
    assert_agrees::<SharesOneKey>(&instances);
}

/// When a later reader would read a key the `Option` struct leaves behind, the schema rejects the
/// object, though serde reads it in every order (DESIGN.md, *Flattened fields*).
#[test]
fn a_key_a_later_reader_would_read_as_a_leftover_is_still_rejected() {
    let instances: Vec<Value> = vec![json!({"a": 1, "c": "x", "z": 1})];
    assert_eq!(vec![true], serde_verdicts::<SharesOneKey>(&instances));
    assert_schema_accepts::<SharesOneKey>(&[false], &instances);
}

/// An `Option` struct of two keys before a map, which reads every key left.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct BeforeAMap {
    #[serde(flatten)]
    s: Option<ReadsAC>,
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
}

#[test]
fn an_option_struct_before_a_map_may_fail_on_its_only_key() {
    let instances: Vec<Value> = vec![
        json!({"a": "x"}),
        json!({"c": "x", "q": 1}),
        json!({"a": 1, "c": 1, "q": 1}),
        json!({"a": "x", "c": "y"}),
        json!({"a": "x", "q": "y"}),
    ];
    let expected: Vec<bool> = vec![true, true, true, false, false];
    assert_eq!(expected, serde_verdicts::<BeforeAMap>(&instances));
    assert_agrees::<BeforeAMap>(&instances);
}

#[test]
fn a_key_a_later_map_would_read_as_a_leftover_is_still_rejected() {
    let instances: Vec<Value> = vec![json!({"a": "x", "c": 1}), json!({"a": 300, "c": 1})];
    assert_eq!(vec![true, true], serde_verdicts::<BeforeAMap>(&instances));
    assert_schema_accepts::<BeforeAMap>(&[false, false], &instances);
}

/// A closed struct with an `Option` struct of two keys, merged into a parent.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MergesClosed {
    #[serde(flatten)]
    q: ClosedOverTwoKeys,
}

/// [`MergesClosed`] with a key of its own the merged struct then never sees.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TakesAFirst {
    a: Option<String>,
    #[serde(flatten)]
    q: ClosedOverTwoKeys,
}

/// [`MergesClosed`] through an `Option`.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MergesClosedOption {
    #[serde(flatten)]
    q: Option<ClosedOverTwoKeys>,
    w: Option<u8>,
}

#[test]
fn the_check_moves_up_with_the_struct_that_holds_it() {
    let instances: Vec<Value> = vec![
        json!({"a": "x"}),
        json!({"a": 1, "c": 1, "x": 1}),
        json!({"a": 1, "c": "x"}),
        json!({"a": "x", "c": "y"}),
        json!({"a": 1, "c": 1, "q": 1}),
    ];
    let expected: Vec<bool> = vec![true, true, false, false, false];
    assert_eq!(expected, serde_verdicts::<MergesClosed>(&instances));
    assert_agrees::<MergesClosed>(&instances);
}

#[test]
fn the_moved_check_ignores_a_key_the_outer_parent_takes() {
    let instances: Vec<Value> = vec![
        json!({"a": "x", "c": "y"}),
        json!({"a": "x", "c": 1}),
        json!({"c": "y"}),
        json!({"a": 1, "c": "x"}),
        json!({"c": "y", "q": 1}),
    ];
    let expected: Vec<bool> = vec![true, true, true, false, false];
    assert_eq!(expected, serde_verdicts::<TakesAFirst>(&instances));
    assert_agrees::<TakesAFirst>(&instances);
}

#[test]
fn an_option_drops_the_check_of_the_struct_it_holds() {
    let instances: Vec<Value> = vec![
        json!({"a": 1, "c": "y"}),
        json!({"a": "x", "c": "y", "w": 1}),
        json!({"a": 1, "c": 1, "w": 2}),
        json!({"a": 1, "w": "x"}),
    ];
    let expected: Vec<bool> = vec![true, true, true, false];
    assert_eq!(expected, serde_verdicts::<MergesClosedOption>(&instances));
    assert_agrees::<MergesClosedOption>(&instances);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Leaf {
    n: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ReadsLeaves {
    l: Leaf,
    m: Leaf,
}

/// A closed parent of an `Option` struct whose fields are named types: the check refers to them.
#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct ClosedOverLeaves {
    #[serde(flatten)]
    s: Option<ReadsLeaves>,
}

#[test]
fn the_check_refers_to_the_named_types_of_the_option_struct() {
    let instances: Vec<Value> = vec![
        json!({"l": {"n": 1}, "m": {"n": 2}}),
        json!({"l": {"n": "x"}}),
        json!({"l": {"n": "x"}, "m": {"n": 2}}),
        json!({"l": 1, "m": 2}),
        json!({}),
    ];
    let expected: Vec<bool> = vec![true, true, false, false, true];
    assert_eq!(expected, serde_verdicts::<ClosedOverLeaves>(&instances));
    assert_agrees::<ClosedOverLeaves>(&instances);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AliasedAB {
    #[serde(alias = "y")]
    a: u8,
    b: u8,
}

/// A closed parent of an `Option` struct with an aliased field: serde takes the second name it
/// finds, then fails on it as a duplicate field, leaving the keys after it.
#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct ClosedOverAliased {
    x: Option<u8>,
    #[serde(flatten)]
    s: Option<AliasedAB>,
}

#[test]
fn a_closed_parent_rejects_a_key_both_names_of_an_aliased_field_may_leave_behind() {
    let instances: Vec<Value> = vec![
        json!({"a": 1, "y": 1}),
        json!({"a": "x", "y": 1}),
        json!({"a": "x", "y": "z"}),
        json!({"a": 1, "y": 1, "x": 1}),
        json!({"a": 1, "b": 1}),
        json!({"y": 1, "b": 1}),
        json!({"y": "x"}),
        json!({"a": 1, "y": 1, "b": 1}),
        json!({"a": 1, "y": 1, "b": "x"}),
        json!({"a": "x", "y": 1, "b": 1}),
        json!({"a": 1, "y": 1, "q": 1}),
    ];
    let expected: Vec<bool> = vec![
        true, false, false, true, true, true, true, false, false, false, false,
    ];
    assert_eq!(expected, serde_verdicts::<ClosedOverAliased>(&instances));
    assert_agrees::<ClosedOverAliased>(&instances);
}

#[test]
fn the_check_forbids_both_names_of_an_aliased_field_beside_a_third_key() {
    let each: Value = json!([{"required": ["a"]}, {"required": ["y"]}, {"required": ["b"]}]);
    let expected: Value = json!({
        "type": "object",
        "properties": {"a": true, "b": true, "x": byte(), "y": true},
        "additionalProperties": false,
        "allOf": [{
            "anyOf": [
                {"not": {"anyOf": each}},
                {
                    "anyOf": [
                        {"properties": {"a": byte(), "y": byte(), "b": byte()}},
                        {"oneOf": each},
                    ],
                    "not": {"required": ["a", "y", "b"]},
                },
            ],
        }],
    });
    assert_eq!(expected, document::<ClosedOverAliased>());
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ThreeNames {
    #[serde(alias = "y", alias = "z")]
    a: Option<u8>,
}

/// A closed parent of an `Option` struct whose only field has three names: two of them leave the
/// third behind in some order.
#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct ClosedOverThreeNames {
    #[serde(flatten)]
    s: Option<ThreeNames>,
}

#[test]
fn a_closed_parent_rejects_three_names_of_one_field() {
    let instances: Vec<Value> = vec![
        json!({"a": 1, "y": 1}),
        json!({"a": "x", "z": 1}),
        json!({"y": 1, "z": 2}),
        json!({"a": "x"}),
        json!({"a": 1, "y": 1, "z": 1}),
        json!({"a": 1, "y": 1, "q": 1}),
    ];
    let expected: Vec<bool> = vec![true, false, true, true, false, false];
    assert_eq!(expected, serde_verdicts::<ClosedOverThreeNames>(&instances));
    assert_agrees::<ClosedOverThreeNames>(&instances);
}

#[test]
fn three_names_of_one_field_make_one_set() {
    let each: Value = json!([{"required": ["a"]}, {"required": ["y"]}, {"required": ["z"]}]);
    let expected: Value = json!({
        "type": "object",
        "properties": {"a": true, "y": true, "z": true},
        "additionalProperties": false,
        "allOf": [{
            "anyOf": [
                {"not": {"anyOf": each}},
                {
                    "anyOf": [
                        {"properties": {"a": byte(), "y": byte(), "z": byte()}},
                        {"oneOf": each},
                    ],
                    "not": {"required": ["a", "y", "z"]},
                },
            ],
        }],
    });
    assert_eq!(expected, document::<ClosedOverThreeNames>());
}

/// [`ClosedOverAliased`] whose parent reads `y` itself, so the `Option` struct never sees it.
#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct TakesTheAlias {
    y: Option<String>,
    #[serde(flatten)]
    s: Option<AliasedAB>,
}

#[test]
fn an_alias_the_parent_takes_is_no_duplicate() {
    let instances: Vec<Value> = vec![
        json!({"a": 1, "y": "x", "b": 1}),
        json!({"a": 1, "y": "x"}),
        json!({"a": "x", "y": "x", "b": "y"}),
        json!({"a": 1, "y": 1, "b": 1}),
    ];
    let expected: Vec<bool> = vec![true, true, false, false];
    assert_eq!(expected, serde_verdicts::<TakesTheAlias>(&instances));
    assert_agrees::<TakesTheAlias>(&instances);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum BOrZ {
    #[serde(rename = "b")]
    B(u8),
    #[serde(rename = "z")]
    Z(u8),
}

/// An `Option` struct with an aliased field before an enum reading one of its keys.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AliasedSharesOneKey {
    #[serde(flatten)]
    s: Option<AliasedAB>,
    #[serde(flatten)]
    e: BOrZ,
}

#[test]
fn both_names_of_an_aliased_field_may_leave_a_shared_key_behind() {
    let instances: Vec<Value> = vec![
        json!({"a": 1, "y": 1, "z": 1}),
        json!({"a": 1, "b": 1, "z": 1}),
        json!({"a": 1, "y": 1, "b": "x", "z": 1}),
        json!({"a": 1, "y": 1, "b": 1}),
    ];
    let expected: Vec<bool> = vec![true, true, false, false];
    assert_eq!(expected, serde_verdicts::<AliasedSharesOneKey>(&instances));
    assert_agrees::<AliasedSharesOneKey>(&instances);
}

/// When the later enum would read the key both names leave behind, the schema rejects the object,
/// though serde reads it in every order (DESIGN.md, *Flattened fields*).
#[test]
fn a_key_both_names_leave_for_a_later_reader_is_still_rejected() {
    let instances: Vec<Value> = vec![json!({"a": 1, "y": 1, "b": 1, "z": 1})];
    assert_eq!(
        vec![true],
        serde_verdicts::<AliasedSharesOneKey>(&instances)
    );
    assert_schema_accepts::<AliasedSharesOneKey>(&[false], &instances);
}

/// [`ClosedOverAliased`], merged into a parent.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MergesClosedAliased {
    #[serde(flatten)]
    q: ClosedOverAliased,
}

/// [`ClosedOverAliased`] beside a key of its own that the merged struct then never sees.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TakesYFirst {
    y: Option<String>,
    #[serde(flatten)]
    q: ClosedOverAliased,
}

#[test]
fn the_duplicate_check_moves_up_and_ignores_a_name_the_outer_parent_takes() {
    let instances: Vec<Value> = vec![
        json!({"a": 1, "y": 1}),
        json!({"a": 1, "y": "x", "b": 1}),
        json!({"a": 1, "y": 1, "b": 1}),
        json!({"a": 1, "b": 1, "x": "y"}),
    ];
    assert_eq!(
        vec![true, false, false, false],
        serde_verdicts::<MergesClosedAliased>(&instances)
    );
    assert_agrees::<MergesClosedAliased>(&instances);
    assert_eq!(
        vec![false, true, false, false],
        serde_verdicts::<TakesYFirst>(&instances)
    );
    assert_agrees::<TakesYFirst>(&instances);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AliasedAny {
    #[serde(alias = "y")]
    a: Value,
    b: Value,
}

/// A closed parent of an `Option` struct whose fields take any value: only both names of the
/// aliased field beside another key can leave it behind.
#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct ClosedOverAliasedAny {
    #[serde(flatten)]
    s: Option<AliasedAny>,
}

#[test]
fn only_both_names_beside_another_key_leave_a_key_of_an_untyped_struct() {
    let instances: Vec<Value> = vec![
        json!({"a": 1, "y": "x"}),
        json!({"a": null, "b": [1]}),
        json!({"y": {}}),
        json!({"a": 1, "y": 1, "b": 1}),
        json!({"a": 1, "q": 1}),
    ];
    let expected: Vec<bool> = vec![true, true, true, false, false];
    assert_eq!(expected, serde_verdicts::<ClosedOverAliasedAny>(&instances));
    assert_agrees::<ClosedOverAliasedAny>(&instances);
}

#[test]
fn an_untyped_struct_needs_only_the_duplicate_check() {
    let expected: Value = json!({
        "type": "object",
        "properties": {"a": true, "b": true, "y": true},
        "additionalProperties": false,
        "allOf": [{"not": {"required": ["a", "y", "b"]}}],
    });
    assert_eq!(expected, document::<ClosedOverAliasedAny>());
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FiveAliased {
    #[serde(alias = "a1", alias = "a2", alias = "a3")]
    a: u8,
    #[serde(alias = "b1", alias = "b2", alias = "b3")]
    b: u8,
    #[serde(alias = "c1", alias = "c2", alias = "c3")]
    c: u8,
    #[serde(alias = "d1", alias = "d2", alias = "d3")]
    d: u8,
    #[serde(alias = "e1", alias = "e2", alias = "e3")]
    e: u8,
}

/// A closed parent of an `Option` struct of five fields with three aliases each.
#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct ClosedOverFiveAliased {
    #[serde(flatten)]
    s: Option<FiveAliased>,
}

#[test]
fn many_aliased_fields_forbid_two_names_beside_any_judged_key() {
    let instances: Vec<Value> = vec![
        json!({"a": 1, "b": 1, "c": 1, "d": 1, "e": 1}),
        json!({"a1": 1, "b2": 1, "c3": 1, "d": 1, "e1": 1}),
        json!({"a": 1, "a1": 1}),
        json!({"a": 1, "a1": 1, "a2": 1}),
        json!({"a": 1, "a1": 1, "b": 1}),
        json!({"a2": 1, "a3": 1, "e3": "x"}),
        json!({"a": "x", "b1": 1}),
        json!({"a": "x", "b": "x"}),
        json!({"a": 1, "q": 1}),
    ];
    let expected: Vec<bool> = vec![true, true, true, false, false, false, false, false, false];
    assert_eq!(
        expected,
        serde_verdicts::<ClosedOverFiveAliased>(&instances)
    );
    assert_agrees::<ClosedOverFiveAliased>(&instances);
}

/// Each field's check grows with its pairs of names plus the judged keys outside it, not with
/// their product: 6 pairs, 16 keys and 4 sets of three names for each of the five fields, beside
/// the 40 sets of the rest of the check (540 sets and 16.8 KB as the product).
#[test]
fn the_duplicate_check_grows_with_pairs_plus_judged_keys() {
    let text: String = serde_json::to_string(&document::<ClosedOverFiveAliased>()).expect("text");
    assert_eq!(170, text.matches("\"required\"").count());
    assert!(
        (5_000..=5_500).contains(&text.len()),
        "{} bytes",
        text.len()
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FourNamesAB {
    #[serde(alias = "y", alias = "z", alias = "w")]
    a: u8,
    b: u8,
}

/// A closed parent of two `Option` structs, the later one taking the key the first one leaves.
#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct LaterOptionTakesTheLeftover {
    #[serde(flatten)]
    s: Option<AliasedAB>,
    #[serde(flatten)]
    t: Option<FourNamesAB>,
}

/// When a later flattened `Option` struct takes the key both names leave behind, the schema
/// still rejects the object under a closed parent, though serde reads it in every order
/// (DESIGN.md, *Flattened fields*).
#[test]
fn a_key_a_later_option_struct_takes_is_still_rejected() {
    let instances: Vec<Value> = vec![json!({"a": 1, "b": 1, "y": 1})];
    assert_eq!(
        vec![true],
        serde_verdicts::<LaterOptionTakesTheLeftover>(&instances)
    );
    assert_schema_accepts::<LaterOptionTakesTheLeftover>(&[false], &instances);
}
