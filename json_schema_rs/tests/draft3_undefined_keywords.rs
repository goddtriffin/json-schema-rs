//! The draft 4 keywords draft 3 does not define, in a draft-3 schema: every front end ignores them
//! as it ignores any unknown keyword, and applies them with `lenient_draft3_keywords`.

use json_schema_rs::lint::{LintRule, lint};
use json_schema_rs::reverse_code_gen::{
    GeneratedSchema, ReverseCodeGenError, ReverseCodeGenResult, ReverseCodeGenSettings,
    SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs::{
    CodeGenSettings, CompiledSchema, JsonSchema, JsonSchemaSettings, Registry, Schema,
    generate_rust, validate,
};
use serde_json::{Value, json};

const DRAFT3: &str = "http://json-schema.org/draft-03/schema#";
const DRAFT4: &str = "http://json-schema.org/draft-04/schema#";
const DRAFT202012: &str = "https://json-schema.org/draft/2020-12/schema";

fn default() -> JsonSchemaSettings {
    JsonSchemaSettings::default()
}

fn lenient() -> JsonSchemaSettings {
    JsonSchemaSettings::builder()
        .lenient_draft3_keywords(true)
        .build()
}

/// Each keyword with a value, and an instance the value refuses.
fn keywords() -> Vec<(&'static str, Value, Value)> {
    vec![
        ("allOf", json!([{"type": "string"}]), json!(5)),
        ("anyOf", json!([{"type": "string"}]), json!(5)),
        ("maxProperties", json!(0), json!({"a": 1})),
        ("minProperties", json!(1), json!({})),
        ("multipleOf", json!(2), json!(3)),
        ("not", json!({"type": "string"}), json!("a")),
        ("oneOf", json!([{"type": "string"}]), json!(5)),
    ]
}

/// `schema` with `$schema` set to `draft`.
fn in_draft(draft: &str, mut schema: Value) -> Value {
    schema["$schema"] = json!(draft);
    schema
}

fn parsed(document: &Value, settings: &JsonSchemaSettings) -> Schema {
    Schema::new_from_serde_value(document, settings).expect("the schema parses")
}

/// Whether `document` accepts `instance`, or why it does not load.
fn accepts(
    document: &Value,
    instance: &Value,
    settings: &JsonSchemaSettings,
) -> Result<bool, String> {
    let schema: Schema =
        Schema::new_from_serde_value(document, settings).map_err(|errors| errors.to_string())?;
    Registry::new(&schema).map_err(|errors| errors.to_string())?;
    Ok(validate(&schema, instance).is_ok())
}

/// What each keyword does with one setting: its name beside `outcome` of its document.
fn each<T>(
    draft: &str,
    settings: &JsonSchemaSettings,
    outcome: impl Fn(&Value, &Value, &JsonSchemaSettings) -> T,
) -> Vec<(&'static str, T)> {
    keywords()
        .into_iter()
        .map(|(keyword, value, instance)| {
            let document: Value = in_draft(draft, json!({keyword: value}));
            (keyword, outcome(&document, &instance, settings))
        })
        .collect()
}

/// `value` beside each keyword.
fn for_each<T: Clone>(value: &T) -> Vec<(&'static str, T)> {
    keywords()
        .into_iter()
        .map(|(keyword, _, _)| (keyword, value.clone()))
        .collect()
}

#[test]
fn validation_ignores_each_keyword() {
    let expected: Vec<(&str, Result<bool, String>)> = for_each(&Ok(true));
    let actual: Vec<(&str, Result<bool, String>)> = each(DRAFT3, &default(), accepts);
    assert_eq!(expected, actual);
}

#[test]
fn validation_applies_each_keyword_with_the_setting() {
    let expected: Vec<(&str, Result<bool, String>)> = for_each(&Ok(false));
    let actual: Vec<(&str, Result<bool, String>)> = each(DRAFT3, &lenient(), accepts);
    assert_eq!(expected, actual);
}

#[test]
fn the_setting_changes_nothing_in_draft_4() {
    let expected: Vec<(&str, Result<bool, String>)> = each(DRAFT4, &default(), accepts);
    let actual: Vec<(&str, Result<bool, String>)> = each(DRAFT4, &lenient(), accepts);
    assert_eq!(expected, actual);
}

/// A model built with serde is read by the draft-3 rules when the registry takes it.
#[test]
fn an_unparsed_schema_ignores_each_keyword() {
    let expected: Vec<(&str, bool)> = for_each(&true);
    let actual: Vec<(&str, bool)> = each(DRAFT3, &default(), |document, instance, _| {
        let schema: Schema = serde_json::from_value(document.clone()).expect("serde reads it");
        validate(&schema, instance).is_ok()
    });
    assert_eq!(expected, actual);
}

/// Writing a parsed model and reading it again gives the user's keywords no meaning, also beside
/// the draft's own forms.
#[test]
fn a_schema_written_and_read_again_ignores_each_keyword() {
    let beside = |document: &Value| -> Value {
        let mut document: Value = document.clone();
        document["extends"] = json!({"minimum": 1});
        document["disallow"] = json!(["null", {"type": "boolean"}]);
        document["type"] = json!(["any", {"divisibleBy": 2}]);
        document
    };
    let expected: Vec<(&str, (bool, Value))> = each(DRAFT3, &default(), |document, _, settings| {
        let written: Value =
            serde_json::to_value(parsed(&beside(document), settings)).expect("serialize");
        (true, written)
    });
    let actual: Vec<(&str, (bool, Value))> =
        each(DRAFT3, &default(), |document, instance, settings| {
            let written: Value =
                serde_json::to_value(parsed(&beside(document), settings)).expect("serialize");
            let reread: Schema = parsed(&written, settings);
            (
                validate(&reread, instance).is_ok(),
                serde_json::to_value(&reread).expect("serialize"),
            )
        });
    assert_eq!(expected, actual);
}

/// A value draft 4 refuses is any value under an unknown keyword.
#[test]
fn a_malformed_value_is_ignored() {
    let malformed = |settings: &JsonSchemaSettings| -> Vec<(&'static str, bool)> {
        keywords()
            .into_iter()
            .chain([("definitions", json!({}), json!(1))])
            .map(|(keyword, _, _)| {
                let document: Value = in_draft(DRAFT3, json!({keyword: "x"}));
                (keyword, accepts(&document, &json!(1), settings).is_ok())
            })
            .collect()
    };
    let expected: [Vec<(&str, bool)>; 2] = [true, false].map(|loads: bool| {
        let mut all: Vec<(&str, bool)> = for_each(&loads);
        all.push(("definitions", loads));
        all
    });
    let actual: [Vec<(&str, bool)>; 2] = [malformed(&default()), malformed(&lenient())];
    assert_eq!(expected, actual);
}

#[test]
fn an_unknown_key_is_refused_where_unknown_keys_are() {
    let refusals = |lenient: bool| -> Vec<(&'static str, Option<String>)> {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .lenient_draft3_keywords(lenient)
            .disallow_unknown_fields(true)
            .build();
        each(DRAFT3, &settings, |document, instance, settings| {
            accepts(document, instance, settings).err()
        })
    };
    let unknown: Vec<(&str, Option<String>)> = keywords()
        .into_iter()
        .map(|(keyword, _, _)| {
            (
                keyword,
                Some(format!("unknown keyword \"{keyword}\" at root")),
            )
        })
        .collect();
    let expected: [Vec<(&str, Option<String>)>; 2] = [unknown, for_each(&None)];
    let actual: [Vec<(&str, Option<String>)>; 2] = [refusals(false), refusals(true)];
    assert_eq!(expected, actual);
}

#[test]
fn lint_reports_each_keyword_only_where_it_is_ignored() {
    let rules = |settings: &JsonSchemaSettings| -> Vec<(&'static str, Vec<LintRule>)> {
        each(DRAFT3, settings, |document, _, settings| {
            lint(document, settings, &[])
                .expect("no OpenAPI document")
                .iter()
                .map(|finding| finding.rule)
                .collect()
        })
    };
    let expected: [Vec<(&str, Vec<LintRule>)>; 2] = [
        for_each(&vec![LintRule::OtherDraftKeyword]),
        for_each(&vec![]),
    ];
    let actual: [Vec<(&str, Vec<LintRule>)>; 2] = [rules(&default()), rules(&lenient())];
    assert_eq!(expected, actual);
}

/// The code generated for a field whose schema holds each keyword.
fn field_code(settings: &JsonSchemaSettings, with: bool) -> Vec<(&'static str, String)> {
    let code_gen_settings: CodeGenSettings =
        CodeGenSettings::builder().self_validating(false).build();
    [
        ("allOf", json!([{"minLength": 1}]), "string"),
        ("anyOf", json!([{"minLength": 1}]), "string"),
        ("maxProperties", json!(1), "object"),
        ("minProperties", json!(1), "object"),
        ("multipleOf", json!(2), "integer"),
        ("not", json!({"minLength": 1}), "string"),
        ("oneOf", json!([{"enum": ["a"]}, {"enum": ["b"]}]), "string"),
    ]
    .into_iter()
    .map(|(keyword, value, type_)| {
        let mut field: Value = json!({"type": type_});
        if with {
            field[keyword] = value;
        }
        let document: Value = in_draft(
            DRAFT3,
            json!({"type": "object", "properties": {"field": field}}),
        );
        let code: String = generate_rust(&[parsed(&document, settings)][..], &code_gen_settings)
            .map(|output| String::from_utf8(output.per_schema.concat()).expect("UTF-8"))
            .expect("code");
        (keyword, code)
    })
    .collect()
}

#[test]
fn codegen_ignores_each_keyword() {
    let expected: Vec<(&str, String)> = field_code(&default(), false);
    let actual: Vec<(&str, String)> = field_code(&default(), true);
    assert_eq!(expected, actual);
}

#[test]
fn codegen_applies_each_keyword_with_the_setting() {
    // Without self-validation, generated code never counts the members of a map.
    let expected: Vec<(&str, bool)> = for_each(&true)
        .into_iter()
        .map(|(keyword, _)| (keyword, !keyword.ends_with("Properties")))
        .collect();
    let actual: Vec<(&str, bool)> = field_code(&lenient(), true)
        .into_iter()
        .zip(field_code(&lenient(), false))
        .map(|((keyword, with), (_, without))| (keyword, with != without))
        .collect();
    assert_eq!(expected, actual);
}

/// `document` canonicalized, dereferenced and bundled.
fn rewritten(document: &Value, settings: &JsonSchemaSettings) -> [Value; 3] {
    let schema: Schema = parsed(document, settings);
    let registry: Registry<'_> = Registry::new(&schema).expect("registry");
    [
        registry.canonicalize().expect("canonicalize"),
        registry.dereference().expect("dereference"),
        registry.bundle().expect("bundle"),
    ]
}

/// The value of an unknown keyword is data: its references stay, and nothing in it is rewritten.
#[test]
fn the_commands_that_rewrite_a_schema_leave_each_keyword_as_written() {
    let documents: Vec<Value> = [
        "allOf",
        "anyOf",
        "maxProperties",
        "minProperties",
        "multipleOf",
        "not",
        "oneOf",
    ]
    .into_iter()
    .map(|keyword| {
        in_draft(
            DRAFT3,
            json!({keyword: [{"$ref": "#/properties/a", "required": true, "type": ["any"]}],
                "properties": {"a": {"type": "string"}}}),
        )
    })
    .collect();
    let expected: Vec<[Value; 3]> = documents
        .iter()
        .map(|document| [document.clone(), document.clone(), document.clone()])
        .collect();
    let actual: Vec<[Value; 3]> = documents
        .iter()
        .map(|document| rewritten(document, &default()))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn the_draft_s_own_forms_keep_their_names_when_a_schema_is_rewritten() {
    let document: Value = in_draft(
        DRAFT3,
        json!({"disallow": ["null"], "divisibleBy": 2, "extends": [{"minimum": 1}],
            "type": ["string", {"maximum": 9}]}),
    );
    let in_model = |refused: Value| -> Value {
        in_draft(
            DRAFT3,
            json!({"disallow": [refused], "divisibleBy": 2, "extends": [{"minimum": 1}],
                "type": [{"type": "string"}, {"maximum": 9}]}),
        )
    };
    let expected: [Value; 3] = [
        in_model(json!({"type": "null"})),
        in_model(json!({"type": ["null"]})),
        in_model(json!({"type": ["null"]})),
    ];
    let actual: [Value; 3] = rewritten(&document, &default());
    assert_eq!(expected, actual);
}

/// `definitions` only holds schemas, so a reference reaches them with and without the setting.
#[test]
fn references_into_definitions_resolve() {
    let document: Value = in_draft(
        DRAFT3,
        json!({"definitions": {"A": {"type": "string", "extends": {"$ref": "#/definitions/B"}},
                "B": {"minLength": 2}},
            "properties": {"a": {"$ref": "#/definitions/A"}}}),
    );
    let verdicts = |settings: &JsonSchemaSettings| -> [Result<bool, String>; 3] {
        [json!({"a": "xy"}), json!({"a": "x"}), json!({"a": 1})]
            .map(|instance: Value| accepts(&document, &instance, settings))
    };
    let expected: [[Result<bool, String>; 3]; 2] = [
        [Ok(true), Ok(false), Ok(false)],
        [Ok(true), Ok(false), Ok(false)],
    ];
    let actual: [[Result<bool, String>; 3]; 2] = [verdicts(&default()), verdicts(&lenient())];
    assert_eq!(expected, actual);
}

/// Codegen names the type of a `definitions` entry as it does in the other drafts.
#[test]
fn codegen_names_the_types_of_definitions() {
    let code = |draft: &str, container: &str| -> String {
        let document: Value = in_draft(
            draft,
            json!({"type": "object",
                "properties": {"a": {"$ref": format!("#/{container}/Item")}},
                (container): {"Item": {"type": "object", "properties": {"b": {"type": "string"}}}}}),
        );
        let settings: CodeGenSettings = CodeGenSettings::builder().self_validating(false).build();
        generate_rust(&[parsed(&document, &default())][..], &settings)
            .map(|output| String::from_utf8(output.per_schema.concat()).expect("UTF-8"))
            .expect("code")
    };
    let expected: String = code(DRAFT4, "definitions");
    let actual: String = code(DRAFT3, "definitions");
    assert_eq!(expected, actual);
}

/// An `id` below an unknown keyword names no resource, in draft 3 as in draft 4 (`if`).
#[test]
fn an_id_below_an_ignored_keyword_names_no_resource() {
    let loads = |draft: &str, keyword: &str, settings: &JsonSchemaSettings| -> bool {
        let document: Value = in_draft(
            draft,
            json!({keyword: [{"id": "http://example.com/a", "type": "string"}],
                "properties": {"a": {"$ref": "http://example.com/a"}}}),
        );
        accepts(&document, &json!(1), settings).is_ok()
    };
    let expected: [bool; 4] = [false, false, true, true];
    let actual: [bool; 4] = [
        loads(DRAFT3, "allOf", &default()),
        loads(DRAFT4, "if", &default()),
        loads(DRAFT3, "allOf", &lenient()),
        loads(DRAFT3, "extends", &default()),
    ];
    assert_eq!(expected, actual);
}

/// A reference by JSON Pointer reaches a schema below an unknown keyword, read as draft 3.
#[test]
fn a_pointer_below_an_ignored_keyword_resolves() {
    let document: Value = in_draft(
        DRAFT3,
        json!({"not": {"disallow": "string", "multipleOf": 2},
            "properties": {"a": {"$ref": "#/not"}}}),
    );
    let expected: [Result<bool, String>; 2] = [Ok(false), Ok(true)];
    let actual: [Result<bool, String>; 2] = [json!({"a": "x"}), json!({"a": 3})]
        .map(|instance: Value| accepts(&document, &instance, &default()));
    assert_eq!(expected, actual);
}

/// Each resource is read in its own draft, so only the draft-3 one ignores the keywords.
#[test]
fn an_embedded_resource_ignores_the_keywords_of_its_own_draft_only() {
    let embedded = |outer: &str, inner: &str, id: &str| -> Vec<(&'static str, bool)> {
        keywords()
            .into_iter()
            .map(|(keyword, value, instance)| {
                let resource: Value =
                    in_draft(inner, json!({id: "http://example.com/a", keyword: value}));
                let document: Value = in_draft(outer, json!({"properties": {"a": resource}}));
                let accepted: Result<bool, String> =
                    accepts(&document, &json!({"a": instance}), &default());
                (keyword, accepted.expect("the schema loads"))
            })
            .collect()
    };
    let expected: [Vec<(&str, bool)>; 2] = [for_each(&true), for_each(&false)];
    let actual: [Vec<(&str, bool)>; 2] = [
        embedded(DRAFT202012, DRAFT3, "$id"),
        embedded(DRAFT3, DRAFT202012, "id"),
    ];
    assert_eq!(expected, actual);
}

/// A document without `$schema` inherits the draft of the resource that refers to it.
#[test]
fn a_document_a_draft_3_reference_loads_ignores_each_keyword() {
    let behind = |settings: JsonSchemaSettings| -> Vec<(&'static str, bool)> {
        keywords()
            .into_iter()
            .map(|(keyword, value, instance)| {
                let root: Schema = parsed(
                    &in_draft(DRAFT3, json!({"$ref": "http://example.com/other"})),
                    &settings,
                );
                let registry: Registry<'_> = Registry::builder()
                    .settings(settings.clone())
                    .document("http://example.com/other", json!({keyword: value}))
                    .build(&root)
                    .expect("registry");
                let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compile");
                (keyword, compiled.is_valid(&instance))
            })
            .collect()
    };
    let expected: [Vec<(&str, bool)>; 2] = [for_each(&true), for_each(&false)];
    let actual: [Vec<(&str, bool)>; 2] = [behind(default()), behind(lenient())];
    assert_eq!(expected, actual);
}

/// A type with a hand-written draft-3 schema that refuses strings, numbers that are odd or at least
/// 3, and an `x` that is not null. The draft 4 keywords in it, which would refuse more, are ignored.
struct Draft3Type;

impl Draft3Type {
    fn schema() -> Value {
        in_draft(
            DRAFT3,
            json!({
                "definitions": {"b": {"type": ["null", {"disallow": "any"}], "not": {}}},
                "disallow": ["string", {"type": "number", "minimum": 3}],
                "extends": {"divisibleBy": 2, "minProperties": 9},
                "allOf": [{"disallow": "any"}],
                "properties": {"x": {"$ref": "#/definitions/b"}}
            }),
        )
    }

    fn object() -> JsonSchema {
        parsed(&Self::schema(), &default())
            .into_object()
            .expect("the schema is an object")
    }

    /// What the schema says of the values that tell its keywords apart.
    fn verdicts(document: &Value, wrap: fn(Value) -> Value) -> Vec<(Value, Result<bool, String>)> {
        [
            json!(null),
            json!("a"),
            json!(1),
            json!(2),
            json!(4),
            json!({}),
            json!({"x": null}),
            json!({"x": 1}),
        ]
        .into_iter()
        .map(|value: Value| {
            let verdict: Result<bool, String> = accepts(document, &wrap(value.clone()), &default());
            (value, verdict)
        })
        .collect()
    }

    fn expected() -> Vec<(Value, Result<bool, String>)> {
        vec![
            (json!(null), Ok(true)),
            (json!("a"), Ok(false)),
            (json!(1), Ok(false)),
            (json!(2), Ok(true)),
            (json!(4), Ok(false)),
            (json!({}), Ok(true)),
            (json!({"x": null}), Ok(true)),
            (json!({"x": 1}), Ok(false)),
        ]
    }
}

impl ToJsonSchema for Draft3Type {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(Self::object())
    }
}

fn generator(target: TargetDialect) -> SchemaGenerator {
    SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(target),
        ..Default::default()
    })
}

