//! `evaluate` and `annotations` evaluate an instance once, and give what the two-pass reference
//! gives: the collect mode for the errors, then the verbose trace for the annotations of a valid
//! instance. The reference is kept here only, to compare against: hand-written schemas cover
//! every combinator, reference and `unevaluated*` path in both verdicts, and the official JSON
//! Schema Test Suite (validation and annotation cases, every draft) covers the rest.

use super::super::compiled::CompiledSchema;
use super::super::error::{ValidationError, ValidationErrorKind};
use super::super::eval::{EVALUATIONS, TraceRecord};
use super::{
    Annotation, BasicOutput, FlagOutput, Output, OutputFormat, OutputUnit, TraceKind,
    annotation_unit, basic, branch_unit, detailed, detailed_annotations, kept_annotations,
};
use crate::json_schema::{JsonSchemaSettings, Registry, Schema, SpecVersion};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const FORMATS: [OutputFormat; 4] = [
    OutputFormat::Flag,
    OutputFormat::Basic,
    OutputFormat::Detailed,
    OutputFormat::Verbose,
];

const DRAFTS: [SpecVersion; 5] = [
    SpecVersion::Draft04,
    SpecVersion::Draft06,
    SpecVersion::Draft07,
    SpecVersion::Draft201909,
    SpecVersion::Draft202012,
];

/// The reference trace of a valid instance, when the schema keeps annotations.
fn reference_trace(compiled: &CompiledSchema, instance: &Value) -> Option<TraceRecord> {
    if compiled.annotations.is_empty() {
        return None;
    }
    let (valid, trace, depth_exceeded): (bool, TraceRecord, Option<ValidationError>) =
        compiled.trace_verbose(instance);
    (valid && depth_exceeded.is_none()).then_some(trace)
}

/// [`CompiledSchema::evaluate`] in two passes. `verbose` was always one pass (the verbose
/// trace alone), so it has no reference: [`differences`] only counts its evaluations.
fn reference_evaluate(compiled: &CompiledSchema, instance: &Value, format: OutputFormat) -> Output {
    match format {
        OutputFormat::Flag => Output::Flag(FlagOutput {
            valid: compiled.is_valid(instance),
        }),
        OutputFormat::Basic => match compiled.validate_unlimited(instance) {
            Err(errors) => Output::Basic(BasicOutput {
                valid: false,
                errors: basic(&errors),
                annotations: Vec::new(),
            }),
            Ok(()) => Output::Basic(BasicOutput {
                valid: true,
                errors: Vec::new(),
                annotations: reference_trace(compiled, instance).map_or_else(Vec::new, |trace| {
                    kept_annotations(&trace)
                        .into_iter()
                        .map(|(_, unit)| annotation_unit(unit))
                        .collect()
                }),
            }),
        },
        OutputFormat::Detailed => match compiled.validate_unlimited(instance) {
            Err(errors) => Output::Detailed(detailed(&errors)),
            Ok(()) => Output::Detailed(reference_trace(compiled, instance).map_or_else(
                || OutputUnit {
                    valid: true,
                    ..branch_unit()
                },
                |trace| detailed_annotations(&trace),
            )),
        },
        OutputFormat::Verbose => unreachable!("verbose has no two-pass reference"),
    }
}

/// [`CompiledSchema::annotations`] in two passes.
fn reference_annotations(
    compiled: &CompiledSchema,
    instance: &Value,
) -> Result<Vec<Annotation>, Vec<ValidationError>> {
    if compiled.annotations.is_empty() {
        return compiled.validate_unlimited(instance).map(|()| Vec::new());
    }
    let (valid, trace, depth_exceeded): (bool, TraceRecord, Option<ValidationError>) =
        compiled.trace_verbose(instance);
    if let Some(error) = depth_exceeded {
        return Err(vec![error]);
    }
    if !valid {
        return compiled.validate_unlimited(instance).map(|()| Vec::new());
    }
    Ok(kept_annotations(&trace)
        .into_iter()
        .filter_map(|(_, unit)| match &unit.kind {
            TraceKind::Annotation {
                keyword,
                value,
                locations,
            } => Some(Annotation {
                keyword: keyword.to_string(),
                keyword_location: locations.keyword_location.clone(),
                absolute_keyword_location: locations.absolute_keyword_location.clone(),
                instance_location: locations.instance_location.clone(),
                value: value.clone(),
            }),
            TraceKind::Subschema { .. } | TraceKind::Error(_) | TraceKind::Pass(_) => None,
        })
        .collect())
}

