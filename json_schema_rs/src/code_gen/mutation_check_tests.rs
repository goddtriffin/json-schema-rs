//! Checks that the `TryFrom<serde_json::Value>` of generated types changes a value exactly as
//! [`CompiledSchema::validate_mut`] does (DESIGN.md, *Changing what a generated type reads*).
//!
//! For every input of the official JSON Schema Test Suite and every benchmark fixture, under
//! several settings, the static of its generated types is built as generated code holds it. The
//! root type's `deserialize` (what `TryFrom` calls) must give the verdict, the changed value and
//! the errors `validate_mut` gives on the same schema, instance and settings; every other type
//! must change each value as its schemas, compiled from the documents as read, do. A root that
//! only holds `allOf` or `$ref` validates as the schemas it names, with or without these settings,
//! so its errors have the same instance locations and problems but start their keyword locations
//! there; any other root's errors must be equal whole. Such a root is compared only with those
//! schemas when a dynamic reference is below them.

use super::input::{CachingRetriever, CodeGenInput};
use super::merge_check_tests::{
    SUITE_DRAFTS, SuiteFiles, case_settings, json_files, read_json, repository_root, suite,
    suite_draft_cases, with_nested,
};
use super::rust_backend::prepare_graph;
use super::rust_validators::{embedded_validators, with_embedded_static};
use super::settings::CodeGenSettings;
use crate::json_schema::{JsonSchemaSettings, Registry, Schema, SchemaRef, Scope};
use crate::validator::{
    CompiledEntries, CompiledSchema, Mutations, NodeId, TypeValidators, ValidationError,
};
use crate::{CoerceTypes, RemoveAdditional, TypeValidationError};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

/// The value a type or `validate_mut` read, or its errors.
type Outcome = Result<Value, Vec<ValidationError>>;

/// The distinct problems and instance locations of `outcome`'s errors, sorted: what the types of a root
/// validating as the schemas it names share with `validate_mut`.
fn without_keyword_locations(outcome: &Outcome) -> Result<&Value, Vec<String>> {
    outcome.as_ref().map_err(|errors| {
        let mut problems: Vec<String> = errors
            .iter()
            .map(|error| format!("{} {:?}", error.instance_location, error.kind))
            .collect();
        problems.sort();
        problems.dedup();
        problems
    })
}

/// What the comparison found.
#[derive(Debug, Default)]
struct Report {
    /// Root types compared with `validate_mut`, and the instances each read.
    roots: usize,
    /// Of those roots, the ones that validate as their own schema, so with equal errors.
    whole_roots: usize,
    /// Of the others, the ones with a dynamic reference: not compared with `validate_mut`.
    scopes_lost: usize,
    root_instances: usize,
    /// Of those instances, the ones the settings changed.
    changed: usize,
    /// Instances read by any type and compared with its schemas as read.
    type_instances: usize,
    mismatches: Vec<String>,
}

/// The settings compared: every value of each, alone and together, and the one-entry unions
/// flattened into the type holding them.
fn code_gen_settings() -> Vec<CodeGenSettings> {
    vec![
        CodeGenSettings::builder()
            .coerce_types(CoerceTypes::Scalars)
            .build(),
        CodeGenSettings::builder()
            .remove_additional(RemoveAdditional::Disallowed)
            .apply_defaults(true)
            .build(),
        CodeGenSettings::builder()
            .coerce_types(CoerceTypes::Arrays)
            .remove_additional(RemoveAdditional::Undeclared)
            .apply_defaults(true)
            .build(),
        CodeGenSettings::builder()
            .coerce_types(CoerceTypes::Arrays)
            .remove_additional(RemoveAdditional::Undeclared)
            .apply_defaults(true)
            .flatten_single_entry_combinators(true)
            .build(),
    ]
}

/// `value` with every number, boolean and `null` in it written as a string, and every string
/// that reads as another scalar as that scalar: what coercion is for.
fn as_other_scalars(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(as_other_scalars).collect()),
        Value::Object(members) => Value::Object(
            members
                .iter()
                .map(|(name, member)| (name.clone(), as_other_scalars(member)))
                .collect::<Map<String, Value>>(),
        ),
        Value::String(text) => serde_json::from_str(text).unwrap_or_else(|_| value.clone()),
        Value::Null => Value::String(String::new()),
        scalar => Value::String(scalar.to_string()),
    }
}

/// `data`, the values nested in it, and all of them with their scalars of other types.
fn instances(data: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = with_nested(data);
    let mut seen: HashSet<String> = out.iter().map(Value::to_string).collect();
    for value in out.clone() {
        let other: Value = as_other_scalars(&value);
        if seen.insert(other.to_string()) {
            out.push(other);
        }
    }
    out
}

