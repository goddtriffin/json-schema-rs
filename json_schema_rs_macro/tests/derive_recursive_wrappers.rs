//! Integration test: a derived type that holds itself through a hand-written generic type that
//! implements only `json_schema`. The schema is finite and accepts what serde reads on every
//! target, or generation fails with an error naming the hand-written type.

use json_schema_rs::{
    JsonSchema, ReverseCodeGenError, ReverseCodeGenResult, ReverseCodeGenSettings, Schema,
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

/// The document `T` generates for `target`.
fn generated<T: ToJsonSchema>(target: TargetDialect) -> Result<Value, Vec<ReverseCodeGenError>> {
    SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(target),
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<T>()
    .map(|schema| schema.to_value())
}

/// Whether the schema document `schema` accepts `instance`.
fn accepts(schema: &Value, instance: &Value) -> bool {
    let schema: Schema = Schema::try_from(schema.to_string().as_str()).expect("parse");
    json_schema_rs::validate(&schema, instance).is_ok()
}

/// Asserts that serde reads `T` from `instances` as `expected` says, and that the document of `T`
/// accepts the same ones on every target, and as `T::json_schema` returns it.
fn assert_agrees<T: ToJsonSchema + for<'de> Deserialize<'de>>(
    instances: &[Value],
    expected: &[bool],
) {
    let serde: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| T::deserialize(instance).is_ok())
        .collect();
    assert_eq!(expected, serde.as_slice(), "serde's verdicts");
    let mut documents: Vec<Value> = EVERY_TARGET
        .into_iter()
        .map(|target: TargetDialect| generated::<T>(target).expect("schema"))
        .collect();
    documents.push(serde_json::to_value(T::json_schema().expect("schema")).expect("JSON"));
    for document in documents {
        let actual: Vec<bool> = instances
            .iter()
            .map(|instance: &Value| accepts(&document, instance))
            .collect();
        assert_eq!(serde, actual, "{document}");
    }
}

/// A wrapper with the schema of the type it holds.
#[derive(Deserialize)]
#[serde(transparent)]
struct Wrapper<T> {
    #[expect(dead_code)]
    inner: Box<T>,
}

impl<T: ToJsonSchema> ToJsonSchema for Wrapper<T> {
    fn json_schema() -> ReverseCodeGenResult {
        T::json_schema()
    }
}

/// A second wrapper, distinct from [`Wrapper`].
#[derive(Deserialize)]
#[serde(transparent)]
struct Other<T> {
    #[expect(dead_code)]
    inner: Box<T>,
}