/// How many evaluations `run` started.
fn evaluations<T>(run: impl FnOnce() -> T) -> (T, usize) {
    let before: usize = EVALUATIONS.with(std::cell::Cell::get);
    let out: T = run();
    (out, EVALUATIONS.with(std::cell::Cell::get) - before)
}

/// Whether the trace's depth guard fires on `instance` when the schema keeps annotations: then
/// `basic` and `detailed` recover with a collect pass.
fn trace_guard_fires(compiled: &CompiledSchema, instance: &Value) -> bool {
    !compiled.annotations.is_empty() && compiled.trace_annotations(instance).is_err()
}

/// Every difference between the one-pass outputs of `instance` and the reference's, and a
/// call that took more evaluations than it should (one, or two for `basic` and `detailed`
/// recovering from the trace's depth guard), described.
fn differences(compiled: &CompiledSchema, instance: &Value) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let recovery: bool = trace_guard_fires(compiled, instance);
    for format in FORMATS {
        let (actual, passes): (Output, usize) = evaluations(|| compiled.evaluate(instance, format));
        let expected_passes: usize =
            if recovery && matches!(format, OutputFormat::Basic | OutputFormat::Detailed) {
                2
            } else {
                1
            };
        if passes != expected_passes {
            found.push(format!("{format:?} on {instance}: {passes} evaluations"));
        }
        if matches!(format, OutputFormat::Verbose) {
            continue;
        }
        let expected: Output = reference_evaluate(compiled, instance, format);
        if actual != expected {
            found.push(format!(
                "{format:?} on {instance}: {actual:?} != {expected:?}"
            ));
        }
    }
    let (actual, passes) = evaluations(|| compiled.annotations(instance));
    if passes != 1 {
        found.push(format!("annotations on {instance}: {passes} evaluations"));
    }
    let expected: Result<Vec<Annotation>, Vec<ValidationError>> =
        reference_annotations(compiled, instance);
    if actual != expected {
        found.push(format!(
            "annotations on {instance}: {actual:?} != {expected:?}"
        ));
    }
    found
}

/// `schema` compiled in `draft`, keeping annotations or not, with the remote schemas
/// `remotes`; `None` when it does not compile.
fn compile(
    schema: &Value,
    draft: SpecVersion,
    annotations: bool,
    remotes: &BTreeMap<String, Value>,
) -> Option<CompiledSchema> {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .default_spec_version(draft)
        .build();
    let schema: Schema = Schema::new_from_serde_value(schema, &settings).ok()?;
    let registry: Registry<'_> = Registry::builder()
        .base_uri("https://example.com/schema.json".to_string())
        .retriever(remotes.clone())
        .settings(settings)
        .build(&schema)
        .ok()?;
    CompiledSchema::builder()
        .annotations(annotations)
        .build(&registry)
        .ok()
}

/// Every difference over `cases` (a schema and its instances), in every draft, with and
/// without annotations, and how many schema/instance pairs were compared.
fn suite_differences(
    cases: &[(Value, Vec<Value>, BTreeMap<String, Value>)],
    drafts: &[SpecVersion],
) -> (Vec<String>, usize) {
    let mut found: Vec<String> = Vec::new();
    let mut compared: usize = 0;
    for (schema, instances, remotes) in cases {
        for draft in drafts {
            for annotations in [true, false] {
                let Some(compiled) = compile(schema, *draft, annotations, remotes) else {
                    continue;
                };
                for instance in instances {
                    compared += 1;
                    found.extend(
                        differences(&compiled, instance).into_iter().map(|d| {
                            format!("{draft:?} {schema} (annotations {annotations}): {d}")
                        }),
                    );
                }
            }
        }
    }
    (found, compared)
}

