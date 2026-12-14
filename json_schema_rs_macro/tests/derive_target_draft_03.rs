//! Integration test: `TargetDialect::Draft03` writes the schema of a derived type in draft-03's
//! keywords. The validator reads no draft-03, so a test-only translator reads the document
//! back as draft-04: the draft-03 metaschema, translated, checks each document, and the
//! translated document accepts and rejects what the in-memory model does.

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

/// A type that uses most of what the dialect conversions rewrite.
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

fn settings() -> ReverseCodeGenSettings {
    ReverseCodeGenSettings {
        dialect: Some(TargetDialect::Draft03),
        ..ReverseCodeGenSettings::default()
    }
}

fn written<T: ToJsonSchema>() -> Result<Value, Vec<ReverseCodeGenError>> {
    SchemaGenerator::new(settings())
        .into_root_schema_for::<T>()
        .map(|schema: GeneratedSchema| serde_json::to_value(&schema).expect("serialize"))
}

/// The document `T` generates as draft-03.
fn generated<T: ToJsonSchema>() -> GeneratedSchema {
    SchemaGenerator::new(settings())
        .into_root_schema_for::<T>()
        .expect("schema")
}

fn address_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"city": {"type": "string", "required": true}}
    })
}

// --- a test-only reader of draft-03, by translation to draft-04 ---

/// `pointer`, a JSON Pointer into a draft-03 document, pointing at the same schema once the
/// document is translated by [`to_draft_04`].
fn translated_pointer(pointer: &str) -> String {
    let tokens: Vec<&str> = pointer.split('/').skip(1).collect();
    let mut out: Vec<&str> = Vec::new();
    let mut index: usize = 0;
    while index < tokens.len() {
        let token: &str = tokens[index];
        let next: Option<&str> = tokens.get(index + 1).copied();
        match token {
            "properties" | "patternProperties" | "definitions" | "dependencies" => {
                out.push(token);
                out.extend(next);
                index += 2;
            }
            "extends" => {
                out.push("allOf");
                index += 1;
            }
            "type" => {
                out.push("anyOf");
                index += 1;
            }
            "disallow" => {
                out.extend(["not", "anyOf"]);
                index += 1;
            }
            _ => {
                out.push(token);
                index += 1;
            }
        }
        // The index of `extends`, `type`, `disallow` or `items` that follows is kept.
        if matches!(token, "extends" | "type" | "disallow" | "items")
            && let Some(position) = tokens.get(index)
            && position.parse::<usize>().is_ok()
        {
            out.push(position);
            index += 1;
        }
    }
    out.iter()
        .fold(String::new(), |pointer: String, token: &&str| {
            format!("{pointer}/{token}")
        })
}

/// The branches of a draft-03 `type` or `disallow` value, as draft-04 schemas.
fn branches(value: Value) -> Vec<Value> {
    let entries: Vec<Value> = match value {
        Value::Array(entries) => entries,
        entry => vec![entry],
    };
    entries
        .into_iter()
        .map(|entry: Value| match entry {
            Value::String(name) if name == "any" => json!({}),
            Value::String(name) => json!({"type": name}),
            schema => schema,
        })
        .collect()
}

/// Whether the draft-03 `type` value needs `anyOf` in draft-04: it holds a schema or `any`.
fn needs_any_of(value: &Value) -> bool {
    match value {
        Value::String(name) => name == "any",
        Value::Array(entries) => entries
            .iter()
            .any(|entry: &Value| entry.is_object() || entry == "any"),
        _ => false,
    }
}

