//! A draft-3 schema loads exactly when draft 3's official metaschema accepts it, whether it is
//! parsed or read straight through serde, and for codegen as for the validator.

use json_schema_rs::{
    CodeGenSettings, CompiledSchema, ExclusiveBounds, FormatMode, JsonSchemaSettings, Registry,
    Schema, SpecVersion, generate_rust,
};
use serde_json::{Map, Value, json};
use std::fmt;

const DRAFT3: &str = "http://json-schema.org/draft-03/schema#";
const DRAFT4: &str = "http://json-schema.org/draft-04/schema#";

/// The official draft-3 metaschema, as published.
const METASCHEMA: &str = include_str!("draft_03/schema.json");

/// Every keyword of the metaschema.
const KEYWORDS: [&str; 29] = [
    "$ref",
    "$schema",
    "additionalItems",
    "additionalProperties",
    "default",
    "dependencies",
    "description",
    "disallow",
    "divisibleBy",
    "enum",
    "exclusiveMaximum",
    "exclusiveMinimum",
    "extends",
    "format",
    "id",
    "items",
    "maxItems",
    "maxLength",
    "maximum",
    "minItems",
    "minLength",
    "minimum",
    "pattern",
    "patternProperties",
    "properties",
    "required",
    "title",
    "type",
    "uniqueItems",
];

/// Whether draft 3's metaschema accepts a document.
struct Metaschema {
    schema: Schema,
}

impl Metaschema {
    /// Without its `format`s: a `$ref` such as `#`, which the metaschema itself writes, is no
    /// `uri`.
    fn new() -> Metaschema {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .format_mode(FormatMode::Annotation)
            .build();
        let schema: Schema =
            Schema::new_from_str(METASCHEMA, &settings).expect("the metaschema loads");
        Metaschema { schema }
    }

    /// The documents it accepts, in order.
    fn accepted<'a>(&self, documents: &'a [Value]) -> Vec<&'a Value> {
        let registry: Registry<'_> = Registry::new(&self.schema).expect("registry");
        let compiled: CompiledSchema =
            CompiledSchema::new(&registry).expect("the metaschema compiles");
        documents
            .iter()
            .filter(|document: &&Value| compiled.is_valid(*document))
            .collect()
    }
}

/// Whether each way of reading a schema takes it.
#[derive(Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is the answer of one way of reading"
)]
struct Loads {
    parsed: bool,
    parsed_from_text: bool,
    serde_built: bool,
    serde_built_codegen: bool,
}

impl Loads {
    const fn all(loads: bool) -> Loads {
        Loads {
            parsed: loads,
            parsed_from_text: loads,
            serde_built: loads,
            serde_built_codegen: loads,
        }
    }

    fn of(document: &Value) -> Loads {
        let settings: JsonSchemaSettings = JsonSchemaSettings::default();
        let unread: Option<Schema> = serde_json::from_value(document.clone()).ok();
        Loads {
            parsed: Schema::new_from_serde_value(document, &settings).is_ok(),
            parsed_from_text: Schema::new_from_str(&document.to_string(), &settings).is_ok(),
            serde_built: unread
                .as_ref()
                .is_some_and(|schema| Registry::new(schema).is_ok()),
            serde_built_codegen: unread.is_some_and(|schema| {
                generate_rust(&[schema][..], &CodeGenSettings::default()).is_ok()
            }),
        }
    }
}

impl fmt::Debug for Loads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "parsed: {}, from text: {}, serde-built: {}, in codegen: {}",
            self.parsed, self.parsed_from_text, self.serde_built, self.serde_built_codegen
        )
    }
}

/// `schema` with draft 3's `$schema`, unless it has one.
fn in_draft3(mut schema: Value) -> Value {
    if let Some(object) = schema.as_object_mut() {
        object.entry("$schema").or_insert_with(|| json!(DRAFT3));
    }
    schema
}

