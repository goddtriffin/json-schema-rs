//! The keyword values draft 3's metaschema forbids are refused wherever draft 3 reads a schema,
//! whatever keywords sit beside them, and nowhere else.

use json_schema_rs::{
    CodeGenError, CodeGenInput, CodeGenSettings, CompiledSchema, DialectSettings, ExclusiveBounds,
    FormatMode, GenerateRustOutput, InputFormat, JsonSchemaSettings, JsonSchemaSettingsBuilder,
    Registry, RegistryBuilder, RegistryError, Schema, SpecVersion, generate_rust, validate,
};
use serde_json::{Value, json};
use std::collections::HashMap;

const DRAFT3: &str = "http://json-schema.org/draft-03/schema#";

/// The errors of parsing one document, from a `Value` and from text.
type Errors = (Vec<String>, Vec<String>);

/// What a wrong `type` or `disallow` is told.
const TYPES: &str = "a type name, or an array of distinct type names and schemas (put a schema in \
                     an array)";

/// What a `required` that is no boolean is told.
const REQUIRED: &str = "a boolean: put \"required\": true in the property's own schema (an array of \
                        names is draft 4's form, which `lenient_draft3_keywords` accepts)";

/// What an `exclusiveMinimum` that is no boolean is told.
const EXCLUSIVE_MINIMUM: &str = "a boolean beside \"minimum\" (a number is draft 6's form, which \
                                 `lenient_draft3_keywords` accepts)";

/// Values the keywords only draft 3 defines do not take, with what the error says it expects.
fn wrong_values() -> Vec<(&'static str, Value, &'static str)> {
    let positive: &str = "a number strictly greater than 0";
    let schemas: &str = "a schema (an object) or an array of schemas (objects)";
    vec![
        ("divisibleBy", json!(-1), positive),
        ("divisibleBy", json!(0), positive),
        ("divisibleBy", json!("2"), positive),
        ("divisibleBy", json!(null), positive),
        ("extends", json!(5), schemas),
        ("extends", json!("a"), schemas),
        ("extends", json!(true), schemas),
        ("extends", json!(false), schemas),
        ("extends", json!([{}, true]), schemas),
        ("extends", json!([{}, 5]), schemas),
        ("disallow", json!(5), TYPES),
        ("disallow", json!(false), TYPES),
        ("disallow", json!([true]), TYPES),
        ("disallow", json!(["string", 5]), TYPES),
        ("disallow", json!([{}, null]), TYPES),
        ("disallow", json!({}), TYPES),
        ("disallow", json!({"minimum": 3}), TYPES),
        ("disallow", json!(["string", "string"]), TYPES),
        ("disallow", json!(["any", "string", "any"]), TYPES),
        ("disallow", json!(["custom", "custom"]), TYPES),
        ("disallow", json!([{}, {}]), TYPES),
        (
            "disallow",
            json!([{"minimum": 1}, "null", {"minimum": 1.0}]),
            TYPES,
        ),
    ]
}

/// Values draft 3 does not take for keywords other drafts define as well, with what the error
/// says it expects.
fn wrong_shared_values() -> Vec<(&'static str, Value, &'static str)> {
    let distinct: &str = "an array of distinct values, at least one";
    vec![
        ("type", json!(true), TYPES),
        ("type", json!([true]), TYPES),
        ("type", json!(["string", false]), TYPES),
        ("type", json!({}), TYPES),
        ("type", json!({"type": "string"}), TYPES),
        ("type", json!(["null", "null"]), TYPES),
        ("type", json!(["any", "any"]), TYPES),
        ("type", json!(["custom", "string", "custom"]), TYPES),
        ("type", json!([{}, {}]), TYPES),
        (
            "type",
            json!(["string", {"minimum": 1}, {"minimum": 1.0}]),
            TYPES,
        ),
        ("enum", json!([]), distinct),
        ("enum", json!([1, 1]), distinct),
        ("enum", json!([1, "a", 1.0]), distinct),
        (
            "exclusiveMinimum",
            json!(true),
            "a boolean beside \"minimum\"",
        ),
        (
            "exclusiveMaximum",
            json!(false),
            "a boolean beside \"maximum\"",
        ),
        ("maxLength", json!("1"), "an integer"),
        (
            "maxLength",
            json!(-1.0),
            "an integer written without a fraction or exponent",
        ),
        (
            "maxLength",
            json!(1e300),
            "an integer written without a fraction or exponent",
        ),
        (
            "items",
            json!([true]),
            "a schema (an object) or an array of schemas (objects)",
        ),
        (
            "items",
            json!([{}, 5]),
            "a schema (an object) or an array of schemas (objects)",
        ),
    ]
}

/// Every value draft 3 refuses, with what the error says it expects.
fn all_wrong_values() -> Vec<(&'static str, Value, &'static str)> {
    let mut values: Vec<(&'static str, Value, &'static str)> = wrong_values();
    values.extend(wrong_shared_values());
    values
}

/// Values each keyword takes.
fn right_values() -> Vec<(&'static str, Value)> {
    vec![
        ("divisibleBy", json!(2)),
        ("divisibleBy", json!(0.5)),
        ("extends", json!({"minimum": 1})),
        ("extends", json!([])),
        ("extends", json!([{"minimum": 1}, {"divisibleBy": 2}])),
        ("extends", json!([{"minimum": 1}, {"minimum": 1}])),
        ("disallow", json!("string")),
        ("disallow", json!("any")),
        ("disallow", json!("not-a-type")),
        ("disallow", json!([])),
        ("disallow", json!(["string"])),
        ("disallow", json!([{"minimum": 3}])),
        ("disallow", json!(["string", {"minimum": 3}])),
        ("disallow", json!(["string", {"type": "string"}])),
        ("disallow", json!([{"minimum": 1}, {"maximum": 1}])),
        ("type", json!([])),
        ("type", json!([{"minimum": 3}])),
        ("type", json!(["string", "null"])),
        ("maxLength", json!(-1)),
        ("enum", json!([1, "1", [1]])),
    ]
}

/// Booleans where a schema goes, which `lenient_booleans` reads only in draft 4.
#[test]
fn lenient_booleans_does_not_reach_them() {
    let lenient: JsonSchemaSettings = JsonSchemaSettings::builder().lenient_booleans(true).build();
    let mut expected: Vec<Errors> = Vec::new();
    let mut actual: Vec<Errors> = Vec::new();
    for (keyword, value, takes) in all_wrong_values() {
        for beside in [json!({}), json!({"not": {}})] {
            let mut schema: Value = beside;
            schema["$schema"] = json!(DRAFT3);
            schema[keyword] = value.clone();
            expected.push(both(refusal(keyword, &value, "root", takes)));
            actual.push(errors(&schema, &lenient));
        }
    }
    assert_eq!(expected, actual);
}

/// The settings that apply draft 4's keywords in draft 3.
fn lenient_keywords() -> JsonSchemaSettings {
    JsonSchemaSettings::builder()
        .lenient_draft3_keywords(true)
        .build()
}

/// The error for `value` of `keyword` in the schema at `path`.
fn refusal(keyword: &str, value: &Value, path: &str, takes: &str) -> String {
    format!("invalid \"{keyword}\" value {value} at {path}: expected {takes}")
}

