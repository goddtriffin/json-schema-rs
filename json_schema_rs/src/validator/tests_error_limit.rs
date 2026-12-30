//! Tests of [`CompiledSchemaBuilder::error_limit`]: every way to get errors stops at it, says
//! so, and keeps the verdict.

use super::{
    CompiledSchema, CompiledSchemaBuilder, Output, OutputFormat, ValidationError,
    ValidationErrorKind, ValidationResult, best_match,
};
use crate::json_pointer::JsonPointer;
use crate::json_schema::{Registry, Schema};
use serde_json::{Map, Value, json};
use std::num::NonZeroUsize;

fn compile(schema: &Value, builder: &CompiledSchemaBuilder) -> CompiledSchema {
    let schema: Schema = Schema::try_from(schema).expect("valid schema");
    let registry: Registry = Registry::new(&schema).expect("registry");
    builder.build(&registry).expect("schema compiles")
}

fn limited(limit: usize) -> CompiledSchemaBuilder {
    CompiledSchema::builder().error_limit(NonZeroUsize::new(limit))
}

/// `definitions` definitions that each refuse a non-string and whose `oneOf` refers to all the
/// others at the same value: the errors of a number grow with the factorial of `definitions`.
fn mutual(definitions: usize) -> Value {
    let defs: Map<String, Value> = (0..definitions)
        .map(|i| {
            let others: Vec<Value> = (0..definitions)
                .filter(|j| *j != i)
                .map(|j| json!({"$ref": format!("#/$defs/d{j}")}))
                .collect();
            let body: Value = json!({"allOf": [{"type": "string"}, {"oneOf": others}]});
            (format!("d{i}"), body)
        })
        .collect();
    json!({"$ref": "#/$defs/d0", "$defs": defs})
}

fn marker(limit: usize) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::ErrorLimitReached { limit },
        JsonPointer::root(),
        JsonPointer::root(),
    )
}

fn expected_string(index: usize) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::ExpectedString {
            got: "number".to_string(),
        },
        JsonPointer::from(vec![index.to_string()]),
        JsonPointer::from_segments(["items", "type"]),
    )
}

/// How many errors there are, those nested as causes included.
fn count(errors: &[ValidationError]) -> usize {
    errors
        .iter()
        .map(|error| match error.kind() {
            ValidationErrorKind::NoSubschemaMatched { causes, .. } => 1 + count(causes),
            _ => 1,
        })
        .sum()
}

/// How many errors there are, and whether the last one says that the list is incomplete.
fn cut(errors: &[ValidationError]) -> (usize, bool) {
    let incomplete: bool = errors.last().is_some_and(ValidationError::is_error_limit);
    (count(errors), incomplete)
}

fn validate_strings(limit: usize) -> ValidationResult {
    compile(&json!({"items": {"type": "string"}}), &limited(limit)).validate(&json!([1, 2, 3]))
}

// --- The boundary ---

#[test]
fn a_list_below_the_error_limit_is_complete() {
    let expected: ValidationResult = Err((0..3).map(expected_string).collect());
    let actual: ValidationResult = validate_strings(4);
    assert_eq!(expected, actual);
}

#[test]
fn a_list_as_long_as_the_error_limit_is_complete() {
    let expected: ValidationResult = Err((0..3).map(expected_string).collect());
    let actual: ValidationResult = validate_strings(3);
    assert_eq!(expected, actual);
}

#[test]
fn a_list_one_past_the_error_limit_says_it_is_incomplete() {
    let expected: ValidationResult = Err(vec![expected_string(0), expected_string(1), marker(2)]);
    let actual: ValidationResult = validate_strings(2);
    assert_eq!(expected, actual);
}

#[test]
fn the_default_error_limit_is_a_million() {
    let instance: Value = json!(vec![1; 1_000_001]);
    let schema: Value = json!({"items": {"type": "string"}});
    let errors: Vec<ValidationError> = compile(&schema, &CompiledSchema::builder())
        .validate(&instance)
        .expect_err("invalid");
    let expected: (usize, bool) = (1_000_001, true);
    let actual: (usize, bool) = cut(&errors);
    assert_eq!(expected, actual);
}

