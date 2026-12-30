//! Validating instances held in a representation other than `serde_json::Value`: a small tree
//! type whose objects keep their members in the order given (unsorted), checked against the
//! same instance as a `Value`.

use super::instance::{DISPLAY_LIMIT, display_value};
use super::{
    Annotation, CompiledSchema, Instance, InstanceObject, InstanceRef, Output, OutputFormat,
    ValidationError, ValidationErrorKind,
};
use crate::json_schema::{JsonSchemaSettings, Registry, Schema};
use crate::number::{json_equal, json_hash};
use serde_json::{Map, Number, Value, json};
use std::borrow::Cow;
use std::cell::Cell;
use std::hash::{DefaultHasher, Hasher};

thread_local! {
    /// How often this thread looked a name up in a [`Members`], each time a scan.
    static LOOKUPS: Cell<usize> = const { Cell::new(0) };
}

/// A JSON tree with objects as member lists in insertion order; with `UNIQUE`, its objects
/// declare [`InstanceObject::UNIQUE_NAMES`].
#[derive(Debug)]
enum Doc<const UNIQUE: bool = false> {
    Null,
    Bool(bool),
    Number(Number),
    Text(String),
    List(Vec<Doc<UNIQUE>>),
    Record(Members<UNIQUE>),
}

/// An object's members; with `copies`, [`InstanceObject::get`] gives a copy of each value
/// rather than the member [`InstanceObject::iter`] gives, which turns off `properties`'s lookup
/// of member positions by value address (see [`walked_doc`]).
#[derive(Debug)]
struct Members<const UNIQUE: bool = false> {
    members: Vec<(String, Doc<UNIQUE>)>,
    copies: Option<Vec<Doc<UNIQUE>>>,
}

impl<const UNIQUE: bool> Members<UNIQUE> {
    fn new(members: Vec<(String, Doc<UNIQUE>)>) -> Members<UNIQUE> {
        Members {
            members,
            copies: None,
        }
    }
}

impl<const UNIQUE: bool> Instance for Doc<UNIQUE> {
    type Object = Members<UNIQUE>;

    fn view(&self) -> InstanceRef<'_, Doc<UNIQUE>> {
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

impl<const UNIQUE: bool> InstanceObject<Doc<UNIQUE>> for Members<UNIQUE> {
    const UNIQUE_NAMES: bool = UNIQUE;

    fn len(&self) -> usize {
        self.members.len()
    }

    fn get(&self, name: &str) -> Option<&Doc<UNIQUE>> {
        LOOKUPS.with(|lookups| lookups.set(lookups.get() + 1));
        let at: usize = self.members.iter().position(|(key, _)| key == name)?;
        Some(match &self.copies {
            Some(copies) => &copies[at],
            None => &self.members[at].1,
        })
    }

    fn iter<'a>(&'a self) -> impl Iterator<Item = (&'a str, &'a Doc<UNIQUE>)>
    where
        Doc<UNIQUE>: 'a,
    {
        self.members
            .iter()
            .map(|(key, value)| (key.as_str(), value))
    }
}

/// `value` as a [`Doc`], each object's members in reverse sorted order, so no keyword can
/// lean on sorted members. Recursive: test values are shallow.
fn doc(value: &Value) -> Doc {
    doc_with(value)
}

/// [`doc`] whose objects declare unique names, so `properties` may look its names up in them.
fn unique_doc(value: &Value) -> Doc<true> {
    doc_with(value)
}

fn doc_with<const UNIQUE: bool>(value: &Value) -> Doc<UNIQUE> {
    match value {
        Value::Null => Doc::Null,
        Value::Bool(b) => Doc::Bool(*b),
        Value::Number(n) => Doc::Number(n.clone()),
        Value::String(s) => Doc::Text(s.clone()),
        Value::Array(items) => Doc::List(items.iter().map(doc_with).collect()),
        Value::Object(object) => Doc::Record(Members::new(
            object
                .iter()
                .rev()
                .map(|(key, value)| (key.clone(), doc_with(value)))
                .collect(),
        )),
    }
}