/// What reading `instance` as type `index` of `validators` gives.
fn read(validators: &TypeValidators<'_>, index: usize, instance: &Value) -> Outcome {
    validators
        .deserialize::<Value>(index, instance.clone())
        .map_err(|error| match error {
            TypeValidationError::Invalid(errors) => errors.into_iter().collect(),
            other => panic!("not a validation error: {other}"),
        })
}

/// What `validate_mut` of `library` gives for `instance`, and the value it leaves.
fn library_outcome(library: &CompiledSchema, instance: &Value) -> (Outcome, Value) {
    let mut value: Value = instance.clone();
    let outcome: Outcome = match library.validate_mut(&mut value) {
        Ok(()) => Ok(value.clone()),
        Err(errors) => Err(errors.into_iter().collect()),
    };
    (outcome, value)
}

/// The first of the types `targets` that reads `instance` differently from the schemas it was
/// generated from, `nodes` of `as_read`.
fn type_mismatch(
    validators: &TypeValidators<'_>,
    as_read: &CompiledSchema,
    nodes: &[Box<[NodeId]>],
    targets: &[Vec<String>],
    instance: &Value,
    report: &mut Report,
) -> Option<String> {
    for (index, uris) in targets.iter().enumerate().take(TYPES) {
        let mut expected: Value = instance.clone();
        as_read.mutate_at(&nodes[index], &mut expected);
        let expected: Outcome = as_read
            .validate_at(&nodes[index], &expected)
            .map(|()| expected)
            .map_err(|errors| errors.into_iter().collect());
        let actual: Outcome = read(validators, index, instance);
        report.type_instances += 1;
        if expected != actual {
            return Some(format!(
                "{uris:?}: {instance}: as read {expected:?}, the type {actual:?}"
            ));
        }
    }
    None
}

/// Compares the types generated for `schema` with `validate_mut` on `instances`. A schema codegen
/// rejects is not compared.
fn check_generation(
    name: &str,
    schema: &Schema,
    retriever: &BTreeMap<String, Value>,
    settings: &JsonSchemaSettings,
    code_gen: &CodeGenSettings,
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
    let Ok((graph, Some(sets), _)) =
        prepare_graph(&[schema], &registries, input.retrieval_settings(), code_gen)
    else {
        return;
    };
    let mutations: Mutations = code_gen.mutations();
    let Ok(library) = CompiledSchema::builder()
        .coerce_types(mutations.coerce_types)
        .remove_additional(mutations.remove_additional)
        .apply_defaults(mutations.apply_defaults)
        .build(&registries[0])
    else {
        return;
    };
    let mut targets: Vec<Vec<String>> = Vec::new();
    let mut seen: BTreeSet<&Vec<String>> = BTreeSet::new();
    let root = graph.targets[graph.schemas[0].root.index()].as_ref();
    for target in root.into_iter().chain(graph.targets.iter().flatten()) {
        if seen.insert(&target.uris) {
            targets.push(target.uris.clone());
        }
    }
    let root_scope: Scope = match registries[0].root() {
        SchemaRef::Object(root) => registries[0].enter(registries[0].root_scope(), root),
        SchemaRef::Bool(_) => registries[0].root_scope(),
    };
    let whole: bool = root.is_some_and(|target| {
        target.uris.len() == 1
            && target.uris.first() == registries[0].location_uri(root_scope, &[]).as_ref()
    });
    if root.is_none() {
        // A type that validates nothing changes nothing, so `validate_mut` must not either.
        for instance in instances {
            let (_, value): (Outcome, Value) = library_outcome(&library, instance);
            if value != *instance {
                report.mismatches.push(format!(
                    "{name}: a root without schemas: {instance} became {value}"
                ));
                return;
            }
        }
        return;
    }
    let Some(Ok(((mut as_read, nodes), _))) = embedded_validators(&sets[0], &targets) else {
        return;
    };
    as_read.mutations = mutations;
    // The schemas such a root names are entered without it, so a dynamic reference below them
    // resolves without its resource, with or without these settings.
    let loses_scope: bool = !whole && as_read.uses_dynamic_scope;
    let compared = with_embedded_static(&sets[0], &targets, |validators| {
        #[expect(clippy::expect_used, reason = "checked by `with_embedded_static`")]
        let (embedded, embedded_nodes): CompiledEntries = validators.compile().expect("compiles");
        report.roots += 1;
        report.whole_roots += usize::from(whole);
        report.scopes_lost += usize::from(loses_scope);
        for instance in instances {
            let (outcome, value): (Outcome, Value) = library_outcome(&library, instance);
            let mut changed: Value = instance.clone();
            embedded.mutate_at(&embedded_nodes[0], &mut changed);
            let expected: (&Outcome, &Value) = (&outcome, &value);
            let actual: (Outcome, Value) = (read(validators, 0, instance), changed);
            report.root_instances += 1;
            report.changed += usize::from(value != *instance);
            let equal: bool = if whole {
                expected == (&actual.0, &actual.1)
            } else {
                without_keyword_locations(&outcome) == without_keyword_locations(&actual.0)
                    && value == actual.1
            };
            if !equal && !loses_scope {
                report.mismatches.push(format!(
                    "{name}: {instance}: `validate_mut` {expected:?}, the type {actual:?}"
                ));
                return;
            }
            if let Some(mismatch) =
                type_mismatch(validators, &as_read, &nodes, &targets, instance, report)
            {
                report.mismatches.push(format!("{name}: {mismatch}"));
                return;
            }
        }
    });
    if compared.is_none() {
        report
            .mismatches
            .push(format!("{name}: the embedded documents do not compile"));
    }
}

