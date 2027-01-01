//! Checks that embedding never changes what a self-validating type validates.
//!
//! What a static embeds is the documents read, their `file:` URIs made machine-independent,
//! pruned to what validation reads, with the entries under the root resource written as their
//! fragment alone; each step keeps the validator the same by construction (DESIGN.md, *Pruning
//! keeps validation*). These tests check it against the validator itself: for every input of
//! the official JSON Schema Test Suite and every benchmark fixture, the targets of its generated
//! types (all together, as a static embeds them, and each alone, which prunes the most; up to 16
//! per input) are compiled from the documents read and from the embedded ones. The two must compile
//! to the same validator, and validate every instance and every value nested in it alike (verdict
//! and every error). The root type must reject what the validator of the schema itself rejects, for
//! the same reasons. The suite hardly writes a keyword where validation ignores it, so schemas built
//! here do, for every keyword that holds schemas in each draft; others hold draft 3's forms below an
//! unknown keyword, where the document keeps them as written.

use super::input::{CachingRetriever, CodeGenInput};
use super::merge_check_tests::{
    SUITE_DRAFTS, SuiteFiles, case_settings, json_files, read_json, repository_root, suite,
    suite_draft_cases, with_nested,
};
use super::rust_backend::prepare_graph;
use super::rust_validators::{EmbeddedSet, embedded_validators};
use super::settings::CodeGenSettings;
use super::type_graph::TypeGraph;
use crate::json_schema::{
    Dialect, InputFormat, JsonSchemaSettings, RefSiblings, Registry, Schema, SpecVersion,
    SubschemaPosition,
};
use crate::validator::{CompiledEntries, CompiledSchema, ValidationResult};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// What one check found.
#[derive(Debug, Default)]
struct Report {
    /// Entry lists checked.
    checked: usize,
    /// Differences: where, and what differed.
    mismatches: Vec<String>,
}