/// [`doc`] with every object's `get` giving copies (see [`Members`]): `properties` under
/// annotations cannot place a looked-up value among the members, so it always walks the object.
/// The oracle for the member lookup's thresholds.
fn walked_doc(value: &Value) -> Doc {
    match value {
        Value::Array(items) => Doc::List(items.iter().map(walked_doc).collect()),
        Value::Object(object) => Doc::Record(Members {
            members: object
                .iter()
                .rev()
                .map(|(key, value)| (key.clone(), walked_doc(value)))
                .collect(),
            copies: Some(object.values().rev().map(walked_doc).collect()),
        }),
        _ => doc(value),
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
fn unique_doc_instances_get_the_same_verdicts_and_errors_as_values() {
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
        .map(|(schema, instance)| outcome(schema, &unique_doc(instance)))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn unique_doc_properties_errors_follow_the_names_when_looked_up() {
    // Unsorted unique names and an object at least as large as the list: `properties` looks its
    // names up, so errors come in the names' order, not the members' (which `doc` reverses).
    let compiled: CompiledSchema = compile(&json!({"properties": {
        "a": {"type": "string"},
        "b": {"type": "string"}
    }}));
    let value: Value = json!({"a": 1, "b": 2, "c": 3});
    let expected: (Vec<String>, Vec<String>) = (
        vec![
            "/a: expected string, got number".to_string(),
            "/b: expected string, got number".to_string(),
        ],
        vec![
            "/b: expected string, got number".to_string(),
            "/a: expected string, got number".to_string(),
        ],
    );
    let errors = |result: Result<(), Vec<ValidationError>>| -> Vec<String> {
        result
            .expect_err("invalid")
            .iter()
            .map(ToString::to_string)
            .collect()
    };
    let actual: (Vec<String>, Vec<String>) = (
        errors(compiled.validate(&unique_doc(&value))),
        errors(compiled.validate(&doc(&value))),
    );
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
        .filter_map(|error| match error.kind() {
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

/// How many member indexes `run` built.
fn member_indexes(run: impl FnOnce()) -> usize {
    let before: usize = super::eval::MEMBER_INDEXES.with(std::cell::Cell::get);
    run();
    super::eval::MEMBER_INDEXES.with(std::cell::Cell::get) - before
}

#[test]
fn duplicate_member_names_are_each_evaluated_on_a_wide_object() {
    // `get` gives the first `a` only; each `a` is evaluated all the same, as the walk of a small
    // object evaluates it, so the second is not left to `unevaluatedProperties`.
    let schema: Value = json!({"allOf": [
        {"properties": {"p000": true}},
        {"properties": {"p001": true}},
        {"properties": {"p002": true}},
        {"properties": {"a": true}}
    ], "unevaluatedProperties": {"type": "integer"}});
    let object = |count: usize| -> Doc {
        let mut members: Vec<(String, Doc)> = vec![
            ("a".to_string(), Doc::Number(1.into())),
            ("a".to_string(), Doc::Text("x".to_string())),
        ];
        members.extend((0..count).map(|i| (format!("p{i:03}"), Doc::Number(i.into()))));
        Doc::Record(Members::new(members))
    };
    let compiled: CompiledSchema = compile(&schema);
    let traced: CompiledSchema = compile_with(&schema, true);
    let expected: Vec<bool> = vec![true; 4];
    let actual: Vec<bool> = vec![
        compiled.validate(&object(10)).is_ok(),
        compiled.validate(&object(70)).is_ok(),
        traced.annotations(&object(10)).is_ok(),
        traced.annotations(&object(70)).is_ok(),
    ];
    assert_eq!(expected, actual);
}

/// An object of `members` in the given order, names repeated as given: what a custom
/// [`Instance`] may hold, and `serde_json` never does.
fn repeated(members: &[(&str, Value)]) -> Doc {
    Doc::Record(Members::new(
        members
            .iter()
            .map(|(name, value)| ((*name).to_string(), doc(value)))
            .collect(),
    ))
}

#[test]
fn repeated_member_names_get_the_walks_verdict_and_errors_on_every_path() {
    // Each member is evaluated, whatever path a keyword takes: `properties` looking its names
    // up in a larger object, the closed-object form's member count, and the name-presence
    // keywords. Checked in the verdict, collect and annotation modes.
    let cases: Vec<(Value, Vec<(&str, Value)>)> = vec![
        (
            json!({"properties": {"a": {"type": "integer"}}}),
            vec![("a", json!(1)), ("a", json!("x"))],
        ),
        (
            json!({"properties": {"a": {"type": "integer"}}}),
            vec![("a", json!("x")), ("a", json!(1))],
        ),
        (
            json!({"properties": {"a": {"type": "integer"}}}),
            vec![("b", json!(0)), ("a", json!(1)), ("a", json!(2))],
        ),
        (
            json!({"properties": {"a": {"type": "integer"}}, "additionalProperties": false}),
            vec![("a", json!(1)), ("a", json!(2))],
        ),
        (
            json!({"properties": {"a": {"type": "integer"}}, "additionalProperties": false}),
            vec![("a", json!(1)), ("a", json!("x"))],
        ),
        (
            json!({"properties": {"a": true}, "additionalProperties": false}),
            vec![("a", json!(1)), ("a", json!(2)), ("b", json!(3))],
        ),
        (
            json!({"required": ["a", "b"]}),
            vec![("a", json!(1)), ("a", json!(2))],
        ),
        (
            json!({"dependentRequired": {"a": ["b"]}}),
            vec![("a", json!(1)), ("b", json!(2)), ("a", json!(3))],
        ),
        (
            json!({"dependentSchemas": {"a": {"required": ["b"]}}}),
            vec![("a", json!(1)), ("a", json!(2))],
        ),
        (
            json!({"propertyNames": {"maxLength": 1}}),
            vec![("a", json!(1)), ("a", json!(2))],
        ),
        (
            json!({"maxProperties": 1}),
            vec![("a", json!(1)), ("a", json!(2))],
        ),
    ];
    let expected: Vec<(bool, Vec<String>, bool)> = vec![
        (
            false,
            vec!["/a: expected integer, got string".to_string()],
            false,
        ),
        (
            false,
            vec!["/a: expected integer, got string".to_string()],
            false,
        ),
        (true, vec![], true),
        (true, vec![], true),
        (
            false,
            vec!["/a: expected integer, got string".to_string()],
            false,
        ),
        (
            false,
            vec!["/b: additional property \"b\" not allowed".to_string()],
            false,
        ),
        (
            false,
            vec!["root: missing required property \"b\"".to_string()],
            false,
        ),
        (true, vec![], true),
        (
            false,
            vec!["root: missing required property \"b\"".to_string()],
            false,
        ),
        (true, vec![], true),
        (
            false,
            vec!["root: object has 2 propert(ies), maximum is 1".to_string()],
            false,
        ),
    ];
    let actual: Vec<(bool, Vec<String>, bool)> = cases
        .iter()
        .map(|(schema, members)| {
            let instance: Doc = repeated(members);
            let (valid, errors): (bool, Vec<String>) = outcome(&compile(schema), &instance);
            let traced: bool = compile_with(schema, true).annotations(&instance).is_ok();
            (valid, errors, traced)
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn repeated_member_does_not_stand_in_for_a_required_one_in_a_closed_object() {
    let schema: Value = json!({
        "required": ["a", "b"],
        "properties": {"a": true, "b": true},
        "additionalProperties": false
    });
    let instance: Doc = repeated(&[("a", json!(1)), ("a", json!(2))]);
    let expected: (bool, Vec<String>) = (
        false,
        vec!["root: missing required property \"b\"".to_string()],
    );
    let actual: (bool, Vec<String>) = outcome(&compile(&schema), &instance);
    assert_eq!(expected, actual);
}

#[test]
fn repeated_member_does_not_stand_in_for_a_required_one_in_an_open_object() {
    let schema: Value = json!({"required": ["a", "b"], "properties": {"a": true, "b": true}});
    let instance: Doc = repeated(&[("a", json!(1)), ("a", json!(2))]);
    let expected: (bool, Vec<String>) = (
        false,
        vec!["root: missing required property \"b\"".to_string()],
    );
    let actual: (bool, Vec<String>) = outcome(&compile(&schema), &instance);
    assert_eq!(expected, actual);
}

#[test]
fn map_object_claims_unique_names() {
    let expected: bool = true;
    let actual: bool = <Map<String, Value> as InstanceObject<Value>>::UNIQUE_NAMES;
    assert_eq!(expected, actual);
}

#[test]
fn doc_object_claims_no_unique_names() {
    let expected: bool = false;
    let actual: bool = <Members as InstanceObject<Doc>>::UNIQUE_NAMES;
    assert_eq!(expected, actual);
}

#[test]
fn unique_names_claim_lets_properties_and_the_closed_form_assume_one_member_per_name() {
    // The opposite of the walk above: an object that claims unique names falsely is looked up
    // by name (the second `a` is never evaluated) and its member count read as an unknown member.
    let open: CompiledSchema = compile(&json!({"properties": {"a": {"type": "integer"}}}));
    let closed: CompiledSchema = compile(&json!({
        "properties": {"a": {"type": "integer"}},
        "additionalProperties": false
    }));
    let members = |second: Value| -> Doc<true> {
        Doc::Record(Members::new(vec![
            ("a".to_string(), unique_doc(&json!(1))),
            ("a".to_string(), unique_doc(&second)),
        ]))
    };
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        open.is_valid(&members(json!("x"))),
        closed.is_valid(&members(json!(2))),
    );
    assert_eq!(expected, actual);
}

#[test]
fn annotations_index_a_wide_object_once_around_nested_wide_objects() {
    // Under annotations every `properties` marks positions, with or without
    // `unevaluatedProperties`; a nested wide object must not take the outer object's index.
    let branches: Vec<Value> = (0..6)
        .map(|i| json!({"properties": {format!("p{i:03}"): true, "child": {"properties": {"p000": true}}}}))
        .collect();
    let compiled: CompiledSchema = compile_with(&json!({"allOf": branches}), true);
    let mut value: Value = wide_object(70);
    value["child"] = wide_object(70);
    let instance: Doc = doc(&value);
    let mut annotations: Vec<Annotation> = Vec::new();
    let indexes: usize = member_indexes(|| {
        annotations = compiled.annotations(&instance).expect("valid");
    });
    let expected: (usize, Vec<Annotation>) = (
        1,
        sorted_names(compiled.annotations(&value).expect("valid")),
    );
    assert_eq!(expected, (indexes, sorted_names(annotations)));
}

#[test]
fn enum_around_the_index_threshold_matches_a_scan() {
    // Up to eight values other than strings are scanned, more are indexed by hash: each list
    // here, with and without strings beside, decides every instance as comparing it with each
    // value does.
    let others: Vec<Value> = vec![
        json!(0),
        json!(1.5),
        json!(null),
        json!(true),
        json!([1, 2.0]),
        json!({"b": 1, "a": [null]}),
        json!(18_446_744_073_709_551_615_u64),
        json!(-7),
        json!(false),
        json!(2.25),
    ];
    let instances: Vec<Value> = vec![
        json!(0),
        json!(0.0),
        json!(1.5),
        json!(null),
        json!(true),
        json!(false),
        json!([1.0, 2]),
        json!([2, 1]),
        json!({"a": [null], "b": 1.0}),
        json!({"a": [null]}),
        json!(18_446_744_073_709_551_615_u64),
        json!(18_446_744_073_709_551_614_u64),
        json!(-7.0),
        json!(2.25),
        json!(3),
        json!("0"),
        json!("s"),
        json!({}),
        json!([]),
    ];
    let mut expected: Vec<(usize, bool, Value, bool)> = Vec::new();
    let mut actual: Vec<(usize, bool, Value, bool)> = Vec::new();
    for count in [8, 9, 10] {
        for strings in [false, true] {
            let mut values: Vec<Value> = others[..count].to_vec();
            if strings {
                values.extend([json!("s"), json!("t")]);
            }
            let compiled: CompiledSchema = compile(&json!({"enum": values}));
            for instance in &instances {
                let scan: bool = values.iter().any(|value| json_equal(value, instance));
                expected.push((count, strings, instance.clone(), scan));
                expected.push((count, strings, instance.clone(), scan));
                actual.push((
                    count,
                    strings,
                    instance.clone(),
                    compiled.is_valid(instance),
                ));
                actual.push((
                    count,
                    strings,
                    instance.clone(),
                    compiled.is_valid(&doc(instance)),
                ));
            }
        }
    }
    assert_eq!(expected, actual);
}

/// A schema of `branches` `properties` keywords on one object of [`wide_object`] members (each
/// branch names one member and checks another), next to `unevaluatedProperties`: `true` for
/// annotations, a failing schema for errors.
fn branches_schema(branches: usize, valid: bool) -> Value {
    let branches: Vec<Value> = (0..branches)
        .map(|i| {
            json!({"properties": {
                format!("p{:03}", i * 5): {"type": "integer", "title": "P"},
                format!("p{:03}", i * 5 + 61): {"type": if valid { "integer" } else { "string" }}
            }})
        })
        .collect();
    let unevaluated: Value = if valid {
        json!(true)
    } else {
        json!({"maximum": 30})
    };
    json!({"allOf": branches, "unevaluatedProperties": unevaluated})
}

#[test]
fn member_lookup_around_its_thresholds_matches_the_walk() {
    // Objects of 64 members and more are indexed from the third `properties` that walks them;
    // either side of both thresholds, the result is the walk's (`walked_doc` turns the lookup
    // off): verdicts, errors in order, annotations and the detailed output.
    let mut expected: Vec<(usize, usize, bool)> = Vec::new();
    let mut looked_up: Vec<(usize, usize, bool)> = Vec::new();
    for members in [63, 64, 65] {
        for branches in [2, 3, 4] {
            let value: Value = wide_object(members);
            let (fast, walked): (Doc, Doc) = (doc(&value), walked_doc(&value));
            let failing: CompiledSchema = compile(&branches_schema(branches, false));
            let passing: CompiledSchema = compile_with(&branches_schema(branches, true), true);
            let errors: Vec<String> = failing
                .validate(&walked)
                .expect_err("invalid")
                .iter()
                .map(ToString::to_string)
                .collect();
            let annotations: Vec<Annotation> = passing.annotations(&walked).expect("valid");
            let detailed: Output = failing.evaluate(&walked, OutputFormat::Detailed);
            let mut fast_errors: Vec<String> = Vec::new();
            let mut fast_annotations: Vec<Annotation> = Vec::new();
            let mut fast_detailed: Option<Output> = None;
            let mut fast_valid: bool = true;
            let indexes: usize = member_indexes(|| {
                fast_valid = failing.is_valid(&fast);
                fast_errors = failing
                    .validate(&fast)
                    .expect_err("invalid")
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                fast_annotations = passing.annotations(&fast).expect("valid");
                fast_detailed = Some(failing.evaluate(&fast, OutputFormat::Detailed));
            });
            assert_eq!(
                (false, errors, annotations, Some(detailed)),
                (fast_valid, fast_errors, fast_annotations, fast_detailed),
                "{members} members, {branches} branches"
            );
            expected.push((members, branches, members >= 64 && branches >= 3));
            looked_up.push((members, branches, indexes > 0));
        }
    }
    assert_eq!(expected, looked_up);
}

// --- equality of objects that repeat a name ---

/// Whether `a` equals `b`, `b` equals `a`, and their hashes agree.
fn equality<A: Instance, B: Instance>(a: &A, b: &B) -> (bool, bool, bool) {
    (json_equal(a, b), json_equal(b, a), hash_of(a) == hash_of(b))
}

fn hash_of<I: Instance>(value: &I) -> u64 {
    let mut hasher: DefaultHasher = DefaultHasher::new();
    json_hash(value, &mut hasher);
    hasher.finish()
}

#[test]
fn objects_that_repeat_different_names_are_unequal_in_both_directions() {
    let expected: (bool, bool, bool) = (false, false, false);
    let actual: (bool, bool, bool) = equality(
        &repeated(&[("a", json!(1)), ("a", json!(1))]),
        &repeated(&[("a", json!(1)), ("b", json!(1))]),
    );
    assert_eq!(expected, actual);
}

#[test]
fn object_that_repeats_a_name_equals_the_object_with_its_last_value() {
    let twice: Doc = repeated(&[("a", json!(1)), ("b", json!(0)), ("a", json!(2))]);
    let expected: Vec<(bool, bool, bool)> = vec![(true, true, true); 3];
    let actual: Vec<(bool, bool, bool)> = vec![
        equality(&twice, &json!({"a": 2, "b": 0})),
        equality(&twice, &unique_doc(&json!({"a": 2, "b": 0}))),
        equality(&twice, &doc(&json!({"a": 2, "b": 0}))),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn object_that_repeats_a_name_differs_from_the_object_with_its_first_value() {
    let expected: (bool, bool, bool) = (false, false, false);
    let actual: (bool, bool, bool) = equality(
        &repeated(&[("a", json!(1)), ("a", json!(2))]),
        &json!({"a": 1}),
    );
    assert_eq!(expected, actual);
}

/// The names agree position by position, but each repeats, so only the last values count.
#[test]
fn objects_that_repeat_a_name_alike_are_equal_by_their_last_values() {
    let expected: (bool, bool, bool) = (true, true, true);
    let actual: (bool, bool, bool) = equality(
        &repeated(&[("a", json!(1)), ("a", json!(3))]),
        &repeated(&[("a", json!(2)), ("a", json!(3))]),
    );
    assert_eq!(expected, actual);
}

#[test]
fn unique_items_tells_objects_that_repeat_different_names_apart_in_either_order() {
    let compiled: CompiledSchema = compile(&json!({"uniqueItems": true}));
    let twice = || repeated(&[("a", json!(1)), ("a", json!(1))]);
    let both = || repeated(&[("a", json!(1)), ("b", json!(1))]);
    let expected: (bool, bool) = (true, true);
    let actual: (bool, bool) = (
        compiled.is_valid(&Doc::List(vec![twice(), both()])),
        compiled.is_valid(&Doc::List(vec![both(), twice()])),
    );
    assert_eq!(expected, actual);
}

/// Up to 15 items are compared pairwise and more through a hash set; both find the duplicate.
#[test]
fn unique_items_finds_an_equal_object_that_repeats_a_name_among_few_and_many_items() {
    let compiled: CompiledSchema = compile(&json!({"uniqueItems": true}));
    let items = |fillers: u32| -> Doc {
        let mut items: Vec<Doc> = vec![repeated(&[("a", json!(1)), ("a", json!(2))])];
        items.extend((0..fillers).map(|n| Doc::Number(n.into())));
        items.push(repeated(&[("a", json!(2))]));
        Doc::List(items)
    };
    let expected: (bool, bool) = (false, false);
    let actual: (bool, bool) = (compiled.is_valid(&items(2)), compiled.is_valid(&items(40)));
    assert_eq!(expected, actual);
}

/// `enum` compares a few values one by one and looks more up by hash.
#[test]
fn const_and_enum_accept_an_object_that_repeats_a_name_by_its_last_value() {
    let many: Vec<Value> = (0..20).map(|n| json!({"a": n})).collect();
    let schemas: [Value; 3] = [
        json!({"const": {"a": 2}}),
        json!({"enum": [{"a": 2}, {"a": 30}]}),
        json!({"enum": many}),
    ];
    let expected: Vec<(bool, bool)> = vec![(true, false); 3];
    let actual: Vec<(bool, bool)> = schemas
        .iter()
        .map(|schema| {
            let compiled: CompiledSchema = compile(schema);
            (
                compiled.is_valid(&repeated(&[("a", json!(99)), ("a", json!(2))])),
                compiled.is_valid(&repeated(&[("a", json!(2)), ("a", json!(99))])),
            )
        })
        .collect();
    assert_eq!(expected, actual);
}

/// How a repeat is looked for depends on the member count; each way finds one between the first and
/// the last member, and none where all names differ.
#[test]
fn repeated_name_is_found_at_every_object_size() {
    let sizes: [usize; 7] = [2, 4, 5, 64, 256, 257, 400];
    let object = |names: &mut dyn Iterator<Item = usize>| -> Doc {
        Doc::Record(Members::new(
            names.map(|n| (format!("n{n}"), Doc::Null)).collect(),
        ))
    };
    let expected: Vec<[(bool, bool, bool); 2]> =
        vec![[(false, false, false), (true, true, true)]; sizes.len()];
    let actual: Vec<[(bool, bool, bool); 2]> = sizes
        .iter()
        .map(|size| {
            let distinct: Doc = object(&mut (0..*size));
            [
                equality(&object(&mut (0..size - 1).chain([0])), &distinct),
                equality(&object(&mut (1..*size).chain([0])), &distinct),
            ]
        })
        .collect();
    assert_eq!(expected, actual);
}

/// An object of the members `n<name>: <value>`.
fn numbered(members: impl IntoIterator<Item = (usize, usize)>) -> Doc {
    Doc::Record(Members::new(
        members
            .into_iter()
            .map(|(name, value)| (format!("n{name}"), Doc::Number(value.into())))
            .collect(),
    ))
}

/// Up to 128 names out of place are looked up, and more make both objects be sorted: either way
/// only a repeated name's last value counts, whichever side repeats it.
#[test]
fn members_in_another_order_are_equal_by_last_values_at_every_object_size() {
    let sizes: [usize; 7] = [3, 32, 127, 128, 129, 130, 300];
    let expected: Vec<[(bool, bool, bool); 6]> = vec![
        [
            (true, true, true),
            (true, true, true),
            (true, true, true),
            (false, false, false),
            (false, false, false),
            (false, false, false),
        ];
        sizes.len()
    ];
    let actual: Vec<[(bool, bool, bool); 6]> = sizes
        .iter()
        .map(|&size| {
            let distinct: Doc = numbered((0..size).map(|n| (n, n)));
            let reversed = || (0..size).rev().map(|n| (n, n));
            // Name 1 comes first with another value, then again near the end.
            let twice: Doc = numbered([(1, 0)].into_iter().chain(reversed()));
            let twice_elsewhere: Doc = numbered((0..size).map(|n| (n, n)).chain([(1, 1)]));
            [
                equality(&numbered(reversed()), &distinct),
                equality(&twice, &distinct),
                equality(&twice, &twice_elsewhere),
                // The last value differs.
                equality(&numbered(reversed().chain([(1, 0)])), &distinct),
                // One name differs, the last one found out of place.
                equality(
                    &numbered((1..size).rev().map(|n| (n, n)).chain([(size, 0)])),
                    &distinct,
                ),
                // As many members, but one side repeats a name in place of another.
                equality(
                    &numbered((1..size).rev().map(|n| (n, n)).chain([(1, 1)])),
                    &distinct,
                ),
            ]
        })
        .collect();
    assert_eq!(expected, actual);
}

/// A lookup may scan every member, so comparing wide objects takes a bounded number of them.
#[test]
fn comparing_wide_objects_looks_up_a_bounded_number_of_names() {
    let size: usize = 1_000;
    let distinct: Doc = numbered((0..size).map(|n| (n, n)));
    let reversed: Doc = numbered((0..size).rev().map(|n| (n, n)));
    let repeating: Doc = numbered(
        (0..size)
            .map(|n| (n, n))
            .chain((0..size).map(|_| (size - 1, size - 1))),
    );
    let lookups = |a: &Doc, b: &Doc| -> (bool, usize) {
        LOOKUPS.with(|lookups| lookups.set(0));
        (json_equal(a, b), LOOKUPS.with(Cell::get))
    };
    let expected: [(bool, usize); 4] = [(true, 128); 4];
    let actual: [(bool, usize); 4] = [
        lookups(&reversed, &distinct),
        lookups(&distinct, &reversed),
        lookups(&repeating, &distinct),
        lookups(&distinct, &repeating),
    ];
    assert_eq!(expected, actual);
}

/// A xorshift generator, so the random cases are the same in every run.
struct Random(u64);

impl Random {
    /// A number below `limit`.
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).expect("31 bits") % limit
    }
}

/// A random value of few distinct names and scalars, so names repeat and equal values are common;
/// now and then a wide object.
fn random_doc(random: &mut Random, depth: usize) -> Doc {
    match random.below(if depth == 0 { 3 } else { 8 }) {
        0 => Doc::Null,
        1 => Doc::Number(Number::from_f64(1.0).expect("finite")),
        2 => Doc::Number(1.into()),
        3 => Doc::List(
            (0..random.below(3))
                .map(|_| random_doc(random, depth - 1))
                .collect(),
        ),
        _ => {
            let mut members: Vec<(String, Doc)> = if random.below(40) == 0 {
                (0..[63, 127][random.below(2)] + random.below(3))
                    .map(|n| (format!("w{n}"), Doc::Null))
                    .collect()
            } else {
                Vec::new()
            };
            for _ in 0..random.below(5) {
                let name: String = ["a", "b", "c", "w1"][random.below(4)].to_string();
                let at: usize = random.below(members.len() + 1);
                members.insert(at, (name, random_doc(random, depth - 1)));
            }
            // In another order now and then, for names out of place.
            if random.below(2) == 0 {
                members.reverse();
            }
            Doc::Record(Members::new(members))
        }
    }
}

/// The definition, written plainly: `to_value` keeps each name's last value, and two values
/// without repeats are equal when their parts are.
fn plainly_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| plainly_equal(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.keys().all(|name| b.contains_key(name))
                && b.keys().all(|name| a.contains_key(name))
                && a.iter().all(|(name, value)| plainly_equal(value, &b[name]))
        }
        (a, b) => a == b,
    }
}

#[test]
fn json_equal_and_json_hash_match_the_plain_definition_on_random_repeated_names() {
    let mut random: Random = Random(0x9E37_79B9_7F4A_7C15);
    let (mut equal, mut unequal): (u32, u32) = (0, 0);
    for _ in 0..20_000 {
        let (a, b): (Doc, Doc) = (random_doc(&mut random, 2), random_doc(&mut random, 2));
        let (a_value, b_value): (Value, Value) =
            (a.to_value().into_owned(), b.to_value().into_owned());
        let same: bool = plainly_equal(&a_value, &b_value);
        // Unequal values hash apart too: a 64-bit collision among these is out of the question.
        let expected: Vec<(bool, bool, bool)> = vec![(same, same, same); 4];
        let actual: Vec<(bool, bool, bool)> = vec![
            equality(&a, &b),
            equality(&a, &b_value),
            equality(&a_value, &b),
            equality(&a, &unique_doc(&b_value)),
        ];
        assert_eq!(expected, actual, "{a:?}\n{b:?}");
        assert_eq!((true, true, true), equality(&a, &a_value), "{a:?}");
        *(if same { &mut equal } else { &mut unequal }) += 1;
    }
    assert!(
        equal > 1_000 && unequal > 1_000,
        "{equal} equal, {unequal} unequal pairs"
    );
}
