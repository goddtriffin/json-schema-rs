//! Integration test: a `#[serde(flatten)]` field whose type is still being generated (the field's
//! type holds the flattening type) allows the parent's keys, whichever type is the root. Each
//! agreement test runs the same instances through serde and through the derived schema, on every
//! target the validator reads.

use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::{Deserialize, Serialize};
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

/// The targets with `unevaluatedProperties`, which a struct that flattens an enum needs.
const UNEVALUATED_TARGETS: [TargetDialect; 3] = [
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

/// The schema `T` generates for `target`.
fn generated<T: ToJsonSchema>(target: TargetDialect, inline_subschemas: bool) -> GeneratedSchema {
    SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(target),
        inline_subschemas,
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<T>()
    .expect("schema")
}

/// Asserts that serde reads each instance as `T` exactly when `expected` says, and that the
/// document of `T` gives the same verdicts on each of `targets`, with and without inlined subschemas,
/// for the instance and for what serde writes back.
fn assert_agrees<T: ToJsonSchema + for<'de> Deserialize<'de> + Serialize>(
    targets: &[TargetDialect],
    cases: &[(Value, bool)],
) {
    for (instance, expected) in cases {
        let read: Option<T> = T::deserialize(instance).ok();
        assert_eq!(*expected, read.is_some(), "serde: {instance}");
        let written: Value = serde_json::to_value(&read).expect("serialize");
        for &target in targets {
            for inline_subschemas in [false, true] {
                let text: String = generated::<T>(target, inline_subschemas)
                    .to_value()
                    .to_string();
                let schema: Schema = Schema::try_from(text.as_str()).expect("parse");
                let actual: bool = json_schema_rs::validate(&schema, instance).is_ok();
                assert_eq!(*expected, actual, "{target:?}: {instance} in {text}");
                let actual: bool = json_schema_rs::validate(&schema, &written).is_ok();
                assert_eq!(*expected, actual, "{target:?}: wrote {written} in {text}");
            }
        }
    }
}

/// Cases for one entry of the list `key` of a folder: `entry` is read, and is not once `missing`
/// is taken out of it.
fn entry_cases(key: &str, entry: &Value, missing: &str) -> [(Value, bool); 2] {
    let mut without: Value = entry.clone();
    without
        .as_object_mut()
        .expect("object")
        .remove(missing)
        .expect("key");
    [
        (json!({"files": [], key: [entry]}), true),
        (json!({"files": [], key: [without]}), false),
    ]
}

/// Held by every type that flattens it.
#[derive(Serialize, Deserialize, ToJsonSchema)]
struct Folder {
    files: Vec<String>,
    #[serde(default)]
    boxed: Vec<Boxed>,
    #[serde(default)]
    newtype: Vec<ThroughNewtype>,
    #[serde(default)]
    transparent: Vec<ThroughTransparent>,
    #[serde(default)]
    from: Vec<ThroughFrom>,
    #[serde(default)]
    tagged: Vec<Tagged>,
    #[serde(default)]
    nested: Vec<Nested>,
    #[serde(default)]
    optional: Vec<Optional>,
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
struct Boxed {
    name: String,
    #[serde(flatten)]
    folder: Box<Folder>,
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
struct Optional {
    name: String,
    #[serde(flatten)]
    folder: Option<Box<Folder>>,
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
struct FolderNewtype(Box<Folder>);

#[derive(Serialize, Deserialize, ToJsonSchema)]
struct ThroughNewtype {
    name: String,
    #[serde(flatten)]
    folder: FolderNewtype,
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
#[serde(transparent)]
struct FolderTransparent {
    folder: Box<Folder>,
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
struct ThroughTransparent {
    name: String,
    #[serde(flatten)]
    folder: FolderTransparent,
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
#[serde(from = "Folder")]
struct FolderFrom {
    #[serde(flatten)]
    folder: Box<Folder>,
}

impl From<Folder> for FolderFrom {
    fn from(folder: Folder) -> Self {
        Self {
            folder: Box::new(folder),
        }
    }
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
struct ThroughFrom {
    name: String,
    #[serde(flatten)]
    folder: FolderFrom,
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
#[serde(tag = "kind")]
enum Tagged {
    Folder(Box<Folder>),
    Link { to: String },
}

/// Flattens a type that flattens the folder.
#[derive(Serialize, Deserialize, ToJsonSchema)]
struct Nested {
    size: u8,
    #[serde(flatten)]
    boxed: Boxed,
}

#[test]
fn a_flattened_struct_that_is_the_type_being_generated_allows_the_parents_keys() {
    let named: Value = json!({"name": "n", "files": []});
    let cases: Vec<(Value, bool)> = [
        entry_cases("boxed", &named, "files"),
        entry_cases("newtype", &named, "files"),
        entry_cases("transparent", &named, "files"),
        entry_cases("from", &named, "name"),
        entry_cases("tagged", &json!({"kind": "Folder", "files": []}), "files"),
        entry_cases(
            "nested",
            &json!({"size": 1, "name": "n", "files": []}),
            "name",
        ),
        entry_cases("optional", &named, "name"),
    ]
    .concat();
    assert_agrees::<Folder>(&EVERY_TARGET, &cases);
}

#[test]
fn a_struct_that_flattens_the_type_that_holds_it_agrees_with_serde_as_the_root() {
    let entry: Value = json!({"name": "a", "files": [], "boxed": [{"name": "b", "files": []}]});
    assert_agrees::<Boxed>(
        &EVERY_TARGET,
        &[
            (entry, true),
            (
                json!({"name": "a", "files": [], "boxed": [{"name": "b"}]}),
                false,
            ),
        ],
    );
}

/// A payload of a tagged enum is the root.
#[test]
fn an_internally_tagged_enum_whose_payload_holds_it_agrees_with_serde_as_the_root() {
    assert_agrees::<Tagged>(
        &EVERY_TARGET,
        &[
            (
                json!({"kind": "Folder", "files": [], "tagged": [{"kind": "Folder", "files": []}]}),
                true,
            ),
            (
                json!({"kind": "Folder", "files": [], "tagged": [{"kind": "Folder"}]}),
                false,
            ),
        ],
    );
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
struct Closed {
    entries: Vec<FlattensClosed>,
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
struct FlattensClosed {
    name: String,
    #[serde(flatten)]
    closed: Box<Closed>,
}

#[test]
fn a_deny_unknown_fields_struct_that_is_being_generated_allows_the_parents_keys() {
    assert_agrees::<Closed>(
        &EVERY_TARGET,
        &[
            (json!({"entries": [{"name": "a", "entries": []}]}), true),
            (json!({"entries": [{"name": "a"}]}), false),
            (json!({"entries": [], "name": "a"}), false),
        ],
    );
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
struct CatchAll {
    entries: Vec<FlattensCatchAll>,
    #[serde(flatten)]
    counts: BTreeMap<String, u8>,
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
struct FlattensCatchAll {
    name: String,
    #[serde(flatten)]
    catch_all: Box<CatchAll>,
}

#[test]
fn a_flattened_struct_with_a_catch_all_map_that_is_being_generated_hides_the_parents_keys() {
    assert_agrees::<CatchAll>(
        &EVERY_TARGET,
        &[
            (
                json!({"entries": [{"name": "a", "n": 1, "entries": []}]}),
                true,
            ),
            (
                json!({"entries": [{"name": "a", "n": "x", "entries": []}]}),
                false,
            ),
        ],
    );
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
#[json_schema(id = "https://example.com/shelf.json")]
struct Shelf {
    books: Vec<Book>,
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
struct Book {
    title: String,
    #[serde(flatten)]
    shelf: Box<Shelf>,
}

#[test]
fn a_flattened_schema_resource_that_is_being_generated_allows_the_parents_keys() {
    assert_agrees::<Shelf>(
        &EVERY_TARGET,
        &[
            (json!({"books": [{"title": "a", "books": []}]}), true),
            (json!({"books": [{"title": "a"}]}), false),
        ],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Left {
    l: u8,
    rights: Vec<Right>,
    #[serde(flatten)]
    right: Option<Box<Right>>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Right {
    key: u8,
    #[serde(flatten)]
    left: Option<Box<Left>>,
}

#[test]
fn types_that_flatten_each_other_agree_with_serde() {
    let instances: [Value; 3] = [
        json!({"l": 1, "rights": []}),
        json!({"l": 1, "rights": [{"key": 2, "l": 1, "rights": []}]}),
        json!({"l": 1, "rights": [{"l": 1, "rights": []}]}),
    ];
    let expected: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| Left::deserialize(instance).is_ok())
        .collect();
    let schema: Schema = Schema::from(Left::json_schema().expect("schema"));
    let actual: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(&schema, instance).is_ok())
        .collect();
    assert_eq!(expected, actual);
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
struct Open {
    parts: Vec<Part>,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
#[serde(tag = "kind")]
enum Part {
    Open(Open),
}

#[test]
fn an_open_struct_that_is_being_generated_merges_into_the_type_that_flattens_it() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"parts": {"type": "array", "items": {"$ref": "#/$defs/Part"}}},
        "required": ["parts"],
        "$defs": {"Part": {
            "type": "object",
            "properties": {
                "kind": {"type": "string", "const": "Open"},
                "parts": {"type": "array", "items": {"$ref": "#/$defs/Part"}},
            },
            "required": ["kind", "parts"],
        }},
    });
    let actual: Value = generated::<Open>(TargetDialect::Draft202012, false).to_value();
    assert_eq!(expected, actual);
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
struct Holder {
    nested: Vec<Holder>,
    entries: Vec<FlattensHolder>,
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
struct FlattensHolder {
    x: u8,
    #[serde(flatten)]
    either: HolderOrQ,
}

#[derive(Serialize, Deserialize, ToJsonSchema)]
#[serde(untagged)]
enum HolderOrQ {
    Holder(Holder),
    Q { q: u8 },
}

#[test]
fn a_flattened_untagged_payload_that_is_the_type_being_generated_allows_the_parents_keys() {
    assert_agrees::<Holder>(
        &UNEVALUATED_TARGETS,
        &[
            (
                json!({"nested": [], "entries": [{"x": 1, "nested": [], "entries": []}]}),
                true,
            ),
            (json!({"nested": [], "entries": [{"x": 1, "q": 2}]}), true),
            (
                json!({"nested": [], "entries": [{"x": 1, "nested": []}]}),
                false,
            ),
        ],
    );
}

#[test]
fn a_struct_that_flattens_an_untagged_enum_agrees_with_serde_as_the_root() {
    assert_agrees::<FlattensHolder>(
        &UNEVALUATED_TARGETS,
        &[
            (
                json!({"x": 1, "nested": [], "entries": [{"x": 1, "q": 2}]}),
                true,
            ),
            (json!({"x": 1, "nested": []}), false),
        ],
    );
}
