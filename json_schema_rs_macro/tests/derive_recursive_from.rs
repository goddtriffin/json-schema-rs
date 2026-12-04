//! Integration test: a type serde reads as another type (`#[serde(from)]`, `try_from`) that holds
//! itself. The schema is finite, a `$ref` standing for each inner copy, and accepts what serde
//! reads on every target. A type whose recursion passes a named type has no definition of its own.

use json_schema_rs::{
    GeneratedSchema, Nullable, ReverseCodeGenError, ReverseCodeGenSettings, Schema,
    SchemaGenerator, TargetDialect, ToJsonSchema,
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

/// The document `T` generates with `settings`.
fn written<T: ToJsonSchema>(
    settings: ReverseCodeGenSettings,
) -> Result<GeneratedSchema, Vec<ReverseCodeGenError>> {
    SchemaGenerator::new(settings).into_root_schema_for::<T>()
}

/// The document `T` generates for `target`.
fn generated<T: ToJsonSchema>(target: TargetDialect) -> GeneratedSchema {
    written::<T>(ReverseCodeGenSettings {
        dialect: Some(target),
        ..ReverseCodeGenSettings::default()
    })
    .expect("schema")
}

/// The default document of `T`.
fn document<T: ToJsonSchema>() -> Value {
    written::<T>(ReverseCodeGenSettings::default())
        .expect("schema")
        .to_value()
}

/// Asserts that serde reads `T` from `instances` as `expected` says, and that the document of `T`
/// accepts the same ones on every target.
fn assert_agrees<T: ToJsonSchema + for<'de> Deserialize<'de>>(
    instances: &[Value],
    expected: &[bool],
) {
    let serde: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| T::deserialize(instance).is_ok())
        .collect();
    assert_eq!(expected, serde.as_slice(), "serde's verdicts");
    for target in EVERY_TARGET {
        let text: String = generated::<T>(target).to_value().to_string();
        let schema: Schema = Schema::try_from(text.as_str()).expect("parse");
        let actual: Vec<bool> = instances
            .iter()
            .map(|instance: &Value| json_schema_rs::validate(&schema, instance).is_ok())
            .collect();
        assert_eq!(serde, actual, "{target:?}: {text}");
    }
}

/// Declares the type `$name`, read `from` the type `$source`, which `$literal` names.
macro_rules! read_from {
    ($name:ident, $literal:literal, $source:ty) => {
        #[derive(Deserialize, ToJsonSchema)]
        #[serde(from = $literal)]
        struct $name {
            #[expect(dead_code)]
            source: Box<$source>,
        }

        impl From<$source> for $name {
            fn from(source: $source) -> Self {
                $name {
                    source: Box::new(source),
                }
            }
        }
    };
}

read_from!(Tree, "Vec<Tree>", Vec<Tree>);
read_from!(SelfTree, "Vec<Self>", Vec<SelfTree>);
read_from!(Folder, "BTreeMap<String, Folder>", BTreeMap<String, Folder>);
read_from!(
    OptionalTree,
    "Option<Vec<OptionalTree>>",
    Option<Vec<OptionalTree>>
);
read_from!(OnlyNull, "Option<Box<OnlyNull>>", Option<Box<OnlyNull>>);
read_from!(Even, "Vec<Odd>", Vec<Odd>);
read_from!(Odd, "BTreeMap<String, Even>", BTreeMap<String, Even>);
read_from!(NullA, "Option<Box<NullB>>", Option<Box<NullB>>);
read_from!(NullB, "Option<Box<NullA>>", Option<Box<NullA>>);

#[test]
fn a_type_read_from_a_vec_of_itself_refers_to_its_own_definition() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "array",
        "items": {"$ref": "#/$defs/Tree"},
        "$defs": {"Tree": {"type": "array", "items": {"$ref": "#/$defs/Tree"}}}
    });
    let actual: Value = document::<Tree>();
    assert_eq!(expected, actual);
}

#[test]
fn a_type_read_from_a_vec_of_itself_accepts_what_serde_reads() {
    assert_agrees::<Tree>(
        &[json!([[], [[]]]), json!([[1]]), json!(1)],
        &[true, false, false],
    );
}

#[test]
fn a_type_that_names_itself_self_accepts_what_serde_reads() {
    assert_agrees::<SelfTree>(&[json!([[], [[]]]), json!([[1]])], &[true, false]);
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Deserialize, ToJsonSchema)]
#[serde(from = "BTreeSet<TreeSet>")]
struct TreeSet {
    children: BTreeSet<TreeSet>,
}

impl From<BTreeSet<TreeSet>> for TreeSet {
    fn from(children: BTreeSet<TreeSet>) -> Self {
        TreeSet { children }
    }
}

#[test]
fn a_type_read_from_a_set_of_itself_accepts_what_serde_reads() {
    assert_agrees::<TreeSet>(&[json!([[[]]]), json!([[1]])], &[true, false]);
}

