//! Validating instances held in a representation other than `serde_json::Value`: a small tree
//! type whose objects keep their members in the order given (unsorted), checked against the
//! same instance as a `Value`.

use super::instance::{DISPLAY_LIMIT, display_value};
use super::{
    Annotation, CompiledSchema, Instance, InstanceObject, InstanceRef, Output, OutputFormat,
    ValidationError, ValidationErrorKind,
};
use crate::json_schema::{JsonSchemaSettings, Registry, Schema};
use crate::number::json_equal;
use serde_json::{Map, Number, Value, json};
use std::borrow::Cow;

/// A JSON tree with objects as member lists in insertion order.
#[derive(Debug)]
enum Doc {
    Null,
    Bool(bool),
    Number(Number),
    Text(String),
    List(Vec<Doc>),
    Record(Members),
}

#[derive(Debug)]
struct Members(Vec<(String, Doc)>);

impl Instance for Doc {
    type Object = Members;

    fn view(&self) -> InstanceRef<'_, Doc> {
        match self {
            Doc::Null => InstanceRef::Null,
            Doc::Bool(b) => InstanceRef::Bool(*b),
            Doc::Number(n) => InstanceRef::Number(Cow::Borrowed(n)),
            Doc::Text(s) => InstanceRef::String(s),
            Doc::List(items) => InstanceRef::Array(items),
            Doc::Record(members) => InstanceRef::Object(members),
        }
    }
}

impl InstanceObject<Doc> for Members {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn get(&self, name: &str) -> Option<&Doc> {
        self.0
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

    fn iter<'a>(&'a self) -> impl Iterator<Item = (&'a str, &'a Doc)>
    where
        Doc: 'a,
    {
        self.0.iter().map(|(key, value)| (key.as_str(), value))
    }
}

/// `value` as a [`Doc`], each object's members in reverse sorted order, so no keyword can
/// lean on sorted members. Recursive: test values are shallow.
fn doc(value: &Value) -> Doc {
    match value {
        Value::Null => Doc::Null,
        Value::Bool(b) => Doc::Bool(*b),
        Value::Number(n) => Doc::Number(n.clone()),
        Value::String(s) => Doc::Text(s.clone()),
        Value::Array(items) => Doc::List(items.iter().map(doc).collect()),
        Value::Object(object) => Doc::Record(Members(
            object
                .iter()
                .rev()
                .map(|(key, value)| (key.clone(), doc(value)))
                .collect(),
        )),
    }
}

fn compile(schema: &Value) -> CompiledSchema {
    compile_with(schema, false)
}

fn compile_with(schema: &Value, annotations: bool) -> CompiledSchema {
    let schema: Schema =
        Schema::new_from_serde_value(schema, &JsonSchemaSettings::default()).expect("parse");
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    CompiledSchema::builder()
        .annotations(annotations)
        .build(&registry)
        .expect("compile schema")
}

/// The verdict and the sorted error messages of `instance`: errors over unsorted members come
/// in member order, so the comparison is as sets.
fn outcome<I: Instance>(compiled: &CompiledSchema, instance: &I) -> (bool, Vec<String>) {
    let mut errors: Vec<String> = compiled
        .validate(instance)
        .err()
        .unwrap_or_default()
        .iter()
        .map(ToString::to_string)
        .collect();
    errors.sort();
    (compiled.is_valid(instance), errors)
}