/// The hand-written cases: every combinator, reference and `unevaluated*` path, each with
/// valid and invalid instances, nested so the causes of one failure hold another's.
#[expect(
    clippy::too_many_lines,
    reason = "one entry per case, each a schema literal"
)]
fn cases() -> Vec<(Value, Vec<Value>)> {
    vec![
        (
            json!({
                "$defs": {
                    "named": {"title": "Named", "type": "object", "required": ["name"],
                              "properties": {"name": {"$ref": "#/$defs/text"}}},
                    "text": {"type": "string", "minLength": 2, "description": "Text"}
                },
                "allOf": [{"$ref": "#/$defs/named"}, {"properties": {"tags": {"items": {"$ref": "#/$defs/text"}}}}]
            }),
            vec![
                json!({"name": "ab", "tags": ["cd"]}),
                json!({"name": "a", "tags": ["cd", 1, "e"]}),
                json!({"tags": []}),
                json!(3),
            ],
        ),
        (
            json!({
                "anyOf": [
                    {"type": "string", "title": "String"},
                    {"oneOf": [
                        {"type": "integer", "minimum": 10, "title": "Big"},
                        {"type": "integer", "maximum": 0, "title": "Negative"},
                        {"anyOf": [{"const": 5}, {"const": 6}], "title": "Five or six"}
                    ]}
                ]
            }),
            vec![
                json!("x"),
                json!(12),
                json!(-3),
                json!(5),
                json!(3),
                json!(null),
                json!(1.5),
            ],
        ),
        (
            json!({"oneOf": [{"type": "number"}, {"minimum": 0}], "title": "One"}),
            vec![json!(-1), json!(1), json!("x")],
        ),
        (
            json!({
                "if": {"properties": {"kind": {"const": "a"}}, "title": "If"},
                "then": {"required": ["a"], "properties": {"a": {"title": "A", "type": "integer"}}},
                "else": {"required": ["b"], "not": {"required": ["a"]}, "title": "Else"}
            }),
            vec![
                json!({"kind": "a", "a": 1}),
                json!({"kind": "a"}),
                json!({"kind": "a", "a": "x"}),
                json!({"kind": "b", "b": 1}),
                json!({"kind": "b", "a": 1}),
                json!({"kind": "b"}),
            ],
        ),
        (
            json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "properties": {"a": {"title": "A"}},
                "allOf": [{"properties": {"b": {"type": "integer"}}}],
                "anyOf": [{"properties": {"c": {"const": 1}}, "required": ["c"]}, {"required": ["d"]}],
                "unevaluatedProperties": {"type": "boolean", "title": "Rest"}
            }),
            vec![
                json!({"a": 1, "b": 2, "c": 1, "e": true}),
                json!({"a": 1, "d": 0}),
                json!({"a": 1, "b": "x", "c": 2, "e": 3}),
                json!({"e": true}),
            ],
        ),
        (
            json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "prefixItems": [{"type": "string"}],
                "contains": {"type": "integer", "title": "Int"},
                "minContains": 2,
                "unevaluatedItems": {"type": "integer"}
            }),
            vec![
                json!(["a", 1, 2]),
                json!(["a", 1]),
                json!([1, "b", 2.5]),
                json!([]),
            ],
        ),
        (
            json!({
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "items": [{"type": "string"}],
                "additionalItems": {"title": "More"},
                "unevaluatedItems": false,
                "dependentSchemas": {"x": {"required": ["y"]}}
            }),
            vec![
                json!(["a", 1]),
                json!([1]),
                json!({"x": 1}),
                json!({"x": 1, "y": 2}),
            ],
        ),
        (
            json!({
                "properties": {"a": {"type": "integer"}, "b": {"title": "B"}},
                "additionalProperties": false,
                "propertyNames": {"maxLength": 3, "title": "Name"}
            }),
            vec![
                json!({"a": 1, "b": 2}),
                json!({"a": "x", "zz": 1, "b": 0}),
                json!({"long": 1, "a": "y"}),
            ],
        ),
        (
            json!({
                "$id": "https://example.com/tree",
                "$dynamicAnchor": "node",
                "type": "object",
                "properties": {"value": {"type": "integer"},
                               "children": {"type": "array", "items": {"$dynamicRef": "#node"}}},
                "title": "Tree"
            }),
            vec![
                json!({"value": 1, "children": [{"value": 2, "children": []}]}),
                json!({"value": 1, "children": [{"value": "x"}, {"children": [{"value": []}]}]}),
            ],
        ),
        (
            json!({"definitions": {"pos": {"minimum": 0, "title": "Pos"}},
                   "properties": {"n": {"$ref": "#/definitions/pos"}},
                   "anyOf": [{"$ref": "#"}, {"type": "object"}]}),
            vec![json!({"n": 1}), json!({"n": -1}), json!(1)],
        ),
        (
            json!({"not": {"anyOf": [{"type": "string"}, {"maximum": 3}]}, "title": "Not"}),
            vec![json!(4), json!(2), json!("s")],
        ),
        (
            json!({
                "if": {"not": {"anyOf": [{"type": "string", "title": "S"}, {"maximum": 3, "title": "Small"}]},
                       "title": "If"},
                "then": {"minimum": 10, "title": "Then"},
                "else": {"title": "Else", "not": {"const": "bad"}}
            }),
            vec![
                json!(12),
                json!(5),
                json!(2),
                json!("s"),
                json!("bad"),
                json!(null),
            ],
        ),
    ]
}