#[test]
fn a_type_read_from_a_map_of_itself_accepts_what_serde_reads() {
    assert_agrees::<Folder>(
        &[json!({"a": {"b": {}}}), json!({"a": {"b": 1}})],
        &[true, false],
    );
}

#[test]
fn a_type_read_from_an_optional_vec_of_itself_accepts_what_serde_reads() {
    assert_agrees::<OptionalTree>(
        &[json!(null), json!([null, [null]]), json!([[1]])],
        &[true, true, false],
    );
}

#[test]
fn mutually_recursive_types_accept_what_serde_reads() {
    assert_agrees::<Even>(
        &[json!([{"a": [{}]}]), json!([{"a": {}}]), json!([[]])],
        &[true, false, false],
    );
}

/// Whether the document of `T` accepts each of `null`, `1` and `{}`, on every target. Serde reads
/// `null`; on any other value it calls itself without end, so it cannot be asked.
fn accepts_null_one_and_object<T: ToJsonSchema>() -> Vec<[bool; 3]> {
    EVERY_TARGET
        .into_iter()
        .map(|target: TargetDialect| {
            let text: String = generated::<T>(target).to_value().to_string();
            let schema: Schema = Schema::try_from(text.as_str()).expect("parse");
            [json!(null), json!(1), json!({})]
                .map(|instance: Value| json_schema_rs::validate(&schema, &instance).is_ok())
        })
        .collect()
}

#[test]
fn a_type_read_from_an_option_of_itself_accepts_only_null() {
    let expected: Vec<[bool; 3]> = vec![[true, false, false]; EVERY_TARGET.len()];
    let actual: Vec<[bool; 3]> = accepts_null_one_and_object::<OnlyNull>();
    assert_eq!(expected, actual);
}

#[test]
fn types_read_from_options_of_each_other_accept_only_null() {
    let expected: Vec<[bool; 3]> = vec![[true, false, false]; EVERY_TARGET.len()];
    let actual: Vec<[bool; 3]> = accepts_null_one_and_object::<NullA>();
    assert_eq!(expected, actual);
}

// --- try_from ---

#[derive(Deserialize, ToJsonSchema)]
#[serde(try_from = "Vec<Checked>")]
struct Checked;

impl TryFrom<Vec<Checked>> for Checked {
    type Error = String;

    fn try_from(_: Vec<Checked>) -> Result<Self, Self::Error> {
        Ok(Checked)
    }
}

#[test]
fn a_type_tried_from_a_vec_of_itself_accepts_what_serde_reads() {
    assert_agrees::<Checked>(&[json!([[], [[]]]), json!([[1]])], &[true, false]);
}

// --- As a field ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Forest {
    oak: Tree,
    elm: Option<Tree>,
    all: Vec<Tree>,
}

#[test]
fn fields_of_a_type_read_from_itself_share_its_definition() {
    let expected: Value = json!({
        "Tree": {"type": "array", "items": {"$ref": "#/$defs/Tree"}}
    });
    let actual: Value = document::<Forest>()["$defs"].clone();
    assert_eq!(expected, actual);
}

