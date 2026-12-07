//! Integration test: an internally tagged newtype variant whose payload is itself an enum refers to
//! one definition of that payload when several variants hold it, so nested enums grow the document
//! linearly. A payload held once is written in place. The agreement tests run the same instances
//! through serde and through the derived schema, on every target, for the model (`schema()`) and the
//! target document (`to_value()`) alike.

use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::{ToJsonSchema, json_schema_to_rust};
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// Every target, `OpenApi30` last: the only one without `$id`.
const EVERY_TARGET: [TargetDialect; 7] = [
    TargetDialect::Draft04,
    TargetDialect::Draft06,
    TargetDialect::Draft07,
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
    TargetDialect::OpenApi30,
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

/// Asserts that, on every target, the model and the document of `T` accept each instance exactly
/// when serde reads `T` from it, and that serde gives the expected verdict.
fn assert_agrees<T: ToJsonSchema + for<'de> Deserialize<'de>>(cases: &[(Value, bool)]) {
    assert_agrees_on::<T>(&EVERY_TARGET, cases);
}

/// [`assert_agrees`] on `targets` alone.
fn assert_agrees_on<T: ToJsonSchema + for<'de> Deserialize<'de>>(
    targets: &[TargetDialect],
    cases: &[(Value, bool)],
) {
    let expected: Vec<bool> = cases.iter().map(|(_, verdict)| *verdict).collect();
    let actual: Vec<bool> = cases
        .iter()
        .map(|(instance, _)| T::deserialize(instance).is_ok())
        .collect();
    assert_eq!(expected, actual, "serde");
    for &target in targets {
        for inline_subschemas in [false, true] {
            let generated: GeneratedSchema = generated::<T>(target, inline_subschemas);
            let document: String = generated.to_value().to_string();
            for schema in [
                Schema::from(generated.schema().clone()),
                Schema::try_from(document.as_str()).expect("parse"),
            ] {
                let actual: Vec<bool> = cases
                    .iter()
                    .map(|(instance, _)| json_schema_rs::validate(&schema, instance).is_ok())
                    .collect();
                assert_eq!(
                    expected, actual,
                    "{target:?} {inline_subschemas}: {document}"
                );
            }
        }
    }
}

/// The names of the definitions `T` generates on JSON Schema 2020-12.
fn definition_names<T: ToJsonSchema>() -> Vec<String> {
    let document: Value = generated::<T>(TargetDialect::Draft202012, false).to_value();
    let definitions: &Map<String, Value> = document["$defs"].as_object().expect("definitions");
    definitions.keys().cloned().collect()
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Leaf {
    v: bool,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "inner")]
#[expect(dead_code)]
enum Inner {
    A(Leaf),
    B(Leaf),
}

/// What [`Inner`] is as a payload.
fn inner_payload() -> Value {
    json!({
        "oneOf": [
            {
                "type": "object",
                "properties": {
                    "inner": {"type": "string", "const": "A"},
                    "v": {"type": "boolean"}
                },
                "required": ["inner", "v"]
            },
            {
                "type": "object",
                "properties": {
                    "inner": {"type": "string", "const": "B"},
                    "v": {"type": "boolean"}
                },
                "required": ["inner", "v"]
            }
        ]
    })
}

/// A variant of an enum tagged with `outer` that holds `payload`.
fn outer_variant(name: &str, payload: &Value) -> Value {
    json!({
        "type": "object",
        "properties": {"outer": {"type": "string", "const": name}},
        "required": ["outer"],
        "allOf": [payload]
    })
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "outer")]
#[expect(dead_code)]
enum HoldsOnce {
    A(Inner),
}

#[test]
fn a_payload_held_once_is_written_in_place() {
    let mut expected: Value = outer_variant("A", &inner_payload());
    expected["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    let actual: Value = generated::<HoldsOnce>(TargetDialect::Draft202012, false).to_value();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "outer")]
#[expect(dead_code)]
enum HoldsTwice {
    A(Inner),
    B(Inner),
}

#[test]
fn a_payload_held_twice_is_one_definition() {
    let reference: Value = json!({"$ref": "#/$defs/InnerFlattened"});
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {"InnerFlattened": inner_payload()},
        "oneOf": [outer_variant("A", &reference), outer_variant("B", &reference)]
    });
    let actual: Value = generated::<HoldsTwice>(TargetDialect::Draft202012, false).to_value();
    assert_eq!(expected, actual);
}

