//! Integration test: `#[derive(ToJsonSchema)]` on generic types (type, lifetime and const
//! parameters). Each instantiation is a named type of its own, its `$defs` key spelling out its
//! arguments; the impl bounds only the parameters the schema reads.

use json_schema_rs::{
    GeneratedSchema, JsonSchema, ReverseCodeGenError, ReverseCodeGenSettings, SchemaGenerator,
    ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::marker::PhantomData;

/// The default document of `T`.
fn document<T: ToJsonSchema>() -> Value {
    let written: Result<GeneratedSchema, Vec<ReverseCodeGenError>> =
        SchemaGenerator::new(ReverseCodeGenSettings::default()).into_root_schema_for::<T>();
    written.expect("schema").to_value()
}

/// The schema of a `u8`.
fn byte() -> Value {
    json!({"maximum": 255, "minimum": 0, "type": "integer"})
}

/// The schema of a `u64`.
fn count() -> Value {
    json!({"maximum": 18_446_744_073_709_551_615_u64, "minimum": 0, "type": "integer"})
}

/// A type with no `ToJsonSchema`, for parameters the schema never reads.
struct NoSchema;

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Page<T> {
    items: Vec<T>,
    total: u64,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Pages {
    small: Page<u8>,
    text: Page<String>,
    again: Page<u8>,
    nested: Page<Page<u8>>,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
enum Either<L, R> {
    Left(L),
    Right(R),
}

#[derive(ToJsonSchema)]
struct Wrapper<T>(T);

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct Id<T, K> {
    value: T,
    #[serde(skip)]
    kind: PhantomData<K>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(from = "Vec<T>")]
struct Bag<T> {
    #[expect(dead_code)]
    items: Vec<T>,
}

impl<T> From<Vec<T>> for Bag<T> {
    fn from(items: Vec<T>) -> Self {
        Bag { items }
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Meta {
    version: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct WithMeta<M> {
    name: String,
    #[serde(flatten)]
    meta: M,
}

#[derive(ToJsonSchema)]
struct Pair<A, B>(A, B);

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Borrowed<'a> {
    #[json_schema(with = "String")]
    name: &'a str,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Labelled<'a, T> {
    #[json_schema(with = "String")]
    label: &'a str,
    value: T,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Fixed<const N: usize> {
    #[json_schema(with = "Vec<u8>")]
    bytes: [u8; N],
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Node<T> {
    value: T,
    children: Vec<Node<T>>,
    parent: Option<Box<Self>>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Tagged<T> {
    name: String,
    #[serde(skip)]
    marker: PhantomData<T>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "kind")]
#[expect(dead_code)]
enum Event<P> {
    Created { payload: P },
    Deleted,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Envelope<P> {
    id: u8,
    #[serde(flatten)]
    event: Event<P>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum Level<T> {
    Low,
    High,
    #[serde(skip)]
    Other(T),
}

fn any_schema(_: &mut SchemaGenerator) -> JsonSchema {
    JsonSchema::default()
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Custom<T> {
    #[json_schema(schema_with = "any_schema")]
    value: T,
}

trait Shape {
    type Repr;
}

impl Shape for NoSchema {
    type Repr = u8;
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Projected<S: Shape> {
    value: S::Repr,
}

/// A type whose schema is the same whatever `T` is, so it needs no `T: ToJsonSchema`.
struct Opaque<T>(PhantomData<T>);

impl<T> ToJsonSchema for Opaque<T> {
    fn json_schema() -> json_schema_rs::ReverseCodeGenResult {
        Ok(JsonSchema::default())
    }
}

#[derive(ToJsonSchema)]
#[json_schema(bound = "")]
#[expect(dead_code)]
struct Holder<T> {
    opaque: Opaque<T>,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Clamped<T>
where
    T: Copy,
{
    value: T,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(from = "String")]
struct Name<'a> {
    #[serde(skip)]
    text: PhantomData<&'a str>,
}

impl From<String> for Name<'_> {
    fn from(_: String) -> Self {
        Name { text: PhantomData }
    }
}

mod first {
    #[derive(json_schema_rs_macro::ToJsonSchema)]
    #[expect(dead_code)]
    pub struct User {
        name: String,
    }
}

mod second {
    #[derive(json_schema_rs_macro::ToJsonSchema)]
    #[expect(dead_code)]
    pub struct User {
        id: u8,
    }
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Users {
    first: Page<first::User>,
    second: Page<second::User>,
}

/// The `Page` body of items with schema `item`.
fn page_body(item: &Value) -> Value {
    json!({
        "properties": {
            "items": {"items": item, "type": "array"},
            "total": count(),
        },
        "required": ["items", "total"],
        "type": "object",
    })
}

#[test]
fn each_instantiation_of_a_generic_struct_has_a_definition_of_its_own() {
    let expected: Value = json!({
        "$defs": {
            "Page_for_Page_for_u8": page_body(&json!({"$ref": "#/$defs/Page_for_u8"})),
            "Page_for_String": page_body(&json!({"type": "string"})),
            "Page_for_u8": page_body(&byte()),
        },
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {
            "again": {"$ref": "#/$defs/Page_for_u8"},
            "nested": {"$ref": "#/$defs/Page_for_Page_for_u8"},
            "small": {"$ref": "#/$defs/Page_for_u8"},
            "text": {"$ref": "#/$defs/Page_for_String"},
        },
        "required": ["small", "text", "again", "nested"],
        "type": "object",
    });
    let actual: Value = document::<Pages>();
    assert_eq!(expected, actual);
}

#[test]
fn arguments_of_the_same_name_from_two_modules_get_two_definitions() {
    let expected: Value = json!({
        "$defs": {
            "Page_for_User0": page_body(&json!({"$ref": "#/$defs/User0"})),
            "Page_for_User1": page_body(&json!({"$ref": "#/$defs/User1"})),
            "User0": {
                "properties": {"name": {"type": "string"}},
                "required": ["name"],
                "type": "object",
            },
            "User1": {
                "properties": {"id": byte()},
                "required": ["id"],
                "type": "object",
            },
        },
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {
            "first": {"$ref": "#/$defs/Page_for_User0"},
            "second": {"$ref": "#/$defs/Page_for_User1"},
        },
        "required": ["first", "second"],
        "type": "object",
    });
    let actual: Value = document::<Users>();
    assert_eq!(expected, actual);
}

#[test]
fn a_generic_struct_root_has_its_argument_schema() {
    let mut expected: Value = page_body(&byte());
    expected["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    let actual: Value = document::<Page<u8>>();
    assert_eq!(expected, actual);
}

#[test]
fn json_schema_of_a_generic_struct_is_its_root_document() {
    let expected: Value = document::<Page<u8>>();
    let actual: Value = serde_json::from_str(
        &String::try_from(&Page::<u8>::json_schema().expect("schema")).expect("serialize"),
    )
    .expect("json");
    assert_eq!(expected, actual);
}

#[test]
fn a_generic_enum_has_each_argument_schema() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "oneOf": [
            {
                "additionalProperties": false,
                "properties": {"Left": byte()},
                "required": ["Left"],
                "type": "object",
            },
            {
                "additionalProperties": false,
                "properties": {"Right": {"type": "string"}},
                "required": ["Right"],
                "type": "object",
            },
        ],
    });
    let actual: Value = document::<Either<u8, String>>();
    assert_eq!(expected, actual);
}

#[test]
fn a_generic_newtype_has_its_argument_schema() {
    let mut expected: Value = byte();
    expected["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    let actual: Value = document::<Wrapper<u8>>();
    assert_eq!(expected, actual);
}

#[test]
fn a_generic_transparent_struct_has_its_read_field_schema() {
    let mut expected: Value = byte();
    expected["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    let actual: Value = document::<Id<u8, NoSchema>>();
    assert_eq!(expected, actual);
}

#[test]
fn a_generic_from_type_has_its_source_schema() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "items": byte(),
        "type": "array",
    });
    let actual: Value = document::<Bag<u8>>();
    assert_eq!(expected, actual);
}

#[test]
fn a_from_type_with_a_lifetime_has_its_source_schema() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "string",
    });
    let actual: Value = document::<Name<'static>>();
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_generic_field_merges_its_argument_properties() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"name": {"type": "string"}, "version": byte()},
        "required": ["name", "version"],
        "type": "object",
    });
    let actual: Value = document::<WithMeta<Meta>>();
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_generic_internally_tagged_enum_has_its_argument_schema() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "allOf": [{
            "oneOf": [
                {
                    "properties": {
                        "kind": {"enum": ["Created", 0], "type": ["integer", "string"]},
                        "payload": byte(),
                    },
                    "required": ["kind", "payload"],
                    "type": "object",
                },
                {
                    "properties": {"kind": {"enum": ["Deleted", 1], "type": ["integer", "string"]}},
                    "required": ["kind"],
                    "type": "object",
                },
            ],
        }],
        "properties": {"id": byte()},
        "required": ["id"],
        "type": "object",
    });
    let actual: Value = document::<Envelope<u8>>();
    assert_eq!(expected, actual);
}

#[test]
fn a_generic_tuple_struct_has_each_argument_schema() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "maxItems": 2,
        "minItems": 2,
        "prefixItems": [byte(), {"type": "string"}],
        "type": "array",
    });
    let actual: Value = document::<Pair<u8, String>>();
    assert_eq!(expected, actual);
}