const TARGETS: [TargetDialect; 4] = [
    TargetDialect::Draft03,
    TargetDialect::Draft04,
    TargetDialect::Draft06,
    TargetDialect::Draft202012,
];

#[test]
fn a_draft_3_root_given_to_the_generator_keeps_its_meaning() {
    let expected: Vec<Vec<(Value, Result<bool, String>)>> =
        TARGETS.iter().map(|_| Draft3Type::expected()).collect();
    let actual: Vec<Vec<(Value, Result<bool, String>)>> = TARGETS
        .into_iter()
        .map(|target: TargetDialect| {
            let generated: GeneratedSchema = generator(target)
                .into_root_schema(Draft3Type::object())
                .expect("the schema converts");
            Draft3Type::verdicts(&generated.to_value(), |value: Value| value)
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_type_with_a_draft_3_schema_keeps_its_meaning_in_another_schema() {
    let expected: Vec<Vec<(Value, Result<bool, String>)>> =
        TARGETS.iter().map(|_| Draft3Type::expected()).collect();
    let actual: Vec<Vec<(Value, Result<bool, String>)>> = TARGETS
        .into_iter()
        .map(|target: TargetDialect| {
            let generated: GeneratedSchema = generator(target)
                .into_root_schema_for::<Vec<Draft3Type>>()
                .expect("the schema converts");
            Draft3Type::verdicts(&generated.to_value(), |value: Value| json!([value]))
        })
        .collect();
    assert_eq!(expected, actual);
}

/// `document`, holding an embedded draft-3 resource under `properties/a`, written for `target`.
fn embedded(resource: Value, target: TargetDialect) -> Result<Value, Vec<ReverseCodeGenError>> {
    let mut resource: Value = in_draft(DRAFT3, resource);
    resource["$id"] = json!("http://example.com/a");
    let document: Value = in_draft(DRAFT202012, json!({"properties": {"a": resource}}));
    generator(target)
        .into_root_schema(
            parsed(&document, &default())
                .into_object()
                .expect("the schema is an object"),
        )
        .map(|generated: GeneratedSchema| generated.to_value()["properties"]["a"].clone())
}

#[test]
fn an_embedded_draft_3_resource_is_written_in_the_target_s_keywords() {
    let expected: Vec<Result<Value, Vec<ReverseCodeGenError>>> = vec![
        Ok(json!({
            "id": "http://example.com/a",
            "definitions": {"b": {}},
            "disallow": [{"type": [{"type": "string"}, {"minimum": 3}]}],
            "divisibleBy": 2
        })),
        Ok(json!({
            "id": "http://example.com/a",
            "definitions": {"b": {}},
            "not": {"anyOf": [{"type": "string"}, {"minimum": 3}]},
            "multipleOf": 2
        })),
        Ok(json!({
            "$id": "http://example.com/a",
            "definitions": {"b": {}},
            "not": {"anyOf": [{"type": "string"}, {"minimum": 3}]},
            "multipleOf": 2
        })),
    ];
    let actual: Vec<Result<Value, Vec<ReverseCodeGenError>>> = [
        TargetDialect::Draft03,
        TargetDialect::Draft04,
        TargetDialect::Draft06,
    ]
    .into_iter()
    .map(|target: TargetDialect| {
        embedded(
            json!({
                "definitions": {"b": {}},
                "disallow": ["string", {"minimum": 3}],
                "divisibleBy": 2
            }),
            target,
        )
    })
    .collect();
    assert_eq!(expected, actual);
}

/// It would start to apply in the target, as `const` of an embedded draft 4 resource would.
#[test]
fn a_keyword_an_embedded_draft_3_resource_ignores_cannot_be_written_in_draft_7() {
    let expected: Vec<(&str, Result<Value, Vec<ReverseCodeGenError>>)> = keywords()
        .into_iter()
        .map(|(name, _, _)| {
            let error: ReverseCodeGenError = ReverseCodeGenError::UnrepresentableKeyword {
                dialect: TargetDialect::Draft07,
                keyword: name.to_string(),
                pointer: "/properties/a".to_string(),
            };
            (name, Err(vec![error]))
        })
        .collect();
    let actual: Vec<(&str, Result<Value, Vec<ReverseCodeGenError>>)> = keywords()
        .into_iter()
        .map(|(name, value, _)| (name, embedded(json!({name: value}), TargetDialect::Draft07)))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_reference_into_a_keyword_the_generator_respells_keeps_its_target() {
    let instances: [Value; 4] = [
        json!({"a": {}}),
        json!({"a": null}),
        json!({"a": "x"}),
        json!(1),
    ];
    let verdicts = |document: &Value| -> Vec<Result<bool, String>> {
        instances
            .iter()
            .map(|instance: &Value| accepts(document, instance, &default()))
            .collect()
    };
    let documents: [Value; 3] =
        ["#/extends/0", "#/allOf/0", "#/definitions/extends"].map(|reference: &str| {
            in_draft(
                DRAFT3,
                json!({
                    "allOf": [{"type": "null"}],
                    "definitions": {"extends": {"type": "string"}},
                    "extends": [{"type": "object"}],
                    "properties": {"a": {"$ref": reference}}
                }),
            )
        });
    let expected: Vec<[Vec<Result<bool, String>>; 3]> =
        vec![documents.each_ref().map(verdicts); TARGETS.len()];
    let actual: Vec<[Vec<Result<bool, String>>; 3]> = TARGETS
        .into_iter()
        .map(|target: TargetDialect| {
            documents.each_ref().map(|document: &Value| {
                let schema: JsonSchema =
                    serde_json::from_value(document.clone()).expect("the model reads the document");
                let generated: GeneratedSchema = generator(target)
                    .into_root_schema(schema)
                    .expect("generates");
                verdicts(&generated.to_value())
            })
        })
        .collect();
    assert_eq!(expected, actual);
}

/// The keyword it names is spelled another way in the generator's model, or dropped there.
#[test]
fn a_reference_in_a_piece_into_a_keyword_the_generator_respells_is_reported() {
    let into: fn(&str) -> Value = |reference: &str| {
        json!({
            "allOf": [{"type": "null"}],
            "definitions": {"extends": {"type": "string"}},
            "extends": [{"type": "object"}],
            "properties": {"a": {"$ref": reference}}
        })
    };
    let expected: Vec<Vec<Vec<ReverseCodeGenError>>> = TARGETS
        .into_iter()
        .map(|dialect: TargetDialect| {
            let error: ReverseCodeGenError = ReverseCodeGenError::UnrepresentableKeyword {
                dialect,
                keyword: "$ref".to_string(),
                pointer: "/properties/a".to_string(),
            };
            vec![vec![error.clone()], vec![error], vec![]]
        })
        .collect();
    let actual: Vec<Vec<Vec<ReverseCodeGenError>>> = TARGETS
        .into_iter()
        .map(|target: TargetDialect| {
            ["#/extends/0", "#/allOf/0", "#/definitions/extends"]
                .into_iter()
                .map(|reference: &str| {
                    let document: Value = in_draft(DRAFT3, into(reference));
                    let mut schema: JsonSchema = parsed(&document, &default())
                        .as_object()
                        .expect("an object")
                        .clone();
                    schema.schema = None;
                    generator(target)
                        .into_root_schema(schema)
                        .err()
                        .unwrap_or_default()
                })
                .collect()
        })
        .collect();
    assert_eq!(expected, actual);
}

/// A piece of a loaded schema has no `$schema`, and still reads as in the schema it is from.
#[test]
fn each_own_form_of_a_piece_of_a_draft_3_schema_keeps_its_meaning() {
    let forms: [Value; 4] = [
        json!({"disallow": "string"}),
        json!({"divisibleBy": 2}),
        json!({"extends": {"type": "null"}}),
        json!({"type": [{"type": "null"}, "string"]}),
    ];
    let expected: Vec<Value> = vec![
        json!({"not": {"type": "string"}}),
        json!({"multipleOf": 2}),
        json!({"allOf": [{"type": "null"}]}),
        json!({"anyOf": [{"type": "null"}, {"type": "string"}]}),
    ];
    let actual: Vec<Value> = forms
        .into_iter()
        .map(|form: Value| {
            let document: Value = in_draft(DRAFT3, json!({"properties": {"a": form}}));
            let piece: JsonSchema = parsed(&document, &default())
                .into_object()
                .and_then(|mut schema: JsonSchema| schema.properties.remove("a"))
                .and_then(Schema::into_object)
                .expect("the property holds a schema");
            let mut written: Value = generator(TargetDialect::Draft202012)
                .into_root_schema(piece)
                .expect("the schema converts")
                .to_value();
            written
                .as_object_mut()
                .expect("the document is an object")
                .remove("$schema");
            written
        })
        .collect();
    assert_eq!(expected, actual);
}

/// Whether `document`, parsed and as a model built with serde, accepts each of `instances`, or
/// why it does not load.
fn accepts_either_way(
    document: &Value,
    instances: &[Value],
    settings: &JsonSchemaSettings,
) -> [Result<Vec<bool>, String>; 2] {
    let verdicts = |schema: &Schema| -> Result<Vec<bool>, String> {
        let registry: Registry<'_> = Registry::new(schema).map_err(|error| error.to_string())?;
        let compiled: CompiledSchema =
            CompiledSchema::new(&registry).map_err(|error| error.to_string())?;
        Ok(instances
            .iter()
            .map(|instance| compiled.is_valid(instance))
            .collect())
    };
    [
        verdicts(&parsed(document, settings)),
        verdicts(&serde_json::from_value(document.clone()).expect("serde reads it")),
    ]
}

/// A `$ref` into a draft-3 resource goes through the keywords of the document around it in that
/// document's draft.
#[test]
fn a_reference_into_a_draft_3_resource_below_a_newer_keyword_reaches_its_target() {
    let instances: [Value; 2] = [json!({"z": 3}), json!({"z": []})];
    let expected: Vec<[Result<Vec<bool>, String>; 2]> =
        vec![[Ok(vec![false, true]), Ok(vec![false, true])]; 6];
    let actual: Vec<[Result<Vec<bool>, String>; 2]> = [DRAFT4, DRAFT202012]
        .into_iter()
        .zip(["id", "$id"])
        .flat_map(|(draft, id)| ["allOf", "anyOf", "oneOf"].map(|keyword| (draft, id, keyword)))
        .map(|(draft, id, keyword)| {
            let resource: Value = in_draft(
                DRAFT3,
                json!({id: "http://example.com/a", "properties": {"a": {"type": "array"}}}),
            );
            let document: Value = in_draft(
                draft,
                json!({keyword: [resource],
                    "properties": {"z": {"$ref": "http://example.com/a#/properties/a"}}}),
            );
            accepts_either_way(&document, &instances, &default())
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_reference_beside_the_draft_3_resource_it_enters_reaches_its_target() {
    let document: Value = in_draft(
        DRAFT202012,
        json!({"allOf": [
            in_draft(DRAFT3,
                json!({"$id": "http://example.com/a", "properties": {"a": {"type": "array"}}})),
            {"$ref": "http://example.com/a#/properties/a"},
        ]}),
    );
    let expected: [Result<Vec<bool>, String>; 2] = [Ok(vec![false, true]), Ok(vec![false, true])];
    let actual: [Result<Vec<bool>, String>; 2] =
        accepts_either_way(&document, &[json!(3), json!([])], &default());
    assert_eq!(expected, actual);
}

/// The other way round: the steps down to the newer resource are draft 3's, those in it its own.
#[test]
fn a_reference_into_a_newer_resource_below_a_draft_3_form_reaches_its_target() {
    let instances: [Value; 2] = [json!({"z": 3}), json!({"z": []})];
    let expected: Vec<[Result<Vec<bool>, String>; 2]> =
        vec![[Ok(vec![false, true]), Ok(vec![false, true])]; 9];
    let actual: Vec<[Result<Vec<bool>, String>; 2]> = ["extends", "type", "disallow"]
        .into_iter()
        .flat_map(|form| ["allOf", "anyOf", "oneOf"].map(|keyword| (form, keyword)))
        .map(|(form, keyword)| {
            let mut resource: Value = in_draft(
                DRAFT202012,
                json!({"id": "http://example.com/a", keyword: [{"$defs": {"a": {"type": "array"}}}]}),
            );
            if form == "disallow" {
                resource["type"] = json!("string");
            }
            let document: Value = in_draft(
                DRAFT3,
                json!({form: [resource],
                    "properties": {"z": {"$ref": format!("http://example.com/a#/{keyword}/0/$defs/a")}}}),
            );
            accepts_either_way(&document, &instances, &default())
        })
        .collect();
    assert_eq!(expected, actual);
}

/// Whether `document` accepts each of `instances`, before and after it is dereferenced.
fn dereferenced_accepts(
    document: &Value,
    instances: &[Value],
    settings: &JsonSchemaSettings,
) -> [Vec<Result<bool, String>>; 2] {
    let dereferenced: Value = {
        let schema: Schema = parsed(document, settings);
        let registry: Registry<'_> = Registry::new(&schema).expect("registry");
        registry.dereference().expect("dereference")
    };
    [document, &dereferenced].map(|document: &Value| {
        instances
            .iter()
            .map(|instance| accepts(document, instance, settings))
            .collect()
    })
}

/// A schema below an unknown keyword is not rewritten when the document is parsed, so its boolean
/// `required` is still there when it takes the place of a reference to it.
#[test]
fn dereferencing_leaves_the_boolean_required_of_an_unread_target_behind() {
    let documents: [Value; 3] = [
        json!({"allOf": [{"type": "integer", "required": true}],
            "properties": {"a": {"$ref": "#/allOf/0"}}}),
        json!({"foo": {"type": "integer", "required": true},
            "properties": {"a": {"$ref": "#/foo"}}}),
        json!({"foo": {"extends": {"type": "integer", "required": true}},
            "properties": {"a": {"$ref": "#/foo"}}}),
    ];
    let instances: [Value; 3] = [json!({}), json!({"a": 1}), json!({"a": "x"})];
    let both: [Vec<Result<bool, String>>; 2] =
        [(); 2].map(|()| vec![Ok(true), Ok(true), Ok(false)]);
    let expected: Vec<[Vec<Result<bool, String>>; 2]> = vec![both; 4];
    let actual: Vec<[Vec<Result<bool, String>>; 2]> = documents
        .iter()
        .map(|document| (document, default()))
        .chain([(&documents[1], lenient())])
        .map(|(document, settings)| {
            dereferenced_accepts(&in_draft(DRAFT3, document.clone()), &instances, &settings)
        })
        .collect();
    assert_eq!(expected, actual);
}

/// A property that is required in the target of a reference still is.
#[test]
fn dereferencing_keeps_the_required_properties_of_an_unread_target() {
    let document: Value = in_draft(
        DRAFT3,
        json!({"foo": {"properties": {"b": {"required": true}}},
            "properties": {"a": {"$ref": "#/foo"}}}),
    );
    let expected: Value = in_draft(
        DRAFT3,
        json!({"foo": {"properties": {"b": {"required": true}}},
            "properties": {"a": {"properties": {"b": {"required": true}}}}}),
    );
    let [_, actual, _]: [Value; 3] = rewritten(&document, &default());
    assert_eq!(expected, actual);
}

/// What `definitions` holds is reached by reference only, so nothing needs it once each reference
/// is replaced, and a reference in it would name a place the output lacks.
#[test]
fn dereferencing_removes_definitions() {
    let document: Value = in_draft(
        DRAFT3,
        json!({"definitions": {"x": {"$ref": "#/disallow/1/properties/a"}},
            "disallow": ["null", {"properties": {"a": {"type": "string"}}, "type": "object"}],
            "properties": {"b": {"$ref": "#/definitions/x"}}}),
    );
    let expected: Value = in_draft(
        DRAFT3,
        json!({"disallow": [{"type": "null"},
                {"properties": {"a": {"type": "string"}}, "type": "object"}],
            "properties": {"b": {"type": "string"}}}),
    );
    let [_, actual, _]: [Value; 3] = rewritten(&document, &default());
    assert_eq!(expected, actual);
}

/// The model holds the schemas of `extends` and `type` typed, so a reference below them that is
/// not written as RFC 3986 has it is spelled out.
#[test]
fn bundling_encodes_a_reference_below_a_draft_3_form() {
    let bundled = |reference: &str| -> Value {
        let below = || json!({"$defs": {"x": {"$ref": reference}}});
        let document: Value = in_draft(
            DRAFT3,
            json!({"extends": [below()], "type": [below()],
                "properties": {"a b": {"type": "string"}}}),
        );
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder().lenient_refs(true).build();
        let [_, _, bundle]: [Value; 3] = rewritten(&document, &settings);
        bundle
    };
    let expected: Value = bundled("#/properties/a%20b");
    let actual: Value = bundled("#/properties/a b");
    assert_eq!(expected, actual);
}

/// Neither setting makes `$defs` a keyword of draft 3, but a reference reads what it names there
/// as draft 3 does.
#[test]
fn the_forms_of_a_definition_apply_with_either_setting() {
    let instances: [Value; 3] = [json!("x"), json!(3), json!(4)];
    let expected: Vec<[Result<Vec<bool>, String>; 2]> =
        vec![[Ok(vec![false, false, true]), Ok(vec![false, false, true])]; 4];
    let actual: Vec<[Result<Vec<bool>, String>; 2]> = ["$defs", "definitions"]
        .into_iter()
        .flat_map(|keyword| [default(), lenient()].map(|settings| (keyword, settings)))
        .map(|(keyword, settings)| {
            let document: Value = in_draft(
                DRAFT3,
                json!({"$ref": format!("#/{keyword}/x"),
                    keyword: {"x": {"disallow": "string", "extends": {"divisibleBy": 2}}}}),
            );
            let schema: Schema = parsed(&document, &settings);
            let by_parsing: Result<Vec<bool>, String> = instances
                .iter()
                .map(|instance| accepts(&document, instance, &settings))
                .collect();
            let mut unparsed: Schema = serde_json::from_value(document).expect("serde reads it");
            if let (Schema::Object(unparsed), Schema::Object(schema)) = (&mut unparsed, &schema) {
                unparsed.dialect_settings = schema.dialect_settings;
            }
            let unparsed: Vec<bool> = instances
                .iter()
                .map(|instance| validate(&unparsed, instance).is_ok())
                .collect();
            [by_parsing, Ok(unparsed)]
        })
        .collect();
    assert_eq!(expected, actual);
}

/// A name in `disallow` that forbids every value leaves the schemas beside it reachable.
#[test]
fn a_reference_into_a_disallow_beside_any_reaches_the_schema_as_written() {
    let document: Value = in_draft(
        DRAFT3,
        json!({
            "definitions": {"x": {"disallow": [{"type": "string"}, "any"]}},
            "properties": {
                "a": {"$ref": "#/definitions/x/disallow/0"},
                "b": {"$ref": "#/definitions/x"}
            }
        }),
    );
    let instances: [Value; 3] = [json!({"a": "s"}), json!({"a": 1}), json!({"b": 1})];
    let expected: Vec<Result<bool, String>> = vec![Ok(true), Ok(false), Ok(false)];
    let actual: Vec<Result<bool, String>> = instances
        .iter()
        .map(|instance| accepts(&document, instance, &default()))
        .collect();
    assert_eq!(expected, actual);
}