/// Generates `schema` (with `retriever` serving the documents its `$ref`s name) and checks the
/// embedding of its types' targets against `instances`, and its root type against the validator
/// of `schema` itself. A generation that fails is not checked (the suite holds schemas codegen
/// rejects).
fn check_generation(
    name: &str,
    schema: &Schema,
    retriever: &BTreeMap<String, Value>,
    settings: &JsonSchemaSettings,
    instances: &[Value],
    report: &mut Report,
) {
    let input: CodeGenInput<'_> = CodeGenInput::new()
        .schema(schema)
        .retriever(retriever.clone())
        .settings(settings.clone());
    let caching: CachingRetriever<'_> = input.caching_retriever();
    let Ok(registry) = input
        .registry_builder(0, &[schema], &input.embedded_ids(&[schema]), &caching)
        .build(schema)
    else {
        return;
    };
    let registries: [Registry<'_>; 1] = [registry];
    let Ok((graph, Some(sets), _)) = prepare_graph(
        &[schema],
        &registries,
        input.retrieval_settings(),
        &CodeGenSettings::default(),
    ) else {
        return;
    };
    let targets: Vec<Vec<String>> = targets(&graph);
    if targets.is_empty() {
        return;
    }
    check_entries(name, &sets[0], &targets, instances, report);
    if let Some(root) = &graph.targets[graph.schemas[0].root.index()] {
        check_root(
            name,
            &registries[0],
            &sets[0],
            &root.uris,
            instances,
            report,
        );
    }
    // Alone, at most `ALONE` targets spread over the list (a large fixture has hundreds).
    let step: usize = targets.len().div_ceil(ALONE);
    for target in targets.iter().step_by(step) {
        check_entries(
            name,
            &sets[0],
            std::slice::from_ref(target),
            instances,
            report,
        );
    }
}

/// What the errors say, each once and without the keyword location: a root type may enter past
/// the keywords that only lead to its schema, and at a schema two of them lead to.
fn failures(result: ValidationResult) -> BTreeSet<(String, String)> {
    result
        .err()
        .into_iter()
        .flatten()
        .map(|error| {
            (
                error.instance_location().to_string(),
                format!("{:?}", error.kind()),
            )
        })
        .collect()
}

/// Compares the root type of `set`, whose validator embeds `root`, with the validator of
/// `registry`'s root schema.
fn check_root(
    name: &str,
    registry: &Registry<'_>,
    set: &EmbeddedSet,
    root: &[String],
    instances: &[Value],
    report: &mut Report,
) {
    let Ok(schema) = CompiledSchema::new(registry) else {
        return;
    };
    let entries: [Vec<String>; 1] = [root.to_vec()];
    let Some(Ok((_, (embedded, nodes)))) = embedded_validators(set, &entries) else {
        report
            .mismatches
            .push(format!("{name}: the root type has no validator"));
        return;
    };
    for instance in instances {
        let a: BTreeSet<(String, String)> = failures(schema.validate(instance));
        let b: BTreeSet<(String, String)> = failures(embedded.validate_at(&nodes[0], instance));
        if a != b {
            report.mismatches.push(format!(
                "{name}: the root type validates {instance} unlike the schema: {a:?} / {b:?}"
            ));
            return;
        }
    }
}

/// How many targets of one input are checked alone.
const ALONE: usize = 16;

/// The distinct targets of `graph`'s types, in order.
fn targets(graph: &TypeGraph) -> Vec<Vec<String>> {
    let mut seen: BTreeSet<&Vec<String>> = BTreeSet::new();
    graph
        .targets
        .iter()
        .flatten()
        .filter(|target| seen.insert(&target.uris))
        .map(|target| target.uris.clone())
        .collect()
}

/// Compiles `entries` from `set`'s documents as read and as embedded, and compares them.
fn check_entries(
    name: &str,
    set: &EmbeddedSet,
    entries: &[Vec<String>],
    instances: &[Value],
    report: &mut Report,
) {
    let Some(compiled) = embedded_validators(set, entries) else {
        return;
    };
    report.checked += 1;
    let ((read, read_nodes), (embedded, embedded_nodes)): (CompiledEntries, CompiledEntries) =
        match compiled {
            Ok(compiled) => compiled,
            Err(error) => {
                report
                    .mismatches
                    .push(format!("{name}: {entries:?}: {error}"));
                return;
            }
        };
    for (index, uris) in entries.iter().enumerate() {
        for instance in instances {
            let a: (ValidationResult, bool) = (
                read.validate_at(&read_nodes[index], instance),
                read.is_valid_at(&read_nodes[index], instance),
            );
            let b: (ValidationResult, bool) = (
                embedded.validate_at(&embedded_nodes[index], instance),
                embedded.is_valid_at(&embedded_nodes[index], instance),
            );
            if a != b {
                report.mismatches.push(format!(
                    "{name}: {uris:?} validates {instance} differently embedded: {a:?} / {b:?}"
                ));
                return;
            }
        }
    }
}

#[test]
fn embedded_types_validate_like_the_documents_read_on_the_test_suite() {
    let suite: SuiteFiles = suite();
    let mut report: Report = Report::default();
    for (draft, release, spec_version) in SUITE_DRAFTS {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .default_spec_version(spec_version)
            .build();
        let (files, remotes) = suite_draft_cases(&suite, release);
        for (name, cases) in files {
            for case in &cases {
                let data: Vec<Value> = case["tests"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|test| test["data"].clone())
                    .collect();
                if let Ok(schema) =
                    Schema::new_from_serde_value(&case["schema"], &case_settings(case, &settings))
                {
                    check_generation(
                        &format!("{draft}/{name}: {}", case["description"]),
                        &schema,
                        &remotes,
                        &settings,
                        &with_nested(&data),
                        &mut report,
                    );
                }
            }
        }
    }
    let expected: (Vec<String>, bool) = (Vec::new(), true);
    let actual: (Vec<String>, bool) = (report.mismatches, report.checked > 0);
    assert_eq!(expected, actual);
}

#[test]
fn embedded_types_validate_like_the_documents_read_on_the_benchmark_fixtures() {
    let fixtures: PathBuf = repository_root()
        .join("json_schema_rs_benchmark")
        .join("fixtures");
    let mut report: Report = Report::default();
    for schema_path in json_files(&fixtures)
        .into_iter()
        .filter(|path| path.file_name().is_some_and(|n| n == "schema.json"))
    {
        let dir: &Path = schema_path.parent().expect("fixture directory");
        let name: String = dir.display().to_string();
        let settings: JsonSchemaSettings = JsonSchemaSettings::default();
        let schema: Schema = Schema::new_from_serde_value(&read_json(&schema_path), &settings)
            .expect("fixture schema parses");
        // Resources are registered under their root `$id`.
        let resources: BTreeMap<String, Value> = json_files(&dir.join("resources"))
            .into_iter()
            .map(|path| {
                let document: Value = read_json(&path);
                let id: String = document["$id"].as_str().expect("resource $id").to_string();
                (id.trim_end_matches('#').to_string(), document)
            })
            .collect();
        let instances: Vec<Value> = with_nested(
            &json_files(&dir.join("instances"))
                .iter()
                .map(|path| read_json(path))
                .collect::<Vec<Value>>(),
        );
        let checked: usize = report.checked;
        check_generation(
            &name,
            &schema,
            &resources,
            &settings,
            &instances,
            &mut report,
        );
        if report.checked == checked {
            report.mismatches.push(format!("{name}: codegen failed"));
        }
    }
    let expected: (Vec<String>, bool) = (Vec::new(), true);
    let actual: (Vec<String>, bool) = (report.mismatches, report.checked > 0);
    assert_eq!(expected, actual);
}

/// A `$ref` of `dialect` to the schema `names` lead to from the root.
fn fragment(dialect: Dialect, names: &[&str]) -> String {
    match dialect.fragment_delimiter() {
        Some(delimiter) => format!("#{}", names.join(&delimiter.to_string())),
        None => format!("#/{}", names.join("/")),
    }
}

/// The metaschema of a dialect with only the core and validation vocabularies.
const NO_APPLICATORS: &str = "https://example.com/meta/no-applicators";

/// Schemas with `keyword` (holding schemas at `position`) in the property `q`, named by its value
/// and what is beside it: a `$ref`, or nothing (which leaves `then`, `else` and `additionalItems`
/// ignored). What the keyword holds names a definition nothing else reaches or opens a resource
/// with anchors, and the property `l` names it or is absent.
fn schemas_holding(
    keyword: &str,
    position: SubschemaPosition,
    schema: &str,
    dialect: Dialect,
) -> Vec<(String, Value)> {
    let definitions: &str = if dialect.keyword("$defs").is_some() {
        "$defs"
    } else {
        "definitions"
    };
    let id: &str = if dialect.keyword("$id").is_some() {
        "$id"
    } else {
        "id"
    };
    let reference = |name: &str| json!({"$ref": fragment(dialect, &[definitions, name])});
    let contents: [(&str, Value); 3] = [
        ("a reference", reference("Only")),
        (
            "a resource",
            json!({id: "https://example.com/inner", "$anchor": "a", "$dynamicAnchor": "d",
                definitions: {"In": {"type": "string"}}, "properties": {"n": reference("In")}}),
        ),
        (
            "a nested reference",
            json!({"title": "N", "properties": {"n": reference("Only")}}),
        ),
    ];
    let mut out: Vec<(String, Value)> = Vec::new();
    for (content_name, content) in contents {
        let (value, entry): (Value, Option<&str>) = match position {
            SubschemaPosition::Single => (content, None),
            // Draft 3's one schema is read as an array of one.
            SubschemaPosition::Array | SubschemaPosition::SingleOrArray => {
                (json!([content]), Some("0"))
            }
            SubschemaPosition::Map => (json!({"k": content}), Some("k")),
        };
        for (beside_name, beside) in [("$ref", Some(reference("Named"))), ("nothing", None)] {
            for named in [false, true] {
                let mut q: Value = beside.clone().unwrap_or_else(|| json!({}));
                q[keyword] = value.clone();
                let mut properties: Value = json!({"q": q});
                if named {
                    let mut names: Vec<&str> = vec!["properties", "q", keyword];
                    names.extend(entry);
                    properties["l"] = json!({"$ref": fragment(dialect, &names)});
                }
                let mut document: Value = json!({
                    "$schema": schema,
                    "type": "object",
                    "properties": properties,
                    definitions: {
                        "Only": {"type": "object", "minProperties": 1},
                        "Named": {"type": "object", "maxProperties": 1}
                    }
                });
                // So that the instances, which have one property, tell the schemas apart.
                if dialect.before_draft3() {
                    for path in ["/properties/q", "/definitions/Only", "/definitions/Named"] {
                        document.pointer_mut(path).expect("it is there")["optional"] = json!(true);
                    }
                }
                out.push((
                    format!("{keyword} with {content_name} beside {beside_name}, named: {named}"),
                    document,
                ));
            }
        }
    }
    out
}

/// Instances that tell the schemas of [`schemas_holding`] apart.
fn holding_instances() -> Vec<Value> {
    let values: [Value; 7] = [
        json!({}),
        json!({"k": 1}),
        json!({"n": {}}),
        json!({"n": "s", "k": {}}),
        json!([1, {}]),
        json!("s"),
        json!(1),
    ];
    values
        .iter()
        .flat_map(|v| [json!({"q": v}), json!({"l": v}), v.clone()])
        .collect()
}

/// Every keyword that holds schemas, where its draft (or a setting, or its dialect's vocabularies)
/// ignores it and where not.
#[test]
fn keywords_validation_ignores_leave_the_embedded_documents_valid() {
    let retriever: BTreeMap<String, Value> = BTreeMap::from([(
        NO_APPLICATORS.to_string(),
        json!({
            "$id": NO_APPLICATORS,
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                "https://json-schema.org/draft/2020-12/vocab/validation": true
            }
        }),
    )]);
    let instances: Vec<Value> = holding_instances();
    let mut report: Report = Report::default();
    let mut unchecked: Vec<String> = Vec::new();
    for (schema, spec_version) in [
        (
            "http://json-schema.org/draft-00/schema#",
            SpecVersion::Draft00,
        ),
        (
            "http://json-schema.org/draft-01/schema#",
            SpecVersion::Draft01,
        ),
        (
            "http://json-schema.org/draft-02/schema#",
            SpecVersion::Draft02,
        ),
        (
            "http://json-schema.org/draft-03/schema#",
            SpecVersion::Draft03,
        ),
        (
            "http://json-schema.org/draft-04/schema#",
            SpecVersion::Draft04,
        ),
        (
            "http://json-schema.org/draft-06/schema#",
            SpecVersion::Draft06,
        ),
        (
            "http://json-schema.org/draft-07/schema#",
            SpecVersion::Draft07,
        ),
        (
            "https://json-schema.org/draft/2019-09/schema",
            SpecVersion::Draft201909,
        ),
        (
            "https://json-schema.org/draft/2020-12/schema",
            SpecVersion::Draft202012,
        ),
        (NO_APPLICATORS, SpecVersion::Draft202012),
    ] {
        let dialect: Dialect = Dialect::for_spec_version(spec_version);
        for ref_siblings in [RefSiblings::Ignored, RefSiblings::Evaluated] {
            let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
                .ref_siblings(ref_siblings)
                .build();
            for keyword in dialect.keywords() {
                let Some(position) = keyword.subschemas else {
                    continue;
                };
                let mut cases: Vec<(String, Value)> =
                    schemas_holding(keyword.name, position, schema, dialect);
                if keyword.name == "items" {
                    let one: SubschemaPosition = SubschemaPosition::Single;
                    cases.extend(schemas_holding(keyword.name, one, schema, dialect));
                }
                for (name, value) in cases {
                    let name: String = format!("{schema} {ref_siblings:?}: {name}");
                    let parsed: Schema =
                        Schema::new_from_serde_value(&value, &settings).expect("schema parses");
                    let checked: usize = report.checked;
                    check_generation(
                        &name,
                        &parsed,
                        &retriever,
                        &settings,
                        &instances,
                        &mut report,
                    );
                    if report.checked == checked {
                        unchecked.push(name);
                    }
                }
            }
        }
    }
    let expected: (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let actual: (Vec<String>, Vec<String>) = (report.mismatches, unchecked);
    assert_eq!(expected, actual);
}

/// Draft-3 schemas with every form only that draft has, alone and in each other. Below a keyword
/// draft 3 does not define a document keeps them as written, while the validator reads them
/// rewritten.
fn draft3_forms() -> Vec<Value> {
    let inner: [Value; 7] = [
        json!({"dependencies": {"a": "b"}}),
        json!({"type": "object", "properties": {"a": {"type": "string", "required": true}}}),
        json!({"properties": {"a": {"$ref": "#/definitions/Named", "required": true}}}),
        json!({"id": "https://example.com/inner", "divisibleBy": 2,
            "properties": {"a": {"$ref": "#/definitions/In"}},
            "definitions": {"In": {"type": "string"}}}),
        json!({"id": "https://example.com/other", "$schema": "http://json-schema.org/draft-07/schema#",
            "properties": {"a": {"const": "s"}}}),
        json!({"properties": {"a": {"extends": {"$ref": "#/definitions/Only"}}}}),
        json!({"$ref": "#/definitions/Named"}),
    ];
    let mut forms: Vec<Value> = inner.to_vec();
    for schema in &inner {
        let wrapped: Vec<Value> = vec![
            json!({"extends": schema}),
            json!({"extends": [schema, {"title": "T", "divisibleBy": 3}]}),
            json!({"type": [schema]}),
            json!({"type": ["integer", schema]}),
            json!({"type": [schema, "null"]}),
            json!({"type": ["any", schema]}),
            json!({"disallow": [schema]}),
            json!({"disallow": ["string", schema]}),
            json!({"disallow": "string", "extends": {"extends": schema}}),
            json!({"items": schema}),
            json!({"items": [schema], "additionalItems": {"type": ["null", schema]}}),
            json!({"dependencies": {"a": schema, "b": "a"}}),
            json!({"additionalProperties": {"disallow": [schema]}}),
            json!({"patternProperties": {"^b": {"extends": schema}}}),
            json!({"extends": {"type": ["integer", {"extends": schema}]}, "disallow": [schema]}),
            json!({"extends": schema, "type": [schema], "disallow": [schema],
                "allOf": [schema], "anyOf": [schema, {}], "not": schema}),
        ];
        forms.extend(wrapped);
    }
    forms.iter_mut().for_each(number_ids);
    forms
}

/// Numbers each `id` in `form`: a document holds an id once.
fn number_ids(form: &mut Value) {
    let mut ids: usize = 0;
    let mut stack: Vec<&mut Value> = vec![form];
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(map) => {
                for (key, value) in map {
                    if let (true, Value::String(id)) = (key == "id", &mut *value) {
                        ids += 1;
                        id.push_str(&ids.to_string());
                    }
                    stack.push(value);
                }
            }
            Value::Array(items) => stack.extend(items),
            _ => {}
        }
    }
}