#[test]
fn fields_of_a_type_read_from_itself_accept_what_serde_reads() {
    assert_agrees::<Forest>(
        &[
            json!({"oak": [[]], "elm": [], "all": [[[]]]}),
            json!({"oak": [[]], "elm": [1], "all": []}),
            json!({"oak": [[1]], "all": []}),
        ],
        &[true, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MaybeNull {
    #[serde(default)]
    field: Nullable<Tree>,
}

#[test]
fn a_nullable_field_of_a_type_read_from_itself_accepts_what_serde_reads() {
    assert_agrees::<MaybeNull>(
        &[
            json!({}),
            json!({"field": null}),
            json!({"field": [[]]}),
            json!({"field": [1]}),
        ],
        &[true, true, true, false],
    );
}

/// The schema of a [`Tree`], for `schema_with`.
fn tree_schema(generator: &mut SchemaGenerator) -> json_schema_rs::JsonSchema {
    Tree::json_schema_with(generator)
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Overridden {
    #[json_schema(with = "Tree")]
    with: Value,
    #[json_schema(schema_with = "tree_schema")]
    schema_with: Value,
}

#[test]
fn overridden_field_schemas_share_the_definition_of_a_type_read_from_itself() {
    let expected: Value = json!({
        "with": {"$ref": "#/$defs/Tree"},
        "schema_with": {"$ref": "#/$defs/Tree"}
    });
    let actual: Value = document::<Overridden>()["properties"].clone();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensFolder {
    #[serde(flatten)]
    folder: Folder,
}

#[test]
fn a_flattened_map_of_itself_accepts_what_serde_reads() {
    assert_agrees::<FlattensFolder>(
        &[json!({"a": {"b": {}}}), json!({"a": {"b": 1}})],
        &[true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensOnlyNull {
    x: u8,
    #[serde(flatten)]
    inner: OnlyNull,
}

// Serde reads no object: it calls itself without end.
#[test]
fn a_flattened_option_of_itself_accepts_no_object() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"x": {"type": "integer", "minimum": 0, "maximum": 255}},
        "required": ["x"],
        "allOf": [{"not": {}}],
        "unevaluatedProperties": false
    });
    let actual: Value = document::<FlattensOnlyNull>();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "kind")]
enum Tagged {
    Folder(#[expect(dead_code)] Folder),
    Empty,
}

#[test]
fn a_tagged_map_of_itself_accepts_what_serde_reads() {
    assert_agrees::<Tagged>(
        &[
            json!({"kind": "Folder", "a": {"b": {}}}),
            json!({"kind": "Folder", "a": 1}),
            json!({"kind": "Empty"}),
        ],
        &[true, false, true],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "urn:example:grove")]
#[expect(dead_code)]
struct Grove {
    trees: Tree,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Land {
    grove: Grove,
    tree: Tree,
}

#[test]
fn a_type_read_from_itself_inside_a_resource_accepts_what_serde_reads() {
    assert_agrees::<Land>(
        &[
            json!({"grove": {"trees": [[]]}, "tree": [[]]}),
            json!({"grove": {"trees": [[1]]}, "tree": [[]]}),
            json!({"grove": {"trees": [[]]}, "tree": [[1]]}),
        ],
        &[true, false, false],
    );
}

mod other {
    use super::{Deserialize, ToJsonSchema};

    #[derive(Deserialize, ToJsonSchema)]
    #[expect(dead_code)]
    pub struct Tree {
        height: u8,
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TwoTrees {
    list: Tree,
    tall: other::Tree,
}

#[test]
fn a_type_read_from_itself_beside_a_type_of_its_name_accepts_what_serde_reads() {
    assert_agrees::<TwoTrees>(
        &[
            json!({"list": [[]], "tall": {"height": 1}}),
            json!({"list": {"height": 1}, "tall": {"height": 1}}),
            json!({"list": [[]], "tall": [[]]}),
        ],
        &[true, false, false],
    );
}

#[test]
fn a_type_read_from_itself_keeps_its_definition_with_inline_subschemas() {
    let expected: Value = json!({
        "Tree": {"type": "array", "items": {"$ref": "#/$defs/Tree"}}
    });
    let actual: Value = written::<Forest>(ReverseCodeGenSettings {
        inline_subschemas: true,
        ..ReverseCodeGenSettings::default()
    })
    .expect("schema")
    .to_value()["$defs"]
        .clone();
    assert_eq!(expected, actual);
}

#[test]
fn openapi_30_writes_a_type_read_from_itself() {
    let tree: Value = json!({"$ref": "#/components/schemas/Tree"});
    let expected: Value = json!({
        "type": "array",
        "items": tree,
        "components": {"schemas": {"Tree": {"type": "array", "items": tree}}}
    });
    let actual: Value = generated::<Tree>(TargetDialect::OpenApi30).to_value();
    assert_eq!(expected, actual);
}

// --- Recursion through a named type ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NodeSource {
    children: Vec<Node>,
}
read_from!(Node, "NodeSource", NodeSource);

#[test]
fn a_type_read_from_a_struct_that_holds_it_has_only_the_structs_definition() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "children": {"type": "array", "items": {"$ref": "#/$defs/NodeSource"}}
        },
        "additionalProperties": false,
        "required": ["children"],
        "$defs": {
            "NodeSource": {
                "type": "object",
                "properties": {
                    "children": {"type": "array", "items": {"$ref": "#/$defs/NodeSource"}}
                },
                "additionalProperties": false,
                "required": ["children"]
            }
        }
    });
    let actual: Value = document::<Node>();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Wrapper(Vec<Wrapped>);
read_from!(Wrapped, "Wrapper", Wrapper);

#[test]
fn a_type_read_from_a_newtype_that_holds_it_accepts_what_serde_reads() {
    assert_agrees::<Wrapped>(&[json!([[]]), json!([[1]])], &[true, false]);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct Clear {
    inner: Vec<Seen>,
}
read_from!(Seen, "Vec<Clear>", Vec<Clear>);

#[test]
fn a_type_read_from_transparent_structs_that_hold_it_accepts_what_serde_reads() {
    assert_agrees::<Seen>(&[json!([[[]]]), json!([[1]])], &[true, false]);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum Json {
    Number(i64),
    List(Vec<Read>),
    Map(BTreeMap<String, Read>),
}
read_from!(Read, "Json", Json);

#[test]
fn a_type_read_from_an_enum_that_holds_it_accepts_what_serde_reads() {
    assert_agrees::<Read>(
        &[json!([1, {"a": [2]}]), json!([{"a": ["b"]}])],
        &[true, false],
    );
}