#[test]
fn a_struct_with_a_lifetime_parameter_has_its_fields_schema() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"name": {"type": "string"}},
        "required": ["name"],
        "type": "object",
    });
    let actual: Value = document::<Borrowed<'static>>();
    assert_eq!(expected, actual);
}

#[test]
fn a_struct_with_lifetime_and_type_parameters_has_its_fields_schema() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"label": {"type": "string"}, "value": byte()},
        "required": ["label", "value"],
        "type": "object",
    });
    let actual: Value = document::<Labelled<'static, u8>>();
    assert_eq!(expected, actual);
}

#[test]
fn each_const_argument_has_a_definition_of_its_own() {
    let fixed: Value = json!({
        "properties": {"bytes": {"items": byte(), "type": "array"}},
        "required": ["bytes"],
        "type": "object",
    });
    let expected: Value = json!({
        "$defs": {"Fixed_for_3": fixed, "Fixed_for_4": fixed},
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "maxItems": 2,
        "minItems": 2,
        "prefixItems": [{"$ref": "#/$defs/Fixed_for_3"}, {"$ref": "#/$defs/Fixed_for_4"}],
        "type": "array",
    });
    let actual: Value = document::<Pair<Fixed<3>, Fixed<4>>>();
    assert_eq!(expected, actual);
}