/// Every position of a draft-3 document that holds a schema: the document around `schema`, and
/// where an error in it points.
fn positions(schema: &Value) -> Vec<(Value, &'static str)> {
    let mut root: Value = schema.clone();
    root["$schema"] = json!(DRAFT3);
    let mut positions: Vec<(Value, &'static str)> = vec![(root, "root")];
    positions.extend(
        [
            (json!({"properties": {"a": schema}}), "/properties/a"),
            (
                json!({"patternProperties": {"a": schema}}),
                "/patternProperties/a",
            ),
            (
                json!({"additionalProperties": schema}),
                "/additionalProperties",
            ),
            (json!({"items": schema}), "/items"),
            (json!({"items": [{}, schema]}), "/items/1"),
            (
                json!({"items": [{}], "additionalItems": schema}),
                "/additionalItems",
            ),
            (json!({"extends": schema}), "/extends"),
            (json!({"extends": [{}, schema]}), "/extends/1"),
            (json!({"type": ["string", schema]}), "/type/1"),
            (json!({"type": ["any", schema]}), "/type/1"),
            (json!({"disallow": [schema]}), "/disallow/0"),
            (json!({"disallow": ["string", schema]}), "/disallow/1"),
            (json!({"dependencies": {"a": schema}}), "/dependencies/a"),
            (
                json!({"$ref": "#/definitions/a", "definitions": {"a": schema}}),
                "/definitions/a",
            ),
            (
                json!({"properties": {"a": {"items": {"extends": schema}}}}),
                "/properties/a/items/extends",
            ),
        ]
        .map(|(mut document, path): (Value, &'static str)| {
            document["$schema"] = json!(DRAFT3);
            (document, path)
        }),
    );
    positions
}

/// The [`positions`] whose values are checked: draft 3 defines no `definitions`, so its content is
/// data unless `lenient_draft3_keywords` applies the keyword.
fn checked_positions(schema: &Value, lenient: bool) -> Vec<(Value, &'static str)> {
    positions(schema)
        .into_iter()
        .filter(|(_, path): &(Value, &str)| lenient || *path != "/definitions/a")
        .collect()
}

/// The errors of parsing `document`, read from a `Value` and from text.
fn errors(document: &Value, settings: &JsonSchemaSettings) -> Errors {
    let messages = |parsed: Result<Schema, json_schema_rs::JsonSchemaParseErrors>| -> Vec<String> {
        parsed.map_or_else(
            |errors| errors.iter().map(ToString::to_string).collect(),
            |_| Vec::new(),
        )
    };
    (
        messages(Schema::new_from_serde_value(document, settings)),
        messages(Schema::new_from_str(&document.to_string(), settings)),
    )
}

fn default_errors(document: &Value) -> Errors {
    errors(document, &JsonSchemaSettings::default())
}

/// `message` from a `Value` and from text.
fn both(message: String) -> Errors {
    (vec![message.clone()], vec![message])
}

#[test]
fn a_wrong_value_is_refused_at_every_schema_position_alone_and_beside_other_keywords() {
    let mut expected: Vec<(Value, Errors)> = Vec::new();
    let mut actual: Vec<(Value, Errors)> = Vec::new();
    for (keyword, value, takes) in all_wrong_values() {
        for beside in [
            json!({}),
            json!({"not": {}}),
            json!({"minLength": 1, "title": "t"}),
            json!({"x-unknown": 1}),
        ] {
            let mut schema: Value = beside;
            schema[keyword] = value.clone();
            for settings in [JsonSchemaSettings::default(), lenient_keywords()] {
                for (document, path) in checked_positions(&schema, settings.lenient_draft3_keywords)
                {
                    expected.push((
                        document.clone(),
                        both(refusal(keyword, &value, path, takes)),
                    ));
                    actual.push((document.clone(), errors(&document, &settings)));
                }
            }
        }
    }
    assert_eq!(expected, actual);
}

#[test]
fn every_wrong_value_in_a_document_is_reported() {
    let expected: Errors = {
        let messages: Vec<String> = vec![
            r#"invalid "disallow" value 5 at root: expected a type name, or an array of distinct type names and schemas (put a schema in an array)"#.to_string(),
            r#"invalid "extends" value 5 at root: expected a schema (an object) or an array of schemas (objects)"#.to_string(),
            r#"invalid "divisibleBy" value -1 at /properties/a: expected a number strictly greater than 0"#.to_string(),
        ];
        (messages.clone(), messages)
    };
    let actual: Errors = default_errors(&json!({
        "$schema": DRAFT3,
        "disallow": 5,
        "extends": 5,
        "properties": {"a": {"divisibleBy": -1}, "b": {"divisibleBy": 2}},
    }));
    assert_eq!(expected, actual);
}

#[test]
fn a_right_value_loads_at_every_schema_position() {
    let mut expected: Vec<(Value, Errors)> = Vec::new();
    let mut actual: Vec<(Value, Errors)> = Vec::new();
    for (keyword, value) in right_values() {
        for beside in [json!({}), json!({"not": {"type": "null"}})] {
            let mut schema: Value = beside;
            schema[keyword] = value.clone();
            for settings in [JsonSchemaSettings::default(), lenient_keywords()] {
                for (document, _) in positions(&schema) {
                    expected.push((document.clone(), (Vec::new(), Vec::new())));
                    actual.push((document.clone(), errors(&document, &settings)));
                }
            }
        }
    }
    assert_eq!(expected, actual);
}

#[test]
fn a_wrong_value_in_data_or_under_an_unknown_keyword_is_left_alone() {
    let data: Value = json!({"divisibleBy": -1, "extends": 5, "disallow": 5});
    let expected: Vec<Errors> = vec![(Vec::new(), Vec::new()); 4];
    let actual: Vec<Errors> = [
        json!({"$schema": DRAFT3, "enum": [data]}),
        json!({"$schema": DRAFT3, "default": data}),
        json!({"$schema": DRAFT3, "x-unknown": data}),
        // Property names, not keywords.
        json!({"$schema": DRAFT3, "properties": {"divisibleBy": {}, "extends": {}, "disallow": {}}}),
    ]
    .iter()
    .map(default_errors)
    .collect();
    assert_eq!(expected, actual);
}

/// Another draft does not define the names, so any value stays an unknown key, alone and beside
/// a keyword the check looks at.
#[test]
fn the_names_take_any_value_in_other_drafts() {
    let mut expected: Vec<(Value, Value)> = Vec::new();
    let mut actual: Vec<(Value, Value)> = Vec::new();
    for draft in [
        "http://json-schema.org/draft-04/schema#",
        "http://json-schema.org/draft-06/schema#",
        "http://json-schema.org/draft-07/schema#",
        "https://json-schema.org/draft/2019-09/schema",
        "https://json-schema.org/draft/2020-12/schema",
    ] {
        for (keyword, value, _) in wrong_values() {
            for beside in [json!({}), json!({"not": {"type": "null"}})] {
                let mut schema: Value = beside;
                schema[keyword] = value.clone();
                let document: Value = json!({"$schema": draft, "properties": {"a": schema}});
                let parsed: Schema =
                    Schema::new_from_str(&document.to_string(), &JsonSchemaSettings::default())
                        .expect("the names are unknown keywords here");
                expected.push((document.clone(), document.clone()));
                actual.push((document, serde_json::to_value(&parsed).expect("serialize")));
            }
        }
    }
    assert_eq!(expected, actual);
}

/// However draft 3 is chosen, the check runs; where another draft wins, it does not.
#[test]
#[expect(clippy::too_many_lines, reason = "one case per way to choose a draft")]
fn the_check_follows_the_draft_the_schema_is_read_in() {
    let builder = JsonSchemaSettings::builder;
    let build = JsonSchemaSettingsBuilder::build;
    let default3: JsonSchemaSettings = build(builder().default_spec_version(SpecVersion::Draft03));
    let forced3: JsonSchemaSettings = build(builder().forced_spec_version(SpecVersion::Draft03));
    let forced4: JsonSchemaSettings = build(builder().forced_spec_version(SpecVersion::Draft04));
    let openapi: JsonSchemaSettings = build(builder().input_format(InputFormat::OpenApi));
    let any: JsonSchemaSettings = JsonSchemaSettings::default();
    let draft7: &str = "http://json-schema.org/draft-07/schema#";
    let embedded = |outer: &str, inner: &str, id: &str| -> Value {
        json!({"$schema": outer, "properties": {"a": {
            "$schema": inner, id: "http://example.com/a", "divisibleBy": -1,
        }}})
    };
    let cases: Vec<(&str, Value, &JsonSchemaSettings, Option<&str>)> = vec![
        ("no $schema", json!({"divisibleBy": -1}), &any, None),
        (
            "default draft 3",
            json!({"divisibleBy": -1}),
            &default3,
            Some("root"),
        ),
        (
            "$schema over the default draft",
            json!({"$schema": draft7, "divisibleBy": -1}),
            &default3,
            None,
        ),
        (
            "draft 3 forced over $schema",
            json!({"$schema": draft7, "divisibleBy": -1}),
            &forced3,
            Some("root"),
        ),
        (
            "draft 4 forced over $schema",
            json!({"$schema": DRAFT3, "divisibleBy": -1}),
            &forced4,
            None,
        ),
        (
            "draft 3 in draft 4",
            embedded("http://json-schema.org/draft-04/schema#", DRAFT3, "id"),
            &any,
            Some("/properties/a"),
        ),
        (
            "draft 3 in draft 7",
            embedded(draft7, DRAFT3, "$id"),
            &any,
            Some("/properties/a"),
        ),
        (
            "draft 3 in draft 2020-12",
            embedded(
                "https://json-schema.org/draft/2020-12/schema",
                DRAFT3,
                "$id",
            ),
            &any,
            Some("/properties/a"),
        ),
        (
            "draft 7 in draft 3",
            embedded(DRAFT3, draft7, "id"),
            &any,
            None,
        ),
        (
            "OpenAPI 3.1 whose dialect is draft 3",
            json!({"openapi": "3.1.0", "info": {"title": "t", "version": "1"},
                "jsonSchemaDialect": DRAFT3,
                "components": {"schemas": {"Pet": {"divisibleBy": -1}}}}),
            &openapi,
            Some("/components/schemas/Pet"),
        ),
        (
            "OpenAPI 3.1",
            json!({"openapi": "3.1.0", "info": {"title": "t", "version": "1"},
                "components": {"schemas": {"Pet": {"divisibleBy": -1}}}}),
            &openapi,
            None,
        ),
        (
            "OpenAPI 3.0",
            json!({"openapi": "3.0.3", "info": {"title": "t", "version": "1"},
                "components": {"schemas": {"Pet": {"divisibleBy": -1}}}}),
            &openapi,
            None,
        ),
    ];
    let expected: Vec<(&str, Errors)> = cases
        .iter()
        .map(|(name, _, _, path)| {
            let messages: Vec<String> = path
                .iter()
                .map(|path| {
                    format!(
                        "invalid \"divisibleBy\" value -1 at {path}: expected a number strictly greater than 0"
                    )
                })
                .collect();
            (*name, (messages.clone(), messages))
        })
        .collect();
    let actual: Vec<(&str, Errors)> = cases
        .iter()
        .map(|(name, document, settings, _)| (*name, errors(document, settings)))
        .collect();
    assert_eq!(expected, actual);
}

/// A document a `$ref` loads, and a schema a `$ref` reaches under an unknown keyword, are
/// checked when the registry reads them.
#[test]
fn a_wrong_value_behind_a_ref_is_refused() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    let build = |root: Value| -> Vec<String> {
        let root: Schema = Schema::new_from_serde_value(&root, &settings).expect("the root loads");
        Registry::builder()
            .document("http://example.com/other.json", json!({"divisibleBy": -1}))
            .build(&root)
            .map_or_else(
                |errors| errors.iter().map(ToString::to_string).collect(),
                |_| Vec::new(),
            )
    };
    let expected: Vec<Vec<String>> = vec![
        vec![r#"$ref "http://example.com/other.json" at /properties/a ("http://example.com/other.json") does not resolve: "http://example.com/other.json" is not a valid schema: invalid "divisibleBy" value -1 at root: expected a number strictly greater than 0"#.to_string()],
        vec![r#""json-schema:///#/x-unknown" is not a valid schema: invalid "divisibleBy" value -1 at root: expected a number strictly greater than 0"#.to_string()],
    ];
    let actual: Vec<Vec<String>> = vec![
        build(
            json!({"$schema": DRAFT3, "properties": {"a": {"$ref": "http://example.com/other.json"}}}),
        ),
        build(
            json!({"$schema": DRAFT3, "properties": {"a": {"$ref": "#/x-unknown"}},
            "x-unknown": {"divisibleBy": -1}}),
        ),
    ];
    assert_eq!(expected, actual);
}

/// Codegen refuses a wrong value a `$ref` reaches under `definitions`, which draft 3 does not
/// define, as the validator does, also when the code it writes holds no validator.
#[test]
fn a_wrong_value_behind_a_ref_is_refused_by_codegen_as_by_the_validator() {
    let documents: Vec<Value> = [
        json!({"type": {}}),
        json!({"type": ["string", {}, {}]}),
        json!({"type": ["integer", "null", "null"]}),
        json!({"type": [true]}),
        json!({"disallow": {}}),
        json!({"enum": [1, 1.0]}),
        json!({"type": ["string", "null"]}),
    ]
    .into_iter()
    .map(|target: Value| {
        json!({"$schema": DRAFT3, "$ref": "#/definitions/a", "definitions": {"a": target}})
    })
    .collect();
    let judged = |schema: &Schema| -> (bool, bool) {
        let compiles: bool = Registry::new(schema)
            .is_ok_and(|registry: Registry<'_>| CompiledSchema::new(&registry).is_ok());
        (compiles, generated(schema).is_ok())
    };
    let expected: Vec<(&Value, [(bool, bool); 2])> = documents
        .iter()
        .enumerate()
        .map(|(index, document)| (document, [(index == 6, index == 6); 2]))
        .collect();
    let actual: Vec<(&Value, [(bool, bool); 2])> = documents
        .iter()
        .map(|document: &Value| {
            let parsed: Schema =
                Schema::new_from_serde_value(document, &JsonSchemaSettings::default())
                    .expect("an unknown keyword is not read");
            (document, [judged(&parsed), judged(&unparsed(document))])
        })
        .collect();
    assert_eq!(expected, actual);
}

/// `"type": []` names no type, so no value fits; `"disallow": []` forbids none.
#[test]
fn an_empty_type_rejects_every_value_and_an_empty_disallow_none() {
    let instances: [Value; 7] = [
        json!(null),
        json!(true),
        json!(1),
        json!(1.5),
        json!("a"),
        json!([]),
        json!({}),
    ];
    let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    let mut expected: Vec<(Value, bool)> = Vec::new();
    let mut actual: Vec<(Value, bool)> = Vec::new();
    for (schema, takes) in [
        (json!({"$schema": DRAFT3, "type": []}), false),
        (json!({"$schema": DRAFT3, "disallow": []}), true),
    ] {
        let parsed: Schema =
            Schema::new_from_serde_value(&schema, &settings).expect("the schema loads");
        for read in [parsed, unparsed(&schema)] {
            for instance in &instances {
                expected.push((schema.clone(), takes));
                actual.push((schema.clone(), validate(&read, instance).is_ok()));
            }
        }
    }
    assert_eq!(expected, actual);
}

/// A schema shorter than nothing takes no string, and says nothing of other values.
#[test]
fn a_negative_max_length_rejects_every_string() {
    let schema: Value = json!({"$schema": DRAFT3, "maxLength": -1});
    let expected: [[bool; 3]; 2] = [[false, false, true]; 2];
    let parsed: Schema = Schema::new_from_serde_value(&schema, &JsonSchemaSettings::default())
        .expect("the schema loads");
    let actual: [[bool; 3]; 2] = [parsed, unparsed(&schema)].map(|read: Schema| {
        [json!(""), json!("a"), json!(1)].map(|instance: Value| validate(&read, &instance).is_ok())
    });
    assert_eq!(expected, actual);
}

/// Two references to equal schemas in `type` or `disallow` stay two different schemas in the
/// output with every reference replaced, which loads and judges as before.
#[test]
fn a_dereferenced_schema_loads_and_keeps_every_verdict() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    let instances: [Value; 4] = [json!(null), json!(1), json!("a"), json!([])];
    let mut expected: Vec<(Value, Vec<bool>)> = Vec::new();
    let mut actual: Vec<(Value, Vec<bool>)> = Vec::new();
    for keyword in ["type", "disallow"] {
        let document: Value = json!({
            "$schema": DRAFT3,
            keyword: [{"$ref": "#/definitions/a"}, {"$ref": "#/definitions/b"}],
            "definitions": {"a": {"type": "string"}, "b": {"type": "string"}},
        });
        let schema: Schema =
            Schema::new_from_serde_value(&document, &settings).expect("the schema loads");
        let output: Value = Registry::new(&schema)
            .expect("registry")
            .dereference()
            .expect("dereferenced");
        let reloaded: Schema =
            Schema::new_from_serde_value(&output, &settings).expect("the output loads");
        let verdicts = |schema: &Schema| -> Vec<bool> {
            instances
                .iter()
                .map(|instance| validate(schema, instance).is_ok())
                .collect()
        };
        expected.push((document.clone(), verdicts(&schema)));
        actual.push((document, verdicts(&reloaded)));
    }
    assert_eq!(expected, actual);
}

/// The canonical form of a draft-3 schema that loads also loads, in canonical form already, and
/// judges every instance as the schema does.
#[test]
fn the_canonical_form_loads_and_keeps_every_verdict() {
    let instances: Vec<Value> = vec![
        json!(null),
        json!(1),
        json!(2),
        json!(3),
        json!(0.5),
        json!("a"),
        json!([]),
        json!([1, 2]),
        json!([2, "a"]),
        json!({}),
        json!({"a": 1}),
        json!({"a": 2}),
        json!({"a": "b"}),
        json!({"b": 3}),
        json!({"a": [1, 3]}),
    ];
    let canonical = |schema: &Schema| -> Value {
        Registry::builder()
            .build(schema)
            .expect("registry")
            .canonicalize()
            .expect("canonical form")
    };
    let verdicts = |schema: &Schema| -> Vec<bool> {
        instances
            .iter()
            .map(|instance| validate(schema, instance).is_ok())
            .collect()
    };
    let mut expected: Vec<(Value, Value, Vec<bool>)> = Vec::new();
    let mut actual: Vec<(Value, Value, Vec<bool>)> = Vec::new();
    for (keyword, value) in right_values() {
        for beside in [
            json!({}),
            json!({"not": {"type": "null"}, "multipleOf": 1, "allOf": [{"maximum": 9}]}),
        ] {
            let mut schema: Value = beside;
            schema[keyword] = value.clone();
            for settings in [JsonSchemaSettings::default(), lenient_keywords()] {
                for (document, _) in positions(&schema) {
                    let parsed: Schema = Schema::new_from_serde_value(&document, &settings)
                        .expect("the schema loads");
                    let form: Value = canonical(&parsed);
                    let reloaded: Schema = Schema::new_from_serde_value(&form, &settings)
                        .expect("the canonical form loads");
                    expected.push((document.clone(), form, verdicts(&parsed)));
                    actual.push((document, canonical(&reloaded), verdicts(&reloaded)));
                }
            }
        }
    }
    assert_eq!(expected, actual);
}

/// `document` read with serde's `Deserialize`, which skips what parsing does.
fn unparsed(document: &Value) -> Schema {
    serde_json::from_value(document.clone()).expect("serde reads any object")
}

/// The keyword and location of each value the registry refuses in `schema`.
fn registry_refusals(schema: &Schema) -> Vec<(String, String)> {
    let Err(errors) = Registry::builder().build(schema) else {
        return Vec::new();
    };
    errors
        .iter()
        .map(|error| match error {
            RegistryError::InvalidKeywordValue {
                location, keyword, ..
            } => (keyword.clone(), location.clone()),
            other => (String::new(), other.to_string()),
        })
        .collect()
}

/// The generated code, or each error.
type Generated = Result<Vec<Vec<u8>>, Vec<String>>;

/// What codegen says of `schema`.
fn generated(schema: &Schema) -> Generated {
    generated_with(schema, &CodeGenSettings::default())
}

/// What codegen says of `schema` with `settings`.
fn generated_with(schema: &Schema, settings: &CodeGenSettings) -> Generated {
    match generate_rust(&[schema.clone()][..], settings) {
        Ok(output) => Ok(output.per_schema),
        Err(CodeGenError::Batch { source, .. }) => match *source {
            CodeGenError::InvalidSchema(errors) => {
                Err(errors.iter().map(ToString::to_string).collect())
            }
            other => Err(vec![other.to_string()]),
        },
        Err(other) => Err(vec![other.to_string()]),
    }
}

/// Draft 3's other forms, which only draft 3 rewrites.
fn other_forms() -> Vec<(&'static str, Value)> {
    vec![
        ("dependencies", json!({"a": "b"})),
        ("dependencies", json!({"a": "b", "b": ["a"], "c": {}})),
        ("required", json!(true)),
        ("type", json!("any")),
        ("type", json!(["string", {"minimum": 3}])),
        ("type", json!(["any", {"minimum": 3}])),
    ]
}

#[test]
fn an_unparsed_schema_with_a_wrong_value_is_refused_by_the_registry_where_parsing_refuses_it() {
    let mut expected: Vec<(Value, Vec<(String, String)>)> = Vec::new();
    let mut actual: Vec<(Value, Vec<(String, String)>)> = Vec::new();
    for (keyword, value, _) in all_wrong_values() {
        for (document, path) in checked_positions(&json!({keyword: value}), false) {
            expected.push((
                document.clone(),
                // The root's JSON Pointer is empty.
                vec![(keyword.to_string(), path.replace("root", ""))],
            ));
            actual.push((document.clone(), registry_refusals(&unparsed(&document))));
        }
    }
    assert_eq!(expected, actual);
}

#[test]
fn an_unparsed_schema_with_a_wrong_value_is_refused_by_codegen_as_parsing_refuses_it() {
    let mut expected: Vec<(Value, Generated)> = Vec::new();
    let mut actual: Vec<(Value, Generated)> = Vec::new();
    for (keyword, value, _) in all_wrong_values() {
        for (document, _) in checked_positions(&json!({keyword: value}), false) {
            expected.push((document.clone(), Err(default_errors(&document).0)));
            actual.push((document.clone(), generated(&unparsed(&document))));
        }
    }
    assert_eq!(expected, actual);
}

#[test]
fn an_unparsed_schema_judges_and_generates_as_the_parsed_one() {
    type Outcome = (Vec<bool>, Generated);
    let instances: Vec<Value> = vec![
        json!(1),
        json!(2),
        json!("a"),
        json!([1, "a"]),
        json!({}),
        json!({"a": 1}),
        json!({"a": 2, "b": 3}),
        json!({"a": {"a": 1}}),
    ];
    let outcome = |schema: &Schema| -> Outcome {
        let verdicts: Vec<bool> = instances
            .iter()
            .map(|instance| validate(schema, instance).is_ok())
            .collect();
        (verdicts, generated(schema))
    };
    let mut expected: Vec<(Value, Outcome)> = Vec::new();
    let mut actual: Vec<(Value, Outcome)> = Vec::new();
    for (keyword, value) in right_values().into_iter().chain(other_forms()) {
        for (document, _) in positions(&json!({keyword: value})) {
            let parsed: Schema =
                Schema::new_from_serde_value(&document, &JsonSchemaSettings::default())
                    .expect("the schema parses");
            expected.push((document.clone(), outcome(&parsed)));
            actual.push((document.clone(), outcome(&unparsed(&document))));
        }
    }
    assert_eq!(expected, actual);
}

/// An embedded resource of another draft is read in its own.
#[test]
fn an_unparsed_schema_is_read_in_the_draft_of_each_resource() {
    let accepts_three = |document: &Value| -> Result<bool, Vec<String>> {
        let schema: Schema = unparsed(document);
        let registry: Registry<'_> = Registry::builder().build(&schema).map_err(|errors| {
            errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<String>>()
        })?;
        let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("the schema compiles");
        Ok(compiled.is_valid(&json!(3)))
    };
    let draft7: &str = "http://json-schema.org/draft-07/schema#";
    let expected: Vec<Result<bool, Vec<String>>> = vec![
        Err(vec![
            r#"the value of "divisibleBy" at /allOf/0 must be a number strictly greater than 0"#
                .to_string(),
        ]),
        Ok(true),
        Ok(true),
    ];
    let actual: Vec<Result<bool, Vec<String>>> = [
        json!({"$schema": draft7, "allOf": [
            {"$schema": DRAFT3, "$id": "http://example.com/a", "divisibleBy": -1}]}),
        json!({"$schema": DRAFT3, "extends": [
            {"$schema": draft7, "id": "http://example.com/a", "divisibleBy": -1}]}),
        json!({"$schema": draft7, "divisibleBy": -1}),
    ]
    .iter()
    .map(accepts_three)
    .collect();
    assert_eq!(expected, actual);
}