/// The schemas of [`draft3_forms`] where parsing rewrites them and where it does not: in a
/// property, a `$ref` target below an unknown keyword, and one a second `$ref` enters.
fn draft3_roots() -> Vec<(String, Value)> {
    let definitions: Value = json!({
        "Named": {"type": ["object", "string"], "disallow": [{"divisibleBy": 5}]},
        "Only": {"type": "object"},
        "In": {"type": "string"}
    });
    let mut roots: Vec<(String, Value)> = Vec::new();
    for form in draft3_forms() {
        for (place, q, unknown) in [
            ("a property", form.clone(), json!({})),
            (
                "a target",
                json!({"$ref": "#/x-shared/Foo"}),
                json!({"Foo": form}),
            ),
            (
                "a required target",
                json!({"$ref": "#/x-shared/Foo", "required": true}),
                json!({"Foo": form}),
            ),
            (
                "a target in a target",
                json!({"$ref": "#/x-shared/Outer", "extends": {"$ref": "#/x-shared/Outer/items"}}),
                json!({"Outer": {"items": form}}),
            ),
        ] {
            roots.push((
                format!("{form} in {place}"),
                json!({
                    "$schema": "http://json-schema.org/draft-03/schema#",
                    "type": "object",
                    "properties": {"q": q},
                    "x-shared": unknown,
                    "definitions": definitions
                }),
            ));
        }
        let mut resource: Value = form.clone();
        resource["$schema"] = json!("http://json-schema.org/draft-03/schema#");
        resource["id"] = json!("https://example.com/foo");
        resource["definitions"] = definitions.clone();
        roots.push((
            format!("{form} in a resource of draft 4"),
            json!({
                "$schema": "http://json-schema.org/draft-04/schema#",
                "type": "object",
                "properties": {"q": {"$ref": "#/x-shared/Foo"}},
                "x-shared": {"Foo": resource},
                "definitions": definitions
            }),
        ));
    }
    roots
}