#[test]
fn no_error_limit_reports_every_error() {
    let instance: Value = json!(vec![1; 1_000_002]);
    let schema: Value = json!({"items": {"type": "string"}});
    let errors: Vec<ValidationError> =
        compile(&schema, &CompiledSchema::builder().error_limit(None))
            .validate(&instance)
            .expect_err("invalid");
    let expected: (usize, bool) = (1_000_002, false);
    let actual: (usize, bool) = cut(&errors);
    assert_eq!(expected, actual);
}

// --- Nested causes ---

#[test]
fn the_error_limit_counts_causes() {
    let schema: Value = json!({"anyOf": [{"type": "string"}, {"type": "null"}, {"minimum": 5}]});
    let expected: ValidationResult = Err(vec![
        ValidationError::new(
            ValidationErrorKind::NoSubschemaMatched {
                subschema_count: 3,
                causes: vec![ValidationError::new(
                    ValidationErrorKind::ExpectedString {
                        got: "number".to_string(),
                    },
                    JsonPointer::root(),
                    JsonPointer::from_segments(["anyOf", "0", "type"]),
                )],
            },
            JsonPointer::root(),
            JsonPointer::from_segments(["anyOf"]),
        ),
        marker(2),
    ]);
    let actual: ValidationResult = compile(&schema, &limited(2)).validate(&json!(1));
    assert_eq!(expected, actual);
}

// --- Every way to get errors, on a schema whose errors multiply ---

#[test]
fn validate_stops_at_the_error_limit() {
    let errors: Vec<ValidationError> = compile(&mutual(20), &limited(100))
        .validate(&json!(1))
        .expect_err("invalid");
    let expected: (usize, bool) = (101, true);
    let actual: (usize, bool) = cut(&errors);
    assert_eq!(expected, actual);
}

#[test]
fn validate_with_max_errors_stops_at_the_error_limit() {
    let builder: CompiledSchemaBuilder = limited(100).max_errors(NonZeroUsize::new(50));
    let errors: Vec<ValidationError> = compile(&mutual(20), &builder)
        .validate(&json!(1))
        .expect_err("invalid");
    let expected: (usize, bool) = (101, true);
    let actual: (usize, bool) = cut(&errors);
    assert_eq!(expected, actual);
}

#[test]
fn validate_mut_stops_at_the_error_limit() {
    let errors: Vec<ValidationError> = compile(&mutual(20), &limited(100))
        .validate_mut(&mut json!(1))
        .expect_err("invalid");
    let expected: (usize, bool) = (101, true);
    let actual: (usize, bool) = cut(&errors);
    assert_eq!(expected, actual);
}

#[test]
fn iter_errors_stops_at_the_error_limit() {
    let compiled: CompiledSchema = compile(&mutual(20), &limited(100));
    let errors: Vec<ValidationError> = compiled.iter_errors(&json!(1)).collect();
    let expected: (usize, bool) = (101, true);
    let actual: (usize, bool) = cut(&errors);
    assert_eq!(expected, actual);
}

/// The first error of `iter_errors` can hold causes without end itself.
#[test]
fn the_first_error_of_iter_errors_stops_at_the_error_limit() {
    let mut schema: Value = mutual(20);
    schema["$defs"]["d0"]["allOf"][0] = json!(true);
    let compiled: CompiledSchema = compile(&schema, &limited(100));
    let errors: Vec<ValidationError> = compiled.iter_errors(&json!(1)).take(1).collect();
    let expected: usize = 100;
    let actual: usize = count(&errors);
    assert_eq!(expected, actual);
}

#[test]
fn best_match_picks_an_error_of_an_incomplete_list() {
    let errors: Vec<ValidationError> = compile(&mutual(20), &limited(100))
        .validate(&json!(1))
        .expect_err("invalid");
    let expected: Option<String> = Some("root: expected string, got number".to_string());
    let actual: Option<String> = best_match(&errors).map(ToString::to_string);
    assert_eq!(expected, actual);
}

