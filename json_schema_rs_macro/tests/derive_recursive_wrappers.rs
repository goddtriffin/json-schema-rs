//! Integration test: a derived type that holds itself through a hand-written generic type. One that
//! implements only `json_schema` is an error naming it; one that passes the generator on gives a
//! finite schema.

use json_schema_rs::{
    GeneratedSchema, JsonSchema, ReverseCodeGenError, ReverseCodeGenResult, Schema,
    SchemaGenerator, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

/// The document of `T`.
fn generated<T: ToJsonSchema>() -> Result<Value, Vec<ReverseCodeGenError>> {
    T::json_schema().map(|schema: JsonSchema| serde_json::to_value(schema).expect("JSON"))
}

/// The document whose root is `root`.
fn document(mut root: Value) -> Value {
    root["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    root
}

/// The errors of a document that holds `T` in itself.
fn refused<T>() -> Result<Value, Vec<ReverseCodeGenError>> {
    Err(vec![ReverseCodeGenError::RecursiveJsonSchema {
        type_name: std::any::type_name::<T>().to_string(),
    }])
}

/// A wrapper with the schema of the type it holds.
#[derive(Deserialize)]
#[expect(dead_code)]
struct My<T>(Box<T>);

impl<T: ToJsonSchema> ToJsonSchema for My<T> {
    fn json_schema() -> ReverseCodeGenResult {
        T::json_schema()
    }
}

/// A second wrapper, distinct from [`My`].
#[expect(dead_code)]
struct Other<T>(Box<T>);

impl<T: ToJsonSchema> ToJsonSchema for Other<T> {
    fn json_schema() -> ReverseCodeGenResult {
        T::json_schema()
    }
}

/// [`My`] written as `RecursiveJsonSchema` says.
#[derive(Deserialize)]
#[expect(dead_code)]
struct PassesGenerator<T>(Box<T>);

impl<T: ToJsonSchema> ToJsonSchema for PassesGenerator<T> {
    fn json_schema() -> ReverseCodeGenResult {
        SchemaGenerator::default()
            .into_root_schema_for::<Self>()
            .map(GeneratedSchema::into_schema)
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        T::json_schema_with(generator)
    }
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Node {
    a: My<Node>,
}

#[test]
fn a_type_that_holds_itself_in_a_wrapper_is_an_error_naming_the_wrapper() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = refused::<My<Node>>();
    let actual: Result<Value, Vec<ReverseCodeGenError>> = generated::<Node>();
    assert_eq!(expected, actual);
}

#[test]
fn a_wrapper_of_a_type_that_holds_it_is_an_error_naming_the_wrapper() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = refused::<My<Node>>();
    let actual: Result<Value, Vec<ReverseCodeGenError>> = generated::<My<Node>>();
    assert_eq!(expected, actual);
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Linked {
    a: PassesGenerator<Linked>,
}

#[test]
fn a_type_that_holds_itself_in_a_wrapper_that_passes_the_generator_refers_to_itself() {
    let body: Value = json!({
        "type": "object",
        "properties": {"a": {"$ref": "#/$defs/Linked"}},
        "additionalProperties": false,
        "required": ["a"]
    });
    let mut root: Value = body.clone();
    root["$defs"] = json!({"Linked": body});
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(document(root));
    let actual: Result<Value, Vec<ReverseCodeGenError>> = generated::<Linked>();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(from = "My<Self>")]
struct FromMy;

impl From<My<FromMy>> for FromMy {
    fn from(_: My<FromMy>) -> Self {
        FromMy
    }
}

#[test]
fn a_type_read_from_a_wrapper_of_itself_is_an_error_naming_the_wrapper() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = refused::<My<FromMy>>();
    let actual: Result<Value, Vec<ReverseCodeGenError>> = generated::<FromMy>();
    assert_eq!(expected, actual);
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct HoldsFromMy {
    field: FromMy,
}

#[test]
fn a_field_of_a_type_read_from_a_wrapper_of_itself_is_an_error_naming_the_wrapper() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = refused::<My<FromMy>>();
    let actual: Result<Value, Vec<ReverseCodeGenError>> = generated::<HoldsFromMy>();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(from = "PassesGenerator<Vec<Self>>")]
struct Nested;

impl From<PassesGenerator<Vec<Nested>>> for Nested {
    fn from(_: PassesGenerator<Vec<Nested>>) -> Self {
        Nested
    }
}

#[test]
fn a_type_read_from_a_wrapper_that_passes_the_generator_refers_to_itself() {
    let schema: Schema = Schema::from(Nested::json_schema().expect("schema"));
    let expected: [bool; 2] = [true, false];
    let actual: [bool; 2] = [json!([[], [[]]]), json!([[1]])]
        .map(|instance: Value| json_schema_rs::validate(&schema, &instance).is_ok());
    assert_eq!(expected, actual);
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Even {
    odd: Option<My<Odd>>,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Odd {
    even: Option<Other<Even>>,
}

#[test]
fn types_that_hold_each_other_in_two_wrappers_are_an_error_naming_the_first() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = refused::<My<Odd>>();
    let actual: Result<Value, Vec<ReverseCodeGenError>> = generated::<Even>();
    assert_eq!(expected, actual);
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Tree {
    children: Vec<My<Tree>>,
}

#[test]
fn a_type_that_holds_itself_in_a_container_of_wrappers_is_an_error_naming_the_wrapper() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = refused::<My<Tree>>();
    let actual: Result<Value, Vec<ReverseCodeGenError>> = generated::<Tree>();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Folder {
    entries: Vec<Entry>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Entry {
    name: String,
    #[serde(flatten)]
    folder: My<Folder>,
}

#[test]
fn a_flattened_wrapper_that_holds_itself_is_an_error_naming_the_wrapper() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = refused::<My<Folder>>();
    let actual: Result<Value, Vec<ReverseCodeGenError>> = generated::<Folder>();
    assert_eq!(expected, actual);
}

/// The type it holds with a `tag` beside its own fields.
#[expect(dead_code)]
struct Tagged<T>(Box<T>);

impl<T: ToJsonSchema> ToJsonSchema for Tagged<T> {
    fn json_schema() -> ReverseCodeGenResult {
        let mut schema: JsonSchema = T::json_schema()?;
        schema
            .properties
            .insert("tag".to_string(), Schema::from(String::json_schema()?));
        Ok(schema)
    }
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct HoldsTagged {
    next: Option<Tagged<HoldsTagged>>,
}

#[test]
fn a_wrapper_that_adds_to_the_schema_that_holds_it_is_an_error_naming_the_wrapper() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = refused::<Tagged<HoldsTagged>>();
    let actual: Result<Value, Vec<ReverseCodeGenError>> = generated::<HoldsTagged>();
    assert_eq!(expected, actual);
}

/// Declares types that each hold every one of them in a [`My`].
macro_rules! hold_each_other {
    ($($name:ident: $fields:tt),*) => {$(hold_each_other!(@ $name $fields);)*};
    (@ $name:ident { $($field:ident: $ty:ident),* }) => {
        #[derive(ToJsonSchema)]
        #[expect(dead_code)]
        struct $name { $($field: Option<My<$ty>>),* }
    };
}

hold_each_other!(
    A0: {a: A0, b: A1, c: A2, d: A3, e: A4, f: A5, g: A6, h: A7, i: A8, j: A9, k: B0, l: B1},
    A1: {a: A0, b: A1, c: A2, d: A3, e: A4, f: A5, g: A6, h: A7, i: A8, j: A9, k: B0, l: B1},
    A2: {a: A0, b: A1, c: A2, d: A3, e: A4, f: A5, g: A6, h: A7, i: A8, j: A9, k: B0, l: B1},
    A3: {a: A0, b: A1, c: A2, d: A3, e: A4, f: A5, g: A6, h: A7, i: A8, j: A9, k: B0, l: B1},
    A4: {a: A0, b: A1, c: A2, d: A3, e: A4, f: A5, g: A6, h: A7, i: A8, j: A9, k: B0, l: B1},
    A5: {a: A0, b: A1, c: A2, d: A3, e: A4, f: A5, g: A6, h: A7, i: A8, j: A9, k: B0, l: B1},
    A6: {a: A0, b: A1, c: A2, d: A3, e: A4, f: A5, g: A6, h: A7, i: A8, j: A9, k: B0, l: B1},
    A7: {a: A0, b: A1, c: A2, d: A3, e: A4, f: A5, g: A6, h: A7, i: A8, j: A9, k: B0, l: B1},
    A8: {a: A0, b: A1, c: A2, d: A3, e: A4, f: A5, g: A6, h: A7, i: A8, j: A9, k: B0, l: B1},
    A9: {a: A0, b: A1, c: A2, d: A3, e: A4, f: A5, g: A6, h: A7, i: A8, j: A9, k: B0, l: B1},
    B0: {a: A0, b: A1, c: A2, d: A3, e: A4, f: A5, g: A6, h: A7, i: A8, j: A9, k: B0, l: B1},
    B1: {a: A0, b: A1, c: A2, d: A3, e: A4, f: A5, g: A6, h: A7, i: A8, j: A9, k: B0, l: B1}
);

#[test]
fn types_that_all_hold_each_other_in_wrappers_are_one_error() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = refused::<My<A0>>();
    let actual: Result<Value, Vec<ReverseCodeGenError>> = generated::<A0>();
    assert_eq!(expected, actual);
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Leaf {
    x: u8,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct HoldsLeaf {
    first: My<Leaf>,
    second: My<Leaf>,
}

/// The document of [`HoldsLeaf`], which is not recursive.
fn holds_leaf() -> Value {
    let leaf: Value = json!({
        "type": "object",
        "properties": {"x": {"type": "integer", "minimum": 0, "maximum": 255}},
        "additionalProperties": false,
        "required": ["x"]
    });
    json!({
        "type": "object",
        "properties": {"first": leaf, "second": leaf},
        "additionalProperties": false,
        "required": ["first", "second"]
    })
}

#[test]
fn a_wrapper_that_is_not_recursive_is_written_in_place_each_time() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(document(holds_leaf()));
    let actual: Result<Value, Vec<ReverseCodeGenError>> = generated::<HoldsLeaf>();
    assert_eq!(expected, actual);
}

#[test]
fn an_error_leaves_later_documents_unchanged() {
    let expected: [Result<Value, Vec<ReverseCodeGenError>>; 3] = [
        refused::<My<Node>>(),
        refused::<My<Node>>(),
        Ok(document(holds_leaf())),
    ];
    let actual: [Result<Value, Vec<ReverseCodeGenError>>; 3] = [
        generated::<Node>(),
        generated::<Node>(),
        generated::<HoldsLeaf>(),
    ];
    assert_eq!(expected, actual);
}

thread_local! {
    static FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// A type whose `json_schema` panics the first time.
struct PanicsOnce;

impl ToJsonSchema for PanicsOnce {
    fn json_schema() -> ReverseCodeGenResult {
        assert!(!FAILS.replace(false), "json_schema failed");
        bool::json_schema()
    }
}

#[test]
fn a_panic_in_json_schema_leaves_later_documents_unchanged() {
    let panicked: std::thread::Result<Result<Value, Vec<ReverseCodeGenError>>> =
        std::panic::catch_unwind(generated::<Vec<PanicsOnce>>);
    assert!(panicked.is_err(), "json_schema panics");
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(document(
        json!({"type": "array", "items": {"type": "boolean"}}),
    ));
    let actual: Result<Value, Vec<ReverseCodeGenError>> = generated::<Vec<PanicsOnce>>();
    assert_eq!(expected, actual);
}

#[test]
fn types_with_the_same_name_are_told_apart() {
    #[derive(ToJsonSchema)]
    #[expect(dead_code)]
    struct Item {
        x: u8,
    }
    type Inner = Item;
    let actual: Result<Value, Vec<ReverseCodeGenError>> = {
        #[derive(ToJsonSchema)]
        #[expect(dead_code)]
        struct Item {
            inner: My<Inner>,
        }
        #[derive(ToJsonSchema)]
        #[expect(dead_code)]
        struct Holder {
            item: My<Item>,
        }
        generated::<Holder>()
    };
    let object = |name: &str, property: Value| -> Value {
        json!({
            "type": "object",
            "properties": {name: property},
            "additionalProperties": false,
            "required": [name]
        })
    };
    let x: Value = json!({"type": "integer", "minimum": 0, "maximum": 255});
    let expected: Result<Value, Vec<ReverseCodeGenError>> =
        Ok(document(object("item", object("inner", object("x", x)))));
    assert_eq!(expected, actual);
}