impl<T: ToJsonSchema> ToJsonSchema for Other<T> {
    fn json_schema() -> ReverseCodeGenResult {
        T::json_schema()
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Node {
    value: u8,
    next: Option<Wrapper<Node>>,
}

#[test]
fn a_type_that_holds_itself_in_a_wrapper_refers_to_the_wrappers_definition() {
    let body: Value = json!({
        "type": "object",
        "properties": {
            "value": {"type": "integer", "minimum": 0, "maximum": 255},
            "next": {"$ref": "#/$defs/Wrapper"}
        },
        "additionalProperties": false,
        "required": ["value"]
    });
    let mut expected: Value = body.clone();
    expected["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    expected["$defs"] = json!({"Wrapper": body});
    let actual: Value = generated::<Node>(TargetDialect::Draft202012).expect("schema");
    assert_eq!(expected, actual);
}

#[test]
fn a_type_that_holds_itself_in_a_wrapper_accepts_what_serde_reads() {
    assert_agrees::<Node>(
        &[
            json!({"value": 1, "next": {"value": 2, "next": {"value": 3}}}),
            json!({"value": 1, "next": {"value": 2, "next": {"value": "3"}}}),
        ],
        &[true, false],
    );
}

#[test]
fn a_wrapper_of_a_recursive_type_accepts_what_serde_reads() {
    assert_agrees::<Wrapper<Node>>(
        &[
            json!({"value": 1, "next": {"value": 2}}),
            json!({"value": 1, "next": {"value": "2"}}),
        ],
        &[true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Even {
    even: bool,
    odd: Option<Wrapper<Odd>>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Odd {
    odd: bool,
    even: Option<Other<Even>>,
}

#[test]
fn types_that_hold_each_other_in_two_wrappers_accept_what_serde_reads() {
    assert_agrees::<Even>(
        &[
            json!({"even": true, "odd": {"odd": true, "even": {"even": true}}}),
            json!({"even": true, "odd": {"odd": true, "even": {"odd": true}}}),
        ],
        &[true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Tree {
    children: Vec<Wrapper<Tree>>,
    byname: std::collections::BTreeMap<String, Other<Tree>>,
}

#[test]
fn wrappers_inside_containers_accept_what_serde_reads() {
    let leaf: Value = json!({"children": [], "byname": {}});
    assert_agrees::<Tree>(
        &[
            json!({"children": [leaf], "byname": {"a": leaf}}),
            json!({"children": [leaf], "byname": {"a": {"children": [1], "byname": {}}}}),
        ],
        &[true, false],
    );
}

/// The type it holds with a `tag` beside its own fields.
#[derive(Deserialize)]
#[expect(dead_code)]
struct Tagged<T> {
    tag: String,
    #[serde(flatten)]
    inner: Box<T>,
}

impl<T: ToJsonSchema> ToJsonSchema for Tagged<T> {
    fn json_schema() -> ReverseCodeGenResult {
        let mut schema: JsonSchema = T::json_schema()?;
        schema
            .properties
            .insert("tag".to_string(), Schema::from(String::json_schema()?));
        schema
            .required
            .get_or_insert_default()
            .push("tag".to_string());
        Ok(schema)
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsTagged {
    value: u8,
    next: Option<Tagged<HoldsTagged>>,
}

#[test]
fn a_wrapper_that_adds_to_the_inner_schema_accepts_what_serde_reads() {
    assert_agrees::<HoldsTagged>(
        &[
            json!({"value": 1, "next": {"tag": "a", "value": 2, "next": {"tag": "b", "value": 3}}}),
            json!({"value": 1, "next": {"tag": "a", "value": 2, "next": {"value": 3}}}),
            json!({"value": 1, "next": {"tag": "a", "value": 2, "next": {"tag": "b"}}}),
        ],
        &[true, false, false],
    );
}

/// A list written by hand.
#[derive(Deserialize)]
#[serde(transparent)]
struct List<T> {
    #[expect(dead_code)]
    items: Vec<T>,
}

impl<T: ToJsonSchema> ToJsonSchema for List<T> {
    fn json_schema() -> ReverseCodeGenResult {
        let mut schema: JsonSchema = Vec::<Value>::json_schema()?;
        schema.items = Some(Schema::from(T::json_schema()?));
        Ok(schema)
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(from = "List<Nested>")]
struct Nested {
    #[expect(dead_code)]
    items: List<Nested>,
}

impl From<List<Nested>> for Nested {
    fn from(items: List<Nested>) -> Self {
        Nested { items }
    }
}

#[test]
fn a_type_read_from_a_wrapper_of_itself_accepts_what_serde_reads() {
    assert_agrees::<Nested>(&[json!([[], [[]]]), json!([[1]])], &[true, false]);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Extra {
    extra: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensWrapper {
    next: Option<Wrapper<FlattensWrapper>>,
    #[serde(flatten)]
    extra: Wrapper<Extra>,
}

#[test]
fn a_recursive_type_that_flattens_a_wrapper_of_another_type_accepts_what_serde_reads() {
    assert_agrees::<FlattensWrapper>(
        &[
            json!({"extra": 1, "next": {"extra": 2}}),
            json!({"extra": 1, "next": {}}),
        ],
        &[true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensRecursive {
    name: String,
    #[serde(flatten)]
    node: Wrapper<Node>,
}

#[test]
fn a_type_that_flattens_a_wrapper_of_a_recursive_type_accepts_what_serde_reads() {
    assert_agrees::<FlattensRecursive>(
        &[
            json!({"name": "a", "value": 1, "next": {"value": 2}}),
            json!({"name": "a", "value": 1, "next": {"value": "2"}}),
            json!({"name": "a"}),
        ],
        &[true, false, false],
    );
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
    folder: Wrapper<Folder>,
}

/// The errors of a document that cannot refer back to `T`.
fn refused<T>() -> Result<Value, Vec<ReverseCodeGenError>> {
    Err(vec![ReverseCodeGenError::RecursiveJsonSchema {
        type_name: std::any::type_name::<T>().to_string(),
    }])
}

#[test]
fn a_flattened_wrapper_that_holds_itself_is_an_error_naming_the_wrapper() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = refused::<Wrapper<Folder>>();
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        generated::<Folder>(TargetDialect::Draft202012);
    assert_eq!(expected, actual);
}

#[derive(ToJsonSchema)]
#[json_schema(id = "https://example.com/resource")]
#[expect(dead_code)]
struct Resource {
    next: Option<Wrapper<Resource>>,
}

#[test]
fn a_type_with_an_id_that_holds_itself_in_a_wrapper_is_an_error_naming_the_wrapper() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = refused::<Wrapper<Resource>>();
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        generated::<Resource>(TargetDialect::Draft202012);
    assert_eq!(expected, actual);
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct HoldsPlain {
    plain: Wrapper<Extra>,
}

#[test]
fn a_wrapper_of_a_type_that_is_not_recursive_is_written_in_place() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"plain": {
            "type": "object",
            "properties": {"extra": {"type": "integer", "minimum": 0, "maximum": 255}},
            "additionalProperties": false,
            "required": ["extra"]
        }},
        "additionalProperties": false,
        "required": ["plain"]
    });
    let actual: Value = generated::<HoldsPlain>(TargetDialect::Draft202012).expect("schema");
    assert_eq!(expected, actual);
}

/// Declares types that each hold every one of them in a [`Wrapper`].
macro_rules! hold_each_other {
    ($($name:ident: $fields:tt),*) => {$(hold_each_other!(@ $name $fields);)*};
    (@ $name:ident { $($field:ident: $ty:ident),* }) => {
        #[derive(ToJsonSchema)]
        #[expect(dead_code)]
        struct $name { $($field: Option<Wrapper<$ty>>),* }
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
fn types_that_all_hold_each_other_in_wrappers_have_one_definition_per_wrapper() {
    let expected: usize = 12;
    let document: Value = generated::<A0>(TargetDialect::Draft202012).expect("schema");
    let actual: usize = document["$defs"].as_object().expect("definitions").len();
    assert_eq!(expected, actual);
}

/// A type whose `json_schema` panics after it has asked for a recursive type's schema.
struct Panics;

impl ToJsonSchema for Panics {
    fn json_schema() -> ReverseCodeGenResult {
        let _ = Node::json_schema();
        panic!("json_schema failed");
    }
}

#[test]
fn a_panic_in_json_schema_leaves_later_documents_unchanged() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> =
        std::thread::spawn(|| generated::<Node>(TargetDialect::Draft202012))
            .join()
            .expect("thread");
    let panicked: std::thread::Result<JsonSchema> =
        std::panic::catch_unwind(|| Panics::json_schema_with(&mut SchemaGenerator::default()));
    assert!(panicked.is_err(), "json_schema panics");
    let actual: Result<Value, Vec<ReverseCodeGenError>> =
        generated::<Node>(TargetDialect::Draft202012);
    assert_eq!(expected, actual);
}

/// A type whose `json_schema` asks for the schema of a recursive type and drops it.
struct Unrelated;

impl ToJsonSchema for Unrelated {
    fn json_schema() -> ReverseCodeGenResult {
        let _ = Node::json_schema()?;
        bool::json_schema()
    }
}

#[test]
fn a_recursive_schema_that_is_not_used_leaves_no_definition_behind() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "boolean"
    });
    let actual: Value = generated::<Unrelated>(TargetDialect::Draft202012).expect("schema");
    assert_eq!(expected, actual);
}