/// The units of an output that hold an error, and whether the last of its root's says the
/// output is incomplete.
fn output(schema: &Value, builder: &CompiledSchemaBuilder, format: OutputFormat) -> (usize, bool) {
    fn errors(unit: &Value) -> usize {
        let nested: usize = ["errors", "annotations"]
            .iter()
            .filter_map(|key| unit[*key].as_array())
            .flatten()
            .map(errors)
            .sum();
        nested + usize::from(unit["error"].is_string())
    }
    let output: Value = serde_json::to_value(compile(schema, builder).evaluate(&json!(1), format))
        .expect("output serializes");
    let last: &Value = output["errors"]
        .as_array()
        .and_then(|units| units.last())
        .unwrap_or(&Value::Null);
    let incomplete: bool = last["error"]
        .as_str()
        .is_some_and(|error| error.contains("the error list is incomplete"));
    (errors(&output), incomplete)
}

#[test]
fn the_flag_output_builds_no_error() {
    let expected: (usize, bool) = (0, false);
    let actual: (usize, bool) = output(&mutual(20), &limited(100), OutputFormat::Flag);
    assert_eq!(expected, actual);
}

#[test]
fn every_output_with_errors_stops_at_the_error_limit() {
    for format in [
        OutputFormat::Basic,
        OutputFormat::Detailed,
        OutputFormat::Verbose,
    ] {
        for annotating in [false, true] {
            let builder: CompiledSchemaBuilder = limited(100).annotations(annotating);
            let (errors, incomplete): (usize, bool) = output(&mutual(20), &builder, format);
            assert!(incomplete, "{format:?}, annotating: {annotating}");
            assert!(errors <= 101, "{format:?}: {errors} errors");
        }
    }
}

// --- The verdict and the annotations ---

/// Valid only through its last branch: the first one's errors pass any limit.
fn valid_last() -> Value {
    let mut schema: Value = mutual(20);
    schema["anyOf"] = json!([{"$ref": "#/$defs/d0"}, {"title": "number"}]);
    schema.as_object_mut().expect("object").remove("$ref");
    schema
}

#[test]
fn a_valid_instance_stays_valid_past_the_error_limit() {
    for format in [
        OutputFormat::Flag,
        OutputFormat::Basic,
        OutputFormat::Detailed,
        OutputFormat::Verbose,
    ] {
        for annotating in [false, true] {
            let compiled: CompiledSchema =
                compile(&valid_last(), &limited(100).annotations(annotating));
            assert!(
                compiled.evaluate(&json!(1), format).is_valid(),
                "{format:?}, annotating: {annotating}"
            );
        }
    }
}

#[test]
fn annotations_are_complete_past_the_error_limit() {
    let compiled: CompiledSchema = compile(&valid_last(), &limited(100).annotations(true));
    let expected: Value = json!({
        "valid": true,
        "annotations": [{
            "valid": true,
            "keywordLocation": "/anyOf/1/title",
            "instanceLocation": "",
            "annotation": "number"
        }]
    });
    let actual: Value = serde_json::to_value(compiled.evaluate(&json!(1), OutputFormat::Basic))
        .expect("output serializes");
    assert_eq!(expected, actual);
}

/// `not` passes because its subschema fails, however many errors that has.
#[test]
fn not_is_right_past_the_error_limit() {
    let mut schema: Value = mutual(20);
    schema["not"] = json!({"$ref": "#/$defs/d0"});
    schema.as_object_mut().expect("object").remove("$ref");
    let compiled: CompiledSchema = compile(&schema, &limited(1));
    let expected: [bool; 3] = [true; 3];
    let actual: [bool; 3] = [
        compiled.is_valid(&json!(1)),
        compiled.validate(&json!(1)).is_ok(),
        compiled
            .evaluate(&json!(1), OutputFormat::Verbose)
            .is_valid(),
    ];
    assert_eq!(expected, actual);
}

// --- Errors no output shows ---

