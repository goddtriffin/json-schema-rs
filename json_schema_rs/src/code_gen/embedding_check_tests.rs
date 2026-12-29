//! Checks that embedding never changes what a self-validating type validates.
//!
//! What a static embeds is the documents read, their `file:` URIs made machine-independent,
//! pruned to what validation reads, with the entries under the root resource written as their
//! fragment alone; each step keeps the validator the same by construction (DESIGN.md, *Pruning
//! keeps validation*). These tests check it against the validator itself: for every input of
//! the official JSON Schema Test Suite and every benchmark fixture, the targets of its generated
//! types (all together, as a static embeds them, and each alone, which prunes the most; up to 16
//! per input) are
//! compiled from the documents read and from the embedded ones. The two must compile to the same
//! validator, and validate every instance and every value nested in it alike (verdict and every
//! error). The suite hardly writes a keyword where validation ignores it, so schemas built here do,
//! for every keyword that holds schemas in each draft.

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
use crate::validator::{CompiledEntries, ValidationResult};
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
/// embedding of its types' targets against `instances`. A generation that fails is not checked
/// (the suite holds schemas codegen rejects).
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
    let Ok(registry) = input.registry_builder(0, &[schema], &caching).build(schema) else {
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
    let reference = |name: &str| json!({"$ref": format!("#/{definitions}/{name}")});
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
        let (value, path): (Value, &str) = match position {
            SubschemaPosition::Single => (content, ""),
            // Draft 3's one schema is read as an array of one.
            SubschemaPosition::Array | SubschemaPosition::SingleOrArray => (json!([content]), "/0"),
            SubschemaPosition::Map => (json!({"k": content}), "/k"),
        };
        for (beside_name, beside) in [("$ref", Some(reference("Named"))), ("nothing", None)] {
            for named in [false, true] {
                let mut q: Value = beside.clone().unwrap_or_else(|| json!({}));
                q[keyword] = value.clone();
                let mut properties: Value = json!({"q": q});
                if named {
                    let target: String = format!("#/properties/q/{keyword}{path}");
                    properties["l"] = json!({"$ref": target});
                }
                out.push((
                    format!("{keyword} with {content_name} beside {beside_name}, named: {named}"),
                    json!({
                        "$schema": schema,
                        "type": "object",
                        "properties": properties,
                        definitions: {
                            "Only": {"type": "object", "minProperties": 1},
                            "Named": {"type": "object", "maxProperties": 1}
                        }
                    }),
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