/// The draft-3 document `{"properties": {"a": {"$ref": OTHER}}}`, whose `$ref`d document
/// decides what `a` may be.
const OTHER: &str = "http://example.com/other";

/// Which of four instances are valid, or what is refused.
type Verdicts = Result<[bool; 4], String>;

/// Whether `root` accepts each of `{"a": 1}`, `{"a": 2}`, `{"a": 3}` and `{"a": 4}` with the
/// document `OTHER` that `add` gives the builder, or what is refused.
fn verdicts_behind_a_ref<'a>(
    root: &Schema,
    add: impl FnOnce(RegistryBuilder<'a>) -> RegistryBuilder<'a>,
) -> Verdicts {
    let registry: Registry<'_> = add(Registry::builder())
        .build(root)
        .map_err(|error| error.to_string())?;
    let compiled: CompiledSchema =
        CompiledSchema::new(&registry).map_err(|error| error.to_string())?;
    Ok([1, 2, 3, 4].map(|a: i32| compiled.is_valid(&json!({"a": a}))))
}

#[test]
fn an_unparsed_document_is_read_in_the_draft_of_the_resource_that_refers_to_it() {
    let draft3: Schema =
        unparsed(&json!({"$schema": DRAFT3, "properties": {"a": {"$ref": OTHER}}}));
    let draft4: Schema = unparsed(&json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "properties": {"a": {"$ref": OTHER}},
    }));
    let bound: Value = json!({"minimum": 1, "exclusiveMinimum": true});
    let embedding: Value = json!({
        "minimum": 1,
        "exclusiveMinimum": true,
        "allOf": [{"$schema": DRAFT3, "id": "http://example.com/embedded", "divisibleBy": 2}],
    });
    let extending: Value = json!({
        "extends": [{"$schema": DRAFT3, "id": "http://example.com/embedded", "divisibleBy": 2}],
    });
    let forms: Value = json!({"divisibleBy": 2, "extends": {"minimum": 3}});
    let wrong: Value = json!({"divisibleBy": "x"});
    let refused: &str =
        r#"the value of "divisibleBy" at root must be a number strictly greater than 0"#;
    let cases: Vec<(&Schema, Value, Verdicts)> = vec![
        (&draft3, bound.clone(), Ok([false, true, true, true])),
        (&draft4, bound, Ok([false, true, true, true])),
        // Draft 3 ignores `allOf`, draft 4 `extends`.
        (&draft3, embedding.clone(), Ok([false, true, true, true])),
        (&draft4, embedding, Ok([false, true, false, true])),
        (&draft3, extending.clone(), Ok([false, true, false, true])),
        (&draft4, extending, Ok([true; 4])),
        (&draft3, forms.clone(), Ok([false, false, false, true])),
        (&draft4, forms, Ok([true; 4])),
        (&draft3, wrong.clone(), Err(refused.to_string())),
        (&draft4, wrong, Ok([true; 4])),
    ];
    let mut expected: Vec<(Value, Verdicts)> = Vec::new();
    let mut actual: Vec<(Value, Verdicts)> = Vec::new();
    for (root, document, verdicts) in cases {
        let other: Schema = unparsed(&document);
        actual.push((
            document.clone(),
            verdicts_behind_a_ref(root, |builder| builder.parsed_document(OTHER, &other)),
        ));
        expected.push((document, verdicts));
    }
    assert_eq!(expected, actual);
}