/// The draft-03 `document` read as draft-04, keyword by keyword. An explicit stack of JSON
/// Pointers into the translated document.
fn to_draft_04(mut document: Value) -> Value {
    let mut stack: Vec<String> = vec![String::new()];
    while let Some(at) = stack.pop() {
        let Some(Value::Object(schema)) = document.pointer_mut(&at) else {
            continue;
        };
        let mut children: Vec<String> = Vec::new();
        if let Some(extends) = schema.remove("extends") {
            let all_of: Vec<Value> = match extends {
                Value::Array(schemas) => schemas,
                schema => vec![schema],
            };
            children.extend((0..all_of.len()).map(|index: usize| format!("/allOf/{index}")));
            schema.insert("allOf".to_string(), Value::Array(all_of));
        }
        if schema.get("type").is_some_and(needs_any_of) {
            let any_of: Vec<Value> = branches(schema.remove("type").expect("type"));
            children.extend((0..any_of.len()).map(|index: usize| format!("/anyOf/{index}")));
            schema.insert("anyOf".to_string(), Value::Array(any_of));
        }
        if let Some(disallow) = schema.remove("disallow") {
            let any_of: Vec<Value> = branches(disallow);
            children.extend((0..any_of.len()).map(|index: usize| format!("/not/anyOf/{index}")));
            schema.insert("not".to_string(), json!({"anyOf": any_of}));
        }
        if let Some(divisor) = schema.remove("divisibleBy") {
            schema.insert("multipleOf".to_string(), divisor);
        }
        if let Some(Value::String(format)) = schema.get_mut("format") {
            match format.as_str() {
                "ip-address" => *format = "ipv4".to_string(),
                "host-name" => *format = "hostname".to_string(),
                _ => {}
            }
        }
        if let Some(Value::String(reference)) = schema.get_mut("$ref")
            && let Some(pointer) = reference.strip_prefix('#')
        {
            *reference = format!("#{}", translated_pointer(pointer));
        }
        if let Some(Value::Object(dependencies)) = schema.get_mut("dependencies") {
            for (name, dependency) in dependencies.iter_mut() {
                if let Value::String(property) = dependency {
                    *dependency = json!([property]);
                } else if dependency.is_object() {
                    children.push(format!("/dependencies/{name}"));
                }
            }
        }
        if !matches!(schema.get("required"), Some(Value::Array(_))) {
            schema.remove("required");
        }
        let mut required: Vec<Value> = Vec::new();
        if let Some(Value::Object(properties)) = schema.get_mut("properties") {
            for (name, property) in properties.iter_mut() {
                if let Value::Object(property) = property
                    && property.remove("required") == Some(Value::Bool(true))
                {
                    required.push(Value::String(name.clone()));
                }
            }
        }
        if !required.is_empty() {
            schema.insert("required".to_string(), Value::Array(required));
        }
        for keyword in ["properties", "patternProperties", "definitions"] {
            if let Some(Value::Object(entries)) = schema.get(keyword) {
                children.extend(
                    entries
                        .keys()
                        .map(|name: &String| format!("/{keyword}/{name}")),
                );
            }
        }
        for keyword in ["additionalProperties", "additionalItems", "items"] {
            match schema.get(keyword) {
                Some(Value::Object(_)) => children.push(format!("/{keyword}")),
                Some(Value::Array(items)) => children
                    .extend((0..items.len()).map(|index: usize| format!("/{keyword}/{index}"))),
                _ => {}
            }
        }
        stack.extend(
            children
                .into_iter()
                .map(|child: String| format!("{at}{child}")),
        );
    }
    if let Value::Object(root) = &mut document {
        root.insert(
            "$schema".to_string(),
            json!("http://json-schema.org/draft-04/schema#"),
        );
    }
    document
}

/// The draft-03 metaschema, read as draft-04. Draft-03's `uri` format admits a relative
/// reference (a `$ref` of `#/definitions/A`), which draft-04 names `uri-reference`.
fn draft_03_metaschema() -> Schema {
    let text: &str = include_str!("fixtures/draft-03/schema.json");
    let mut metaschema: Value = to_draft_04(serde_json::from_str(text).expect("metaschema"));
    for keyword in ["$ref", "id", "$schema"] {
        metaschema["properties"][keyword]["format"] = json!("uri-reference");
    }
    Schema::try_from(metaschema.to_string()).expect("parse")
}

/// Whether `T` written as draft-03 conforms to the draft-03 metaschema.
fn conforms<T: ToJsonSchema>() -> bool {
    let document: Value = written::<T>().expect("schema");
    json_schema_rs::validate(&draft_03_metaschema(), &document).is_ok()
}

/// Whether the in-memory 2020-12 model of `T` accepts `instance`.
fn model_accepts<T: ToJsonSchema>(instance: &Value) -> bool {
    let schema: Schema = Schema::from(generated::<T>().into_schema());
    json_schema_rs::validate(&schema, instance).is_ok()
}

/// Whether the draft-03 JSON of `T`, read as draft-04, accepts `instance`.
fn target_accepts<T: ToJsonSchema>(instance: &Value) -> bool {
    let document: Value = to_draft_04(generated::<T>().to_value());
    let schema: Schema = Schema::try_from(document.to_string()).expect("parse");
    json_schema_rs::validate(&schema, instance).is_ok()
}

/// The verdict of `accepts` on each of `instances`.
fn verdicts(accepts: fn(&Value) -> bool, instances: &[Value]) -> Vec<bool> {
    instances.iter().map(accepts).collect()
}

#[test]
fn the_translator_reads_the_draft_03_metaschema_back_as_draft_04_keywords() {
    let expected: Value = json!({"anyOf": [{"type": "string"}, {"$ref": "#"}]});
    let metaschema: Value =
        serde_json::from_str(include_str!("fixtures/draft-03/schema.json")).expect("metaschema");
    let actual: Value = to_draft_04(metaschema)["properties"]["type"]["items"].clone();
    assert_eq!(expected, actual);
}

