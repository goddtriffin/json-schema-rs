//! The schemas of an `OpenAPI` 3.1 document are read by the rules of its `jsonSchemaDialect`,
//! whatever draft that names.

use json_schema_rs::{
    CodeGenSettings, InputFormat, JsonSchemaParseErrors, JsonSchemaSettings, OperationSchemas,
    Registry, Schema, generate_rust, validate,
};
use serde_json::{Value, json};

const DIALECTS: [&str; 7] = [
    "http://json-schema.org/draft-03/schema#",
    "http://json-schema.org/draft-04/schema#",
    "http://json-schema.org/draft-06/schema#",
    "http://json-schema.org/draft-07/schema#",
    "https://json-schema.org/draft/2019-09/schema",
    "https://json-schema.org/draft/2020-12/schema",
    "https://spec.openapis.org/oas/3.1/dialect/base",
];

fn settings() -> JsonSchemaSettings {
    JsonSchemaSettings::builder()
        .input_format(InputFormat::OpenApi)
        .openapi_operation_schemas(OperationSchemas::Included)
        .build()
}

/// An `OpenAPI` 3.1 document of `dialect` with `schemas` as its components.
fn document(dialect: &str, schemas: &Value) -> Value {
    json!({
        "openapi": "3.1.0",
        "info": {"title": "t", "version": "1"},
        "jsonSchemaDialect": dialect,
        "components": {"schemas": schemas},
    })
}

fn parse(document: &Value) -> Result<Schema, JsonSchemaParseErrors> {
    Schema::new_from_str(&document.to_string(), &settings())
}

/// The errors of parsing `document`, sorted; the ones of its registry when it parses.
fn errors(document: &Value) -> Vec<String> {
    let mut errors: Vec<String> = match parse(document) {
        Ok(schema) => Registry::new(&schema).map_or_else(
            |errors| errors.iter().map(ToString::to_string).collect(),
            |_| Vec::new(),
        ),
        Err(errors) => errors.iter().map(ToString::to_string).collect(),
    };
    errors.sort();
    errors
}