/// Schemas that accept `[1]` or `{"a": 1}`, each with a branch that refers to `definitions`
/// mutually referring definitions and whose errors are dropped.
fn dropping(definitions: usize) -> Vec<(Value, Value)> {
    let costly: Value = json!({"$ref": "#/$defs/d0"});
    let title: Value = json!({"title": "kept"});
    let schemas: [(Value, Value); 6] = [
        (json!({"not": costly, "title": "kept"}), json!([1])),
        (json!({"if": costly, "else": title}), json!([1])),
        (
            json!({"contains": {"anyOf": [{"const": 2}, costly]}, "title": "kept"}),
            json!([1, 2]),
        ),
        (
            json!({"propertyNames": {"not": {"allOf": [costly]}}, "title": "kept"}),
            json!({"a": 1}),
        ),
        (json!({"anyOf": [title, costly]}), json!([1])),
        (json!({"oneOf": [title, costly]}), json!([1])),
    ];
    let mut defs: Value = mutual(definitions)["$defs"].take();
    for definition in defs.as_object_mut().expect("object").values_mut() {
        definition["allOf"][0] = json!({"type": "null"});
    }
    schemas
        .into_iter()
        .map(|(mut schema, instance)| {
            schema["$defs"] = defs.clone();
            (schema, instance)
        })
        .collect()
}

/// The errors of these branches are too many to find one by one with 20 definitions, few with 3.
#[test]
fn a_branch_whose_errors_are_dropped_cannot_take_exponential_time() {
    for limit in [None, NonZeroUsize::new(1)] {
        let builder: CompiledSchemaBuilder = CompiledSchema::builder()
            .annotations(true)
            .error_limit(limit);
        for format in [OutputFormat::Basic, OutputFormat::Detailed] {
            let outputs = |definitions: usize| -> Vec<Value> {
                dropping(definitions)
                    .iter()
                    .map(|(schema, instance)| {
                        let output: Output = compile(schema, &builder).evaluate(instance, format);
                        serde_json::to_value(output).expect("output serializes")
                    })
                    .collect()
            };
            let expected: Vec<Value> = outputs(3);
            let actual: Vec<Value> = outputs(20);
            assert_eq!(expected, actual, "{format:?}, limit: {limit:?}");
        }
    }
}

/// `levels` definitions whose first branch evaluates the next one twice and fails, and whose
/// second branch passes.
fn matched(levels: usize) -> Value {
    let mut defs: Map<String, Value> = (0..levels)
        .map(|i| {
            let next: Value = json!({"$ref": format!("#/$defs/t{}", i + 1)});
            let branches: Value =
                json!([{"allOf": [{"type": "string"}, next, next]}, {"title": "kept"}]);
            (format!("t{i}"), json!({"anyOf": branches}))
        })
        .collect();
    defs.insert(format!("t{levels}"), json!({"type": "string"}));
    json!({"$ref": "#/$defs/t0", "$defs": defs})
}

/// Each union drops its first branch's errors, so few are held at a time.
#[test]
fn nested_unions_that_match_cannot_take_exponential_time() {
    let annotations = |levels: usize| -> Result<usize, Vec<ValidationError>> {
        compile(&matched(levels), &limited(100).annotations(true))
            .annotations(&json!(1))
            .map(|annotations| annotations.len())
    };
    let expected: [Result<usize, Vec<ValidationError>>; 2] = [Ok(1), Ok(1)];
    let actual: [Result<usize, Vec<ValidationError>>; 2] = [annotations(3), annotations(60)];
    assert_eq!(expected, actual);
}

/// Dropped errors do not count against the error limit, so the list is complete.
#[test]
fn dropped_errors_do_not_cut_the_error_list() {
    let mut schema: Value = mutual(20);
    schema["not"] = json!({"$ref": "#/$defs/d0"});
    schema["$ref"] = json!("#/$defs/string");
    schema["$defs"]["string"] = json!({"type": "string"});
    let compiled: CompiledSchema = compile(&schema, &limited(1).annotations(true));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::ExpectedString {
            got: "number".to_string(),
        },
        JsonPointer::root(),
        JsonPointer::from_segments(["$ref", "type"]),
    )]);
    let actual: ValidationResult = compiled.annotations(&json!(1)).map(|_| ());
    assert_eq!(expected, actual);
}

// --- With the other limits ---