#[test]
fn a_recursive_generic_struct_refers_to_its_own_instantiation() {
    let node: Value = json!({
        "properties": {
            "children": {"items": {"$ref": "#/$defs/Node_for_u8"}, "type": "array"},
            "parent": {"$ref": "#/$defs/Node_for_u8"},
            "value": byte(),
        },
        "required": ["value", "children"],
        "type": "object",
    });
    let expected: Value = json!({
        "$defs": {"Node_for_u8": node},
        "$ref": "#/$defs/Node_for_u8",
        "$schema": "https://json-schema.org/draft/2020-12/schema",
    });
    let actual: Value = document::<Wrapper<Node<u8>>>();
    assert_eq!(expected, actual);
}

#[test]
fn a_skipped_field_puts_no_bound_on_its_parameter() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"name": {"type": "string"}},
        "required": ["name"],
        "type": "object",
    });
    let actual: Value = document::<Tagged<NoSchema>>();
    assert_eq!(expected, actual);
}

#[test]
fn a_skipped_variant_puts_no_bound_on_its_parameter() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "enum": ["Low", "High"],
        "type": "string",
    });
    let actual: Value = document::<Level<NoSchema>>();
    assert_eq!(expected, actual);
}

#[test]
fn a_schema_with_field_puts_no_bound_on_its_parameter() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"value": {}},
        "required": ["value"],
        "type": "object",
    });
    let actual: Value = document::<Custom<NoSchema>>();
    assert_eq!(expected, actual);
}

