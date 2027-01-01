//! A schema of drafts 0 to 2 loads exactly when its draft's official metaschema accepts it, whether
//! it is parsed or read straight through serde, and for codegen as for the validator.

#[path = "draft_00_02/mod.rs"]
mod draft_00_02;
mod loader_table;

use draft_00_02::{DRAFTS, hyper_schema_text, links_text, schema_text};
use json_schema_rs::{CompiledSchema, JsonSchemaSettings, Registry, Schema, SpecVersion};
use loader_table::{Loads, Metaschema, differences, values};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// Every keyword of each draft's metaschema.
fn keywords(draft: u8) -> Vec<&'static str> {
    let mut keywords: Vec<&'static str> = vec![
        "additionalProperties",
        "contentEncoding",
        "default",
        "description",
        "disallow",
        "enum",
        "extends",
        "format",
        "items",
        "maxItems",
        "maxLength",
        "maximum",
        "maximumCanEqual",
        "minItems",
        "minLength",
        "minimum",
        "minimumCanEqual",
        "optional",
        "pattern",
        "properties",
        "requires",
        "title",
        "type",
    ];
    if draft == 2 {
        keywords.extend(["divisibleBy", "uniqueItems"]);
    } else {
        keywords.push("maxDecimal");
    }
    keywords.sort_unstable();
    keywords
}

/// Keywords the metaschema does not name, so that any value loads: those the hyper-schema and the
/// other drafts define. Not `$schema`: one that is not a string names no draft to read the schema by.
fn undefined_keywords(draft: u8) -> Vec<&'static str> {
    let mut keywords: Vec<&'static str> = vec![
        "$ref",
        "id",
        "links",
        "fragmentResolution",
        "additionalItems",
        "allOf",
        "const",
        "dependencies",
        "exclusiveMaximum",
        "exclusiveMinimum",
        "multipleOf",
        "not",
        "patternProperties",
        "required",
    ];
    if draft == 2 {
        keywords.push("maxDecimal");
    } else {
        keywords.extend(["divisibleBy", "uniqueItems"]);
    }
    keywords
}

/// `schema` with the `$schema` of `draft`, unless it has one.
fn in_draft(draft: u8, mut schema: Value) -> Value {
    if let Some(object) = schema.as_object_mut() {
        object
            .entry("$schema")
            .or_insert_with(|| json!(format!("http://json-schema.org/draft-0{draft}/schema#")));
    }
    schema
}

/// Whether a schema with `value` under `keyword` cannot be compared: `value` is a string that names
/// a document or place that is not there, or a count.
///
/// Every draft refuses a count of 2^64 or more (DESIGN.md, *minLength / maxLength*), and serde
/// reads `1.0` in a typed field as `1`, so only parsing sees how it was written.
fn is_left_out(keyword: &str, value: &Value) -> bool {
    match keyword {
        "$ref" | "id" => value.is_string(),
        "maxDecimal" | "maxItems" | "maxLength" | "minItems" | "minLength" => {
            value.as_f64().is_some_and(|n| n > 1e19) || *value == json!(1.0)
        }
        _ => false,
    }
}

/// Every keyword with every one of [`values`]; `minimum` and `maximum` beside `minimumCanEqual` and
/// `maximumCanEqual`, which need them, and without.
fn keywords_with_values(draft: u8) -> Vec<Value> {
    let mut documents: Vec<Value> = Vec::new();
    for keyword in keywords(draft).into_iter().chain(undefined_keywords(draft)) {
        for value in values() {
            if is_left_out(keyword, &value) {
                continue;
            }
            documents.push(in_draft(draft, json!({keyword: value})));
            for bound in ["minimum", "maximum"] {
                if keyword.ends_with("CanEqual") {
                    documents.push(in_draft(draft, json!({keyword: value, bound: 1})));
                }
            }
        }
    }
    documents
}

/// `schema` at every place where drafts 0 to 2 read a schema.
fn places(draft: u8, schema: &Value) -> Vec<Value> {
    [
        json!({"properties": {"a": schema}}),
        json!({"additionalProperties": schema}),
        json!({"items": schema}),
        json!({"items": [{}, schema]}),
        json!({"items": [], "additionalProperties": schema}),
        json!({"requires": schema}),
        json!({"properties": {"a": {"requires": schema}}}),
        json!({"extends": schema}),
        json!({"extends": [schema, schema]}),
        json!({"type": [schema]}),
        json!({"type": ["any", schema]}),
        json!({"type": ["custom", schema]}),
        json!({"properties": {"a": {"extends": [{"type": [{"items": schema}]}]}}}),
    ]
    .map(|document: Value| in_draft(draft, document))
    .to_vec()
}

/// [`differences`] in each draft, of the documents `documents` gives.
fn differences_in_each(documents: impl Fn(u8) -> Vec<Value>) -> Vec<(Value, Loads)> {
    DRAFTS
        .into_iter()
        .flat_map(|draft: u8| differences(&Metaschema::new(schema_text(draft)), &documents(draft)))
        .collect()
}

