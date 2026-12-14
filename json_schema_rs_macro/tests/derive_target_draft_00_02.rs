//! Integration test: `TargetDialect::Draft00`, `Draft01` and `Draft02` write the schema of a
//! derived type in those drafts' keywords. The validator reads none of them, so test-only
//! translators read each document back as draft-03, then draft-04: the draft's metaschema,
//! translated, checks each document, and the translated document accepts and rejects what the
//! in-memory model does.

use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenError, ReverseCodeGenSettings, Schema, SchemaGenerator,
    TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Address {
    city: String,
}

#[derive(ToJsonSchema)]
#[json_schema(title = "Order")]
#[expect(dead_code)]
struct Order {
    #[json_schema(exclusive_minimum = 0)]
    quantity: u8,
    nicknames: Vec<Option<String>>,
    buyer: Address,
    #[json_schema(deprecated = true)]
    backup: Address,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
enum Mode {
    Fast,
    Slow,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
enum Only {
    Single,
}

#[derive(ToJsonSchema, Deserialize)]
#[expect(dead_code)]
enum Shape {
    Circle(f64),
    Square { side: f64 },
}

/// A type that uses most of what the dialect conversions rewrite. `tags` (`uniqueItems`) has
/// no form in draft-00 and draft-01: [`Plain`] is the same without it.
#[derive(ToJsonSchema)]
#[json_schema(title = "Everything")]
#[expect(dead_code)]
struct Everything {
    id: u8,
    #[json_schema(exclusive_minimum = 0, exclusive_maximum = 10)]
    ratio: f64,
    #[json_schema(minimum = 1, exclusive_maximum = 9)]
    mixed: f64,
    nicknames: Vec<Option<String>>,
    buyer: Address,
    #[json_schema(deprecated = true)]
    backup: Address,
    mode: Mode,
    only: Only,
    shape: Shape,
    tags: HashSet<String>,
    #[json_schema(min_items = 1, max_items = 3)]
    triple: Vec<u8>,
    #[json_schema(default = 5)]
    limit: u32,
}

/// [`Everything`] without the set, which draft-00 and draft-01 cannot express.
#[derive(ToJsonSchema)]
#[json_schema(title = "Plain")]
#[expect(dead_code)]
struct Plain {
    id: u8,
    #[json_schema(exclusive_minimum = 0, exclusive_maximum = 10)]
    ratio: f64,
    #[json_schema(minimum = 1, exclusive_maximum = 9)]
    mixed: f64,
    nicknames: Vec<Option<String>>,
    buyer: Address,
    #[json_schema(deprecated = true)]
    backup: Address,
    mode: Mode,
    only: Only,
    shape: Shape,
    pair: (u8, String),
    #[json_schema(min_items = 1, max_items = 3)]
    triple: Vec<u8>,
    #[json_schema(default = 5)]
    limit: u32,
    note: Option<String>,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Lone {
    tags: HashSet<String>,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Node {
    next: Option<Box<Node>>,
    address: Address,
}

#[derive(ToJsonSchema)]
#[json_schema(id = "https://example.com/leaf.json")]
#[expect(dead_code)]
struct Leaf {
    v: u8,
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Tree {
    leaf: Leaf,
}

#[derive(ToJsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct Flat {
    a: u8,
    #[serde(flatten)]
    shape: Shape,
}

/// Internally tagged: the tag sits beside the variant's fields.
#[derive(ToJsonSchema, Deserialize)]
#[serde(tag = "kind")]
#[expect(dead_code)]
enum Internal {
    Circle { radius: f64 },
    Dot,
}

/// Adjacently tagged: the tag and the content are two keys.
#[derive(ToJsonSchema, Deserialize)]
#[serde(tag = "type", content = "value")]
#[expect(dead_code)]
enum Adjacent {
    Stop,
    Open(String),
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Tagged {
    internal: Internal,
    adjacent: Adjacent,
}

/// Untagged, with variants one instance can satisfy both of (`anyOf`).
#[derive(ToJsonSchema, Deserialize)]
#[serde(untagged)]
#[expect(dead_code)]
enum Loose {
    Small(u8),
    Big(u16),
}

const DRAFTS: [TargetDialect; 3] = [
    TargetDialect::Draft00,
    TargetDialect::Draft01,
    TargetDialect::Draft02,
];

/// The number of `dialect`, as the readers take it.
fn number(dialect: TargetDialect) -> u8 {
    match dialect {
        TargetDialect::Draft00 => 0,
        TargetDialect::Draft01 => 1,
        _ => 2,
    }
}

fn settings(dialect: TargetDialect) -> ReverseCodeGenSettings {
    ReverseCodeGenSettings {
        dialect: Some(dialect),
        ..ReverseCodeGenSettings::default()
    }
}

fn written<T: ToJsonSchema>(dialect: TargetDialect) -> Result<Value, Vec<ReverseCodeGenError>> {
    SchemaGenerator::new(settings(dialect))
        .into_root_schema_for::<T>()
        .map(|schema: GeneratedSchema| serde_json::to_value(&schema).expect("serialize"))
}

/// `T` written in each of drafts 00 to 02.
fn written_in_each<T: ToJsonSchema>() -> Vec<Result<Value, Vec<ReverseCodeGenError>>> {
    DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| written::<T>(*dialect))
        .collect()
}

/// The document `T` generates in `dialect`.
fn generated<T: ToJsonSchema>(dialect: TargetDialect) -> GeneratedSchema {
    SchemaGenerator::new(settings(dialect))
        .into_root_schema_for::<T>()
        .expect("schema")
}

/// The draft-03 reader, which reads the drafts 00 to 02 reader's output on as draft-04.
#[path = "../../json_schema_rs/tests/draft_03/mod.rs"]
#[expect(dead_code, reason = "this test reads no draft-03 metaschema")]
mod draft_03;

/// The drafts 00 to 02 reader, shared with the target's unit tests.
#[path = "../../json_schema_rs/tests/draft_00_02/mod.rs"]
mod draft_00_02;

/// `document`, written in `dialect`, read as draft-04.
fn read(document: Value, dialect: TargetDialect) -> Value {
    draft_03::to_draft_04(draft_00_02::to_draft_03(document, number(dialect)))
}

/// The metaschema of `dialect`, read as draft-04.
fn metaschema(dialect: TargetDialect) -> Schema {
    let document: Value = draft_03::to_draft_04(draft_00_02::metaschema(number(dialect)));
    Schema::try_from(document.to_string()).expect("parse")
}

/// Whether `T` written in `dialect` conforms to the metaschema of `dialect`.
fn conforms<T: ToJsonSchema>(dialect: TargetDialect) -> bool {
    let document: Value = written::<T>(dialect).expect("schema");
    json_schema_rs::validate(&metaschema(dialect), &document).is_ok()
}

/// Whether `T` written in each draft conforms to its metaschema.
fn conforms_in_each<T: ToJsonSchema>() -> Vec<bool> {
    DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| conforms::<T>(*dialect))
        .collect()
}

/// Whether the in-memory 2020-12 model of `T` accepts `instance`.
fn model_accepts<T: ToJsonSchema>(instance: &Value) -> bool {
    let schema: Schema = Schema::from(generated::<T>(TargetDialect::Draft02).into_schema());
    json_schema_rs::validate(&schema, instance).is_ok()
}

/// Whether the JSON of `T` written in `dialect`, read as draft-04, accepts `instance`.
fn target_accepts<T: ToJsonSchema>(dialect: TargetDialect, instance: &Value) -> bool {
    let document: Value = read(generated::<T>(dialect).to_value(), dialect);
    let schema: Schema = Schema::try_from(document.to_string()).expect("parse");
    json_schema_rs::validate(&schema, instance).is_ok()
}

/// The model's verdicts on `instances`, once for each draft.
fn model_verdicts<T: ToJsonSchema>(instances: &[Value]) -> Vec<Vec<bool>> {
    let verdicts: Vec<bool> = instances.iter().map(model_accepts::<T>).collect();
    vec![verdicts; DRAFTS.len()]
}

/// The verdicts of `T` written in each draft on `instances`.
fn target_verdicts<T: ToJsonSchema>(instances: &[Value]) -> Vec<Vec<bool>> {
    DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| {
            instances
                .iter()
                .map(|instance: &Value| target_accepts::<T>(*dialect, instance))
                .collect()
        })
        .collect()
}

fn address_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"city": {"type": "string"}}
    })
}

