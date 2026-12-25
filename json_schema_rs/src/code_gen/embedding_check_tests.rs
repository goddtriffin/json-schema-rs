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
//! error).

use super::input::{CachingRetriever, CodeGenInput};
use super::merge_check_tests::{
    SUITE_DRAFTS, SuiteFiles, case_settings, json_files, read_json, repository_root, suite,
    suite_draft_cases, with_nested,
};
use super::rust_backend::prepare_graph;
use super::rust_validators::{EmbeddedSet, embedded_validators};
use super::settings::CodeGenSettings;
use super::type_graph::TypeGraph;
use crate::json_schema::{JsonSchemaSettings, Registry, Schema};
use crate::validator::{CompiledEntries, ValidationResult};
use serde_json::Value;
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