/// Instances that tell the schemas of [`draft3_roots`] apart, each at the property they describe.
fn draft3_instances() -> Vec<Value> {
    let values: [Value; 14] = [
        json!({}),
        json!({"a": 1}),
        json!({"a": "s"}),
        json!({"a": "s", "b": 1}),
        json!({"b": {}}),
        json!({"b": {"a": 1}}),
        json!({"a": {}, "b": 2}),
        json!([]),
        json!([{"a": 1}, {"a": 1}]),
        json!([{"a": "s", "b": 0}, null]),
        json!("s"),
        json!(6),
        json!(7),
        json!(null),
    ];
    values
        .iter()
        .map(|v| json!({"q": v}))
        .chain([json!({})])
        .collect()
}

#[test]
fn draft3_forms_leave_the_embedded_documents_valid() {
    let mut report: Report = Report::default();
    let mut unchecked: Vec<String> = Vec::new();
    let instances: Vec<Value> = draft3_instances();
    for lenient in [false, true] {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .lenient_draft3_keywords(lenient)
            .build();
        for (name, value) in draft3_roots() {
            let name: String = format!("lenient {lenient}: {name}");
            let parsed: Schema =
                Schema::new_from_serde_value(&value, &settings).expect("schema parses");
            let checked: usize = report.checked;
            check_generation(
                &name,
                &parsed,
                &BTreeMap::new(),
                &settings,
                &instances,
                &mut report,
            );
            if report.checked == checked {
                unchecked.push(name);
            }
        }
    }
    let expected: (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let actual: (Vec<String>, Vec<String>) = (report.mismatches, unchecked);
    assert_eq!(expected, actual);
}

/// The forms of drafts 0 to 2, parsed and as a `$ref` finds them below an unknown keyword.
#[test]
fn forms_of_drafts_0_to_2_leave_the_embedded_documents_valid() {
    let mut report: Report = Report::default();
    let mut unchecked: Vec<String> = Vec::new();
    let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    for (draft, delimiter) in [(0, "."), (1, "."), (2, "/")] {
        let to = |path: &[&str]| json!({"$ref": format!("#{}", path.join(delimiter))});
        let inner: [Value; 6] = [
            json!({"type": "object", "properties": {"a": {"type": "string"}}}),
            json!({"properties": {"a": {"type": "string", "optional": true, "requires": "b"}}}),
            json!({"properties": {"a": to(&["definitions", "Named"])}}),
            json!({"properties": {"b": {"optional": true,
                "requires": {"properties": {"a": to(&["definitions", "Only"])}}}}}),
            json!({"additionalProperties": {"requires": {"properties": {"a": {"type": "string"}}}}}),
            json!({"minimum": 6, "minimumCanEqual": false}),
        ];
        let forms: Vec<Value> = inner
            .iter()
            .flat_map(|schema: &Value| {
                [
                    schema.clone(),
                    json!({"extends": schema}),
                    json!({"extends": [schema, {"title": "T", "disallow": "null"}]}),
                    json!({"type": ["integer", schema]}),
                    json!({"type": ["any", schema]}),
                    json!({"items": schema}),
                    json!({"properties": {"b": {"optional": true, "requires": schema}}}),
                ]
            })
            .collect();
        for form in forms {
            for (place, q, unknown) in [
                ("a property", form.clone(), json!({})),
                (
                    "a target",
                    to(&["x-shared", "Foo"]),
                    json!({"Foo": form.clone()}),
                ),
                (
                    "a target in a target",
                    json!({"extends": to(&["x-shared", "Outer", "items"])}),
                    json!({"Outer": {"items": form.clone()}}),
                ),
            ] {
                let name: String = format!("draft {draft}: {form} in {place}");
                let value: Value = json!({
                    "$schema": format!("http://json-schema.org/draft-0{draft}/schema#"),
                    "type": "object",
                    "properties": {"q": q},
                    "x-shared": unknown,
                    "definitions": {
                        "Named": {"type": ["object", "string"], "optional": true},
                        "Only": {"type": "object"}
                    }
                });
                let parsed: Schema =
                    Schema::new_from_serde_value(&value, &settings).expect("schema parses");
                let checked: usize = report.checked;
                check_generation(
                    &name,
                    &parsed,
                    &BTreeMap::new(),
                    &settings,
                    &draft3_instances(),
                    &mut report,
                );
                if report.checked == checked {
                    unchecked.push(name);
                }
            }
        }
    }
    let expected: (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let actual: (Vec<String>, Vec<String>) = (report.mismatches, unchecked);
    assert_eq!(expected, actual);
}

/// A type's schema in a resource only the `$ref`s to it lead to, one of them pruned with the root.
#[test]
fn resource_below_an_unknown_keyword_stays_reachable_in_the_embedded_document() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    let parsed: Schema = Schema::new_from_serde_value(
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "#/x-shared/Foo",
            "x-shared": {"Foo": {"$id": "https://example.com/foo", "type": "object",
                "minProperties": 1, "properties": {"a": {"$ref": "#/$defs/A"}},
                "$defs": {"A": {"type": "object", "required": ["b"]}}}}
        }),
        &settings,
    )
    .expect("schema parses");
    let mut report: Report = Report::default();
    check_generation(
        "a resource",
        &parsed,
        &BTreeMap::new(),
        &settings,
        &[json!({}), json!({"a": {}}), json!({"a": {"b": 1}})],
        &mut report,
    );
    let expected: (Vec<String>, bool) = (Vec::new(), true);
    let actual: (Vec<String>, bool) = (report.mismatches, report.checked > 0);
    assert_eq!(expected, actual);
}