#[test]
fn a_wrong_keyword_value_in_a_component_is_refused_where_it_is_written() {
    let mut expected: Vec<(&str, Vec<String>)> = Vec::new();
    let mut actual: Vec<(&str, Vec<String>)> = Vec::new();
    for dialect in DIALECTS {
        // Draft 3's metaschema sets no minimum.
        let length: &str = if dialect.contains("draft-03") {
            "an integer"
        } else {
            "a non-negative integer"
        };
        expected.push((
            dialect,
            vec![
                format!(r#"invalid "maxLength" value "x" at /components/schemas/a~1b~0c d%25é/properties/p: expected {length}"#),
                r#"invalid "minLength" value -1 at /components/schemas/Pet: expected a non-negative integer"#.to_string(),
                r#"invalid "pattern" value 5 at /components/schemas/Pet/patternProperties/^x: expected a string"#.to_string(),
            ],
        ));
        actual.push((
            dialect,
            errors(&document(
                dialect,
                &json!({
                    "Pet": {"minLength": -1, "patternProperties": {"^x": {"pattern": 5}}},
                    "a/b~c d%25é": {"properties": {"p": {"maxLength": "x"}}},
                }),
            )),
        ));
    }
    assert_eq!(expected, actual);
}

/// `{"minLength": -1}` wherever an operation holds a schema.
#[test]
fn a_wrong_keyword_value_in_an_operation_is_refused() {
    let wrong: Value = json!({"schema": {"minLength": -1}});
    let content: Value = json!({"application/json": wrong});
    let operation: Value = json!({
        "operationId": "op",
        "parameters": [{"name": "q", "in": "query", "schema": {"minLength": -1}}],
        "requestBody": {"content": content},
        "responses": {"200": {"headers": {"X-H": wrong}, "content": content}},
    });
    let count = |dialect: &str| -> usize {
        let mut document: Value = document(dialect, &json!({}));
        document["paths"] = json!({"/a": {"post": operation}});
        document["webhooks"] = json!({"hook": {"post": {
            "operationId": "hooked", "requestBody": {"content": content},
        }}});
        errors(&document).len()
    };
    let expected: Vec<usize> = vec![count("https://json-schema.org/draft/2020-12/schema"); 7];
    let actual: Vec<usize> = DIALECTS.map(count).to_vec();
    assert_eq!((true, expected), (actual[0] > 0, actual));
}

#[test]
fn a_component_with_its_own_dialect_is_checked_by_its_rules() {
    let expected: Vec<Vec<String>> = vec![
        vec![
            r#"invalid "divisibleBy" value -1 at /components/schemas/Three: expected a number strictly greater than 0"#.to_string(),
        ];
        DIALECTS.len()
    ];
    let actual: Vec<Vec<String>> = DIALECTS
        .iter()
        .map(|dialect| {
            errors(&document(
                dialect,
                &json!({
                    "Three": {
                        "$schema": "http://json-schema.org/draft-03/schema#",
                        "$id": "http://example.com/three",
                        "id": "http://example.com/three",
                        "divisibleBy": -1,
                    },
                    "Seven": {
                        "$schema": "http://json-schema.org/draft-07/schema#",
                        "$id": "http://example.com/seven",
                        "id": "http://example.com/seven",
                        "divisibleBy": -1,
                    },
                }),
            ))
        })
        .collect();
    assert_eq!(expected, actual);
}

/// Each keyword that holds schemas only in old drafts, with a reference to another component.
#[test]
fn a_reference_under_a_keyword_of_the_dialect_reaches_its_component() {
    let reference: Value = json!({"$ref": "#/components/schemas/Text"});
    let cases: Vec<(&str, Value, Value)> = vec![
        (DIALECTS[0], json!({"items": [reference]}), json!([1])),
        (
            DIALECTS[3],
            json!({"items": [{}], "additionalItems": reference}),
            json!([1, 1]),
        ),
        (DIALECTS[4], json!({"items": [reference]}), json!([1])),
        (DIALECTS[0], json!({"extends": reference}), json!(1)),
        (DIALECTS[0], json!({"extends": [reference]}), json!(1)),
        (DIALECTS[0], json!({"disallow": [reference]}), json!("a")),
        (DIALECTS[0], json!({"type": ["null", reference]}), json!(1)),
    ];
    let expected: Vec<(bool, bool)> = vec![(true, false); cases.len()];
    let actual: Vec<(bool, bool)> = cases
        .iter()
        .map(|(dialect, holder, refused)| {
            let mut settings: JsonSchemaSettings = settings();
            settings.openapi_schema = Some("Holder".to_string());
            let document: Value = document(
                dialect,
                &json!({"Text": {"type": "string"}, "Holder": holder}),
            );
            let schema: Schema =
                Schema::new_from_str(&document.to_string(), &settings).expect("it loads");
            (
                Registry::new(&schema).is_ok(),
                validate(&schema, refused).is_ok(),
            )
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn the_generated_types_have_the_components_names() {
    let types = |dialect: &str| -> Vec<String> {
        let schema: Schema = parse(&document(
            dialect,
            &json!({
                "Pet": {"type": "object", "properties": {"tag": {"$ref": "#/components/schemas/a-tag"}}},
                "a-tag": {"type": "object", "properties": {"name": {"type": "string"}}},
            }),
        ))
        .expect("the document loads");
        let output = generate_rust(&[schema], &CodeGenSettings::default()).expect("codegen");
        String::from_utf8(output.per_schema[0].clone())
            .expect("UTF-8")
            .lines()
            .filter(|line| line.starts_with("pub struct") || line.contains("tag:"))
            .map(str::to_string)
            .collect()
    };
    let expected: Vec<Vec<String>> = vec![types(DIALECTS[5]); DIALECTS.len()];
    let actual: Vec<Vec<String>> = DIALECTS.map(types).to_vec();
    assert_eq!(expected, actual);
}