#[test]
fn the_keywords_are_those_of_each_metaschema() {
    let expected: Vec<Vec<String>> = DRAFTS
        .into_iter()
        .map(|draft: u8| {
            let metaschema: Value = serde_json::from_str(schema_text(draft)).expect("JSON");
            let properties: &Map<String, Value> =
                metaschema["properties"].as_object().expect("object");
            let mut names: Vec<String> = properties.keys().cloned().collect();
            names.sort_unstable();
            names
        })
        .collect();
    let actual: Vec<Vec<String>> = DRAFTS
        .into_iter()
        .map(|draft: u8| keywords(draft).into_iter().map(str::to_string).collect())
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn every_keyword_takes_the_values_its_metaschema_takes() {
    let expected: Vec<(Value, Loads)> = Vec::new();
    let actual: Vec<(Value, Loads)> = differences_in_each(keywords_with_values);
    assert_eq!(expected, actual);
}

#[test]
fn a_nested_schema_is_held_to_its_metaschema_at_every_place() {
    let schemas: Vec<Value> = vec![
        json!({}),
        json!(true),
        json!({"type": {}}),
        json!({"type": [{}, {}]}),
        json!({"type": []}),
        json!({"type": ["null", "null"]}),
        json!({"type": ["null", "any"]}),
        json!({"type": [true]}),
        json!({"disallow": [{}]}),
        json!({"disallow": []}),
        json!({"disallow": ["null", "null"]}),
        json!({"optional": true}),
        json!({"optional": 1}),
        json!({"requires": "b"}),
        json!({"requires": ["b"]}),
        json!({"required": ["a"]}),
        json!({"minimum": 1, "minimumCanEqual": false}),
        json!({"minimumCanEqual": false}),
        json!({"maximumCanEqual": true}),
        json!({"enum": []}),
        json!({"enum": [1, 1.0]}),
        json!({"maxLength": -1}),
        json!({"minLength": -1}),
        json!({"maxDecimal": 2}),
        json!({"maxDecimal": -1}),
        json!({"divisibleBy": 0}),
        json!({"uniqueItems": 1}),
        json!({"extends": [{}, {}]}),
        json!({"exclusiveMinimum": 1}),
    ];
    let expected: Vec<(Value, Loads)> = Vec::new();
    let actual: Vec<(Value, Loads)> = differences_in_each(|draft: u8| {
        schemas
            .iter()
            .flat_map(|schema: &Value| places(draft, schema))
            .collect()
    });
    assert_eq!(expected, actual);
}

/// Whether the official metaschemas of each draft load, and which of them each accepts, itself
/// included: in the order `schema`, `hyper-schema`, `links`.
#[test]
fn each_official_metaschema_loads_and_accepts_itself() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    let expected: Vec<(u8, [[bool; 3]; 2])> =
        DRAFTS.map(|draft: u8| (draft, [[true; 3]; 2])).to_vec();
    let actual: Vec<(u8, [[bool; 3]; 2])> = DRAFTS
        .map(|draft: u8| {
            let documents: [Value; 3] = [
                schema_text(draft),
                hyper_schema_text(draft),
                links_text(draft),
            ]
            .map(|text: &str| serde_json::from_str(text).expect("JSON"));
            let mut retriever: HashMap<String, Value> = HashMap::new();
            for (name, document) in ["schema", "hyper-schema", "links"].iter().zip(&documents) {
                retriever.insert(
                    format!("http://json-schema.org/draft-0{draft}/{name}"),
                    document.clone(),
                );
            }
            let accepts = |metaschema: &Value| -> [bool; 3] {
                let schema: Schema =
                    Schema::new_from_serde_value(metaschema, &settings).expect("it loads");
                let registry: Registry<'_> = Registry::builder()
                    .retriever(&retriever)
                    .build(&schema)
                    .expect("registry");
                let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("it compiles");
                [0, 1, 2].map(|index: usize| compiled.is_valid(&documents[index]))
            };
            (draft, [accepts(&documents[0]), accepts(&documents[1])])
        })
        .to_vec();
    assert_eq!(expected, actual);
}

#[test]
fn each_official_uri_names_its_draft_with_and_without_its_fragment() {
    let versions: [SpecVersion; 3] = [
        SpecVersion::Draft00,
        SpecVersion::Draft01,
        SpecVersion::Draft02,
    ];
    let uris: Vec<String> = DRAFTS
        .into_iter()
        .flat_map(|draft: u8| {
            ["schema", "schema#", "hyper-schema", "hyper-schema#"]
                .map(|name: &str| format!("http://json-schema.org/draft-0{draft}/{name}"))
        })
        .collect();
    let expected: Vec<Option<SpecVersion>> = versions
        .into_iter()
        .flat_map(|version: SpecVersion| [Some(version); 4])
        .collect();
    let actual: Vec<Option<SpecVersion>> = uris
        .iter()
        .map(|uri: &String| SpecVersion::from_schema_uri(uri))
        .collect();
    assert_eq!(expected, actual);
}