/// A keyword of another draft, holding a `$ref` nothing else follows, in a schema the document
/// keeps as written.
#[test]
fn keywords_the_dialect_lacks_leave_the_embedded_documents_valid() {
    let drafts: [(&str, SpecVersion); 9] = [
        (
            "http://json-schema.org/draft-00/schema#",
            SpecVersion::Draft00,
        ),
        (
            "http://json-schema.org/draft-01/schema#",
            SpecVersion::Draft01,
        ),
        (
            "http://json-schema.org/draft-02/schema#",
            SpecVersion::Draft02,
        ),
        (
            "http://json-schema.org/draft-03/schema#",
            SpecVersion::Draft03,
        ),
        (
            "http://json-schema.org/draft-04/schema#",
            SpecVersion::Draft04,
        ),
        (
            "http://json-schema.org/draft-06/schema#",
            SpecVersion::Draft06,
        ),
        (
            "http://json-schema.org/draft-07/schema#",
            SpecVersion::Draft07,
        ),
        (
            "https://json-schema.org/draft/2019-09/schema",
            SpecVersion::Draft201909,
        ),
        (
            "https://json-schema.org/draft/2020-12/schema",
            SpecVersion::Draft202012,
        ),
    ];
    let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    let mut report: Report = Report::default();
    let mut unchecked: Vec<String> = Vec::new();
    for (schema, spec_version) in drafts {
        let dialect: Dialect = Dialect::for_spec_version(spec_version);
        for (_, other) in drafts {
            for keyword in Dialect::for_spec_version(other).keywords() {
                let Some(position) = keyword.subschemas else {
                    continue;
                };
                if dialect.keyword(keyword.name).is_some() {
                    continue;
                }
                let only: Value = json!({"$ref": fragment(dialect, &["definitions", "Only"])});
                let mut foo: Value = json!({"type": "object", "maxProperties": 1});
                foo[keyword.name] = match position {
                    SubschemaPosition::Single => only,
                    SubschemaPosition::Array | SubschemaPosition::SingleOrArray => json!([only]),
                    SubschemaPosition::Map => json!({"k": only}),
                };
                let value: Value = json!({
                    "$schema": schema,
                    "type": "object",
                    "properties": {"q": {"$ref": fragment(dialect, &["x-shared", "Foo"])}},
                    "x-shared": {"Foo": foo},
                    "definitions": {"Only": {"type": "object", "minProperties": 1}}
                });
                let name: String = format!("{schema}: {}", keyword.name);
                let parsed: Schema =
                    Schema::new_from_serde_value(&value, &settings).expect("schema parses");
                let checked: usize = report.checked;
                check_generation(
                    &name,
                    &parsed,
                    &BTreeMap::new(),
                    &settings,
                    &holding_instances(),
                    &mut report,
                );
                if report.checked == checked {
                    unchecked.push(name);
                }
            }
        }
    }
    let expected: (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let actual: (Vec<String>, Vec<String>) = (report.mismatches, unchecked);
    assert_eq!(expected, actual);
}

/// `OpenAPI` 3.0 ignores what is beside a `$ref`, as draft 4 does.
#[test]
fn keywords_beside_an_openapi_ref_leave_the_embedded_documents_valid() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .input_format(InputFormat::OpenApi)
        .build();
    let named: Value = json!({"$ref": "#/components/schemas/Only"});
    let mut report: Report = Report::default();
    for (keyword, value) in [
        ("allOf", json!([named])),
        ("anyOf", json!([named])),
        ("oneOf", json!([named])),
        ("not", named.clone()),
        ("items", named.clone()),
        ("properties", json!({"k": named})),
        ("additionalProperties", named.clone()),
    ] {
        let mut q: Map<String, Value> = Map::new();
        q.insert("$ref".to_string(), json!("#/components/schemas/Named"));
        q.insert(keyword.to_string(), value);
        let document: Value = json!({
            "openapi": "3.0.3",
            "info": {"title": "T", "version": "1"},
            "paths": {},
            "components": {"schemas": {
                "Holder": {"type": "object", "properties": {"q": q}},
                "Named": {"type": "object", "maxProperties": 1},
                "Only": {"type": "object", "minProperties": 1}
            }}
        });
        let parsed: Schema =
            Schema::new_from_serde_value(&document, &settings).expect("document parses");
        let checked: usize = report.checked;
        check_generation(
            keyword,
            &parsed,
            &BTreeMap::new(),
            &settings,
            &holding_instances(),
            &mut report,
        );
        if report.checked == checked {
            report.mismatches.push(format!("{keyword}: codegen failed"));
        }
    }
    let expected: Vec<String> = Vec::new();
    let actual: Vec<String> = report.mismatches;
    assert_eq!(expected, actual);
}