/// An empty list or map beside draft 3's forms is still there once they are rewritten, and so is
/// every value the rewriting does not touch.
#[test]
fn an_unparsed_schema_keeps_what_sits_beside_draft_3_forms() {
    let documents: Vec<Value> = vec![
        json!({"anyOf": []}),
        json!({"oneOf": []}),
        json!({"allOf": []}),
        json!({"definitions": {}, "$defs": {}, "properties": {}}),
        json!({"anyOf": [], "type": ["string", {"minimum": 1}]}),
        json!({"properties": {"a": {"anyOf": [], "divisibleBy": 2}}}),
        json!({"const": null, "default": null}),
        json!({"type": [], "examples": []}),
        json!({"minimum": 1.0, "maximum": 1e2, "multipleOf": 0.1}),
        json!({"minimum": -0.0, "maximum": 18_446_744_073_709_551_615_u64}),
        json!({"x-b": {"z": 1.50, "a": null}, "x-a": [], "patternProperties": {"z": {}, "a": {}}}),
    ];
    let mut expected: Vec<(Value, String, Vec<bool>, Generated)> = Vec::new();
    let mut actual: Vec<(Value, String, Vec<bool>, Generated)> = Vec::new();
    for mut document in documents {
        document["$schema"] = json!(DRAFT3);
        document["divisibleBy"] = json!(2);
        let outcome = |schema: &Schema| -> (String, Vec<bool>, Generated) {
            let registry: Registry<'_> = Registry::builder().build(schema).expect("registry");
            (
                format!("{:?}", registry.root()),
                [json!(1), json!(2), json!("a"), json!({"a": 2}), json!(null)]
                    .iter()
                    .map(|instance| validate(schema, instance).is_ok())
                    .collect(),
                generated(schema),
            )
        };
        let parsed: Schema =
            Schema::new_from_serde_value(&document, &JsonSchemaSettings::default())
                .expect("the schema parses");
        let (model, verdicts, code): (String, Vec<bool>, Generated) = outcome(&parsed);
        expected.push((document.clone(), model, verdicts, code));
        let (model, verdicts, code): (String, Vec<bool>, Generated) = outcome(&unparsed(&document));
        actual.push((document, model, verdicts, code));
    }
    assert_eq!(expected, actual);
}