#[test]
fn outputs_equal_the_two_pass_reference_on_hand_written_cases() {
    let none: BTreeMap<String, Value> = BTreeMap::new();
    let cases: Vec<(Value, Vec<Value>, BTreeMap<String, Value>)> = cases()
        .into_iter()
        .map(|(schema, instances)| (schema, instances, none.clone()))
        .collect();
    let (found, compared) = suite_differences(&cases, &DRAFTS);
    assert_eq!((Vec::<String>::new(), true), (found, compared > 100));
}

#[test]
fn outputs_equal_the_two_pass_reference_past_the_depth_limit() {
    let schema: Schema = serde_json::from_value(json!({"items": {"items": {"title": "Deep"}}}))
        .expect("test schema parses");
    let registry: Registry<'static> = Registry::builder()
        .build_owned(schema)
        .expect("test registry builds");
    let compiled: CompiledSchema = CompiledSchema::builder()
        .max_depth(Some(2))
        .annotations(true)
        .build(&registry)
        .expect("test schema compiles");
    let mut found: Vec<String> = Vec::new();
    for instance in [json!([[[1]]]), json!([[1]])] {
        found.extend(differences(&compiled, &instance));
    }
    assert_eq!(Vec::<String>::new(), found);
}

/// The trace runs every branch to the end, where the collect mode stops at a branch's verdict:
/// on these schemas only the trace reaches the depth guard. The outputs still give the
/// collect mode's verdict, as on `main`, and `annotations` the guard's error, as on `main`.
#[test]
fn the_trace_depth_guard_does_not_change_the_verdict() {
    let instance: Value = json!([[[1]]]);
    let mut found: Vec<String> = Vec::new();
    for schema in [
        json!({"title": "T", "anyOf": [{"type": "array"}, {"items": {"items": {"items": {}}}}]}),
        json!({"title": "T", "not": {"type": "string", "items": {"items": {"items": {}}}}}),
    ] {
        let parsed: Schema = serde_json::from_value(schema.clone()).expect("test schema parses");
        let registry: Registry<'static> = Registry::builder()
            .build_owned(parsed)
            .expect("test registry builds");
        let compiled: CompiledSchema = CompiledSchema::builder()
            .max_depth(Some(3))
            .annotations(true)
            .build(&registry)
            .expect("test schema compiles");
        let annotations: Result<Vec<Annotation>, Vec<ValidationError>> =
            compiled.annotations(&instance);
        let actual = (
            trace_guard_fires(&compiled, &instance),
            compiled.is_valid(&instance),
            compiled.validate(&instance).is_ok(),
            compiled.evaluate(&instance, OutputFormat::Basic),
            compiled
                .evaluate(&instance, OutputFormat::Detailed)
                .is_valid(),
            annotations.map_err(|errors| {
                errors
                    .iter()
                    .map(|error| {
                        matches!(error.kind, ValidationErrorKind::DepthLimitExceeded { .. })
                    })
                    .collect::<Vec<bool>>()
            }),
        );
        let expected = (
            true,
            true,
            true,
            Output::Basic(BasicOutput {
                valid: true,
                errors: Vec::new(),
                annotations: Vec::new(),
            }),
            true,
            Err(vec![true]),
        );
        if actual != expected {
            found.push(format!("{schema}: {actual:?} != {expected:?}"));
        }
        found.extend(
            differences(&compiled, &instance)
                .into_iter()
                .map(|d| format!("{schema}: {d}")),
        );
    }
    assert_eq!(Vec::<String>::new(), found);
}