#[test]
fn an_associated_type_is_bounded_instead_of_its_parameter() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"value": byte()},
        "required": ["value"],
        "type": "object",
    });
    let actual: Value = document::<Projected<NoSchema>>();
    assert_eq!(expected, actual);
}

#[test]
fn the_bound_attribute_replaces_the_inferred_bounds() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"opaque": {}},
        "required": ["opaque"],
        "type": "object",
    });
    let actual: Value = document::<Holder<NoSchema>>();
    assert_eq!(expected, actual);
}

#[test]
fn a_where_clause_is_kept() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"value": byte()},
        "required": ["value"],
        "type": "object",
    });
    let actual: Value = document::<Clamped<u8>>();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Def<T = u8, const N: usize = 3> {
    bytes: Vec<u8>,
    #[serde(skip)]
    marker: PhantomData<T>,
    #[serde(skip)]
    length: PhantomData<[u8; N]>,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Defaulted {
    plain: Def,
    mapped: Page<std::collections::HashMap<String, u8>>,
}

type OtherName = NoSchema;
type Callback = fn(OtherName) -> u8;
const LENGTH: usize = 3;

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Markers {
    name: Wrapper<PhantomData<Vec<NoSchema>>>,
    path: Wrapper<PhantomData<Vec<self::NoSchema>>>,
    alias: Wrapper<PhantomData<OtherName>>,
    text: Wrapper<PhantomData<&'static str>>,
    length: Wrapper<PhantomData<[NoSchema; LENGTH]>>,
    lifetime: Wrapper<PhantomData<Borrowed<'static>>>,
    function: Wrapper<PhantomData<Callback>>,
    hasher: Wrapper<std::collections::HashSet<u8, std::collections::hash_map::RandomState>>,
}

#[test]
fn a_marker_is_named_by_the_type_it_means() {
    let document: Value = document::<Markers>();
    let expected: Vec<&str> = vec![
        "Wrapper_for_HashSet_for_u8",
        "Wrapper_for_PhantomData_for_Array_of_NoSchema_and_3",
        "Wrapper_for_PhantomData_for_Borrowed_for_",
        "Wrapper_for_PhantomData_for_NoSchema",
        "Wrapper_for_PhantomData_for_Vec_for_NoSchema",
        "Wrapper_for_PhantomData_for_fnTuple_of_NoSchema_u8",
        "Wrapper_for_PhantomData_for_str",
    ];
    let mut actual: Vec<&str> = document["$defs"]
        .as_object()
        .expect("$defs")
        .keys()
        .map(String::as_str)
        .collect();
    actual.sort_unstable();
    assert_eq!(expected, actual);
}

/// Names come from rustc's `type_name`, which leaves out defaulted generic arguments: `Def<u8, 3>`
/// is `Def` and `Page<HashMap<String, u8>>` has no `RandomState` in it. Pinned so a change in
/// rustc fails here.
#[test]
fn names_leave_out_defaulted_generic_arguments() {
    let document: Value = document::<Defaulted>();
    let mut names: Vec<&str> = document["$defs"]
        .as_object()
        .expect("$defs")
        .keys()
        .map(String::as_str)
        .collect();
    names.sort_unstable();
    assert_eq!(vec!["Def", "Page_for_HashMap_for_String_and_u8"], names);
}