/// The settings a model carries are kept, though serde does not write them.
#[test]
fn an_unparsed_schema_keeps_its_settings_when_draft_3_forms_are_rewritten() {
    let settings: DialectSettings = DialectSettings {
        forced_spec_version: Some(SpecVersion::Draft03),
        format_mode: Some(FormatMode::Assertion),
        ..DialectSettings::default()
    };
    let mut schema: Schema = unparsed(&json!({"divisibleBy": 2, "format": "email"}));
    schema
        .as_object_mut()
        .expect("a schema object")
        .dialect_settings = Some(settings);
    let registry: Registry<'_> = Registry::builder().build(&schema).expect("registry");
    let expected: (Option<DialectSettings>, [bool; 4]) =
        (Some(settings), [false, true, true, false]);
    let actual: (Option<DialectSettings>, [bool; 4]) = (
        registry
            .root()
            .as_object()
            .and_then(|root| root.dialect_settings),
        [json!(3), json!(2), json!("a@example.com"), json!("a")]
            .map(|instance: Value| validate(&schema, &instance).is_ok()),
    );
    assert_eq!(expected, actual);
}

/// The registry keeps the caller's model when nothing in it needs rewriting.
#[test]
fn a_parsed_schema_is_not_copied_by_the_registry() {
    let mut expected: Vec<(Value, bool)> = Vec::new();
    let mut actual: Vec<(Value, bool)> = Vec::new();
    for (keyword, value) in right_values().into_iter().chain(other_forms()) {
        for beside in [
            json!({}),
            json!({"not": {}, "minimum": 1, "exclusiveMinimum": true}),
        ] {
            let mut schema: Value = beside;
            schema[keyword] = value.clone();
            for (document, _) in positions(&schema) {
                let parsed: Schema =
                    Schema::new_from_serde_value(&document, &JsonSchemaSettings::default())
                        .expect("the schema parses");
                let registry: Registry<'_> = Registry::builder().build(&parsed).expect("registry");
                let borrowed: bool = std::ptr::eq(
                    parsed.as_object().expect("a schema object"),
                    registry.root().as_object().expect("a schema object"),
                );
                expected.push((document.clone(), true));
                actual.push((document, borrowed));
            }
        }
    }
    assert_eq!(expected, actual);
}