#[test]
fn a_payload_held_twice_is_written_in_place_when_subschemas_are_inlined() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "oneOf": [
            outer_variant("A", &inner_payload()),
            outer_variant("B", &inner_payload())
        ]
    });
    let actual: Value = generated::<HoldsTwice>(TargetDialect::Draft202012, true).to_value();
    assert_eq!(expected, actual);
}

#[test]
fn an_openapi_30_document_shares_a_payload() {
    let expected: Value = json!("#/components/schemas/InnerFlattened");
    let document: Value = generated::<HoldsTwice>(TargetDialect::OpenApi30, false).to_value();
    let actual: Value = document["oneOf"][0]["allOf"][0]["$ref"].clone();
    assert_eq!(expected, actual, "{document}");
}

#[test]
fn a_custom_definitions_path_holds_a_shared_payload() {
    let reference: Value = json!({"$ref": "#/schemas/InnerFlattened"});
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "schemas": {"InnerFlattened": inner_payload()},
        "oneOf": [outer_variant("A", &reference), outer_variant("B", &reference)]
    });
    let actual: Value = SchemaGenerator::new(ReverseCodeGenSettings {
        definitions_path: Some("/schemas".to_string()),
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<HoldsTwice>()
    .expect("schema")
    .to_value();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "inner", rename = "Elsewhere", rename_all = "snake_case")]
#[expect(dead_code)]
enum RenamedInner {
    FirstLeaf(Leaf),
    #[serde(rename = "2nd")]
    SecondLeaf(Leaf),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "outer", rename_all = "snake_case")]
#[expect(dead_code)]
enum HoldsRenamed {
    OneInner(RenamedInner),
    TwoInner(RenamedInner),
}

#[test]
fn renamed_enums_that_share_a_payload_agree_with_serde() {
    assert_agrees::<HoldsRenamed>(&[
        (
            json!({"outer": "one_inner", "inner": "first_leaf", "v": true}),
            true,
        ),
        (
            json!({"outer": "two_inner", "inner": "2nd", "v": true}),
            true,
        ),
        (
            json!({"outer": "two_inner", "inner": "second_leaf", "v": true}),
            false,
        ),
        (
            json!({"outer": "OneInner", "inner": "2nd", "v": true}),
            false,
        ),
    ]);
}

#[test]
fn a_shared_payload_is_named_after_the_rust_type() {
    let expected: Vec<String> = vec!["RenamedInnerFlattened".to_string()];
    let actual: Vec<String> = definition_names::<HoldsRenamed>();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "recursive")]
#[expect(dead_code)]
enum RecursiveRoot {
    Once(Inner),
    Group { items: Vec<RecursiveRoot> },
}

#[test]
fn a_payload_that_a_recursive_root_holds_once_is_written_in_place() {
    let expected: Vec<String> = vec!["RecursiveRoot".to_string()];
    let actual: Vec<String> = definition_names::<RecursiveRoot>();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "https://example.com/held")]
#[expect(dead_code)]
struct HeldResource {
    e: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "inner")]
#[expect(dead_code)]
enum OptionalResource {
    A { t: Option<Box<HeldResource>> },
    B { x: u8 },
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum HoldsOptionalResource {
    P(OptionalResource),
}

// The outer tag takes the key of the field `t`, so the document never refers to the field's type.
#[test]
fn a_resource_only_an_unused_definition_holds_is_left_out() {
    let document: Value =
        generated::<HoldsOptionalResource>(TargetDialect::Draft202012, false).to_value();
    let expected: Option<&Value> = None;
    let actual: Option<&Value> = document.get("$defs");
    assert_eq!(expected, actual, "{document}");
}

#[test]
fn an_openapi_30_document_leaves_out_a_resource_only_an_unused_definition_holds() {
    let document: Value =
        generated::<HoldsOptionalResource>(TargetDialect::OpenApi30, false).to_value();
    let expected: Option<&Value> = None;
    let actual: Option<&Value> = document.get("components");
    assert_eq!(expected, actual, "{document}");
}

mod same_id {
    use super::{Deserialize, Leaf, ToJsonSchema};