#[test]
fn the_translated_metaschema_rejects_a_draft_04_required_array() {
    let expected: bool = false;
    let actual: bool = json_schema_rs::validate(
        &draft_03_metaschema(),
        &json!({"properties": {"a": {}}, "required": ["a"]}),
    )
    .is_ok();
    assert_eq!(expected, actual);
}

// --- what draft-03 writes ---

#[test]
fn order_in_draft_03() {
    let expected: Result<Value, Vec<ReverseCodeGenError>> = Ok(json!({
        "$schema": "http://json-schema.org/draft-03/schema#",
        "title": "Order",
        "type": "object",
        "definitions": {"Address": address_schema()},
        "properties": {
            "quantity": {
                "type": "number",
                "divisibleBy": 1,
                "minimum": 0,
                "exclusiveMinimum": true,
                "maximum": 255,
                "required": true
            },
            "nicknames": {
                "type": "array",
                "items": {"type": ["null", "string"]},
                "required": true
            },
            "buyer": {"extends": [{"$ref": "#/definitions/Address"}], "required": true},
            "backup": {
                "deprecated": true,
                "extends": [{"$ref": "#/definitions/Address"}],
                "required": true
            }
        }
    }));
    let actual: Result<Value, Vec<ReverseCodeGenError>> = written::<Order>();
    assert_eq!(expected, actual);
}

#[test]
fn an_externally_tagged_enum_is_a_type_of_closed_objects_in_draft_03() {
    let number: Value = json!({
        "type": "number",
        "minimum": -1.797_693_134_862_315_7e308,
        "maximum": 1.797_693_134_862_315_7e308
    });
    let mut side: Value = number.clone();
    side["required"] = json!(true);
    let expected: Value = json!({
        "type": [
            {
                "type": "object",
                "additionalProperties": false,
                "properties": {"Circle": side.clone()}
            },
            {
                "type": "object",
                "additionalProperties": false,
                "properties": {"Square": {
                    "type": "object",
                    "properties": {"side": side},
                    "required": true
                }}
            }
        ]
    });
    let actual: Value = written::<Everything>().expect("schema")["definitions"]["Shape"].clone();
    assert_eq!(expected, actual);
}

#[test]
fn an_optional_ref_property_stays_a_bare_ref_in_draft_03() {
    let expected: Value = json!({"$ref": "#/definitions/Node"});
    let actual: Value = written::<Node>().expect("schema")["properties"]["next"].clone();
    assert_eq!(expected, actual);
}

#[test]
fn a_resource_keeps_its_id_in_draft_03() {
    let expected: Value = json!("https://example.com/leaf.json");
    let actual: Value = written::<Tree>().expect("schema")["definitions"]["Leaf"]["id"].clone();
    assert_eq!(expected, actual);
}

