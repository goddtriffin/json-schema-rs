//! Codegen reads the subschemas the model keeps raw (`then`, `else`, `patternProperties` values)
//! in the dialect of the resource each part sits in, with the settings the document was parsed
//! with.

use json_schema_rs::{
    CodeGenSettings, IntegerSemantics, JsonSchemaSettings, Schema, SpecVersion, generate_rust,
};
use serde_json::{Value, json};

const DRAFT3: &str = "http://json-schema.org/draft-03/schema#";
const DRAFT4: &str = "http://json-schema.org/draft-04/schema#";
const DRAFT6: &str = "http://json-schema.org/draft-06/schema#";
const DRAFT7: &str = "http://json-schema.org/draft-07/schema#";
const DRAFT201909: &str = "https://json-schema.org/draft/2019-09/schema";
const DRAFT202012: &str = "https://json-schema.org/draft/2020-12/schema";

/// The code generated for `document`, or the error.
fn generated(document: &Value, settings: &JsonSchemaSettings) -> Result<String, String> {
    let schema: Schema =
        Schema::new_from_serde_value(document, settings).expect("the schema parses");
    generate_rust(&[schema][..], &CodeGenSettings::default())
        .map(|output| String::from_utf8(output.per_schema.concat()).expect("UTF-8"))
        .map_err(|error| error.to_string())
}

/// `outer` documents holding a raw subschema whose property `z` is `embedded`, in each keyword
/// that keeps one raw.
fn around(outer: &str, embedded: &Value) -> Vec<Value> {
    let raw: Value = json!({"properties": {"z": embedded}});
    let mut documents: Vec<Value> = vec![
        json!({"$schema": outer, "type": "object", "patternProperties": {"q": raw}}),
        // The raw subschema is itself inside another one.
        json!({"$schema": outer, "type": "object",
            "patternProperties": {"q": {"type": "object", "patternProperties": {"r": raw}}}}),
    ];
    if outer == DRAFT7 || outer == DRAFT202012 {
        documents.push(json!({"$schema": outer, "type": "object", "if": {}, "then": raw}));
        documents.push(json!({"$schema": outer, "type": "object", "if": {}, "else": raw}));
    }
    documents
}

#[test]
fn a_resource_below_a_raw_subschema_is_read_in_its_own_draft() {
    let cases: Vec<(&str, Value)> = vec![
        // Draft 6 does not define `extends`.
        (
            DRAFT3,
            json!({"$schema": DRAFT6, "id": "http://example.com/a", "extends": 5}),
        ),
        // A boolean bound came before draft 6, and an array of `items` before 2020-12.
        (
            DRAFT7,
            json!({"$schema": DRAFT4, "$id": "http://example.com/a", "type": "number",
                "minimum": 1, "exclusiveMinimum": true}),
        ),
        (
            DRAFT202012,
            json!({"$schema": DRAFT4, "$id": "http://example.com/a", "type": "number",
                "minimum": 1, "exclusiveMinimum": true}),
        ),
        (
            DRAFT202012,
            json!({"$schema": DRAFT201909, "$id": "http://example.com/a", "type": "array",
                "items": [{"type": "string"}]}),
        ),
        // Boolean schemas came in draft 6.
        (
            DRAFT4,
            json!({"$schema": DRAFT7, "id": "http://example.com/a", "properties": {"b": true}}),
        ),
    ];
    let documents: Vec<Value> = cases
        .iter()
        .flat_map(|(outer, embedded)| around(outer, embedded))
        .collect();
    let expected: Vec<(&Value, Option<String>)> =
        documents.iter().map(|document| (document, None)).collect();
    let actual: Vec<(&Value, Option<String>)> = documents
        .iter()
        .map(|document| {
            (
                document,
                generated(document, &JsonSchemaSettings::default()).err(),
            )
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_raw_subschema_is_read_with_the_settings_of_its_document() {
    let numeric: JsonSchemaSettings = JsonSchemaSettings::builder()
        .integer_semantics(IntegerSemantics::Numeric)
        .build();
    let forced4: JsonSchemaSettings = JsonSchemaSettings::builder()
        .forced_spec_version(SpecVersion::Draft04)
        .build();
    let expected: Vec<Option<String>> = vec![None, None];
    let actual: Vec<Option<String>> = vec![
        generated(
            &json!({"$schema": DRAFT4, "type": "object",
                "patternProperties": {"q": {"type": "string", "maxLength": 2.0}}}),
            &numeric,
        )
        .err(),
        generated(
            &json!({"$schema": DRAFT4, "type": "object", "patternProperties": {"q": {
                "properties": {"z": {"$schema": DRAFT7, "id": "http://example.com/a",
                    "type": "number", "minimum": 1, "exclusiveMinimum": true}}}}}),
            &forced4,
        )
        .err(),
    ];
    assert_eq!(expected, actual);
}

/// Only a schema whose `$schema` parsing does not know reaches codegen with a wrong value there.
#[test]
fn an_invalid_raw_subschema_is_reported_under_its_keyword() {
    let expected: Vec<Option<String>> = ["patternProperties", "then", "else"]
        .iter()
        .map(|keyword| {
            Some(format!(
                "invalid subschema: in \"{keyword}\": invalid \"minLength\" value \"a\" at root: expected a non-negative integer"
            ))
        })
        .collect();
    let wrong: Value = json!({"minLength": "a"});
    let actual: Vec<Option<String>> = [
        json!({"$schema": "http://example.com/unknown", "patternProperties": {"q": wrong}}),
        json!({"$schema": "http://example.com/unknown", "if": {}, "then": wrong}),
        json!({"$schema": "http://example.com/unknown", "if": {}, "else": wrong}),
    ]
    .iter()
    .map(|document| generated(document, &JsonSchemaSettings::default()).err())
    .collect();
    assert_eq!(expected, actual);
}