/// How many types are compared per input (a large fixture has hundreds).
const TYPES: usize = 12;

/// Asserts that `report` compared something and found no difference.
fn assert_equal(report: Report) {
    println!(
        "roots {} ({} whole, {} without their scope), instances {} ({} changed), instances of every type {}",
        report.roots,
        report.whole_roots,
        report.scopes_lost,
        report.root_instances,
        report.changed,
        report.type_instances
    );
    for mismatch in &report.mismatches {
        println!("{mismatch}");
    }
    let expected: (Vec<String>, bool) = (Vec::new(), true);
    let actual: (Vec<String>, bool) = (report.mismatches, report.changed > 0);
    assert_eq!(expected, actual);
}

/// What the generated root type of `schema` does with `instance` under `mutations`: whether it
/// takes it, and the value it reads. `None` when codegen rejects the schema.
pub(crate) fn root_type_outcome(
    schema: &Schema,
    settings: &JsonSchemaSettings,
    mutations: Mutations,
    instance: &Value,
) -> Option<(bool, Value)> {
    let code_gen: CodeGenSettings = CodeGenSettings {
        coerce_types: mutations.coerce_types,
        remove_additional: mutations.remove_additional,
        apply_defaults: mutations.apply_defaults,
        ..CodeGenSettings::default()
    };
    let registry: Registry<'_> = Registry::new(schema).ok()?;
    let registries: [Registry<'_>; 1] = [registry];
    let (graph, sets, _) = prepare_graph(&[schema], &registries, settings, &code_gen).ok()?;
    let Some(target) = &graph.targets[graph.schemas[0].root.index()] else {
        return Some((true, instance.clone()));
    };
    with_embedded_static(
        &sets?[0],
        std::slice::from_ref(&target.uris),
        |validators| {
            let mut value: Value = instance.clone();
            if let Ok((compiled, nodes)) = validators.compile() {
                compiled.mutate_at(&nodes[0], &mut value);
            }
            (read(validators, 0, instance).is_ok(), value)
        },
    )
}

#[test]
fn generated_types_change_values_like_validate_mut_on_the_test_suite() {
    let suite: SuiteFiles = suite();
    let mut report: Report = Report::default();
    for (draft, release, spec_version) in SUITE_DRAFTS {
        let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
            .default_spec_version(spec_version)
            .build();
        let (files, remotes) = suite_draft_cases(&suite, release);
        for (name, cases) in files {
            for case in &cases {
                let settings: JsonSchemaSettings = case_settings(case, &settings);
                let Ok(schema) = Schema::new_from_serde_value(&case["schema"], &settings) else {
                    continue;
                };
                let data: Vec<Value> = case["tests"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|test| test["data"].clone())
                    .collect();
                let instances: Vec<Value> = instances(&data);
                for (index, code_gen) in code_gen_settings().iter().enumerate() {
                    check_generation(
                        &format!("{draft}/{name}: {} (settings {index})", case["description"]),
                        &schema,
                        &remotes,
                        &settings,
                        code_gen,
                        &instances,
                        &mut report,
                    );
                }
            }
        }
    }
    assert_equal(report);
}

#[test]
fn generated_types_change_values_like_validate_mut_on_the_benchmark_fixtures() {
    let fixtures: PathBuf = repository_root()
        .join("json_schema_rs_benchmark")
        .join("fixtures");
    let settings: JsonSchemaSettings = JsonSchemaSettings::default();
    let mut report: Report = Report::default();
    for schema_path in json_files(&fixtures)
        .into_iter()
        .filter(|path| path.file_name().is_some_and(|n| n == "schema.json"))
    {
        let dir: &Path = schema_path.parent().expect("fixture directory");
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
        let data: Vec<Value> = json_files(&dir.join("instances"))
            .iter()
            .map(|path| read_json(path))
            .collect();
        let instances: Vec<Value> = data
            .iter()
            .flat_map(|value| [value.clone(), as_other_scalars(value)])
            .collect();
        for (index, code_gen) in code_gen_settings().iter().enumerate() {
            check_generation(
                &format!("{} (settings {index})", dir.display()),
                &schema,
                &resources,
                &settings,
                code_gen,
                &instances,
                &mut report,
            );
        }
    }
    assert_equal(report);
}