/// What a caller adds to a parsed model is read like the rest.
#[test]
fn a_form_added_to_a_parsed_schema_is_read() {
    let changed = |keyword: &str, value: Value| -> Schema {
        let mut schema: Schema = Schema::new_from_serde_value(
            &json!({"$schema": DRAFT3, "properties": {"a": {"minimum": 1}}}),
            &JsonSchemaSettings::default(),
        )
        .expect("the schema parses");
        if let Some(Schema::Object(a)) = schema
            .as_object_mut()
            .and_then(|root| root.properties.get_mut("a"))
        {
            a.extensions.insert(keyword.to_string(), value);
        }
        schema
    };
    let expected: Vec<Verdicts> = vec![
        Ok([false, true, false, true]),
        Ok([false, true, true, true]),
        Err(
            r#"the value of "divisibleBy" at /properties/a must be a number strictly greater than 0"#
                .to_string(),
        ),
    ];
    let actual: Vec<Verdicts> = vec![
        verdicts_behind_a_ref(&changed("divisibleBy", json!(2)), |builder| builder),
        verdicts_behind_a_ref(&changed("exclusiveMinimum", json!(true)), |builder| builder),
        verdicts_behind_a_ref(&changed("divisibleBy", json!(-1)), |builder| builder),
    ];
    assert_eq!(expected, actual);
}

/// Draft 4's boolean bounds become the numeric ones, and one without its bound is dropped; draft 3
/// refuses that one.
#[test]
fn an_unparsed_schema_with_a_boolean_bound_generates_the_parsed_code() {
    let mut expected: Vec<(Value, Generated)> = Vec::new();
    let mut actual: Vec<(Value, Generated)> = Vec::new();
    for draft in [DRAFT3, "http://json-schema.org/draft-04/schema#"] {
        for bounds in [
            json!({"exclusiveMinimum": true}),
            json!({"exclusiveMaximum": false}),
            json!({"minimum": 1, "exclusiveMinimum": true}),
            json!({"maximum": 1, "exclusiveMaximum": false}),
        ] {
            if draft == DRAFT3 && bounds.as_object().is_some_and(|bounds| bounds.len() == 1) {
                continue;
            }
            let mut document: Value = bounds;
            document["$schema"] = json!(draft);
            document["type"] = json!("number");
            let parsed: Schema =
                Schema::new_from_serde_value(&document, &JsonSchemaSettings::default())
                    .expect("the schema parses");
            expected.push((document.clone(), generated(&parsed)));
            actual.push((document.clone(), generated(&unparsed(&document))));
        }
    }
    assert_eq!(expected, actual);
}

/// A custom metaschema based on draft 3.
const CUSTOM: &str = "http://example.com/metaschema";

/// Codegen reads each input in the draft it is read in: a custom metaschema based on draft 3
/// (which only the registry knows) for the inputs that name it.
#[test]
fn codegen_reads_an_unparsed_input_in_the_draft_the_registry_gives_it() {
    let custom: &str = CUSTOM;
    let form: Value = json!({"properties": {"a": {"type": "string", "required": true}}});
    let with = |draft: &str, title: &str, schema: &Value| -> Value {
        let mut schema: Value = schema.clone();
        schema["$schema"] = json!(draft);
        schema["title"] = json!(title);
        schema
    };
    // How many `a` are required fields.
    let required = |documents: [Value; 2]| -> usize {
        let schemas: [Schema; 2] = documents.map(|document: Value| unparsed(&document));
        let input: CodeGenInput<'_> = CodeGenInput::new()
            .schema_at("http://example.com/root", &schemas[0])
            .schema_at(OTHER, &schemas[1])
            .retriever(HashMap::from([(
                CUSTOM.to_string(),
                json!({"$schema": DRAFT3}),
            )]));
        let output: GenerateRustOutput =
            generate_rust(input, &CodeGenSettings::default()).expect("code");
        output
            .shared
            .into_iter()
            .chain(output.per_schema)
            .map(|code: Vec<u8>| {
                let code: String = String::from_utf8(code).expect("UTF-8");
                code.matches("pub a: String,").count()
            })
            .sum()
    };
    let refers: Value = json!({"properties": {"b": {"$ref": OTHER}}});
    let expected: [usize; 2] = [1, 2];
    let actual: [usize; 2] = [
        required([with(custom, "Root", &refers), with(custom, "Other", &form)]),
        required([with(custom, "Root", &form), with(custom, "Other", &form)]),
    ];
    assert_eq!(expected, actual);
}