/// One value of every kind a keyword could be given: each JSON type, the edges of numbers, and
/// lists and objects of each, with and without repeats.
fn values() -> Vec<Value> {
    let huge: Value = serde_json::from_str("123456789012345678901234567890").expect("a number");
    vec![
        json!(null),
        json!(true),
        json!(false),
        json!(0),
        json!(1),
        json!(1.0),
        json!(2.5),
        json!(-1),
        json!(-1.0),
        json!(-0.5),
        json!(1e300),
        huge,
        json!("a"),
        json!(""),
        json!("any"),
        json!("string"),
        json!({}),
        json!({"type": "string"}),
        json!({"a": {}}),
        json!({"a": true}),
        json!({"a": false}),
        json!({"a": 1}),
        json!({"a": null}),
        json!({"a": "b"}),
        json!({"a": []}),
        json!({"a": ["b", "b"]}),
        json!({"a": ["b", 1]}),
        json!({"a": [{}]}),
        json!({"a": {"type": {}}}),
        json!({"a": {"type": ["any", "any"]}}),
        json!([]),
        json!([true]),
        json!([null]),
        json!([1]),
        json!([1, 1]),
        json!([1, 1.0]),
        json!([0, 0.0, 1]),
        json!([1, "1"]),
        json!([[1, {"a": 1}], [1.0, {"a": 1.0}]]),
        json!(["any"]),
        json!(["any", "any"]),
        json!(["string"]),
        json!(["string", "null"]),
        json!(["string", "string"]),
        json!(["string", "null", "string"]),
        json!(["custom", "custom"]),
        json!(["string", {}]),
        json!(["string", true]),
        json!(["string", 1]),
        json!(["string", null]),
        json!(["string", []]),
        json!([{}]),
        json!([{}, {}]),
        json!([{"minimum": 1}, {"minimum": 2}]),
        json!([{"minimum": 1}, {"minimum": 1.0}]),
        json!([{"type": "string"}, {"type": ["string"]}]),
        json!([{"type": {}}]),
        json!([{"disallow": {}}]),
        json!([{"required": ["a"]}]),
        json!(["any", {"enum": []}]),
        json!(["custom", {"exclusiveMinimum": true}]),
        json!([{"extends": true}]),
    ]
}

/// Whether a schema with `value` under `keyword` cannot be compared: `value` is a string that names
/// a document, place or draft that is not there, or a count.
///
/// Every draft refuses a count of 2^64 or more (DESIGN.md, *minLength / maxLength*), and serde
/// reads `1.0` in a typed field as `1`, so only parsing sees how it was written.
fn is_left_out(keyword: &str, value: &Value) -> bool {
    match keyword {
        "$ref" | "$schema" | "id" => value.is_string(),
        "maxItems" | "maxLength" | "minItems" | "minLength" => {
            value.as_f64().is_some_and(|n| n > 1e19) || *value == json!(1.0)
        }
        _ => false,
    }
}

/// Every keyword of the metaschema with every one of [`values`]; `minimum` and `maximum` beside
/// the exclusive bounds, which need them, and without.
fn keywords_with_values() -> Vec<Value> {
    let mut documents: Vec<Value> = Vec::new();
    for keyword in KEYWORDS {
        for value in values() {
            if is_left_out(keyword, &value) {
                continue;
            }
            documents.push(in_draft3(json!({keyword: value})));
            for bound in ["minimum", "maximum"] {
                if keyword.starts_with("exclusive") {
                    documents.push(in_draft3(json!({keyword: value, bound: 1})));
                }
            }
        }
    }
    documents
}

/// `schema` at every place where draft 3 reads a schema.
fn places(schema: &Value) -> Vec<Value> {
    [
        json!({"properties": {"a": schema}}),
        json!({"patternProperties": {"a": schema}}),
        json!({"additionalProperties": schema}),
        json!({"items": schema}),
        json!({"items": [{}, schema]}),
        json!({"items": [], "additionalItems": schema}),
        json!({"extends": schema}),
        json!({"extends": [schema, schema]}),
        json!({"type": [schema]}),
        json!({"type": ["any", schema]}),
        json!({"type": ["custom", schema]}),
        json!({"disallow": [schema]}),
        json!({"disallow": ["any", schema]}),
        json!({"dependencies": {"a": schema}}),
        json!({"properties": {"a": {"extends": [{"type": [{"items": schema}]}]}}}),
    ]
    .map(in_draft3)
    .to_vec()
}