/// The two calls the single pass is for, each counted: `annotations` of an invalid instance
/// and `basic` / `detailed` of a valid one, with annotations kept.
#[test]
fn each_output_evaluates_once() {
    let schema: Value = json!({"properties": {"a": {"title": "A", "minimum": 1}}});
    let none: BTreeMap<String, Value> = BTreeMap::new();
    let compiled: CompiledSchema =
        compile(&schema, SpecVersion::Draft202012, true, &none).expect("schema compiles");
    let invalid: Value = json!({"a": 0});
    let valid: Value = json!({"a": 2});
    let (result, passes) = evaluations(|| compiled.annotations(&invalid));
    assert_eq!((false, 1), (result.is_ok(), passes));
    for format in [OutputFormat::Basic, OutputFormat::Detailed] {
        let (output, passes) = evaluations(|| compiled.evaluate(&valid, format));
        assert_eq!((true, 1), (output.is_valid(), passes));
    }
}

/// The two-pass reference itself takes two evaluations on those calls, so the counter tells
/// one pass from two.
#[test]
fn the_reference_evaluates_twice() {
    let schema: Value = json!({"properties": {"a": {"title": "A", "minimum": 1}}});
    let none: BTreeMap<String, Value> = BTreeMap::new();
    let compiled: CompiledSchema =
        compile(&schema, SpecVersion::Draft202012, true, &none).expect("schema compiles");
    let (_, annotations) = evaluations(|| reference_annotations(&compiled, &json!({"a": 0})));
    let (_, basic) =
        evaluations(|| reference_evaluate(&compiled, &json!({"a": 2}), OutputFormat::Basic));
    assert_eq!((2, 2), (annotations, basic));
}

fn suite_dir(part: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("research")
        .join("json-schema-test-suite")
        .join(part)
        .join("tests")
}

/// Every `.json` file under `dir`, sorted by path (iteratively).
fn json_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut stack: Vec<PathBuf> = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path: PathBuf = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "json") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Each case of the suite's `part` (`validation` or `annotations`): its schema, instances and
/// remote schemas.
fn suite_cases(
    part: &str,
    cases_key: &str,
    instance_key: &str,
) -> Vec<(Value, Vec<Value>, BTreeMap<String, Value>)> {
    let dir: PathBuf = suite_dir(part);
    assert!(
        dir.is_dir(),
        "JSON Schema Test Suite not found at {}. Run `make vendor_test_suite` to clone it.",
        dir.display()
    );
    let mut cases: Vec<(Value, Vec<Value>, BTreeMap<String, Value>)> = Vec::new();
    for path in json_files(&dir) {
        let text: String = std::fs::read_to_string(&path).expect("readable suite file");
        let file: Value = serde_json::from_str(&text).expect("suite file is JSON");
        for case in file[cases_key].as_array().into_iter().flatten() {
            let instances: Vec<Value> = case["tests"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|test| test[instance_key].clone())
                .collect();
            let remotes: BTreeMap<String, Value> = case["externalSchemas"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(uri, schema)| (uri.clone(), schema.clone()))
                .collect();
            cases.push((case["schema"].clone(), instances, remotes));
        }
    }
    cases
}

#[test]
fn outputs_equal_the_two_pass_reference_on_the_validation_suite() {
    let cases = suite_cases("validation", "tests", "data");
    let (found, compared) = suite_differences(&cases, &DRAFTS);
    assert_eq!((Vec::<String>::new(), true), (found, compared > 10_000));
}

#[test]
fn outputs_equal_the_two_pass_reference_on_the_annotation_suite() {
    let cases = suite_cases("annotations", "suite", "instance");
    let (found, compared) = suite_differences(&cases, &DRAFTS);
    assert_eq!((Vec::<String>::new(), true), (found, compared > 100));
}