/// Wrong values in the schemas that reading draft 3's forms drops (what `"any"` or an unknown type
/// name sits beside), in one it keeps, and beside a wrong value of draft 3's own.
fn wrong_values_in_forms() -> Vec<Value> {
    let wrong: Value = json!({"minLength": 1.5});
    [
        json!({"type": ["any", wrong]}),
        json!({"type": ["custom", wrong]}),
        json!({"type": ["string", wrong]}),
        json!({"disallow": ["any", wrong]}),
        json!({"disallow": ["custom", wrong]}),
        json!({"extends": [wrong, {"minLength": "a"}]}),
        json!({"extends": {"minItems": -1}, "divisibleBy": -1}),
        json!({"properties": {"a": {"type": ["any", wrong]}}}),
        json!({"type": ["any", {"pattern": 5}], "maxLength": 1.5}),
        json!({"type": ["any", {"exclusiveMinimum": true}]}),
        json!({"disallow": ["any", {"enum": []}]}),
        json!({"type": ["any", {"type": ["null", "null"]}]}),
    ]
    .into_iter()
    .map(|mut document: Value| {
        document["$schema"] = json!(DRAFT3);
        document
    })
    .collect()
}

#[test]
fn an_unparsed_schema_with_a_wrong_value_in_a_form_is_refused_by_codegen_as_parsing_refuses_it() {
    let expected: Vec<(Value, Generated)> = wrong_values_in_forms()
        .into_iter()
        .map(|document: Value| {
            let refused: Vec<String> = default_errors(&document).0;
            (document, Err(refused))
        })
        .collect();
    let actual: Vec<(Value, Generated)> = wrong_values_in_forms()
        .into_iter()
        .map(|document: Value| {
            let outcome: Generated = generated(&unparsed(&document));
            (document, outcome)
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn parsing_refuses_a_wrong_value_in_a_form() {
    let expected: Vec<(Value, bool)> = wrong_values_in_forms()
        .into_iter()
        .map(|document: Value| (document, true))
        .collect();
    let actual: Vec<(Value, bool)> = wrong_values_in_forms()
        .into_iter()
        .map(|document: Value| {
            let refused: bool = !default_errors(&document).0.is_empty();
            (document, refused)
        })
        .collect();
    assert_eq!(expected, actual);
}

/// Draft 3's counts are integers, written without a fraction or an exponent.
#[test]
fn a_count_written_as_a_float_in_a_form_is_refused_with_and_without_parsing() {
    let documents: Vec<Value> = ["1.0", "1e2"]
        .iter()
        .map(|count| {
            serde_json::from_str(&format!(
                r#"{{"$schema": "{DRAFT3}", "type": ["any", {{"minLength": {count}}}]}}"#
            ))
            .expect("JSON")
        })
        .collect();
    let expected: Vec<(bool, bool)> = vec![(true, true); 2];
    let actual: Vec<(bool, bool)> = documents
        .iter()
        .map(|document| {
            (
                !default_errors(document).0.is_empty(),
                generated(&unparsed(document)).is_err(),
            )
        })
        .collect();
    assert_eq!(expected, actual);
}

/// The later drafts' forms of `required` and of an exclusive bound are told draft 3's form and the
/// setting that accepts them, at load and behind a `$ref`, where only compiling reads them.
#[test]
fn a_later_draft_s_form_is_told_draft_3_s_form_and_the_setting() {
    let cases: [(&str, Value, &str); 3] = [
        ("required", json!(["a"]), REQUIRED),
        ("exclusiveMinimum", json!(1), EXCLUSIVE_MINIMUM),
        ("maxLength", json!("1"), "an integer"),
    ];
    let expected: Vec<(Errors, Vec<String>)> = cases
        .iter()
        .map(|(keyword, value, takes)| {
            (
                both(refusal(keyword, value, "root", takes)),
                vec![format!(
                    "/definitions/a: the value of \"{keyword}\" must be {takes}"
                )],
            )
        })
        .collect();
    let actual: Vec<(Errors, Vec<String>)> = cases
        .iter()
        .map(|(keyword, value, _)| {
            let target: Value = json!({"$schema": DRAFT3, *keyword: value});
            let document: Value = json!({"$schema": DRAFT3, "$ref": "#/definitions/a",
                "definitions": {"a": {*keyword: value}}});
            (default_errors(&target), compile_errors(&document))
        })
        .collect();
    assert_eq!(expected, actual);
}

/// The errors of compiling `document`, which loads.
fn compile_errors(document: &Value) -> Vec<String> {
    let schema: Schema = Schema::new_from_serde_value(document, &JsonSchemaSettings::default())
        .expect("the schema loads");
    let registry: Registry<'_> = Registry::new(&schema).expect("registry");
    CompiledSchema::new(&registry).map_or_else(
        |errors| errors.iter().map(ToString::to_string).collect(),
        |_| Vec::new(),
    )
}

/// With numeric bounds set, a bound is a limit of its own in draft 3 too, at the root, behind a
/// `$ref` and beside `extends`, also once the schema is written and read again.
#[test]
fn the_setting_for_numeric_bounds_applies_in_draft_3() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .exclusive_bounds(ExclusiveBounds::Numeric)
        .build();
    let documents: [Value; 4] = [
        json!({"$schema": DRAFT3, "exclusiveMinimum": 5}),
        json!({"$schema": DRAFT3, "minimum": 1, "exclusiveMinimum": 5}),
        json!({"$schema": DRAFT3, "$ref": "#/definitions/a",
            "definitions": {"a": {"exclusiveMinimum": 5}}}),
        json!({"$schema": DRAFT3, "exclusiveMinimum": 5, "extends": {"type": "integer"}}),
    ];
    let mut expected: Vec<(Value, [bool; 2])> = documents
        .iter()
        .map(|document| (document.clone(), [false, true]))
        .collect();
    // The model holds `extends` as a list.
    expected[3].0["extends"] = json!([{"type": "integer"}]);
    let actual: Vec<(Value, [bool; 2])> = documents
        .iter()
        .map(|document| {
            let schema: Schema =
                Schema::new_from_serde_value(document, &settings).expect("the schema loads");
            let written: Value = serde_json::to_value(&schema).expect("the schema is written");
            let again: Schema =
                Schema::new_from_serde_value(&written, &settings).expect("the output loads");
            let verdicts: [bool; 2] =
                [5, 6].map(|instance: i32| validate(&again, &json!(instance)).is_ok());
            (written, verdicts)
        })
        .collect();
    assert_eq!(expected, actual);
}

/// Codegen gives every `definitions` entry a type, so it names a wrong value there with or
/// without a `$ref` to it, and whether or not the types validate themselves.
#[test]
fn codegen_names_a_wrong_value_in_a_definition() {
    let target: Value = json!({"type": ["string", "string"]});
    let documents: [Value; 4] = [
        json!({"$schema": DRAFT3, "definitions": {"a": target}}),
        json!({"$schema": DRAFT3, "definitions": {"a": {"items": target}}}),
        json!({"$schema": DRAFT3, "definitions": {"a": target}, "$ref": "#/definitions/a"}),
        json!({"$schema": DRAFT3, "properties": {"p": {"$ref": "http://example.com/a"}},
            "definitions": {"a": {"id": "http://example.com/a", "type": ["string", "string"]}}}),
    ];
    let expected: Vec<[Generated; 2]> = [
        "/definitions/a",
        "/definitions/a/items",
        "/definitions/a",
        "/definitions/a",
    ]
    .into_iter()
    .map(|location| {
        [(); 2].map(|()| {
            Err(vec![format!(
                "the value of \"type\" at {location} must be {TYPES}"
            )])
        })
    })
    .collect();
    let actual: Vec<[Generated; 2]> = documents
        .iter()
        .map(|document| {
            let schema: Schema =
                Schema::new_from_serde_value(document, &JsonSchemaSettings::default())
                    .expect("draft 3 does not read definitions");
            [false, true].map(|validates| {
                generated_with(
                    &schema,
                    &CodeGenSettings::builder()
                        .self_validating(validates)
                        .build(),
                )
            })
        })
        .collect();
    assert_eq!(expected, actual);
}

/// A boolean is no schema of draft 3: as a document it is refused when read, and as the target of a
/// `$ref` when the reference is followed, by the validator, codegen and dereferencing.
#[test]
fn a_boolean_that_stands_for_a_schema_is_refused() {
    const TARGET: &str =
        "a schema (an object), since a \"$ref\" leads to it: a boolean is not a draft 3 schema";
    let forced: JsonSchemaSettings = JsonSchemaSettings::builder()
        .forced_spec_version(SpecVersion::Draft03)
        .build();
    let is_no_schema: &str = "a draft 3 schema is an object, not a boolean: write true as {} and false as {\"disallow\": \"any\"}";
    let loaded = |root: &Value| -> Vec<String> {
        let root: Schema = Schema::new_from_serde_value(root, &JsonSchemaSettings::default())
            .expect("the root loads");
        Registry::builder()
            .document("http://example.com/other.json", json!(false))
            .build(&root)
            .map_or_else(
                |errors| errors.iter().map(ToString::to_string).collect(),
                |_| Vec::new(),
            )
    };
    let reference: Value = json!({"$schema": DRAFT3, "$ref": "#/definitions/q",
        "properties": {"a": {"$ref": "#/definitions/q"}}, "definitions": {"q": true}});
    let schema: Schema = Schema::new_from_serde_value(&reference, &JsonSchemaSettings::default())
        .expect("draft 3 does not read definitions");
    let target: String = format!("/definitions: the value of \"q\" must be {TARGET}");
    let expected: Vec<Vec<String>> = vec![
        vec![format!("invalid JSON Schema: {is_no_schema}")],
        vec![format!("invalid JSON Schema: {is_no_schema}")],
        vec![format!(
            "$ref \"http://example.com/other.json\" at /properties/a (\"http://example.com/other.json\") does not resolve: \"http://example.com/other.json\" is not a valid schema: invalid JSON Schema: {is_no_schema}"
        )],
        vec![target.clone()],
        vec![format!(
            "the value of \"q\" at /definitions must be {TARGET}"
        )],
        vec![target],
        vec![format!(
            "root: the value of \"additionalProperties\" must be {TARGET}"
        )],
    ];
    let keyword: Value = json!({"$schema": DRAFT3, "additionalProperties": false,
        "properties": {"a": {"$ref": "#/additionalProperties"}}});
    let (from_value, from_text): Errors = errors(&json!(false), &forced);
    let actual: Vec<Vec<String>> = vec![
        from_value,
        from_text,
        loaded(
            &json!({"$schema": DRAFT3, "properties": {"a": {"$ref": "http://example.com/other.json"}}}),
        ),
        compile_errors(&reference),
        generated(&schema).expect_err("codegen refuses it"),
        vec![dereferenced(&reference).expect_err("it is not copied")],
        compile_errors(&keyword),
    ];
    assert_eq!(expected, actual);
}

/// A boolean schema a draft-3 schema refers to in a resource of a later draft is read in that draft.
#[test]
fn a_boolean_of_a_later_draft_may_be_referred_to_from_draft_3() {
    let document: Value = json!({"$schema": DRAFT3,
        "properties": {"a": {"$ref": "http://example.com/new#/$defs/q"}},
        "definitions": {"new": {"$id": "http://example.com/new", "id": "http://example.com/new",
            "$schema": "https://json-schema.org/draft/2020-12/schema", "$defs": {"q": false}}}});
    let expected: Vec<String> = Vec::new();
    let actual: Vec<String> = compile_errors(&document);
    assert_eq!(expected, actual);
}

/// `document` with every reference replaced, or the error.
fn dereferenced(document: &Value) -> Result<Value, String> {
    let schema: Schema = Schema::new_from_serde_value(document, &JsonSchemaSettings::default())
        .expect("the schema loads");
    Registry::new(&schema)
        .expect("registry")
        .dereference()
        .map_err(|error| error.to_string())
}

/// Dereferencing gives the error compiling gives for a wrong value it would copy, where rewriting
/// or dropping the value would leave a schema that loads.
#[test]
fn a_wrong_value_behind_a_ref_is_not_dereferenced() {
    let documents: Vec<Value> = [
        json!({"required": ["z"]}),
        json!({"type": ["string", "string"]}),
        json!({"properties": {"b": {"disallow": {}}}}),
        json!({"items": {"extends": true}}),
    ]
    .into_iter()
    .map(|target: Value| {
        json!({"$schema": DRAFT3, "properties": {"a": {"$ref": "#/definitions/q"}},
            "definitions": {"q": target}})
    })
    .collect();
    let expected: Vec<Result<Value, String>> = documents
        .iter()
        .map(|document| Err(compile_errors(document).swap_remove(0)))
        .collect();
    let actual: Vec<Result<Value, String>> = documents.iter().map(dereferenced).collect();
    assert_eq!(expected, actual);
}

/// A boolean inside a definition is named by codegen without a `$ref`, and by compiling and
/// dereferencing behind one.
#[test]
fn a_boolean_inside_a_definition_is_refused() {
    let definitions: [(Value, &str, &str); 2] = [
        (
            json!({"items": true}),
            "items",
            "a schema (an object) or an array of schemas (objects)",
        ),
        (
            json!({"properties": {"b": false}}),
            "properties",
            "an object whose values are schemas (objects)",
        ),
    ];
    let expected: Vec<[Vec<String>; 3]> = definitions
        .iter()
        .map(|(_, keyword, shape)| {
            let behind_a_ref: String =
                format!("/definitions/q: the value of \"{keyword}\" must be {shape}");
            [
                vec![format!(
                    "the value of \"{keyword}\" at /definitions/q must be {shape}"
                )],
                vec![behind_a_ref.clone()],
                vec![behind_a_ref],
            ]
        })
        .collect();
    let actual: Vec<[Vec<String>; 3]> = definitions
        .iter()
        .map(|(definition, _, _)| {
            let unreferenced: Value = json!({"$schema": DRAFT3, "definitions": {"q": definition}});
            let referenced: Value = json!({"$schema": DRAFT3, "$ref": "#/definitions/q",
                "definitions": {"q": definition}});
            let schema: Schema =
                Schema::new_from_serde_value(&unreferenced, &JsonSchemaSettings::default())
                    .expect("draft 3 does not read definitions");
            [
                generated(&schema).expect_err("codegen refuses it"),
                compile_errors(&referenced),
                vec![dereferenced(&referenced).expect_err("it is not copied")],
            ]
        })
        .collect();
    assert_eq!(expected, actual);
}