/// `Order` written in `dialect`, whose `$ref` fragments are `definitions` then `delimiter`, and
/// whose integers are `integer` (`maxDecimal: 0` or `divisibleBy: 1`).
fn order_in(dialect: TargetDialect, delimiter: char, integer: (&str, u8)) -> Value {
    let address: String = format!("#definitions{delimiter}Address");
    json!({
        "$schema": format!("http://json-schema.org/draft-0{}/hyper-schema#", number(dialect)),
        "title": "Order",
        "type": "object",
        "definitions": {"Address": address_schema()},
        "properties": {
            "quantity": {
                "type": "number",
                integer.0: integer.1,
                "minimum": 0,
                "minimumCanEqual": false,
                "maximum": 255
            },
            "nicknames": {"type": "array", "items": {"type": ["null", "string"]}},
            "buyer": {"$ref": address},
            "backup": {"deprecated": true, "extends": [{"$ref": address}]}
        }
    })
}

#[test]
fn the_translator_reads_each_metaschema_back_as_draft_04_keywords() {
    let expected: Vec<Value> = vec![json!({"anyOf": [{"type": "string"}, {"$ref": "#"}]}); 3];
    let actual: Vec<Value> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| {
            draft_03::to_draft_04(draft_00_02::metaschema(number(*dialect)))["properties"]["type"]
                ["items"]
                .clone()
        })
        .collect();
    assert_eq!(expected, actual);
}