/// What each way of reading `documents` says, beside what the metaschema says, where they differ.
fn differences(documents: &[Value]) -> Vec<(Value, Loads)> {
    let metaschema: Metaschema = Metaschema::new();
    let mut accepted = metaschema.accepted(documents).into_iter().peekable();
    documents
        .iter()
        .filter_map(|document: &Value| {
            let takes: bool = accepted
                .next_if(|next| std::ptr::eq(*next, document))
                .is_some();
            let loads: Loads = Loads::of(document);
            (loads != Loads::all(takes)).then(|| (document.clone(), loads))
        })
        .collect()
}

#[test]
fn the_keywords_are_those_of_the_metaschema() {
    let metaschema: Value = serde_json::from_str(METASCHEMA).expect("JSON");
    let properties: &Map<String, Value> = metaschema["properties"].as_object().expect("object");
    let mut expected: Vec<&str> = properties.keys().map(String::as_str).collect();
    expected.sort_unstable();
    let actual: Vec<&str> = KEYWORDS.to_vec();
    assert_eq!(expected, actual);
}

#[test]
fn every_keyword_takes_the_values_the_metaschema_takes() {
    let expected: Vec<(Value, Loads)> = Vec::new();
    let actual: Vec<(Value, Loads)> = differences(&keywords_with_values());
    assert_eq!(expected, actual);
}

#[test]
fn a_nested_schema_is_held_to_the_metaschema_at_every_place() {
    let schemas: [Value; 22] = [
        json!({}),
        json!({"type": {}}),
        json!({"type": [{}]}),
        json!({"type": []}),
        json!({"type": ["null", "null"]}),
        json!({"type": ["null", "any"]}),
        json!({"type": [true]}),
        json!({"disallow": {}}),
        json!({"disallow": [{}]}),
        json!({"disallow": []}),
        json!({"disallow": [{}, {}]}),
        json!({"disallow": [false]}),
        json!({"required": true}),
        json!({"required": ["a"]}),
        json!({"minimum": 1, "exclusiveMinimum": true}),
        json!({"exclusiveMinimum": true}),
        json!({"exclusiveMaximum": 1}),
        json!({"enum": [1, 1.0]}),
        json!({"enum": [1, "1"]}),
        json!({"maxLength": -1}),
        json!({"minLength": -1}),
        json!({"extends": [{}, {}]}),
    ];
    let documents: Vec<Value> = schemas.iter().flat_map(places).collect();
    let expected: Vec<(Value, Loads)> = Vec::new();
    let actual: Vec<(Value, Loads)> = differences(&documents);
    assert_eq!(expected, actual);
}