/// Schemas and instances that exercise every kind of keyword, valid and invalid.
fn cases() -> Vec<(Value, Value)> {
    vec![
        (json!({"type": "integer"}), json!(1.0)),
        (json!({"type": "integer"}), json!(1.5)),
        (json!({"type": ["string", "null"]}), json!(null)),
        (json!({"const": {"a": [1, 2.0]}}), json!({"a": [1.0, 2]})),
        (json!({"enum": ["x", 1, {"b": null}]}), json!({"b": null})),
        (json!({"enum": ["x", "y"]}), json!("z")),
        (json!({"minimum": 2, "multipleOf": 0.5}), json!(1.25)),
        (json!({"maxLength": 2, "pattern": "^a"}), json!("bcd")),
        (json!({"format": "email"}), json!("not an email")),
        (json!({"minItems": 2, "uniqueItems": true}), json!([1, 1.0])),
        (
            json!({"prefixItems": [{"type": "string"}], "items": {"type": "integer"}}),
            json!(["a", 1, "b"]),
        ),
        (
            json!({"contains": {"type": "string"}, "minContains": 2}),
            json!([1, "a"]),
        ),
        (
            json!({"required": ["a", "b", "c"], "properties": {"a": {"type": "string"}}}),
            json!({"c": 1, "a": 2}),
        ),
        (
            json!({"properties": {"a": true}, "additionalProperties": false}),
            json!({"z": 1, "a": 1, "y": 2}),
        ),
        (
            json!({"patternProperties": {"^x": {"type": "number"}}}),
            json!({"xa": "s", "xb": 1}),
        ),
        (
            json!({"propertyNames": {"maxLength": 1}, "maxProperties": 1}),
            json!({"ab": 1, "c": 2}),
        ),
        (
            json!({"dependentRequired": {"a": ["b"]}, "dependentSchemas": {"c": {"required": ["d"]}}}),
            json!({"a": 1, "c": 1}),
        ),
        (
            json!({"allOf": [{"properties": {"a": true}}], "unevaluatedProperties": false}),
            json!({"a": 1, "b": 2}),
        ),
        (
            json!({"anyOf": [{"type": "string"}, {"minimum": 5}]}),
            json!(3),
        ),
        (
            json!({"oneOf": [{"type": "number"}, {"type": "integer"}]}),
            json!(3),
        ),
        (
            json!({"if": {"type": "string"}, "then": {"minLength": 3}, "else": {"not": {"type": "null"}}}),
            json!(null),
        ),
        (
            json!({"$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}}}, "$ref": "#/$defs/node"}),
            json!({"next": {"next": {"next": 1}}}),
        ),
        (
            json!({"prefixItems": [true], "unevaluatedItems": false}),
            json!([1, 2]),
        ),
        (
            json!({"items": {"enum": [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, {"b": [1, 2.0], "a": null}]}}),
            json!([{"a": null, "b": [1.0, 2]}, 9.0, {"b": [1, 2]}, 10]),
        ),
        (wide_all_of(100, Some(70)), wide_object(100)),
    ]
}

/// An object of `count` members `p000`, `p001`, ..., each the integer of its number.
fn wide_object(count: usize) -> Value {
    Value::Object((0..count).map(|i| (format!("p{i:03}"), json!(i))).collect())
}

/// `allOf` of one `properties` schema per member of [`wide_object`] but `skip`, next to
/// `unevaluatedProperties: false`: enough branches that `properties` looks names up in the object.
fn wide_all_of(count: usize, skip: Option<usize>) -> Value {
    let branches: Vec<Value> = (0..count)
        .filter(|i| Some(*i) != skip)
        .map(|i| json!({"properties": {format!("p{i:03}"): {"type": "integer", "title": "P"}}}))
        .collect();
    json!({"allOf": branches, "unevaluatedProperties": false})
}

#[test]
fn doc_instances_get_the_same_verdicts_and_errors_as_values() {
    let compiled: Vec<(CompiledSchema, Value)> = cases()
        .into_iter()
        .map(|(schema, instance)| (compile(&schema), instance))
        .collect();
    let expected: Vec<(bool, Vec<String>)> = compiled
        .iter()
        .map(|(schema, instance)| outcome(schema, instance))
        .collect();
    let actual: Vec<(bool, Vec<String>)> = compiled
        .iter()
        .map(|(schema, instance)| outcome(schema, &doc(instance)))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn doc_instance_errors_carry_locations_and_values() {
    let compiled: CompiledSchema = compile(&json!({
        "properties": {"tags": {"items": {"enum": ["a", "b"]}}},
        "required": ["id"]
    }));
    let instance: Doc = doc(&json!({"tags": ["a", {"c": [1]}]}));
    let expected: Vec<String> = vec![
        "root: missing required property \"id\"".to_string(),
        "/tags/1: value {\"c\":[1]} not in enum (allowed: \"a\", \"b\")".to_string(),
    ];
    let actual: Vec<String> = compiled
        .validate(&instance)
        .expect_err("invalid")
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn doc_instance_iter_errors_stops_where_asked() {
    let compiled: CompiledSchema = compile(&json!({"items": {"type": "string"}}));
    let instance: Doc = doc(&json!([1, 2, 3]));
    let expected: Vec<String> = vec!["/0: expected string, got number".to_string()];
    let actual: Vec<String> = compiled
        .iter_errors(&instance)
        .take(1)
        .map(|error: ValidationError| error.to_string())
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn doc_instance_annotations_match_the_values() {
    let compiled: CompiledSchema = compile_with(
        &json!({"properties": {"a": {"title": "A"}}, "unevaluatedProperties": true}),
        true,
    );
    let value: Value = json!({"a": 1, "b": 2});
    let expected: Result<Vec<Annotation>, Vec<ValidationError>> = compiled.annotations(&value);
    let actual: Result<Vec<Annotation>, Vec<ValidationError>> = compiled.annotations(&doc(&value));
    assert_eq!(expected, actual);
}

#[test]
fn doc_instance_basic_output_matches_the_value() {
    let compiled: CompiledSchema = compile(&json!({"items": {"type": "string"}}));
    let value: Value = json!(["a", 1, null]);
    let expected: Output = compiled.evaluate(&value, OutputFormat::Basic);
    let actual: Output = compiled.evaluate(&doc(&value), OutputFormat::Basic);
    assert_eq!(expected, actual);
}

#[test]
fn doc_instance_to_value_rebuilds_the_value() {
    let expected: Value = json!({"b": [1, 2.5, {"c": null, "a": [true, "s"]}], "a": {}});
    let actual: Value = doc(&expected).to_value().into_owned();
    assert_eq!(expected, actual);
}

#[test]
fn doc_instance_to_value_rebuilds_empty_containers() {
    let expected: Value = json!([[], {}, [[]]]);
    let actual: Value = doc(&expected).to_value().into_owned();
    assert_eq!(expected, actual);
}

#[test]
fn json_equal_compares_numbers_across_representations() {
    let expected: bool = true;
    let actual: bool = json_equal(&doc(&json!({"n": [1]})), &json!({"n": [1.0]}));
    assert_eq!(expected, actual);
}

#[test]
fn json_equal_tells_different_members_apart_across_representations() {
    let expected: bool = false;
    let actual: bool = json_equal(&doc(&json!({"a": 1, "b": 2})), &json!({"a": 1, "c": 2}));
    assert_eq!(expected, actual);
}

#[test]
fn value_instance_lends_itself() {
    let value: Value = json!({"a": 1});
    let expected: bool = true;
    let actual: bool = matches!(value.to_value(), Cow::Borrowed(borrowed) if std::ptr::eq(borrowed, &raw const value));
    assert_eq!(expected, actual);
}

#[test]
fn map_object_claims_sorted_keys() {
    let expected: bool = true;
    let actual: bool = <Map<String, Value> as InstanceObject<Value>>::SORTED_KEYS;
    assert_eq!(expected, actual);
}

#[test]
fn display_value_matches_serde_json_for_a_short_value() {
    let values: [Value; 6] = [
        json!(null),
        json!(true),
        json!(-12),
        json!(2.5),
        json!("q\"\\\n\r\t\u{8}\u{c}\u{1}é"),
        json!({"b": [1, {"c": []}], "a": {}}),
    ];
    let expected: Vec<String> = values
        .iter()
        .map(|value| serde_json::to_string(value).expect("serialize"))
        .collect();
    let actual: Vec<String> = values.iter().map(display_value).collect();
    assert_eq!(expected, actual);
}

#[test]
fn display_value_of_a_doc_matches_its_value_in_member_order() {
    let value: Value = json!({"b": [1, null], "a": "x"});
    let expected: String = r#"{"b":[1,null],"a":"x"}"#.to_string();
    let actual: String = display_value(&doc(&value));
    assert_eq!(expected, actual);
}

#[test]
fn display_value_cuts_after_the_limit() {
    // `"` plus 126 `x` plus `"` is exactly the limit; one `x` more is cut.
    let at_limit: Value = json!("x".repeat(DISPLAY_LIMIT - 2));
    let over_limit: Value = json!("x".repeat(DISPLAY_LIMIT - 1));
    let expected: [String; 2] = [
        format!("\"{}\"", "x".repeat(DISPLAY_LIMIT - 2)),
        format!("\"{}...", "x".repeat(DISPLAY_LIMIT - 1)),
    ];
    let actual: [String; 2] = [display_value(&at_limit), display_value(&over_limit)];
    assert_eq!(expected, actual);
}

#[test]
fn display_value_never_cuts_an_escape_in_two() {
    // 126 characters, then a 6-character escape that does not fit.
    let value: Value = json!(format!("{}\u{1}", "x".repeat(DISPLAY_LIMIT - 3)));
    let expected: String = format!("\"{}...", "x".repeat(DISPLAY_LIMIT - 3));
    let actual: String = display_value(&value);
    assert_eq!(expected, actual);
}

#[test]
fn display_value_of_a_deep_instance_stays_short() {
    let mut value: Value = json!(0);
    for _ in 0..1_000 {
        value = json!({ "child": value });
    }
    let expected: String = format!(
        "{}...",
        r#"{"child":"#.repeat(15).chars().take(DISPLAY_LIMIT).collect::<String>()
    );
    let actual: String = display_value(&value);
    assert_eq!(expected, actual);
}

#[test]
fn not_in_enum_error_quotes_a_large_instance_cut_at_every_level() {
    // The issue's shape: each level fails `enum`, so each error quotes its own subtree.
    let schema: Value = json!({"properties": {"child": {"$ref": "#"}}, "enum": [1]});
    let mut instance: Value = json!({"leaf": "x".repeat(1_000)});
    for _ in 0..50 {
        instance = json!({ "child": instance });
    }
    let compiled: CompiledSchema = compile(&schema);
    let errors: Vec<ValidationError> = compiled.validate(&instance).expect_err("invalid");
    // One `enum` error per level, each quoting at most the limit plus `...`.
    let expected: Vec<bool> = vec![true; 51];
    let actual: Vec<bool> = errors
        .iter()
        .filter_map(|error| match &error.kind {
            ValidationErrorKind::NotInEnum { invalid_value, .. } => {
                Some(invalid_value.chars().count() <= DISPLAY_LIMIT + 3)
            }
            _ => None,
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn doc_instance_wide_object_errors_follow_member_order() {
    // Under `unevaluatedProperties`, `properties` walks the object's members, and from the
    // fourth `properties` on one object looks its names up in it instead; the errors still come
    // in the members' order, which `doc` reverses.
    let compiled: CompiledSchema = compile(&json!({"unevaluatedProperties": true, "allOf": [
        {"properties": {"p000": true}},
        {"properties": {"p001": true}},
        {"properties": {"p002": true}},
        {"properties": {"p005": {"type": "string"}, "p040": {"type": "string"}, "p100": {"type": "string"}}}
    ]}));
    let expected: Vec<String> = vec![
        "/p100: expected string, got number".to_string(),
        "/p040: expected string, got number".to_string(),
        "/p005: expected string, got number".to_string(),
    ];
    let actual: Vec<String> = compiled
        .validate(&doc(&wide_object(120)))
        .expect_err("invalid")
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(expected, actual);
}

/// `annotations` with each list of names sorted, as the members' order differs between
/// representations.
fn sorted_names(annotations: Vec<Annotation>) -> Vec<Annotation> {
    annotations
        .into_iter()
        .map(|mut annotation| {
            if let Value::Array(names) = &mut annotation.value {
                names.sort_by_key(ToString::to_string);
            }
            annotation
        })
        .collect()
}

#[test]
fn doc_instance_wide_object_annotations_match_the_values() {
    let mut schema: Value = wide_all_of(100, None);
    schema["unevaluatedProperties"] = json!(true);
    let compiled: CompiledSchema = compile_with(&schema, true);
    let value: Value = wide_object(105);
    let expected: Vec<Annotation> = sorted_names(compiled.annotations(&value).expect("valid"));
    let actual: Vec<Annotation> = sorted_names(compiled.annotations(&doc(&value)).expect("valid"));
    assert_eq!(expected, actual);
}

#[test]
fn wide_object_annotations_name_each_branch_member_and_the_unevaluated_rest() {
    let mut schema: Value = wide_all_of(100, None);
    schema["unevaluatedProperties"] = json!(true);
    let compiled: CompiledSchema = compile_with(&schema, true);
    let annotations: Vec<Annotation> = compiled
        .annotations(&doc(&wide_object(105)))
        .expect("valid");
    let named = |keyword_location: &str| -> Option<Value> {
        annotations
            .iter()
            .find(|annotation| annotation.keyword_location.to_string() == keyword_location)
            .map(|annotation| annotation.value.clone())
    };
    let expected: Vec<Option<Value>> = vec![
        Some(json!(["p000"])),
        Some(json!(["p077"])),
        Some(json!(["p104", "p103", "p102", "p101", "p100"])),
    ];
    let actual: Vec<Option<Value>> = vec![
        named("/allOf/0/properties"),
        named("/allOf/77/properties"),
        named("/unevaluatedProperties"),
    ];
    assert_eq!(expected, actual);
}