// --- what drafts 00 to 02 write ---

#[test]
fn order_in_drafts_00_to_02() {
    let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
        Ok(order_in(TargetDialect::Draft00, '.', ("maxDecimal", 0))),
        Ok(order_in(TargetDialect::Draft01, '.', ("maxDecimal", 0))),
        Ok(order_in(TargetDialect::Draft02, '/', ("divisibleBy", 1))),
    ];
    let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = written_in_each::<Order>();
    assert_eq!(expected, actual);
}

#[test]
fn an_optional_field_is_marked_optional() {
    let expected: Vec<Value> = vec![json!({"type": "string", "optional": true}); 3];
    let actual: Vec<Value> = written_in_each::<Plain>()
        .into_iter()
        .map(|schema: Result<Value, Vec<ReverseCodeGenError>>| {
            schema.expect("schema")["properties"]["note"].clone()
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn an_optional_ref_field_moves_its_ref_into_extends() {
    let expected: Vec<Value> = vec![
        json!({"extends": [{"$ref": "#definitions.Node"}], "optional": true}),
        json!({"extends": [{"$ref": "#definitions.Node"}], "optional": true}),
        json!({"extends": [{"$ref": "#definitions/Node"}], "optional": true}),
    ];
    let actual: Vec<Value> = written_in_each::<Node>()
        .into_iter()
        .map(|schema: Result<Value, Vec<ReverseCodeGenError>>| {
            schema.expect("schema")["properties"]["next"].clone()
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_ref_into_a_rewritten_disjunction_names_its_position_in_each_drafts_form() {
    let expected: Vec<Value> = vec![
        json!([{"$ref": "#extends.0.type.0"}, {"$ref": "#extends.0.type.1"}]),
        json!([{"$ref": "#extends.0.type.0"}, {"$ref": "#extends.0.type.1"}]),
        json!([{"$ref": "#extends/0/type/0"}, {"$ref": "#extends/0/type/1"}]),
    ];
    let actual: Vec<Value> = written_in_each::<Flat>()
        .into_iter()
        .map(|schema: Result<Value, Vec<ReverseCodeGenError>>| {
            let schema: Value = schema.expect("schema");
            json!([
                schema["extends"][1]["type"][0].clone(),
                schema["extends"][1]["type"][1].clone()
            ])
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_set_is_unrepresentable_in_drafts_00_and_01() {
    let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
        Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
            dialect: TargetDialect::Draft00,
            keyword: "uniqueItems".to_string(),
            pointer: "/properties/tags".to_string(),
        }]),
        Err(vec![ReverseCodeGenError::UnrepresentableKeyword {
            dialect: TargetDialect::Draft01,
            keyword: "uniqueItems".to_string(),
            pointer: "/properties/tags".to_string(),
        }]),
        Ok(json!({
            "$schema": "http://json-schema.org/draft-02/hyper-schema#",
            "type": "object",
            "properties": {
                "tags": {"type": "array", "items": {"type": "string"}, "uniqueItems": true}
            }
        })),
    ];
    let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = written_in_each::<Lone>();
    assert_eq!(expected, actual);
}

// --- every document is valid against its draft's metaschema ---

#[test]
fn output_conforms_to_each_metaschema() {
    let expected: Vec<bool> = vec![true; 3];
    let actual: Vec<bool> = conforms_in_each::<Plain>();
    assert_eq!(expected, actual);
}

#[test]
fn draft_02_output_with_a_set_conforms_to_the_draft_02_metaschema() {
    let expected: bool = true;
    let actual: bool = conforms::<Everything>(TargetDialect::Draft02);
    assert_eq!(expected, actual);
}

#[test]
fn a_resource_conforms_to_each_metaschema() {
    let expected: Vec<bool> = vec![true; 3];
    let actual: Vec<bool> = conforms_in_each::<Tree>();
    assert_eq!(expected, actual);
}

#[test]
fn a_recursive_type_conforms_to_each_metaschema() {
    let expected: Vec<bool> = vec![true; 3];
    let actual: Vec<bool> = conforms_in_each::<Node>();
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_enum_conforms_to_each_metaschema() {
    let expected: Vec<bool> = vec![true; 3];
    let actual: Vec<bool> = conforms_in_each::<Flat>();
    assert_eq!(expected, actual);
}

#[test]
fn tagged_enums_conform_to_each_metaschema() {
    let expected: Vec<bool> = vec![true; 3];
    let actual: Vec<bool> = conforms_in_each::<Tagged>();
    assert_eq!(expected, actual);
}

#[test]
fn an_untagged_enum_conforms_to_each_metaschema() {
    let expected: Vec<bool> = vec![true; 3];
    let actual: Vec<bool> = conforms_in_each::<Loose>();
    assert_eq!(expected, actual);
}

// --- the JSON accepts and rejects what the model does ---

/// An instance of `Plain` that every bound accepts.
fn valid_plain() -> Value {
    json!({
        "id": 1, "ratio": 5, "mixed": 2, "nicknames": [null, "a"],
        "buyer": {"city": "X"}, "backup": {"city": "Y"}, "mode": "Fast", "only": "Single",
        "shape": {"Circle": 1.5}, "pair": [1, "a"], "triple": [1], "limit": 5
    })
}

/// `valid_plain` with `field` set to `value`.
fn plain_with(field: &str, value: Value) -> Value {
    let mut instance: Value = valid_plain();
    instance[field] = value;
    instance
}

/// `valid_plain` without `field`.
fn plain_without(field: &str) -> Value {
    let mut instance: Value = valid_plain();
    if let Value::Object(object) = &mut instance {
        object.remove(field);
    }
    instance
}

fn plain_instances() -> Vec<Value> {
    vec![
        valid_plain(),
        plain_with("note", json!("n")),
        plain_with("note", json!(1)),
        plain_without("id"),
        plain_without("buyer"),
        plain_with("id", json!(1.5)),
        plain_with("id", json!(256)),
        plain_with("ratio", json!(0)),
        plain_with("ratio", json!(10)),
        plain_with("mixed", json!(0.5)),
        plain_with("mixed", json!(9)),
        plain_with("nicknames", json!([1])),
        plain_with("buyer", json!({"city": 1})),
        plain_with("buyer", json!({})),
        plain_with("mode", json!("Other")),
        plain_with("only", json!("Fast")),
        plain_with("shape", json!({"Square": {"side": 2}})),
        plain_with("shape", json!({"Square": {}})),
        plain_with("shape", json!({"Circle": 1, "Square": {"side": 2}})),
        plain_with("pair", json!([1, 2])),
        plain_with("pair", json!([1, "a", 3])),
        plain_with("triple", json!([])),
        plain_with("triple", json!([1, 2, 3, 4])),
        plain_with("limit", json!(-1)),
        plain_with("extra", json!(true)),
    ]
}

#[test]
fn the_json_accepts_and_rejects_a_struct_as_the_model_does() {
    let instances: Vec<Value> = plain_instances();
    let expected: Vec<Vec<bool>> = model_verdicts::<Plain>(&instances);
    let actual: Vec<Vec<bool>> = target_verdicts::<Plain>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn the_model_tells_the_plain_instances_apart() {
    let mut expected: Vec<bool> = vec![false; 25];
    for accepted in [0, 1, 16, 24] {
        expected[accepted] = true;
    }
    let actual: Vec<bool> = plain_instances()
        .iter()
        .map(model_accepts::<Plain>)
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn the_draft_02_json_accepts_and_rejects_a_set_as_the_model_does() {
    let instances: Vec<Value> = vec![
        json!({"tags": ["a", "b"]}),
        json!({"tags": ["a", "a"]}),
        json!({"tags": [1]}),
        json!({}),
    ];
    let expected: Vec<bool> = instances.iter().map(model_accepts::<Lone>).collect();
    let actual: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| target_accepts::<Lone>(TargetDialect::Draft02, instance))
        .collect();
    assert_eq!(expected, actual);
}

fn flat_instances() -> Vec<Value> {
    vec![
        json!({"a": 1, "Circle": 1.5}),
        json!({"a": 1, "Square": {"side": 2}}),
        json!({"a": 1}),
        json!({"a": 1, "Circle": 1, "Square": {"side": 2}}),
        json!({"a": 1, "Circle": 1, "x": 2}),
        json!({"a": 1, "Square": {}}),
        json!({"a": 1, "Square": [2]}),
        json!({"Circle": 1.5}),
    ]
}

#[test]
fn the_json_accepts_and_rejects_a_flattened_enum_as_the_model_does() {
    let instances: Vec<Value> = flat_instances();
    let expected: Vec<Vec<bool>> = model_verdicts::<Flat>(&instances);
    let actual: Vec<Vec<bool>> = target_verdicts::<Flat>(&instances);
    assert_eq!(expected, actual);
}

fn node_instances() -> Vec<Value> {
    vec![
        json!({"address": {"city": "a"}}),
        json!({"address": {"city": "a"}, "next": {"address": {"city": "b"}}}),
        json!({"address": {"city": "a"}, "next": {"address": {"city": 1}}}),
        json!({"address": {"city": "a"}, "next": {}}),
        json!({"next": {"address": {"city": "b"}}}),
    ]
}

#[test]
fn the_json_accepts_and_rejects_a_recursive_type_as_the_model_does() {
    let instances: Vec<Value> = node_instances();
    let expected: Vec<Vec<bool>> = model_verdicts::<Node>(&instances);
    let actual: Vec<Vec<bool>> = target_verdicts::<Node>(&instances);
    assert_eq!(expected, actual);
}

fn tagged_instances() -> Vec<Value> {
    vec![
        json!({"internal": {"kind": "Circle", "radius": 1}, "adjacent": {"type": "Stop"}}),
        json!({"internal": {"kind": "Dot"}, "adjacent": {"type": "Open", "value": "u"}}),
        json!({"internal": {"kind": "Circle"}, "adjacent": {"type": "Stop"}}),
        json!({"internal": {"kind": "Square"}, "adjacent": {"type": "Stop"}}),
        json!({"internal": {"kind": "Dot"}, "adjacent": {"type": "Open"}}),
        json!({"internal": {"kind": "Dot"}, "adjacent": {"type": "Open", "value": 1}}),
        json!({"internal": {"radius": 1}, "adjacent": {"type": "Stop"}}),
    ]
}

#[test]
fn the_json_accepts_and_rejects_tagged_enums_as_the_model_does() {
    let instances: Vec<Value> = tagged_instances();
    let expected: Vec<Vec<bool>> = model_verdicts::<Tagged>(&instances);
    let actual: Vec<Vec<bool>> = target_verdicts::<Tagged>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn the_json_accepts_and_rejects_an_untagged_enum_as_the_model_does() {
    let instances: Vec<Value> = vec![json!(1), json!(300), json!(70000), json!(1.5), json!(-1)];
    let expected: Vec<Vec<bool>> = model_verdicts::<Loose>(&instances);
    let actual: Vec<Vec<bool>> = target_verdicts::<Loose>(&instances);
    assert_eq!(expected, actual);
}

#[test]
fn drafts_00_to_02_display_their_names() {
    let expected: Vec<String> = vec![
        "draft-00".to_string(),
        "draft-01".to_string(),
        "draft-02".to_string(),
    ];
    let actual: Vec<String> = DRAFTS.iter().map(ToString::to_string).collect();
    assert_eq!(expected, actual);
}

#[test]
fn each_document_names_its_drafts_hyper_schema() {
    let expected: Vec<Value> = vec![
        json!("http://json-schema.org/draft-00/hyper-schema#"),
        json!("http://json-schema.org/draft-01/hyper-schema#"),
        json!("http://json-schema.org/draft-02/hyper-schema#"),
    ];
    let actual: Vec<Value> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| generated::<Address>(*dialect).to_value()["$schema"].clone())
        .collect();
    assert_eq!(expected, actual);
}