/// Documents for which the answers differ on purpose, or that need settings to be read in draft 3,
/// each with what the metaschema says and whether the schema parses, compiles and generates code.
#[test]
fn the_loader_differs_from_the_metaschema_only_where_it_reads_another_way() {
    let default: JsonSchemaSettings = JsonSchemaSettings::default();
    let forced: JsonSchemaSettings = JsonSchemaSettings::builder()
        .forced_spec_version(SpecVersion::Draft03)
        .build();
    let by_default: JsonSchemaSettings = JsonSchemaSettings::builder()
        .default_spec_version(SpecVersion::Draft03)
        .build();
    let numeric: JsonSchemaSettings = JsonSchemaSettings::builder()
        .exclusive_bounds(ExclusiveBounds::Numeric)
        .build();
    let boolean: JsonSchemaSettings = JsonSchemaSettings::builder()
        .exclusive_bounds(ExclusiveBounds::BooleanModifier)
        .build();
    let rows: Vec<(&JsonSchemaSettings, Value, [bool; 4])> = vec![
        // An embedded resource of another draft follows that draft's rules.
        (
            json!({"properties": {"a": {
                "id": "http://example.com/a", "$schema": DRAFT4, "required": ["b"]}}}),
            [false, true, true, true],
        ),
        // A reference is to a place that must be there; the metaschema reads any string.
        (json!({"$ref": "#/nowhere"}), [true, true, false, false]),
        // A pattern must be a regular expression, which the metaschema says with `format`; it is
        // read when the schema is compiled.
        (json!({"pattern": "("}), [true, true, false, false]),
        // Draft 3 does not define `definitions`: its schemas are checked where a `$ref` reaches
        // them, and by codegen, which gives each a type with or without one.
        (
            json!({"definitions": {"a": {"enum": [1, 1]}}}),
            [true, true, true, false],
        ),
        (
            json!({"definitions": {"a": {"type": {"type": "string"}}}}),
            [true, true, true, false],
        ),
        (
            json!({"definitions": {"a": {"type": ["string", "string"]}}}),
            [true, true, true, false],
        ),
        (
            json!({"$ref": "#/definitions/a", "definitions": {"a": {"enum": [1, 1]}}}),
            [true, true, false, false],
        ),
        // A boolean is no schema of draft 3, so a `$ref` cannot lead to one; without a `$ref`,
        // nothing reads it, and it gets no type.
        (
            json!({"$ref": "#/definitions/a", "definitions": {"a": true}}),
            [true, true, false, false],
        ),
        (json!({"definitions": {"a": true}}), [true; 4]),
        // Without a setting, a boolean document is not read in draft 3.
        (json!(false), [false, true, true, true]),
        // A count is below 2^64 in every draft. The metaschema takes one that is still an integer
        // when read: `serde_json` reads it as a float unless it keeps every digit.
        (
            serde_json::from_str(r#"{"minItems": 18446744073709551616}"#).expect("JSON"),
            [cfg!(feature = "arbitrary-precision"), false, false, false],
        ),
    ]
    .into_iter()
    .map(|(document, answers): (Value, [bool; 4])| (&default, document, answers))
    .chain([
        (&forced, json!(false), [false; 4]),
        (&forced, json!(true), [false; 4]),
        (&by_default, json!(false), [false; 4]),
        // The setting for exclusive bounds wins over the draft.
        (
            &numeric,
            json!({"exclusiveMinimum": 1}),
            [false, true, true, true],
        ),
        (
            &numeric,
            json!({"minimum": 1, "exclusiveMinimum": true}),
            [true, false, false, false],
        ),
        (&boolean, json!({"exclusiveMinimum": 1}), [false; 4]),
        (
            &boolean,
            json!({"minimum": 1, "exclusiveMinimum": true}),
            [true; 4],
        ),
    ])
    .collect();
    let expected: Vec<(Value, [bool; 4])> = rows
        .iter()
        .map(|(_, document, answers)| (in_draft3(document.clone()), *answers))
        .collect();
    let metaschema: Metaschema = Metaschema::new();
    let actual: Vec<(Value, [bool; 4])> = rows
        .iter()
        .zip(&expected)
        .map(|((settings, _, _), (document, _))| {
            let accepted: bool = !metaschema
                .accepted(std::slice::from_ref(document))
                .is_empty();
            let schema: Option<Schema> = Schema::new_from_serde_value(document, settings).ok();
            let compiles: bool = schema.as_ref().is_some_and(|schema: &Schema| {
                Registry::new(schema).is_ok_and(|registry| CompiledSchema::new(&registry).is_ok())
            });
            let parses: bool = schema.is_some();
            let generates: bool = schema.is_some_and(|schema: Schema| {
                generate_rust(&[schema][..], &CodeGenSettings::default()).is_ok()
            });
            (document.clone(), [accepted, parses, compiles, generates])
        })
        .collect();
    assert_eq!(expected, actual);
}