#[test]
fn max_errors_below_the_error_limit_ends_the_list_without_the_marker() {
    let builder: CompiledSchemaBuilder = limited(2).max_errors(NonZeroUsize::new(2));
    let expected: ValidationResult = Err(vec![expected_string(0), expected_string(1)]);
    let actual: ValidationResult =
        compile(&json!({"items": {"type": "string"}}), &builder).validate(&json!([1, 2, 3]));
    assert_eq!(expected, actual);
}

#[test]
fn the_depth_guard_replaces_the_errors_found_before_it() {
    let schema: Value = json!({
        "prefixItems": [{"type": "string"}],
        "items": {"$ref": "#/$defs/deep"},
        "$defs": {"deep": {"items": {"$ref": "#/$defs/deep"}}}
    });
    let errors: Vec<ValidationError> = compile(&schema, &limited(1).max_depth(Some(4)))
        .validate(&json!([1, [[[[]]]]]))
        .expect_err("invalid");
    let expected: Vec<String> = vec!["/1/0: evaluation nested deeper than 4 levels".to_string()];
    let actual: Vec<String> = errors.iter().map(ToString::to_string).collect();
    assert_eq!(expected, actual);
}

/// A closed object's `required` errors go ahead of the `properties` errors found first.
#[test]
fn iter_errors_repeats_no_error_of_a_closed_object_at_the_error_limit() {
    let schema: Value = json!({
        "properties": {"a": {"type": "string"}, "b": {"type": "string"}},
        "additionalProperties": false
    });
    let compiled: CompiledSchema = compile(&schema, &limited(1));
    let instance: Value = json!({"a": 1, "b": 2, "c": 3});
    let errors: Vec<ValidationError> = compiled.iter_errors(&instance).collect();
    let mut distinct: Vec<String> = errors.iter().map(ToString::to_string).collect();
    distinct.dedup();
    let expected: (usize, bool) = (errors.len(), true);
    let actual: (usize, bool) = (distinct.len(), cut(&errors).1);
    assert_eq!(expected, actual);
}

// --- What the marker looks like ---

/// The output of `[1, 2]` against string items, one error past the limit.
fn marked(format: OutputFormat) -> Value {
    let compiled: CompiledSchema = compile(&json!({"items": {"type": "string"}}), &limited(1));
    serde_json::to_value(compiled.evaluate(&json!([1, 2]), format)).expect("output serializes")
}

fn marker_unit() -> Value {
    json!({
        "valid": false,
        "keywordLocation": "",
        "instanceLocation": "",
        "error": "the error list is incomplete: more than 1 error(s) found",
        "code": "JSRS04046",
        "name": "error-limit"
    })
}

#[test]
fn basic_output_ends_with_the_marker() {
    let expected: Value = json!({
        "valid": false,
        "errors": [
            {
                "valid": false,
                "keywordLocation": "/items/type",
                "instanceLocation": "/0",
                "error": "expected string, got number",
                "code": "JSRS04001",
                "name": "type"
            },
            marker_unit()
        ]
    });
    let actual: Value = marked(OutputFormat::Basic);
    assert_eq!(expected, actual);
}

#[test]
fn detailed_output_ends_with_the_marker() {
    let expected: Value = json!({
        "valid": false,
        "keywordLocation": "",
        "instanceLocation": "",
        "errors": [
            {
                "valid": false,
                "keywordLocation": "/items/type",
                "instanceLocation": "/0",
                "error": "expected string, got number",
                "code": "JSRS04001",
                "name": "type"
            },
            marker_unit()
        ]
    });
    let actual: Value = marked(OutputFormat::Detailed);
    assert_eq!(expected, actual);
}

#[test]
fn verbose_output_ends_with_the_marker() {
    let output: Value = marked(OutputFormat::Verbose);
    let expected: Option<Value> = Some(marker_unit());
    let actual: Option<Value> = output["errors"]
        .as_array()
        .and_then(|units| units.last())
        .cloned();
    assert_eq!(expected, actual);
}

#[test]
fn the_masked_marker_is_unchanged() {
    let expected: String =
        "root: the error list is incomplete: more than 7 error(s) found".to_string();
    let actual: String = marker(7).masked().to_string();
    assert_eq!(expected, actual);
}