    #[derive(Deserialize, ToJsonSchema)]
    #[serde(tag = "inner")]
    #[expect(dead_code)]
    pub(super) enum First {
        A(Leaf),
        B(Leaf),
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[serde(tag = "inner")]
    #[expect(dead_code)]
    pub(super) enum Second {
        A(Leaf),
        B(Leaf),
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[serde(tag = "outer")]
    #[json_schema(id = "https://example.com/same")]
    #[expect(dead_code)]
    pub(super) enum HoldsFirst {
        A(First),
        B(First),
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[serde(tag = "outer")]
    #[json_schema(id = "https://example.com/same")]
    #[expect(dead_code)]
    pub(super) enum HoldsSecond {
        A(Second),
        B(Second),
    }

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub(super) struct HoldsSame {
        first: HoldsFirst,
        second: HoldsSecond,
    }
}

#[test]
fn resources_with_one_id_merge_whatever_their_payloads_are_called() {
    let expected: Vec<String> = vec!["HoldsFirst".to_string()];
    let actual: Vec<String> = definition_names::<same_id::HoldsSame>();
    assert_eq!(expected, actual);
}

#[test]
fn nested_enums_that_share_payloads_agree_with_serde() {
    assert_agrees::<HoldsTwice>(&[
        (json!({"outer": "A", "inner": "A", "v": true}), true),
        (json!({"outer": "B", "inner": "B", "v": false}), true),
        (json!({"outer": "B", "inner": "B", "v": 1}), false),
        (json!({"outer": "A", "inner": "C", "v": true}), false),
        (json!({"outer": "A", "v": true}), false),
        (json!({"inner": "A", "v": true}), false),
        (json!({"outer": "C", "inner": "A", "v": true}), false),
    ]);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct InnerFlattened {
    w: bool,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsTheName {
    named: InnerFlattened,
    twice: HoldsTwice,
}

#[test]
fn a_shared_payload_leaves_a_types_name_alone() {
    let document: Value = generated::<HoldsTheName>(TargetDialect::Draft202012, false).to_value();
    let expected: Value = json!({"$ref": "#/$defs/InnerFlattened"});
    let actual: Value = document["properties"]["named"].clone();
    assert_eq!(expected, actual, "{document}");
}

#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "https://example.com/resource")]
#[expect(dead_code)]
struct Resource {
    twice: HoldsTwice,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsResource {
    resource: Resource,
    twice: HoldsTwice,
}

#[test]
fn a_resource_shares_a_payload_among_its_own_definitions() {
    let with_id: &[TargetDialect] = &EVERY_TARGET[..EVERY_TARGET.len() - 1];
    assert_agrees_on::<HoldsResource>(
        with_id,
        &[
            (
                json!({
                    "resource": {"twice": {"outer": "A", "inner": "B", "v": true}},
                    "twice": {"outer": "B", "inner": "A", "v": true}
                }),
                true,
            ),
            (
                json!({
                    "resource": {"twice": {"outer": "A", "inner": "B"}},
                    "twice": {"outer": "B", "inner": "A", "v": true}
                }),
                false,
            ),
            (
                json!({
                    "resource": {"twice": {"outer": "A", "inner": "B", "v": true}},
                    "twice": {"outer": "B", "inner": "A"}
                }),
                false,
            ),
        ],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct Closed {
    v: bool,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "inner")]
#[expect(dead_code)]
enum InnerClosed {
    A(Closed),
    B(Closed),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "outer")]
#[expect(dead_code)]
enum HoldsClosed {
    A(InnerClosed),
    B(InnerClosed),
}

#[test]
fn a_shared_closed_payload_allows_the_tag_and_nothing_else() {
    assert_agrees::<HoldsClosed>(&[
        (json!({"outer": "A", "inner": "A", "v": true}), true),
        (json!({"outer": "B", "inner": "B", "v": true}), true),
        (
            json!({"outer": "B", "inner": "B", "v": true, "x": 1}),
            false,
        ),
    ]);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "node")]
#[expect(dead_code)]
enum Node {
    Binary(Binary),
    Group { items: Vec<Node> },
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "operator")]
#[expect(dead_code)]
enum Binary {
    Add { left: Box<Node>, right: Box<Node> },
    Same(Box<Grouped>),
    Other(Box<Grouped>),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "group")]
#[expect(dead_code)]
enum Grouped {
    One { of: Box<Node> },
    Two { of: Vec<Node> },
}

#[test]
fn recursive_enums_that_share_payloads_agree_with_serde() {
    let leaf: Value = json!({"node": "Group", "items": []});
    let other: Value = json!({"node": "Binary", "operator": "Other", "group": "One", "of": leaf});
    assert_agrees::<Node>(&[
        (other.clone(), true),
        (
            json!({"node": "Binary", "operator": "Add", "left": other, "right": leaf}),
            true,
        ),
        (
            json!({"node": "Binary", "operator": "Same", "group": "Two", "of": [other]}),
            true,
        ),
        (
            json!({"node": "Binary", "operator": "Same", "group": "Two", "of": [{"node": "x"}]}),
            false,
        ),
        (
            json!({"node": "Binary", "operator": "Add", "left": other}),
            false,
        ),
    ]);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "inner")]
#[expect(dead_code)]
enum HoldsItself {
    End(Leaf),
    Again(Wrapper),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Wrapper(Box<HoldsItself>);

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "outer")]
#[expect(dead_code)]
enum HoldsBoth {
    Enum(HoldsItself),
    Wrapper(Wrapper),
}

#[test]
fn a_payload_built_inside_its_own_type_is_built_again_elsewhere() {
    assert_agrees::<HoldsBoth>(&[
        (json!({"outer": "Enum", "inner": "End", "v": true}), true),
        (json!({"outer": "Wrapper", "inner": "End", "v": true}), true),
        (
            json!({"outer": "Wrapper", "inner": "End", "v": true, "unknown": 1}),
            true,
        ),
        (json!({"outer": "Wrapper", "inner": "End"}), false),
    ]);
}

/// Declares enums that each hold the one before twice, with `$deny` added to `#[serde(...)]`.
macro_rules! ladder {
    ([$($deny:ident)?] $first:ident $($rest:ident)*) => {
        #[derive(Deserialize, ToJsonSchema)]
        #[serde(tag = "start" $(, $deny)?)]
        #[expect(dead_code)]
        pub(super) enum $first { A { v: bool }, B { w: bool } }
        ladder!(@ [$($deny)?] $first $($rest)*);
    };
    (@ [$($deny:ident)?] $below:ident $level:ident $($rest:ident)*) => {
        #[derive(Deserialize, ToJsonSchema)]
        #[serde(tag = "type" $(, $deny)?)]
        #[expect(dead_code)]
        pub(super) enum $level {
            A(Box<$below>),
            B(Box<$below>),
            Again { levels: Vec<$level> },
        }
        ladder!(@ [$($deny)?] $level $($rest)*);
    };
    (@ [$($deny:ident)?] $last:ident) => {};
}

mod open {
    use super::{Deserialize, ToJsonSchema};
    ladder!([] L00 L01 L02 L03 L04 L05 L06 L07 L08 L09 L10 L11 L12 L13 L14 L15 L16 L17 L18 L19 L20
        L21 L22 L23 L24);
}

mod closed {
    use super::{Deserialize, ToJsonSchema};
    ladder!([deny_unknown_fields] L00 L01 L02 L03 L04 L05 L06 L07 L08 L09 L10 L11 L12 L13 L14 L15
        L16 L17 L18 L19 L20 L21 L22 L23 L24);
}

// serde reads a level's payload without the level's tag, so the payload's own tagged variants
// (the same tag) never read: it rejects every object, and refers to no level below.
#[test]
fn nested_enums_sharing_a_tag_keep_only_the_payload_the_top_level_holds() {
    let expected: Vec<String> = vec!["L23Flattened".to_string(), "L24".to_string()];
    let actual: Vec<String> = definition_names::<open::L24>();
    assert_eq!(expected, actual);
}

#[test]
fn closed_nested_enums_keep_as_many_definitions_as_open_ones() {
    let expected: usize = definition_names::<open::L24>().len();
    let actual: usize = definition_names::<closed::L24>().len();
    assert_eq!(expected, actual);
}

json_schema_to_rust!(
    r##"{
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {"InnerFlattened": {"oneOf": [
            {"type": "object", "properties": {"inner": {"type": "string", "const": "A"}, "v": {"type": "boolean"}}, "required": ["inner", "v"]},
            {"type": "object", "properties": {"inner": {"type": "string", "const": "B"}, "v": {"type": "boolean"}}, "required": ["inner", "v"]}
        ]}},
        "oneOf": [
            {"type": "object", "properties": {"outer": {"type": "string", "const": "A"}}, "required": ["outer"], "allOf": [{"$ref": "#/$defs/InnerFlattened"}]},
            {"type": "object", "properties": {"outer": {"type": "string", "const": "B"}}, "required": ["outer"], "allOf": [{"$ref": "#/$defs/InnerFlattened"}]}
        ]
    }"##
);

#[test]
fn generated_types_read_a_shared_payload() {
    let expected: Vec<bool> = vec![true, false, false];
    let actual: Vec<bool> = [
        json!({"outer": "B", "inner": "A", "v": true}),
        json!({"outer": "B", "inner": "A"}),
        json!({"outer": "C", "inner": "A", "v": true}),
    ]
    .into_iter()
    .map(|instance: Value| schema_0::RootOneOf::try_from(instance).is_ok())
    .collect();
    assert_eq!(expected, actual);
}