#[test]
fn a_ref_into_a_rewritten_disjunction_names_its_draft_03_position() {
    let expected: Value = json!([
        {"$ref": "#/extends/0/type/0"},
        {"$ref": "#/extends/0/type/1"}
    ]);
    let schema: Value = written::<Flat>().expect("schema");
    let actual: Value = json!([
        schema["extends"][1]["type"][0].clone(),
        schema["extends"][1]["type"][1].clone()
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn an_untagged_enum_is_a_type_of_its_variants_in_draft_03() {
    let expected: Value = json!([
        {"type": "number", "divisibleBy": 1, "minimum": 0, "maximum": 255},
        {"type": "number", "divisibleBy": 1, "minimum": 0, "maximum": 65535}
    ]);
    let actual: Value = written::<Loose>().expect("schema")["type"].clone();
    assert_eq!(expected, actual);
}

// --- every draft-03 document is valid against the draft-03 metaschema ---

#[test]
fn draft_03_output_conforms_to_the_draft_03_metaschema() {
    let expected: bool = true;
    let actual: bool = conforms::<Everything>();
    assert_eq!(expected, actual);
}

#[test]
fn a_draft_03_resource_conforms_to_the_draft_03_metaschema() {
    let expected: bool = true;
    let actual: bool = conforms::<Tree>();
    assert_eq!(expected, actual);
}

#[test]
fn a_draft_03_recursive_type_conforms_to_the_draft_03_metaschema() {
    let expected: bool = true;
    let actual: bool = conforms::<Node>();
    assert_eq!(expected, actual);
}

#[test]
fn a_draft_03_flattened_enum_conforms_to_the_draft_03_metaschema() {
    let expected: bool = true;
    let actual: bool = conforms::<Flat>();
    assert_eq!(expected, actual);
}

#[test]
fn draft_03_tagged_enums_conform_to_the_draft_03_metaschema() {
    let expected: bool = true;
    let actual: bool = conforms::<Tagged>();
    assert_eq!(expected, actual);
}

// --- the draft-03 JSON accepts and rejects what the model does ---

/// An instance of `Everything` that every bound accepts.
fn valid_everything() -> Value {
    json!({
        "id": 1, "ratio": 5, "mixed": 2, "nicknames": [null, "a"],
        "buyer": {"city": "X"}, "backup": {"city": "Y"}, "mode": "Fast", "only": "Single",
        "shape": {"Circle": 1.5}, "tags": ["a"], "triple": [1], "limit": 5
    })
}

/// `valid_everything` with `field` set to `value`.
fn everything_with(field: &str, value: Value) -> Value {
    let mut instance: Value = valid_everything();
    instance[field] = value;
    instance
}

/// `valid_everything` without `field`.
fn everything_without(field: &str) -> Value {
    let mut instance: Value = valid_everything();
    if let Value::Object(object) = &mut instance {
        object.remove(field);
    }
    instance
}

fn everything_instances() -> Vec<Value> {
    vec![
        valid_everything(),
        everything_without("id"),
        everything_without("buyer"),
        everything_with("id", json!(1.5)),
        everything_with("id", json!(256)),
        everything_with("ratio", json!(0)),
        everything_with("ratio", json!(10)),
        everything_with("mixed", json!(0.5)),
        everything_with("mixed", json!(9)),
        everything_with("nicknames", json!([1])),
        everything_with("buyer", json!({"city": 1})),
        everything_with("buyer", json!({})),
        everything_with("mode", json!("Other")),
        everything_with("only", json!("Fast")),
        everything_with("shape", json!({"Square": {"side": 2}})),
        everything_with("shape", json!({"Square": {}})),
        everything_with("shape", json!({"Circle": 1, "Square": {"side": 2}})),
        everything_with("shape", json!("Circle")),
        everything_with("tags", json!(["a", "a"])),
        everything_with("triple", json!([])),
        everything_with("triple", json!([1, 2, 3, 4])),
        everything_with("limit", json!(-1)),
        everything_with("extra", json!(true)),
    ]
}

#[test]
fn the_draft_03_target_json_accepts_and_rejects_everything_as_the_model_does() {
    let instances: Vec<Value> = everything_instances();
    let expected: Vec<bool> = verdicts(model_accepts::<Everything>, &instances);
    let actual: Vec<bool> = verdicts(target_accepts::<Everything>, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn the_draft_03_model_tells_the_everything_instances_apart() {
    let mut expected: Vec<bool> = vec![false; 23];
    for accepted in [0, 14, 22] {
        expected[accepted] = true;
    }
    let actual: Vec<bool> = verdicts(model_accepts::<Everything>, &everything_instances());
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
fn the_draft_03_target_json_accepts_and_rejects_a_flattened_enum_as_the_model_does() {
    let instances: Vec<Value> = flat_instances();
    let expected: Vec<bool> = verdicts(model_accepts::<Flat>, &instances);
    let actual: Vec<bool> = verdicts(target_accepts::<Flat>, &instances);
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
fn the_draft_03_target_json_accepts_and_rejects_a_recursive_type_as_the_model_does() {
    let instances: Vec<Value> = node_instances();
    let expected: Vec<bool> = verdicts(model_accepts::<Node>, &instances);
    let actual: Vec<bool> = verdicts(target_accepts::<Node>, &instances);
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
fn the_draft_03_target_json_accepts_and_rejects_tagged_enums_as_the_model_does() {
    let instances: Vec<Value> = tagged_instances();
    let expected: Vec<bool> = verdicts(model_accepts::<Tagged>, &instances);
    let actual: Vec<bool> = verdicts(target_accepts::<Tagged>, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn draft_03_displays_as_draft_03() {
    let expected: String = "draft-03".to_string();
    let actual: String = TargetDialect::Draft03.to_string();
    assert_eq!(expected, actual);
}

#[test]
fn the_draft_03_document_names_the_draft_03_metaschema() {
    let expected: Value = json!("http://json-schema.org/draft-03/schema#");
    let actual: Value = generated::<Address>().to_value()["$schema"].clone();
    assert_eq!(expected, actual);
}

#[test]
fn the_draft_03_model_schema_uri_is_2020_12() {
    let expected: Option<String> = Some("https://json-schema.org/draft/2020-12/schema".to_string());
    let actual: Option<String> = generated::<Address>().into_schema().schema;
    assert_eq!(expected, actual);
}
