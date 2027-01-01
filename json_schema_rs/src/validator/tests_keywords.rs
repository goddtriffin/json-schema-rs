//! Keyword-by-keyword tests of the compiled validator: sibling keywords, typeless assertions,
//! `$ref` siblings per draft, in-place loops, the depth guard, every applicator and assertion,
//! `format` and content modes, error `Display` text and compile errors.

use super::ValidationErrorKind;
use super::compiled::Keyword;
use super::eval::{DEPTH_LIMIT, UnionChoices};
use super::{
    CompileError, CompileErrors, CompiledSchema, CompiledSchemaBuilder, CustomKeyword, SchemaError,
    ValidateError, ValidationError, ValidationResult, validate, validate_usable,
};
use crate::json_pointer::JsonPointer;
use crate::json_schema::{
    ContentMode, FormatMode, JsonSchema, JsonSchemaSettings, RefSiblings, Registry, RegistryError,
    RegistryErrors, Schema, SpecVersion, UnknownFormats,
};
use serde_json::{Map, Number, Value, json};
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Parses `json` with the default settings (Draft 2020-12 when `$schema` is absent).
fn schema(json: &str) -> JsonSchema {
    schema_with(json, &JsonSchemaSettings::default())
}

/// Parses `json` as `version` when it has no `$schema`.
fn schema_in(json: &str, version: SpecVersion) -> JsonSchema {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .default_spec_version(version)
        .build();
    schema_with(json, &settings)
}

/// Reads `json` straight through serde: the model keeps every keyword value as written, so a
/// value parsing would refuse reaches the validator, which refuses it when it compiles.
fn unchecked(json: &str) -> JsonSchema {
    serde_json::from_str(json).expect("a schema object")
}

fn schema_with(json: &str, settings: &JsonSchemaSettings) -> JsonSchema {
    Schema::new_from_str(json, settings)
        .expect("parse schema")
        .into_object()
        .expect("schema object")
}

/// Compiles `schema` through a default registry.
fn compile(schema: &JsonSchema) -> CompiledSchema {
    let registry: Registry<'_> = Registry::new(schema).expect("build registry");
    CompiledSchema::new(&registry).expect("compile schema")
}

/// `schema` compiled with [`CompiledSchemaBuilder::apply_defaults`] on.
fn compile_with_defaults(schema: &JsonSchema) -> CompiledSchema {
    let registry: Registry<'_> = Registry::new(schema).expect("build registry");
    CompiledSchema::builder()
        .apply_defaults(true)
        .build(&registry)
        .expect("compile schema")
}

/// The compile result of `schema`, without the compiled schema (which has no `PartialEq`).
fn compile_result(schema: &JsonSchema) -> Result<(), CompileErrors> {
    let registry: Registry<'_> = Registry::new(schema).expect("build registry");
    CompiledSchema::new(&registry).map(|_| ())
}

fn ptr(pointer: &str) -> JsonPointer {
    JsonPointer::try_from(pointer).expect("valid JSON Pointer")
}

/// A keyword location.
fn kl(pointer: &str) -> JsonPointer {
    ptr(pointer)
}

fn root() -> JsonPointer {
    JsonPointer::root()
}

fn num(value: i64) -> Number {
    Number::from(value)
}

fn expected_integer(path: &str, keyword_location: &str, got: &str) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::ExpectedInteger {
            got: got.to_string(),
        },
        ptr(path),
        ptr(keyword_location),
    )
}

fn expected_string(path: &str, keyword_location: &str, got: &str) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::ExpectedString {
            got: got.to_string(),
        },
        ptr(path),
        ptr(keyword_location),
    )
}

fn below_minimum(path: &str, keyword_location: &str, minimum: i64, actual: i64) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::BelowMinimum {
            minimum: num(minimum),
            actual: num(actual),
        },
        ptr(path),
        ptr(keyword_location),
    )
}

fn false_schema(path: &str, keyword_location: &str) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::FalseSchema,
        ptr(path),
        ptr(keyword_location),
    )
}

fn unevaluated(path: &str, keyword_location: &str, property: &str) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::DisallowedUnevaluatedProperty {
            property: property.to_string(),
        },
        ptr(path),
        ptr(keyword_location),
    )
}

/// An `anyOf`/`oneOf` at `keyword_location` none of whose branches matched, with the branch
/// errors as `causes`.
fn no_subschema_matched(
    path: &str,
    keyword_location: &str,
    subschema_count: usize,
    causes: Vec<ValidationError>,
) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::NoSubschemaMatched {
            subschema_count,
            causes,
        },
        ptr(path),
        ptr(keyword_location),
    )
}

fn ref_cycle(path: &str, keyword_location: &str, ref_str: &str) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::RefCycle {
            ref_str: ref_str.to_string(),
        },
        ptr(path),
        ptr(keyword_location),
    )
}

/// `levels` arrays nested in one another: `[[...[]...]]`. Built iteratively, since
/// `serde_json` refuses to parse documents nested deeper than 128.
fn nested_arrays(levels: usize) -> Value {
    let mut value: Value = Value::Array(Vec::new());
    for _ in 1..levels {
        value = Value::Array(vec![value]);
    }
    value
}

/// The pointer `/0/0/.../0` with `count` segments.
fn zeros(count: usize) -> JsonPointer {
    JsonPointer::from(vec!["0".to_string(); count])
}

// --- Sibling keywords are all evaluated ---

#[test]
fn const_with_minimum_reports_minimum_when_const_matches() {
    let schema: JsonSchema = schema(r#"{"const":5,"minimum":10}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Err(vec![below_minimum("", "/minimum", 10, 5)]);
    assert_eq!(expected, actual);
}

#[test]
fn const_with_minimum_reports_const_when_above_minimum() {
    let schema: JsonSchema = schema(r#"{"const":5,"minimum":10}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(12));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::NotConst {
            expected: "5".into(),
            actual: "12".to_string(),
        },
        root(),
        kl("/const"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn const_with_minimum_reports_both_when_both_fail() {
    let schema: JsonSchema = schema(r#"{"const":5,"minimum":10}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(3));
    let expected: ValidationResult = Err(vec![
        ValidationError::new(
            ValidationErrorKind::NotConst {
                expected: "5".into(),
                actual: "3".to_string(),
            },
            root(),
            kl("/const"),
        ),
        below_minimum("", "/minimum", 10, 3),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn enum_with_minimum_reports_minimum_for_enum_member() {
    let schema: JsonSchema = schema(r#"{"enum":[1,20],"minimum":10}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(1));
    let expected: ValidationResult = Err(vec![below_minimum("", "/minimum", 10, 1)]);
    assert_eq!(expected, actual);
}

#[test]
fn enum_with_minimum_accepts_enum_member_above_minimum() {
    let schema: JsonSchema = schema(r#"{"enum":[1,20],"minimum":10}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(20));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn enum_with_minimum_reports_both_when_both_fail() {
    let schema: JsonSchema = schema(r#"{"enum":[1,20],"minimum":10}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Err(vec![
        ValidationError::new(
            ValidationErrorKind::NotInEnum {
                invalid_value: "5".to_string(),
                allowed: ["1".to_string(), "20".to_string()].into(),
            },
            root(),
            kl("/enum"),
        ),
        below_minimum("", "/minimum", 10, 5),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn empty_enum_rejects_number() {
    let schema: JsonSchema = schema(r#"{"enum":[]}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(1));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::NotInEnum {
            invalid_value: "1".to_string(),
            allowed: Vec::new().into(),
        },
        root(),
        kl("/enum"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn empty_enum_rejects_null() {
    let schema: JsonSchema = schema(r#"{"enum":[]}"#);
    let actual: ValidationResult = validate_usable(&schema, &Value::Null);
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::NotInEnum {
            invalid_value: "null".to_string(),
            allowed: Vec::new().into(),
        },
        root(),
        kl("/enum"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn any_of_next_to_type_reports_any_of_for_matching_type() {
    let schema: JsonSchema = schema(r#"{"type":"integer","anyOf":[{"minimum":10},{"maximum":0}]}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Err(vec![no_subschema_matched(
        "",
        "/anyOf",
        2,
        vec![
            below_minimum("", "/anyOf/0/minimum", 10, 5),
            ValidationError::new(
                ValidationErrorKind::AboveMaximum {
                    maximum: num(0),
                    actual: num(5),
                },
                root(),
                kl("/anyOf/1/maximum"),
            ),
        ],
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn any_of_next_to_type_reports_type_only_when_branches_ignore_instance() {
    let schema: JsonSchema = schema(r#"{"type":"integer","anyOf":[{"minimum":10},{"maximum":0}]}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!("x"));
    let expected: ValidationResult = Err(vec![expected_integer("", "/type", "string")]);
    assert_eq!(expected, actual);
}

#[test]
fn any_of_next_to_type_accepts_matching_branch() {
    let schema: JsonSchema = schema(r#"{"type":"integer","anyOf":[{"minimum":10},{"maximum":0}]}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(11));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn one_of_next_to_minimum_reports_multiple_matches() {
    let schema: JsonSchema = schema(r#"{"minimum":0,"oneOf":[{"multipleOf":2},{"multipleOf":3}]}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(6));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::MultipleSubschemasMatched {
            subschema_count: 2,
            match_count: 2,
        },
        root(),
        kl("/oneOf"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn one_of_next_to_minimum_reports_both_failures() {
    let schema: JsonSchema = schema(r#"{"minimum":0,"oneOf":[{"multipleOf":2},{"multipleOf":3}]}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(-1));
    let expected: ValidationResult = Err(vec![
        below_minimum("", "/minimum", 0, -1),
        no_subschema_matched(
            "",
            "/oneOf",
            2,
            vec![
                ValidationError::new(
                    ValidationErrorKind::NotMultipleOf {
                        multiple_of: num(2),
                        actual: num(-1),
                    },
                    root(),
                    kl("/oneOf/0/multipleOf"),
                ),
                ValidationError::new(
                    ValidationErrorKind::NotMultipleOf {
                        multiple_of: num(3),
                        actual: num(-1),
                    },
                    root(),
                    kl("/oneOf/1/multipleOf"),
                ),
            ],
        ),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn one_of_next_to_minimum_accepts_single_match() {
    let schema: JsonSchema = schema(r#"{"minimum":0,"oneOf":[{"multipleOf":2},{"multipleOf":3}]}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(4));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn all_of_next_to_type_reports_failing_branch() {
    let schema: JsonSchema = schema(r#"{"type":"number","allOf":[{"minimum":1},{"maximum":3}]}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::AboveMaximum {
            maximum: num(3),
            actual: num(5),
        },
        root(),
        kl("/allOf/1/maximum"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn all_of_next_to_type_reports_type_for_other_kind() {
    let schema: JsonSchema = schema(r#"{"type":"number","allOf":[{"minimum":1},{"maximum":3}]}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!("x"));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::ExpectedNumber {
            got: "string".to_string(),
        },
        root(),
        kl("/type"),
    )]);
    assert_eq!(expected, actual);
}

// --- Typeless assertions apply to instances of their kind ---

#[test]
fn typeless_maximum_rejects_larger_number() {
    let schema: JsonSchema = schema(r#"{"maximum":3}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(4));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::AboveMaximum {
            maximum: num(3),
            actual: num(4),
        },
        root(),
        kl("/maximum"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn typeless_maximum_ignores_string() {
    let schema: JsonSchema = schema(r#"{"maximum":3}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!("4"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn typeless_max_items_rejects_longer_array() {
    let schema: JsonSchema = schema(r#"{"maxItems":1}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, 2]));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::TooManyItems {
            max_items: 1,
            actual_count: 2,
        },
        root(),
        kl("/maxItems"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn typeless_max_items_ignores_object() {
    let schema: JsonSchema = schema(r#"{"maxItems":1}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1, "b": 2}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn typeless_pattern_rejects_non_matching_string() {
    let schema: JsonSchema = schema(r#"{"pattern":"^a"}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!("b"));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::PatternMismatch {
            pattern: "^a".into(),
            value: "b".to_string(),
        },
        root(),
        kl("/pattern"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn typeless_pattern_ignores_number() {
    let schema: JsonSchema = schema(r#"{"pattern":"^a"}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn typeless_items_rejects_wrong_item() {
    let schema: JsonSchema = schema(r#"{"items":{"type":"integer"}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, "x"]));
    let expected: ValidationResult = Err(vec![expected_integer("/1", "/items/type", "string")]);
    assert_eq!(expected, actual);
}

#[test]
fn items_reports_leaf_errors_in_item_order() {
    let schema: JsonSchema = schema(r#"{"items":{"type":"integer","minimum":2}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, "x", 3, 0]));
    let expected: ValidationResult = Err(vec![
        below_minimum("/0", "/items/minimum", 2, 1),
        expected_integer("/1", "/items/type", "string"),
        below_minimum("/3", "/items/minimum", 2, 0),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn typeless_items_ignores_object() {
    let schema: JsonSchema = schema(r#"{"items":{"type":"integer"}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"0": "x"}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn typeless_required_ignores_string() {
    let schema: JsonSchema = schema(r#"{"required":["a"]}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!("a"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

// --- $ref siblings per draft ---

const REF_SIBLINGS_DEFS: &str =
    r##"{"$defs":{"int":{"type":"integer"}},"$ref":"#/$defs/int","minimum":10}"##;
const REF_SIBLINGS_DEFINITIONS: &str =
    r##"{"definitions":{"int":{"type":"integer"}},"$ref":"#/definitions/int","minimum":10}"##;

#[test]
fn ref_siblings_evaluated_in_2020_12() {
    let schema: JsonSchema = schema_in(REF_SIBLINGS_DEFS, SpecVersion::Draft202012);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Err(vec![below_minimum("", "/minimum", 10, 5)]);
    assert_eq!(expected, actual);
}

#[test]
fn ref_siblings_evaluated_in_2019_09() {
    let schema: JsonSchema = schema_in(REF_SIBLINGS_DEFS, SpecVersion::Draft201909);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Err(vec![below_minimum("", "/minimum", 10, 5)]);
    assert_eq!(expected, actual);
}

#[test]
fn ref_siblings_ignored_in_draft_7() {
    let schema: JsonSchema = schema_in(REF_SIBLINGS_DEFINITIONS, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn ref_siblings_ignored_in_draft_6() {
    let schema: JsonSchema = schema_in(REF_SIBLINGS_DEFINITIONS, SpecVersion::Draft06);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn ref_siblings_ignored_in_draft_4() {
    let schema: JsonSchema = schema_in(REF_SIBLINGS_DEFINITIONS, SpecVersion::Draft04);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn ref_target_still_applies_in_draft_7() {
    let schema: JsonSchema = schema_in(REF_SIBLINGS_DEFINITIONS, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!("x"));
    let expected: ValidationResult = Err(vec![expected_integer("", "/$ref/type", "string")]);
    assert_eq!(expected, actual);
}

#[test]
fn ref_siblings_setting_evaluated_overrides_draft_7() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .default_spec_version(SpecVersion::Draft07)
        .ref_siblings(RefSiblings::Evaluated)
        .build();
    let schema: JsonSchema = schema_with(REF_SIBLINGS_DEFINITIONS, &settings);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Err(vec![below_minimum("", "/minimum", 10, 5)]);
    assert_eq!(expected, actual);
}

#[test]
fn ref_siblings_setting_ignored_overrides_2020_12() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .ref_siblings(RefSiblings::Ignored)
        .build();
    let schema: JsonSchema = schema_with(REF_SIBLINGS_DEFS, &settings);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn ref_siblings_setting_ignored_overrides_2019_09() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .default_spec_version(SpecVersion::Draft201909)
        .ref_siblings(RefSiblings::Ignored)
        .build();
    let schema: JsonSchema = schema_with(REF_SIBLINGS_DEFS, &settings);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

// --- $schema spelled with or without its empty fragment ---

/// `REF_SIBLINGS_DEFINITIONS` (or `REF_SIBLINGS_DEFS`) under `$schema: uri`, validating `5`.
fn ref_siblings_under(uri: &str, body: &str) -> ValidationResult {
    let json: String = format!(r#"{{"$schema":"{uri}",{}"#, &body[1..]);
    validate_usable(&schema(&json), &json!(5))
}

#[test]
fn ref_siblings_ignored_under_each_draft_4_to_7_schema_uri_without_empty_fragment() {
    let uris: [&str; 3] = [
        "http://json-schema.org/draft-04/schema",
        "http://json-schema.org/draft-06/schema",
        "http://json-schema.org/draft-07/schema",
    ];
    let expected: Vec<ValidationResult> = vec![Ok(()); 3];
    let actual: Vec<ValidationResult> = uris
        .iter()
        .map(|uri| ref_siblings_under(uri, REF_SIBLINGS_DEFINITIONS))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn ref_siblings_evaluated_under_2019_09_and_2020_12_schema_uris_with_empty_fragment() {
    let uris: [&str; 2] = [
        "https://json-schema.org/draft/2019-09/schema#",
        "https://json-schema.org/draft/2020-12/schema#",
    ];
    let expected: Vec<ValidationResult> = vec![Err(vec![below_minimum("", "/minimum", 10, 5)]); 2];
    let actual: Vec<ValidationResult> = uris
        .iter()
        .map(|uri| ref_siblings_under(uri, REF_SIBLINGS_DEFS))
        .collect();
    assert_eq!(expected, actual);
}

/// An `https` draft-07 URI names no standard meta-schema, so the default draft (2020-12)
/// applies and evaluates `$ref`'s siblings.
#[test]
fn ref_siblings_evaluated_under_an_https_draft_07_schema_uri() {
    let expected: ValidationResult = Err(vec![below_minimum("", "/minimum", 10, 5)]);
    let actual: ValidationResult = ref_siblings_under(
        "https://json-schema.org/draft-07/schema#",
        REF_SIBLINGS_DEFINITIONS,
    );
    assert_eq!(expected, actual);
}

/// 2019-09 has no `prefixItems`, so a 2019-09 `$schema` with its empty fragment ignores it.
#[test]
fn prefix_items_ignored_under_a_2019_09_schema_uri_with_empty_fragment() {
    let schema: JsonSchema = schema(
        r#"{"$schema":"https://json-schema.org/draft/2019-09/schema#","prefixItems":[{"type":"integer"}]}"#,
    );
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = validate_usable(&schema, &json!(["x"]));
    assert_eq!(expected, actual);
}

/// An embedded draft-07 resource whose `$schema` has no empty fragment is read as draft 7:
/// the siblings of its `$ref` are ignored.
const EMBEDDED_DRAFT_07_WITHOUT_EMPTY_FRAGMENT: &str = r##"{
    "$ref": "#/$defs/old",
    "$defs": {"old": {
        "$schema": "http://json-schema.org/draft-07/schema",
        "$id": "https://example.com/old.json",
        "definitions": {"int": {"type": "integer"}},
        "properties": {"a": {"$ref": "#/definitions/int", "minimum": 10}}
    }}
}"##;

#[test]
fn ref_siblings_ignored_in_an_embedded_draft_07_resource_without_empty_fragment() {
    let schema: JsonSchema = schema(EMBEDDED_DRAFT_07_WITHOUT_EMPTY_FRAGMENT);
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 5}));
    assert_eq!(expected, actual);
}

/// With an `https` draft-07 `$schema` the embedded resource is read in the default draft,
/// which evaluates `$ref`'s siblings.
#[test]
fn ref_siblings_evaluated_in_an_embedded_resource_with_an_https_draft_07_schema_uri() {
    let schema: JsonSchema = schema(&EMBEDDED_DRAFT_07_WITHOUT_EMPTY_FRAGMENT.replace(
        "http://json-schema.org/draft-07/schema",
        "https://json-schema.org/draft-07/schema#",
    ));
    let expected: ValidationResult = Err(vec![
        below_minimum("/a", "/$ref/properties/a/minimum", 10, 5)
            .with_absolute_keyword_location("https://example.com/old.json#/properties/a/minimum"),
    ]);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 5}));
    assert_eq!(expected, actual);
}

#[test]
fn ref_target_applies_in_an_embedded_draft_07_resource_without_empty_fragment() {
    let schema: JsonSchema = schema(EMBEDDED_DRAFT_07_WITHOUT_EMPTY_FRAGMENT);
    let expected: ValidationResult = Err(vec![
        expected_integer("/a", "/$ref/properties/a/$ref/type", "string")
            .with_absolute_keyword_location("https://example.com/old.json#/definitions/int/type"),
    ]);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": "x"}));
    assert_eq!(expected, actual);
}

/// A 2020-12 document with a draft-07 `$schema` beside the `$id` `id`: only an id with a part
/// before `#` opens a resource, so only there is `dependentRequired` (unknown in draft 7)
/// ignored.
fn draft_07_schema_beside_id(id: &str) -> JsonSchema {
    schema(
        &json!({"$defs": {"x": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": id,
            "dependentRequired": {"a": ["b"]}
        }}, "$ref": "#/$defs/x"})
        .to_string(),
    )
}

#[test]
fn a_draft_07_schema_beside_a_fragment_only_id_is_read_in_the_enclosing_draft() {
    let expected: [bool; 3] = [false, false, true];
    let actual: [bool; 3] = ["#a", "", "https://example.com/x.json"]
        .map(|id: &str| validate_usable(&draft_07_schema_beside_id(id), &json!({"a": 1})).is_ok());
    assert_eq!(expected, actual);
}

// --- In-place loops ---

const ANY_OF_SELF: &str = r##"{"anyOf":[{"type":"string"},{"$ref":"#"}]}"##;

#[test]
fn any_of_self_ref_rejects_non_string() {
    let schema: JsonSchema = schema(ANY_OF_SELF);
    let actual: ValidationResult = validate_usable(&schema, &json!({"x": 1}));
    let expected: ValidationResult = Err(vec![no_subschema_matched(
        "",
        "/anyOf",
        2,
        vec![
            expected_string("", "/anyOf/0/type", "object"),
            no_subschema_matched(
                "",
                "/anyOf/1/$ref/anyOf",
                2,
                vec![
                    expected_string("", "/anyOf/1/$ref/anyOf/0/type", "object"),
                    ref_cycle("", "/anyOf/1/$ref/anyOf/1/$ref", "#"),
                ],
            ),
        ],
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn any_of_self_ref_accepts_string() {
    let schema: JsonSchema = schema(ANY_OF_SELF);
    let actual: ValidationResult = validate_usable(&schema, &json!("hi"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

const ONE_OF_SELF: &str = r##"{"oneOf":[{"type":"string"},{"$ref":"#"}]}"##;

#[test]
fn one_of_self_ref_rejects_non_string() {
    let schema: JsonSchema = schema(ONE_OF_SELF);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Err(vec![no_subschema_matched(
        "",
        "/oneOf",
        2,
        vec![
            expected_string("", "/oneOf/0/type", "number"),
            no_subschema_matched(
                "",
                "/oneOf/1/$ref/oneOf",
                2,
                vec![
                    expected_string("", "/oneOf/1/$ref/oneOf/0/type", "number"),
                    ref_cycle("", "/oneOf/1/$ref/oneOf/1/$ref", "#"),
                ],
            ),
        ],
    )]);
    assert_eq!(expected, actual);
}

/// The `$ref` branch re-enters the root once before the loop is cut, and that re-entry matches
/// through its string branch, so both branches of the outer `oneOf` match.
#[test]
fn one_of_self_ref_counts_reentered_branch_for_string() {
    let schema: JsonSchema = schema(ONE_OF_SELF);
    let actual: ValidationResult = validate_usable(&schema, &json!("hi"));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::MultipleSubschemasMatched {
            subschema_count: 2,
            match_count: 2,
        },
        root(),
        kl("/oneOf"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn all_of_self_ref_reports_ref_cycle() {
    let schema: JsonSchema = schema(r##"{"allOf":[{"$ref":"#"}]}"##);
    let actual: ValidationResult = validate_usable(&schema, &json!(1));
    let expected: ValidationResult = Err(vec![ref_cycle("", "/allOf/0/$ref/allOf/0/$ref", "#")]);
    assert_eq!(expected, actual);
}

#[test]
fn all_of_self_ref_reports_sibling_errors_and_ref_cycle() {
    let schema: JsonSchema = schema(r##"{"type":"integer","allOf":[{"$ref":"#"}]}"##);
    let actual: ValidationResult = validate_usable(&schema, &json!("x"));
    let expected: ValidationResult = Err(vec![
        expected_integer("", "/type", "string"),
        expected_integer("", "/allOf/0/$ref/type", "string"),
        ref_cycle("", "/allOf/0/$ref/allOf/0/$ref", "#"),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn all_of_self_ref_compiled_is_valid_is_false() {
    let schema: JsonSchema = schema(r##"{"allOf":[{"$ref":"#"}]}"##);
    let compiled: CompiledSchema = compile(&schema);
    let actual: bool = compiled.is_valid(&json!(1));
    let expected: bool = false;
    assert_eq!(expected, actual);
}

/// The inner `not` sees a `RefCycle` (a failing branch), so it passes; the outer `$ref` branch
/// therefore matches and the outer `not` fails.
#[test]
fn not_self_ref_rejects_every_instance() {
    let schema: JsonSchema = schema(r##"{"not":{"$ref":"#"}}"##);
    let actual: ValidationResult = validate_usable(&schema, &json!(1));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::NotSchemaMatched,
        root(),
        kl("/not"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn mutual_defs_recursion_reports_ref_cycle() {
    let schema: JsonSchema = schema(
        r##"{"$defs":{"A":{"$ref":"#/$defs/B"},"B":{"$ref":"#/$defs/A"}},"$ref":"#/$defs/A"}"##,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!(1));
    let expected: ValidationResult = Err(vec![ref_cycle("", "/$ref/$ref/$ref", "#/$defs/A")]);
    assert_eq!(expected, actual);
}

const MUTUAL_ANY_OF: &str = r##"{
  "$defs": {
    "A": {"anyOf": [{"type": "string"}, {"$ref": "#/$defs/B"}]},
    "B": {"$ref": "#/$defs/A"}
  },
  "$ref": "#/$defs/A"
}"##;

#[test]
fn mutual_defs_recursion_through_any_of_rejects_non_string() {
    let schema: JsonSchema = schema(MUTUAL_ANY_OF);
    let actual: ValidationResult = validate_usable(&schema, &json!(1));
    let expected: ValidationResult = Err(vec![no_subschema_matched(
        "",
        "/$ref/anyOf",
        2,
        vec![
            expected_string("", "/$ref/anyOf/0/type", "number"),
            ref_cycle("", "/$ref/anyOf/1/$ref/$ref", "#/$defs/A"),
        ],
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn mutual_defs_recursion_through_any_of_accepts_string() {
    let schema: JsonSchema = schema(MUTUAL_ANY_OF);
    let actual: ValidationResult = validate_usable(&schema, &json!("s"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

const TREE: &str = r##"{
  "type": "object",
  "properties": {
    "name": {"type": "string"},
    "children": {"type": "array", "items": {"$ref": "#"}}
  }
}"##;

#[test]
fn recursive_tree_accepts_nested_instance() {
    let schema: JsonSchema = schema(TREE);
    let instance: Value = json!({
        "name": "a",
        "children": [
            {"name": "b", "children": [{"name": "c", "children": [{"name": "d"}]}]},
            {"name": "e"}
        ]
    });
    let actual: ValidationResult = validate_usable(&schema, &instance);
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn recursive_tree_reports_invalid_leaf_at_depth_three() {
    let schema: JsonSchema = schema(TREE);
    let instance: Value = json!({
        "children": [{"children": [{"children": [{"name": 5}]}]}]
    });
    let actual: ValidationResult = validate_usable(&schema, &instance);
    let expected: ValidationResult = Err(vec![expected_string(
        "/children/0/children/0/children/0/name",
        "/properties/children/items/$ref/properties/children/items/$ref/properties/children/items/$ref/properties/name/type",
        "number",
    )]);
    assert_eq!(expected, actual);
}

// --- Depth guard ---

/// Each array level costs two evaluation levels under `{"items":{"$ref":"#"}}` (the root and
/// its `items` subschema), so `DEPTH_LIMIT / 2` nested arrays are the deepest that fit.
#[test]
fn depth_guard_accepts_deepest_nesting_within_limit() {
    let schema: JsonSchema = schema(r##"{"items":{"$ref":"#"}}"##);
    let instance: Value = nested_arrays(DEPTH_LIMIT / 2);
    let actual: ValidationResult = validate_usable(&schema, &instance);
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn depth_guard_rejects_one_level_past_limit() {
    let schema: JsonSchema = schema(r##"{"items":{"$ref":"#"}}"##);
    let instance: Value = nested_arrays(DEPTH_LIMIT / 2 + 1);
    let actual: ValidationResult = validate_usable(&schema, &instance);
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::DepthLimitExceeded { limit: DEPTH_LIMIT },
        zeros(DEPTH_LIMIT / 2),
        kl(&"/items/$ref".repeat(DEPTH_LIMIT / 2)),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn depth_guard_fits_two_mib_thread() {
    let schema: JsonSchema = schema(r##"{"items":{"$ref":"#"}}"##);
    let instance: Value = nested_arrays(DEPTH_LIMIT * 2);
    let actual: ValidationResult = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn_scoped(scope, || validate_usable(&schema, &instance))
            .expect("spawn thread")
            .join()
            .expect("validation thread did not panic")
    });
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::DepthLimitExceeded { limit: DEPTH_LIMIT },
        zeros(DEPTH_LIMIT / 2),
        kl(&"/items/$ref".repeat(DEPTH_LIMIT / 2)),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn depth_guard_is_valid_fits_two_mib_thread() {
    let schema: JsonSchema = schema(r##"{"items":{"$ref":"#"}}"##);
    let compiled: CompiledSchema = compile(&schema);
    let instance: Value = nested_arrays(DEPTH_LIMIT * 2);
    let actual: bool = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn_scoped(scope, || compiled.is_valid(&instance))
            .expect("spawn thread")
            .join()
            .expect("validation thread did not panic")
    });
    let expected: bool = false;
    assert_eq!(expected, actual);
}

/// A schema that accepts every nested array, so `not` of it rejects every nested array.
const NOT_DEEP: &str =
    r##"{"$defs":{"deep":{"items":{"$ref":"#/$defs/deep"}}},"not":{"$ref":"#/$defs/deep"}}"##;

#[test]
fn depth_guard_inside_not_does_not_accept_instance() {
    let schema: JsonSchema = schema(NOT_DEEP);
    let instance: Value = nested_arrays(DEPTH_LIMIT);
    let actual: ValidationResult = validate_usable(&schema, &instance);
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::DepthLimitExceeded { limit: DEPTH_LIMIT },
        zeros(DEPTH_LIMIT / 2 - 1),
        kl(&format!(
            "/not/$ref{}",
            "/items/$ref".repeat(DEPTH_LIMIT / 2 - 1)
        )),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn not_of_accept_all_rejects_shallow_nested_arrays() {
    let schema: JsonSchema = schema(NOT_DEEP);
    let actual: ValidationResult = validate_usable(&schema, &nested_arrays(3));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::NotSchemaMatched,
        root(),
        kl("/not"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn depth_guard_inside_any_of_reports_depth_limit() {
    let schema: JsonSchema = schema(
        r##"{"$defs":{"deep":{"items":{"$ref":"#/$defs/deep"}}},"anyOf":[{"$ref":"#/$defs/deep"}]}"##,
    );
    let instance: Value = nested_arrays(DEPTH_LIMIT);
    let actual: ValidationResult = validate_usable(&schema, &instance);
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::DepthLimitExceeded { limit: DEPTH_LIMIT },
        zeros(DEPTH_LIMIT / 2 - 1),
        kl(&format!(
            "/anyOf/0/$ref{}",
            "/items/$ref".repeat(DEPTH_LIMIT / 2 - 1)
        )),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn root_raw_keyword_with_invalid_value_is_a_compile_error() {
    let schema: JsonSchema = unchecked(r#"{"minProperties":"x"}"#);
    let actual: Result<(), ValidateError> = validate(&schema, &json!({}));
    let expected: Result<(), ValidateError> = Err(ValidateError::Schema(SchemaError::Compile(
        CompileErrors::new(CompileError::InvalidKeywordValue {
            location: String::new(),
            keyword: "minProperties".to_string(),
            expected: "a non-negative integer",
        }),
    )));
    assert_eq!(expected, actual);
}

// --- not ---

#[test]
fn not_rejects_matching_instance() {
    let schema: JsonSchema = schema(r#"{"not":{"type":"string"}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!("x"));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::NotSchemaMatched,
        root(),
        kl("/not"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn not_accepts_non_matching_instance() {
    let schema: JsonSchema = schema(r#"{"not":{"type":"string"}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(1));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn not_true_rejects_everything() {
    let schema: JsonSchema = schema(r#"{"not":true}"#);
    let actual: ValidationResult = validate_usable(&schema, &Value::Null);
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::NotSchemaMatched,
        root(),
        kl("/not"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn not_false_accepts_everything() {
    let schema: JsonSchema = schema(r#"{"not":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": [1]}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn not_reports_nested_location() {
    let schema: JsonSchema = schema(r#"{"properties":{"a":{"not":{"const":1}}}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::NotSchemaMatched,
        ptr("/a"),
        kl("/properties/a/not"),
    )]);
    assert_eq!(expected, actual);
}

// --- if / then / else ---

const IF_THEN_ELSE: &str =
    r#"{"if":{"type":"integer"},"then":{"minimum":10},"else":{"type":"string"}}"#;

#[test]
fn if_passes_then_passes() {
    let schema: JsonSchema = schema(IF_THEN_ELSE);
    let actual: ValidationResult = validate_usable(&schema, &json!(12));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn if_passes_then_fails() {
    let schema: JsonSchema = schema(IF_THEN_ELSE);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Err(vec![below_minimum("", "/then/minimum", 10, 5)]);
    assert_eq!(expected, actual);
}

#[test]
fn if_fails_else_passes() {
    let schema: JsonSchema = schema(IF_THEN_ELSE);
    let actual: ValidationResult = validate_usable(&schema, &json!("x"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn if_fails_else_fails() {
    let schema: JsonSchema = schema(IF_THEN_ELSE);
    let actual: ValidationResult = validate_usable(&schema, &Value::Null);
    let expected: ValidationResult = Err(vec![expected_string("", "/else/type", "null")]);
    assert_eq!(expected, actual);
}

#[test]
fn if_passes_without_then_accepts() {
    let schema: JsonSchema = schema(r#"{"if":{"type":"integer"},"else":{"type":"string"}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn if_fails_without_then_applies_else() {
    let schema: JsonSchema = schema(r#"{"if":{"type":"integer"},"else":{"type":"string"}}"#);
    let actual: ValidationResult = validate_usable(&schema, &Value::Null);
    let expected: ValidationResult = Err(vec![expected_string("", "/else/type", "null")]);
    assert_eq!(expected, actual);
}

#[test]
fn if_fails_without_else_accepts() {
    let schema: JsonSchema = schema(r#"{"if":{"type":"integer"},"then":{"minimum":10}}"#);
    let actual: ValidationResult = validate_usable(&schema, &Value::Null);
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn if_passes_without_else_applies_then() {
    let schema: JsonSchema = schema(r#"{"if":{"type":"integer"},"then":{"minimum":10}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Err(vec![below_minimum("", "/then/minimum", 10, 5)]);
    assert_eq!(expected, actual);
}

#[test]
fn then_without_if_is_ignored() {
    let schema: JsonSchema = schema(r#"{"then":{"minimum":10},"else":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn if_then_ignored_in_draft_6() {
    let schema: JsonSchema = schema_in(
        r#"{"if":{"type":"integer"},"then":{"minimum":10}}"#,
        SpecVersion::Draft06,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn if_then_applies_in_draft_7() {
    let schema: JsonSchema = schema_in(
        r#"{"if":{"type":"integer"},"then":{"minimum":10}}"#,
        SpecVersion::Draft07,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Err(vec![below_minimum("", "/then/minimum", 10, 5)]);
    assert_eq!(expected, actual);
}

// --- dependentRequired / dependentSchemas / dependencies ---

#[test]
fn dependent_required_reports_each_missing_property() {
    let schema: JsonSchema = schema(r#"{"dependentRequired":{"a":["b","c"]}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Err(vec![
        ValidationError::new(
            ValidationErrorKind::MissingDependentProperty {
                property: "b".to_string(),
                required_by: "a".to_string(),
            },
            root(),
            kl("/dependentRequired"),
        ),
        ValidationError::new(
            ValidationErrorKind::MissingDependentProperty {
                property: "c".to_string(),
                required_by: "a".to_string(),
            },
            root(),
            kl("/dependentRequired"),
        ),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn dependent_required_accepts_all_present() {
    let schema: JsonSchema = schema(r#"{"dependentRequired":{"a":["b","c"]}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1, "b": 2, "c": 3}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn dependent_required_accepts_trigger_absent() {
    let schema: JsonSchema = schema(r#"{"dependentRequired":{"a":["b","c"]}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"b": 2}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn dependent_required_ignores_non_object() {
    let schema: JsonSchema = schema(r#"{"dependentRequired":{"a":["b"]}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(["a"]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn dependent_required_ignored_in_draft_7() {
    let schema: JsonSchema =
        schema_in(r#"{"dependentRequired":{"a":["b"]}}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn dependent_schemas_applies_when_trigger_present() {
    let schema: JsonSchema = schema(r#"{"dependentSchemas":{"a":{"required":["b"]}}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::MissingRequired {
            property: "b".to_string(),
        },
        root(),
        kl("/dependentSchemas/a/required"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn dependent_schemas_skipped_when_trigger_absent() {
    let schema: JsonSchema = schema(r#"{"dependentSchemas":{"a":{"required":["b"]}}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"c": 1}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn dependent_schemas_false_rejects_trigger() {
    let schema: JsonSchema = schema(r#"{"dependentSchemas":{"a":false}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Err(vec![false_schema("", "/dependentSchemas/a")]);
    assert_eq!(expected, actual);
}

#[test]
fn dependencies_array_form_in_draft_7() {
    let schema: JsonSchema = schema_in(r#"{"dependencies":{"a":["b"]}}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::MissingDependentProperty {
            property: "b".to_string(),
            required_by: "a".to_string(),
        },
        root(),
        kl("/dependencies"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn dependencies_array_form_accepts_present_in_draft_7() {
    let schema: JsonSchema = schema_in(r#"{"dependencies":{"a":["b"]}}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1, "b": 2}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn dependencies_schema_form_in_draft_7() {
    let schema: JsonSchema = schema_in(
        r#"{"dependencies":{"a":{"properties":{"b":{"type":"string"}}}}}"#,
        SpecVersion::Draft07,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1, "b": 2}));
    let expected: ValidationResult = Err(vec![expected_string(
        "/b",
        "/dependencies/a/properties/b/type",
        "number",
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn dependencies_schema_form_skipped_without_trigger_in_draft_7() {
    let schema: JsonSchema = schema_in(
        r#"{"dependencies":{"a":{"properties":{"b":{"type":"string"}}}}}"#,
        SpecVersion::Draft07,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!({"b": 2}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

/// 2020-12 keeps `dependencies` in its keyword table for compatibility with earlier drafts.
#[test]
fn dependencies_applies_in_2020_12_for_compatibility() {
    let schema: JsonSchema = schema(r#"{"dependencies":{"a":["b"]}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::MissingDependentProperty {
            property: "b".to_string(),
            required_by: "a".to_string(),
        },
        root(),
        kl("/dependencies"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn dependent_schemas_ignored_in_draft_7() {
    let schema: JsonSchema = schema_in(r#"{"dependentSchemas":{"a":false}}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

// --- prefixItems / items / additionalItems ---

const PREFIX_ITEMS: &str =
    r#"{"prefixItems":[{"type":"integer"},{"type":"string"}],"items":{"type":"boolean"}}"#;

#[test]
fn prefix_items_and_items_accept_matching_array() {
    let schema: JsonSchema = schema(PREFIX_ITEMS);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, "a", true, false]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn items_applies_after_prefix_items() {
    let schema: JsonSchema = schema(PREFIX_ITEMS);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, "a", 3]));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::ExpectedBoolean {
            got: "number".to_string(),
        },
        ptr("/2"),
        kl("/items/type"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn prefix_items_reports_each_position() {
    let schema: JsonSchema = schema(PREFIX_ITEMS);
    let actual: ValidationResult = validate_usable(&schema, &json!(["a", 1]));
    let expected: ValidationResult = Err(vec![
        expected_integer("/0", "/prefixItems/0/type", "string"),
        expected_string("/1", "/prefixItems/1/type", "number"),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn prefix_items_accepts_shorter_array() {
    let schema: JsonSchema = schema(PREFIX_ITEMS);
    let actual: ValidationResult = validate_usable(&schema, &json!([1]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn items_false_after_prefix_accepts_prefix_only() {
    let schema: JsonSchema = schema(r#"{"prefixItems":[{"type":"integer"}],"items":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn items_false_after_prefix_rejects_extra_item() {
    let schema: JsonSchema = schema(r#"{"prefixItems":[{"type":"integer"}],"items":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, 2, 3]));
    let expected: ValidationResult = Err(vec![
        false_schema("/1", "/items"),
        false_schema("/2", "/items"),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn prefix_items_ignored_in_draft_7() {
    let schema: JsonSchema = schema_in(
        r#"{"prefixItems":[{"type":"integer"}]}"#,
        SpecVersion::Draft07,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!(["x"]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn prefix_items_ignored_in_2019_09() {
    let schema: JsonSchema = schema_in(
        r#"{"prefixItems":[{"type":"integer"}]}"#,
        SpecVersion::Draft201909,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!(["x"]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn array_items_in_2020_12_is_a_compile_error() {
    let schema: JsonSchema = schema(r#"{"items":[{"type":"integer"}]}"#);
    let actual: Result<(), ValidateError> = validate(&schema, &json!([1]));
    let expected: Result<(), ValidateError> = Err(ValidateError::Schema(SchemaError::Compile(
        CompileErrors::new(CompileError::InvalidKeywordValue {
            location: String::new(),
            keyword: "items".to_string(),
            expected: "a schema (an object or a boolean)",
        }),
    )));
    assert_eq!(expected, actual);
}

const TUPLE_ITEMS: &str = r#"{"items":[{"type":"integer"}],"additionalItems":{"type":"string"}}"#;

#[test]
fn array_items_and_additional_items_accept_in_draft_7() {
    let schema: JsonSchema = schema_in(TUPLE_ITEMS, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, "a", "b"]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn additional_items_rejects_in_draft_7() {
    let schema: JsonSchema = schema_in(TUPLE_ITEMS, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!(["x", 2]));
    let expected: ValidationResult = Err(vec![
        expected_integer("/0", "/items/0/type", "string"),
        expected_string("/1", "/additionalItems/type", "number"),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn additional_items_rejects_in_2019_09() {
    let schema: JsonSchema = schema_in(TUPLE_ITEMS, SpecVersion::Draft201909);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, 2]));
    let expected: ValidationResult = Err(vec![expected_string(
        "/1",
        "/additionalItems/type",
        "number",
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn additional_items_false_rejects_extra_item_in_draft_7() {
    let schema: JsonSchema = schema_in(
        r#"{"items":[{"type":"integer"}],"additionalItems":false}"#,
        SpecVersion::Draft07,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!([1, 2]));
    let expected: ValidationResult = Err(vec![false_schema("/1", "/additionalItems")]);
    assert_eq!(expected, actual);
}

#[test]
fn array_items_without_additional_items_accepts_extra_item_in_draft_7() {
    let schema: JsonSchema = schema_in(r#"{"items":[{"type":"integer"}]}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, "x"]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn additional_items_ignored_next_to_schema_items_in_draft_7() {
    let schema: JsonSchema = schema_in(
        r#"{"items":{"type":"integer"},"additionalItems":false}"#,
        SpecVersion::Draft07,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!([1, 2]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn schema_items_applies_to_every_item_in_draft_7() {
    let schema: JsonSchema = schema_in(r#"{"items":{"type":"integer"}}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, "x"]));
    let expected: ValidationResult = Err(vec![expected_integer("/1", "/items/type", "string")]);
    assert_eq!(expected, actual);
}

// --- contains / minContains / maxContains ---

#[test]
fn contains_accepts_array_with_match() {
    let schema: JsonSchema = schema(r#"{"contains":{"type":"integer"}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(["a", 1]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn contains_rejects_array_without_match() {
    let schema: JsonSchema = schema(r#"{"contains":{"type":"integer"}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(["a"]));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::TooFewContains {
            min_contains: 1,
            match_count: 0,
        },
        root(),
        kl("/contains"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn contains_rejects_empty_array() {
    let schema: JsonSchema = schema(r#"{"contains":{"type":"integer"}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([]));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::TooFewContains {
            min_contains: 1,
            match_count: 0,
        },
        root(),
        kl("/contains"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn contains_ignores_non_array() {
    let schema: JsonSchema = schema(r#"{"contains":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn min_contains_rejects_too_few_matches() {
    let schema: JsonSchema = schema(r#"{"contains":{"type":"integer"},"minContains":2}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, "a"]));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::TooFewContains {
            min_contains: 2,
            match_count: 1,
        },
        root(),
        kl("/minContains"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn min_contains_accepts_enough_matches() {
    let schema: JsonSchema = schema(r#"{"contains":{"type":"integer"},"minContains":2}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, "a", 2]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn max_contains_rejects_too_many_matches() {
    let schema: JsonSchema = schema(r#"{"contains":{"type":"integer"},"maxContains":1}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, 2, "a"]));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::TooManyContains {
            max_contains: 1,
            match_count: 2,
        },
        root(),
        kl("/maxContains"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn max_contains_accepts_at_most_max_matches() {
    let schema: JsonSchema = schema(r#"{"contains":{"type":"integer"},"maxContains":1}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, "a"]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn min_contains_zero_accepts_empty_array() {
    let schema: JsonSchema = schema(r#"{"contains":{"type":"integer"},"minContains":0}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn min_contains_zero_accepts_no_match() {
    let schema: JsonSchema = schema(r#"{"contains":{"type":"integer"},"minContains":0}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(["a"]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn min_contains_zero_still_checks_max_contains() {
    let schema: JsonSchema =
        schema(r#"{"contains":{"type":"integer"},"minContains":0,"maxContains":1}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, 2]));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::TooManyContains {
            max_contains: 1,
            match_count: 2,
        },
        root(),
        kl("/maxContains"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn min_contains_without_contains_is_ignored() {
    let schema: JsonSchema = schema(r#"{"minContains":2,"maxContains":0}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn contains_rejects_empty_array_in_draft_7() {
    let schema: JsonSchema = schema_in(r#"{"contains":{"type":"integer"}}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!([]));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::TooFewContains {
            min_contains: 1,
            match_count: 0,
        },
        root(),
        kl("/contains"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn min_contains_zero_ignored_in_draft_7() {
    let schema: JsonSchema = schema_in(
        r#"{"contains":{"type":"integer"},"minContains":0}"#,
        SpecVersion::Draft07,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!([]));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::TooFewContains {
            min_contains: 1,
            match_count: 0,
        },
        root(),
        kl("/contains"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn max_contains_ignored_in_draft_7() {
    let schema: JsonSchema = schema_in(
        r#"{"contains":{"type":"integer"},"maxContains":1}"#,
        SpecVersion::Draft07,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!([1, 2]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn contains_ignored_in_draft_4() {
    let schema: JsonSchema = schema_in(r#"{"contains":{"type":"integer"}}"#, SpecVersion::Draft04);
    let actual: ValidationResult = validate_usable(&schema, &json!([]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

// --- propertyNames ---

#[test]
fn property_names_reports_each_bad_name() {
    let schema: JsonSchema = schema(r#"{"propertyNames":{"maxLength":3}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"ab": 1, "abcd": 2}));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::InvalidPropertyName {
            property: "abcd".to_string(),
        },
        ptr("/abcd"),
        kl("/propertyNames"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn property_names_accepts_good_names() {
    let schema: JsonSchema = schema(r#"{"propertyNames":{"maxLength":3}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"ab": 1, "abc": 2}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn property_names_false_rejects_any_member() {
    let schema: JsonSchema = schema(r#"{"propertyNames":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::InvalidPropertyName {
            property: "a".to_string(),
        },
        ptr("/a"),
        kl("/propertyNames"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn property_names_false_accepts_empty_object() {
    let schema: JsonSchema = schema(r#"{"propertyNames":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn property_names_ignored_in_draft_4() {
    let schema: JsonSchema = schema_in(r#"{"propertyNames":false}"#, SpecVersion::Draft04);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

// --- patternProperties / additionalProperties ---

#[test]
fn pattern_properties_rejects_matching_member() {
    let schema: JsonSchema = schema(r#"{"patternProperties":{"^s_":{"type":"string"}}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"other": 1, "s_a": 1}));
    let expected: ValidationResult = Err(vec![expected_string(
        "/s_a",
        "/patternProperties/^s_/type",
        "number",
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn pattern_properties_ignores_non_matching_member() {
    let schema: JsonSchema = schema(r#"{"patternProperties":{"^s_":{"type":"string"}}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"other": 1, "s_a": "x"}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn pattern_properties_applies_every_matching_pattern() {
    let schema: JsonSchema =
        schema(r#"{"patternProperties":{"^a":{"type":"integer"},"b$":{"minimum":10}}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"ab": 5}));
    let expected: ValidationResult = Err(vec![below_minimum(
        "/ab",
        "/patternProperties/b$/minimum",
        10,
        5,
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn pattern_properties_is_unanchored() {
    let schema: JsonSchema = schema(r#"{"patternProperties":{"x":{"type":"integer"}}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"axb": "s"}));
    let expected: ValidationResult = Err(vec![expected_integer(
        "/axb",
        "/patternProperties/x/type",
        "string",
    )]);
    assert_eq!(expected, actual);
}

const ADDITIONAL_SCHEMA: &str = r#"{
  "properties": {"id": {}},
  "patternProperties": {"^x-": {}},
  "additionalProperties": {"type": "integer"}
}"#;

#[test]
fn additional_properties_schema_skips_known_members() {
    let schema: JsonSchema = schema(ADDITIONAL_SCHEMA);
    let actual: ValidationResult =
        validate_usable(&schema, &json!({"id": "s", "n": 1, "x-a": "s"}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn additional_properties_schema_rejects_other_member() {
    let schema: JsonSchema = schema(ADDITIONAL_SCHEMA);
    let actual: ValidationResult = validate_usable(&schema, &json!({"id": "s", "other": "s"}));
    let expected: ValidationResult = Err(vec![expected_integer(
        "/other",
        "/additionalProperties/type",
        "string",
    )]);
    assert_eq!(expected, actual);
}

const ADDITIONAL_FALSE: &str = r#"{
  "properties": {"id": {}},
  "patternProperties": {"^x-": {}},
  "additionalProperties": false
}"#;

#[test]
fn additional_properties_false_with_pattern_properties_accepts_known() {
    let schema: JsonSchema = schema(ADDITIONAL_FALSE);
    let actual: ValidationResult = validate_usable(&schema, &json!({"id": 1, "x-y": 2}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn additional_properties_false_with_pattern_properties_rejects_each_other() {
    let schema: JsonSchema = schema(ADDITIONAL_FALSE);
    let actual: ValidationResult =
        validate_usable(&schema, &json!({"id": 1, "w": 1, "x-y": 2, "z": 3}));
    let expected: ValidationResult = Err(vec![
        ValidationError::new(
            ValidationErrorKind::DisallowedAdditionalProperty {
                property: "w".to_string(),
            },
            ptr("/w"),
            kl("/additionalProperties"),
        ),
        ValidationError::new(
            ValidationErrorKind::DisallowedAdditionalProperty {
                property: "z".to_string(),
            },
            ptr("/z"),
            kl("/additionalProperties"),
        ),
    ]);
    assert_eq!(expected, actual);
}

/// `properties` and `additionalProperties: false` without `patternProperties`, checked in one
/// walk over the members.
const CLOSED: &str =
    r#"{"properties":{"a":{"type":"integer"},"c":{"type":"string"}},"additionalProperties":false}"#;

#[test]
fn closed_properties_accepts_listed_members() {
    let schema: JsonSchema = schema(CLOSED);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1, "c": "x"}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn closed_properties_reports_unknown_members_before_member_errors() {
    let schema: JsonSchema = schema(CLOSED);
    let actual: ValidationResult =
        validate_usable(&schema, &json!({"a": "x", "b": 1, "c": 2, "d": 3}));
    let expected: ValidationResult = Err(vec![
        disallowed_additional("b"),
        disallowed_additional("d"),
        expected_integer("/a", "/properties/a/type", "string"),
        expected_string("/c", "/properties/c/type", "number"),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn closed_properties_reports_unknown_member_of_valid_listed_members() {
    let schema: JsonSchema = schema(CLOSED);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1, "b": 1}));
    let expected: ValidationResult = Err(vec![disallowed_additional("b")]);
    assert_eq!(expected, actual);
}

/// `not` of a closed object whose member `a` nests arbitrarily deep: an unknown member fails the
/// inner schema before `a` is evaluated, so `not` passes without reaching the depth guard. The
/// list's second name lets an object with one unknown member have no more members than names.
const NOT_CLOSED_DEEP: &str = r##"{"$defs":{"deep":{"items":{"$ref":"#/$defs/deep"}}},"not":{"properties":{"a":{"$ref":"#/$defs/deep"},"c":{}},"additionalProperties":false}}"##;

#[test]
fn closed_properties_unknown_member_fails_before_deep_member() {
    let schema: JsonSchema = schema(NOT_CLOSED_DEEP);
    let instance: Value = json!({"a": nested_arrays(DEPTH_LIMIT), "b": 1});
    let actual: ValidationResult = validate_usable(&schema, &instance);
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn closed_properties_unknown_member_fails_before_deep_member_in_verdict_mode() {
    let compiled: CompiledSchema = compile(&schema(NOT_CLOSED_DEEP));
    let instance: Value = json!({"a": nested_arrays(DEPTH_LIMIT), "b": 1});
    let actual: bool = compiled.is_valid(&instance);
    let expected: bool = true;
    assert_eq!(expected, actual);
}

#[test]
fn closed_properties_deep_listed_member_reaches_depth_guard() {
    let compiled: CompiledSchema = compile(&schema(NOT_CLOSED_DEEP));
    let instance: Value = json!({"a": nested_arrays(DEPTH_LIMIT)});
    let actual: bool = compiled.is_valid(&instance);
    let expected: bool = false;
    assert_eq!(expected, actual);
}

/// `required` checked in the closed walk: the names out of order, one of them given twice.
const CLOSED_REQUIRED: &str = r#"{"required":["c","a","c"],"properties":{"a":{"type":"integer"},"b":{"type":"string"},"c":{"type":"string"}},"additionalProperties":false}"#;

/// The assertions of [`CLOSED_REQUIRED`] as `allOf` branches, so each keyword runs on its own, in
/// the order the one walk must report them.
const CLOSED_REQUIRED_APART: &str = r#"{"allOf":[{"required":["c","a","c"]},{"properties":{"a":{"type":"integer"},"b":{"type":"string"},"c":{"type":"string"}},"additionalProperties":false}]}"#;

/// Objects that meet and break each part of [`CLOSED_REQUIRED`], alone and together.
fn closed_required_instances() -> Vec<Value> {
    vec![
        json!({"a": 1, "c": "x"}),
        json!({"a": 1, "b": "y", "c": "x"}),
        json!({}),
        json!({"a": 1}),
        json!({"a": "x", "b": 1}),
        json!({"a": 1, "z": 1}),
        json!({"b": 1, "y": 1, "z": 1}),
        json!({"a": "x", "b": 1, "c": 2, "z": 1}),
        json!([1]),
    ]
}

#[test]
fn closed_properties_reports_missing_names_then_unknown_members_then_member_errors() {
    let schema: JsonSchema = schema(CLOSED_REQUIRED);
    let actual: ValidationResult = validate_usable(&schema, &json!({"b": 1, "z": 1}));
    let missing = |name: &str| -> ValidationError {
        ValidationError::new(
            ValidationErrorKind::MissingRequired {
                property: name.to_string(),
            },
            root(),
            kl("/required"),
        )
    };
    let expected: ValidationResult = Err(vec![
        missing("c"),
        missing("a"),
        missing("c"),
        disallowed_additional("z"),
        expected_string("/b", "/properties/b/type", "number"),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn closed_properties_with_required_gives_the_errors_of_the_keywords_apart() {
    let kinds = |schema_json: &str, limit: Option<usize>| -> Vec<(bool, Vec<String>)> {
        let schema: JsonSchema = schema(schema_json);
        let registry: Registry = Registry::new(&schema).expect("registry");
        let compiled: CompiledSchema = CompiledSchema::builder()
            .max_errors(limit.and_then(NonZeroUsize::new))
            .build(&registry)
            .expect("compile");
        closed_required_instances()
            .iter()
            .map(|instance| {
                let errors: Vec<String> = compiled
                    .validate(instance)
                    .err()
                    .unwrap_or_default()
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                (compiled.is_valid(instance), errors)
            })
            .collect()
    };
    for limit in [None, Some(1), Some(2), Some(3), Some(4)] {
        let expected: Vec<(bool, Vec<String>)> = kinds(CLOSED_REQUIRED_APART, limit);
        let actual: Vec<(bool, Vec<String>)> = kinds(CLOSED_REQUIRED, limit);
        assert_eq!(expected, actual, "limit {limit:?}");
    }
}

#[test]
fn walk_checks_required_only_next_to_it_and_with_every_name_listed() {
    let in_walk = |schema_json: &str| -> bool {
        compile(&schema(schema_json))
            .nodes
            .iter()
            .flat_map(|node| &node.keywords)
            .any(|keyword| matches!(keyword, Keyword::Required(required) if required.in_walk))
    };
    let expected: Vec<bool> = vec![
        true, false, false, false, true, false, true, true, true, false, false, false,
    ];
    let listing = |names: usize| -> String {
        let properties: String = (0..names)
            .map(|i| format!(r#""p{i}":{{}}"#))
            .collect::<Vec<String>>()
            .join(",");
        format!(
            r#"{{"required":["p0"],"properties":{{{properties}}},"additionalProperties":false}}"#
        )
    };
    let actual: Vec<bool> = [
        CLOSED_REQUIRED,
        CLOSED_REQUIRED_APART,
        r#"{"required":["q"],"properties":{"a":{}},"additionalProperties":false}"#,
        r#"{"required":["a"],"minProperties":2,"properties":{"a":{}},"additionalProperties":false}"#,
        &listing(64),
        &listing(65),
        r#"{"required":["a"],"properties":{"a":{}}}"#,
        r#"{"required":["a"],"properties":{"a":{}},"patternProperties":{"^x":{}}}"#,
        r#"{"required":["a"],"properties":{"a":{}},"additionalProperties":{"type":"null"}}"#,
        r#"{"required":["a"],"properties":{"a":{}},"patternProperties":{"^x":{}},"additionalProperties":false}"#,
        r#"{"required":["a","q"],"properties":{"a":{}}}"#,
        &open_required(true),
    ]
    .into_iter()
    .map(in_walk)
    .collect();
    assert_eq!(expected, actual);
}

/// An open object whose walk checks `required`: the names out of order, one of them given twice.
/// With `apart`, a keyword that always passes sits between `required` and `properties`, so each
/// runs on its own, at the same depth and locations.
fn open_required(apart: bool) -> String {
    let between: &str = if apart {
        r#""maxProperties":1000,"#
    } else {
        ""
    };
    format!(
        r##"{{"required":["c","a","c"],{between}"properties":{{"a":{{"type":"integer"}},"b":{{"type":"string","minLength":2}},"c":{{"items":{{"type":"string"}}}},"d":{{"$ref":"#"}}}}}}"##
    )
}

/// Objects that meet and break each part of [`open_required`], alone and together, each also
/// with enough other members for the names to be looked up in the object.
fn open_required_instances() -> Vec<Value> {
    let small: Vec<Value> = vec![
        json!({"a": 1, "c": ["x"]}),
        json!({"a": 1, "b": "yy", "c": [], "z": 1}),
        json!({}),
        json!({"a": 1}),
        json!({"b": "yy"}),
        json!({"a": "x", "b": "y"}),
        json!({"a": "x", "b": 1, "c": [1, "x", 2]}),
        json!({"b": "y", "d": {"a": "x"}}),
        json!({"a": 1, "c": [], "d": {"b": "y", "d": {}}}),
        json!({"a": 1, "c": vec!["x"; 65], "d": {"a": 1}}),
        json!({"b": "y".repeat(65), "c": vec![1; 65]}),
        json!([1]),
    ];
    let large: Vec<Value> = small
        .iter()
        .filter_map(Value::as_object)
        .map(|object| {
            let mut object: Map<String, Value> = object.clone();
            object.extend((0..100).map(|i| (format!("other{i}"), json!(i))));
            Value::Object(object)
        })
        .collect();
    [small, large].concat()
}

/// The verdict and the errors of `schema_json` on each of `instances`, under `limit` errors.
fn outcomes(
    schema_json: &str,
    instances: &[Value],
    limit: Option<usize>,
) -> Vec<(bool, ValidationResult)> {
    let builder: CompiledSchemaBuilder =
        CompiledSchema::builder().max_errors(limit.and_then(NonZeroUsize::new));
    built_outcomes(&schema(schema_json), &builder, instances)
}

/// The verdict and the errors of `schema`, compiled by `builder`, on each of `instances`.
fn built_outcomes(
    schema: &JsonSchema,
    builder: &CompiledSchemaBuilder,
    instances: &[Value],
) -> Vec<(bool, ValidationResult)> {
    let registry: Registry = Registry::new(schema).expect("registry");
    let compiled: CompiledSchema = builder.build(&registry).expect("compile");
    instances
        .iter()
        .map(|instance| {
            let errors: ValidationResult = compiled
                .validate(instance)
                .map_err(|errors| errors.into_iter().collect());
            (compiled.is_valid(instance), errors)
        })
        .collect()
}

#[test]
fn open_properties_with_required_gives_the_errors_of_the_keywords_apart() {
    let instances: Vec<Value> = open_required_instances();
    for limit in [None, Some(1), Some(2), Some(3), Some(4)] {
        let expected: Vec<(bool, ValidationResult)> =
            outcomes(&open_required(true), &instances, limit);
        let actual: Vec<(bool, ValidationResult)> =
            outcomes(&open_required(false), &instances, limit);
        assert_eq!(expected, actual, "limit {limit:?}");
    }
}

/// `inner` four times under `unevaluatedProperties`: from the third walk of a large object,
/// `properties` looks its names' positions up.
fn four_times_annotated(inner: &str) -> String {
    format!(
        r##"{{"$defs":{{"inner":{}}},"allOf":[{{"$ref":"#/$defs/inner"}},{{"$ref":"#/$defs/inner"}},{{"$ref":"#/$defs/inner"}},{{"$ref":"#/$defs/inner"}}],"unevaluatedProperties":{{"type":"integer"}}}}"##,
        inner.replace(r##""$ref":"#""##, r##""$ref":"#/$defs/inner""##)
    )
}

#[test]
fn properties_with_required_under_unevaluated_properties_gives_the_errors_of_the_keywords_apart() {
    let instances: Vec<Value> = open_required_instances();
    let expected: Vec<(bool, ValidationResult)> = outcomes(
        &four_times_annotated(&open_required(true)),
        &instances,
        None,
    );
    let actual: Vec<(bool, ValidationResult)> = outcomes(
        &four_times_annotated(&open_required(false)),
        &instances,
        None,
    );
    assert_eq!(expected, actual);
}

#[test]
fn properties_with_required_next_to_the_depth_limit_gives_the_errors_of_the_keywords_apart() {
    let instances: Vec<Value> = (DEPTH_LIMIT / 2 - 3..=DEPTH_LIMIT / 2 + 1)
        .chain(DEPTH_LIMIT - 3..=DEPTH_LIMIT + 1)
        .flat_map(|levels| {
            [json!({"b": "yy", "c": ["x"]}), json!({"a": 1, "c": ["x"]})].map(|innermost| {
                (0..levels).fold(innermost, |d, _| json!({"a": 1, "c": [], "d": d}))
            })
        })
        .collect();
    let negated = |inner: String| -> String {
        format!(
            r##"{{"$defs":{{"inner":{}}},"not":{{"$ref":"#/$defs/inner"}}}}"##,
            inner.replace(r##""$ref":"#""##, r##""$ref":"#/$defs/inner""##)
        )
    };
    for wrap in [&negated as &dyn Fn(String) -> String, &|inner| inner] {
        let expected: Vec<(bool, ValidationResult)> =
            outcomes(&wrap(open_required(true)), &instances, None);
        let actual: Vec<(bool, ValidationResult)> =
            outcomes(&wrap(open_required(false)), &instances, None);
        assert_eq!(expected, actual);
    }
}

/// An object schema that lists `a`, a bounded leaf of one to five levels of the depth limit, and
/// requires `z`. In the verdict mode an object without `z` must fail as `{"required":["z"]}`
/// does, whatever `a` holds and however near the limit it sits.
const BOUNDED_MEMBERS: [&str; 6] = [
    r#"{"type":"array"}"#,
    r##"{"$ref":"#/$defs/int"}"##,
    r#"{"items":{"type":"integer"}}"#,
    r##"{"items":{"$ref":"#/$defs/int"}}"##,
    r##"{"$ref":"#/$defs/ints"}"##,
    r##"{"$ref":"#/$defs/unions"}"##,
];

/// `not` of an object schema (see [`BOUNDED_MEMBERS`]), below any number of `next`; with
/// `closing` after its `properties`.
fn not_bounded_member(member: &str, closing: &str) -> String {
    format!(
        r##"{{
            "$defs":{{
                "int":{{"type":"integer"}},
                "ints":{{"items":{{"$ref":"#/$defs/int"}}}},
                "union":{{"anyOf":[{{"type":"integer"}},{{"type":"null"}}]}},
                "unions":{{"items":{{"$ref":"#/$defs/union"}}}},
                "o":{{"required":["z"],"properties":{{"a":{member},"z":{{}}}}{closing}}}
            }},
            "properties":{{"next":{{"$ref":"#"}},"last":{{"not":{{"$ref":"#/$defs/o"}}}}}}
        }}"##
    )
}

/// The same with nothing but `required` in the object schema.
const NOT_REQUIRED: &str = r##"{
    "$defs":{"o":{"required":["z"]}},
    "properties":{"next":{"$ref":"#"},"last":{"not":{"$ref":"#/$defs/o"}}}
}"##;

#[test]
fn missing_name_fails_before_a_reference_leaf_too_deep_for_the_depth_limit() {
    let schema: JsonSchema = schema(
        r##"{"$defs":{"int":{"type":"integer"},"o":{"required":["z"],"properties":{"a":{"items":{"$ref":"#/$defs/int"}},"z":{}}}},"not":{"$ref":"#/$defs/o"}}"##,
    );
    // The root, `not` and the reference take three levels; `required` needs no more.
    let expected: Vec<(bool, bool)> = [vec![(false, false); 2], vec![(true, true); 11]].concat();
    let actual: Vec<(bool, bool)> = (1..=13)
        .map(|limit| {
            let builder: CompiledSchemaBuilder = CompiledSchema::builder().max_depth(Some(limit));
            let (valid, errors): (bool, ValidationResult) =
                built_outcomes(&schema, &builder, &[json!({"a": [1]})]).remove(0);
            (valid, errors.is_ok())
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn missing_name_fails_before_any_bounded_member_next_to_the_default_depth_limit() {
    // Each `next` takes two levels, and `last` starts on either parity.
    let instances: Vec<Value> = (DEPTH_LIMIT / 2 - 6..=DEPTH_LIMIT / 2)
        .flat_map(|levels| {
            [json!({"last": {"a": [1]}}), json!({"last": {"a": ["x"]}})]
                .map(|last| (0..levels).fold(last, |next, _| json!({"next": next})))
        })
        .collect();
    let is_valid = |schema_json: &str| -> Vec<bool> {
        let wrapped: String = format!(r##"{{"$ref":"#/$defs/root","$defs":{{"root":{}}}}}"##, {
            schema_json
                .replace("#/$defs/", "#/$defs/root/$defs/")
                .replace(r##""$ref":"#""##, r##""$ref":"#/$defs/root""##)
        });
        [schema_json, &wrapped]
            .iter()
            .flat_map(|schema_json| outcomes(schema_json, &instances, None))
            .flat_map(|(valid, errors)| [valid, errors.is_ok()])
            .collect()
    };
    let expected: Vec<bool> = is_valid(NOT_REQUIRED);
    assert!(
        expected.contains(&true) && expected.contains(&false),
        "the deepest instances pass the depth limit"
    );
    for member in BOUNDED_MEMBERS {
        for closing in ["", r#","additionalProperties":false"#] {
            let actual: Vec<bool> = is_valid(&not_bounded_member(member, closing));
            assert_eq!(expected, actual, "{member}{closing}");
        }
    }
}

#[test]
fn members_decided_in_bounded_time_are_short_and_read_their_text_once_at_most() {
    let exact: bool = cfg!(feature = "arbitrary-precision");
    let cases: Vec<(&str, Value, bool)> = vec![
        (r#"{"type":"string"}"#, json!("x"), true),
        (r#"{"type":"string"}"#, json!("x".repeat(64)), true),
        (r#"{"type":"string"}"#, json!("x".repeat(65)), false),
        (r#"{"type":"integer"}"#, json!(1), !exact),
        (r#"{"type":"number"}"#, json!(1), true),
        (r#"{"minLength":1,"maxLength":9}"#, json!("x"), true),
        (r#"{"minimum":1}"#, json!(1), !exact),
        (r#"{"enum":["a","b"]}"#, json!("a"), true),
        (r#"{"enum":["a",{}]}"#, json!("a"), false),
        (r#"{"const":1}"#, json!(1), false),
        (r#"{"const":"a"}"#, json!("a"), true),
        (r#"{"const":"a"}"#, json!("a".repeat(65)), false),
        (r#"{"pattern":"^a"}"#, json!("a"), true),
        (r#"{"pattern":"^a"}"#, json!("a".repeat(65)), false),
        (r#"{"pattern":"^(a)\\1"}"#, json!("aa"), false),
        (r#"{"uniqueItems":true}"#, json!([1]), false),
        (
            r#"{"minItems":1,"items":{"type":"string"}}"#,
            json!(["a"]),
            true,
        ),
        (
            r#"{"items":{"type":"string"}}"#,
            json!(vec!["a"; 65]),
            false,
        ),
        (r#"{"items":{"maxLength":3}}"#, json!(["a"]), false),
        (
            r#"{"items":{"items":{"type":"string"}}}"#,
            json!([["a"]]),
            false,
        ),
        (r#"{"properties":{"a":{}}}"#, json!({}), false),
        (
            r#"{"oneOf":[{"type":"null"},{"type":"object"}]}"#,
            json!({}),
            true,
        ),
        (
            r#"{"anyOf":[{"type":"null"},{"minLength":1}]}"#,
            json!("a"),
            false,
        ),
    ];
    let expected: Vec<(&str, bool)> = cases.iter().map(|case| (case.0, case.2)).collect();
    let actual: Vec<(&str, bool)> = cases
        .iter()
        .map(|(schema_json, value, _)| {
            let compiled: CompiledSchema = compile(&schema(schema_json));
            (
                *schema_json,
                compiled.takes_bounded_time(compiled.root, value),
            )
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn only_type_is_set_when_type_is_the_only_keyword() {
    let only_type = |schema_json: &str| -> bool {
        let compiled: CompiledSchema = compile(&schema(schema_json));
        compiled.nodes.iter().any(|node| node.only_type.is_some())
    };
    let expected: Vec<bool> = vec![true, true, false, false, false];
    let actual: Vec<bool> = [
        r#"{"type":"integer"}"#,
        r#"{"type":["string","null"],"title":"t"}"#,
        r#"{"type":"integer","minimum":1}"#,
        "{}",
        r#"{"properties":{"a":false}}"#,
    ]
    .into_iter()
    .map(only_type)
    .collect();
    assert_eq!(expected, actual);
}

/// [`NOT_CLOSED_DEEP`] with a required name: its absence fails the inner schema before `a` is
/// evaluated.
const NOT_CLOSED_REQUIRED_DEEP: &str = r##"{"$defs":{"deep":{"items":{"$ref":"#/$defs/deep"}}},"not":{"required":["c"],"properties":{"a":{"$ref":"#/$defs/deep"},"b":{},"c":{}},"additionalProperties":false}}"##;

#[test]
fn closed_properties_missing_name_fails_before_deep_member() {
    let schema: JsonSchema = schema(NOT_CLOSED_REQUIRED_DEEP);
    let deep: Value = nested_arrays(DEPTH_LIMIT);
    let compiled: CompiledSchema = compile(&schema);
    let expected: Vec<bool> = vec![true, false];
    let actual: Vec<bool> = [json!({"a": deep, "b": 1}), json!({"a": deep, "c": 1})]
        .iter()
        .map(|instance| compiled.is_valid(instance))
        .collect();
    assert_eq!(expected, actual);
}

/// How many strings the format `counted` checks in `schema_json` on `instance`, with the outcome:
/// for `is_valid`, `validate`, `validate` under `max_errors` 1, and the first item of
/// `iter_errors`.
fn counted_checks(schema_json: &str, instance: &Value) -> Vec<(bool, usize)> {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .format_mode(FormatMode::Assertion)
        .build();
    let schema: JsonSchema = schema_with(schema_json, &settings);
    let registry: Registry = Registry::new(&schema).expect("registry");
    let checks: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let build = |limit: Option<usize>| -> CompiledSchema {
        let counter: Arc<AtomicUsize> = Arc::clone(&checks);
        CompiledSchema::builder()
            .format("counted", move |_: &str| {
                counter.fetch_add(1, Ordering::Relaxed);
                true
            })
            .max_errors(limit.and_then(NonZeroUsize::new))
            .build(&registry)
            .expect("compile")
    };
    let compiled: CompiledSchema = build(None);
    let limited: CompiledSchema = build(Some(1));
    let modes: [&dyn Fn() -> bool; 4] = [
        &|| compiled.is_valid(instance),
        &|| compiled.validate(instance).is_ok(),
        &|| limited.validate(instance).is_ok(),
        &|| compiled.iter_errors(instance).next().is_none(),
    ];
    modes
        .iter()
        .map(|mode| {
            checks.store(0, Ordering::Relaxed);
            (mode(), checks.load(Ordering::Relaxed))
        })
        .collect()
}

/// A union of two objects told apart by the name each requires, whose `child` is the union
/// again. `child` sorts before both names, so a walk meets it first. `closing` follows each
/// `properties`.
fn recursive_union(union: &str, closing: &str) -> String {
    let branch = |name: &str| -> String {
        format!(
            r##"{{"required":["{name}"],"properties":{{"child":{{"$ref":"#"}},"{name}":{{"format":"counted"}}}}{closing}}}"##
        )
    };
    format!(
        r#"{{"{union}":[{},{}]}}"#,
        branch("kind_a"),
        branch("kind_b")
    )
}

/// Closes an object for [`recursive_union`].
const CLOSING: &str = r#","additionalProperties":false"#;

/// `levels` objects, each the `child` of the one around it, all of the union's second kind.
fn nested_kind_b(levels: usize) -> Value {
    (1..levels).fold(
        json!({"kind_b": ""}),
        |child, _| json!({"child": child, "kind_b": ""}),
    )
}

#[test]
fn recursive_any_of_closed_objects_evaluates_each_level_once() {
    let expected: Vec<(bool, usize)> = vec![(true, 12); 4];
    let actual: Vec<(bool, usize)> =
        counted_checks(&recursive_union("anyOf", CLOSING), &nested_kind_b(12));
    assert_eq!(expected, actual);
}

#[test]
fn recursive_one_of_closed_objects_evaluates_each_level_once() {
    let expected: Vec<(bool, usize)> = vec![(true, 12); 4];
    let actual: Vec<(bool, usize)> =
        counted_checks(&recursive_union("oneOf", CLOSING), &nested_kind_b(12));
    assert_eq!(expected, actual);
}

#[test]
fn recursive_unions_of_open_objects_evaluate_each_level_once() {
    let expected: Vec<Vec<(bool, usize)>> = vec![vec![(true, 12); 4]; 2];
    let actual: Vec<Vec<(bool, usize)>> = ["anyOf", "oneOf"]
        .iter()
        .map(|union| counted_checks(&recursive_union(union, ""), &nested_kind_b(12)))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn recursive_union_of_large_open_objects_evaluates_each_level_once() {
    let pad = |mut level: Value| -> Value {
        for i in 0..20 {
            level[format!("other{i}")] = json!(i);
        }
        level
    };
    let instance: Value = (1..12).fold(pad(json!({"kind_b": ""})), |child, _| {
        pad(json!({"child": child, "kind_b": ""}))
    });
    let expected: Vec<(bool, usize)> = vec![(true, 12); 4];
    let actual: Vec<(bool, usize)> = counted_checks(&recursive_union("anyOf", ""), &instance);
    assert_eq!(expected, actual);
}

#[test]
fn open_properties_missing_name_fails_before_a_member_except_to_collect_all_errors() {
    let schema_json: &str = r#"{"required":["id"],"properties":{"data":{"items":{"properties":{"x":{"format":"counted"}}}},"id":{},"k":{"type":"integer"}}}"#;
    let instance: Value = json!({"data": vec![json!({"x": ""}); 50], "k": 1});
    let expected: Vec<(bool, usize)> = vec![(false, 0), (false, 50), (false, 0), (false, 0)];
    let actual: Vec<(bool, usize)> = counted_checks(schema_json, &instance);
    assert_eq!(expected, actual);
}

#[test]
fn missing_name_fails_before_the_third_annotated_walk_of_a_large_object_in_verdict_mode() {
    let schema_json: &str = r#"{"allOf":[{"properties":{"a":{}}},{"properties":{"b":{}}},{"required":["id"],"properties":{"data":{"format":"counted"},"id":{}}}],"unevaluatedProperties":true}"#;
    let mut instance: Value = json!({"data": ""});
    for i in 0..100 {
        instance[format!("other{i}")] = json!(i);
    }
    let expected: Option<(bool, usize)> = Some((false, 0));
    let actual: Option<(bool, usize)> = counted_checks(schema_json, &instance).into_iter().next();
    assert_eq!(expected, actual);
}

#[test]
fn closed_properties_missing_name_fails_before_objects_of_a_member_except_to_collect_all_errors() {
    let schema_json: &str = r#"{"required":["id"],"properties":{"data":{"items":{"properties":{"x":{"format":"counted"}}}},"id":{},"k":{"type":"integer"}},"additionalProperties":false}"#;
    let instance: Value = json!({"data": vec![json!({"x": ""}); 50], "k": 1});
    let expected: Vec<(bool, usize)> = vec![(false, 0), (false, 50), (false, 0), (false, 0)];
    let actual: Vec<(bool, usize)> = counted_checks(schema_json, &instance);
    assert_eq!(expected, actual);
}

#[test]
fn closed_properties_missing_name_fails_before_leaf_items_of_a_member_in_verdict_mode() {
    let schema_json: &str = r#"{"required":["id"],"properties":{"data":{"items":{"format":"counted"}},"id":{},"k":{"type":"integer"}},"additionalProperties":false}"#;
    let instance: Value = json!({"data": vec![""; 50], "k": 1});
    let expected: Option<(bool, usize)> = Some((false, 0));
    let actual: Option<(bool, usize)> = counted_checks(schema_json, &instance).into_iter().next();
    assert_eq!(expected, actual);
}

#[test]
fn required_name_the_closed_list_lacks_is_missing_and_unknown() {
    let schema: JsonSchema =
        schema(r#"{"required":["q"],"properties":{"a":{}},"additionalProperties":false}"#);
    let compiled: CompiledSchema = compile(&schema);
    let expected: Vec<bool> = vec![false, false, false];
    let actual: Vec<bool> = [json!({"a": 1}), json!({"q": 1}), json!({})]
        .iter()
        .map(|instance| compiled.is_valid(instance))
        .collect();
    assert_eq!(expected, actual);
}

// --- minProperties / maxProperties ---

#[test]
fn min_properties_rejects_too_few() {
    let schema: JsonSchema = schema(r#"{"minProperties":2}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::TooFewProperties {
            min_properties: 2,
            actual_count: 1,
        },
        root(),
        kl("/minProperties"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn min_properties_accepts_exact_count() {
    let schema: JsonSchema = schema(r#"{"minProperties":2}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1, "b": 2}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn min_properties_zero_accepts_empty_object() {
    let schema: JsonSchema = schema(r#"{"minProperties":0}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn max_properties_rejects_too_many() {
    let schema: JsonSchema = schema(r#"{"maxProperties":1}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1, "b": 2}));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::TooManyProperties {
            max_properties: 1,
            actual_count: 2,
        },
        root(),
        kl("/maxProperties"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn max_properties_accepts_exact_count() {
    let schema: JsonSchema = schema(r#"{"maxProperties":1}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn min_max_properties_ignore_non_object() {
    let schema: JsonSchema = schema(r#"{"minProperties":2,"maxProperties":0}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

// --- $dynamicRef / $dynamicAnchor ---

const STRICT_TREE: &str = r##"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "https://example.com/strict-tree",
  "$dynamicAnchor": "node",
  "$ref": "tree",
  "unevaluatedProperties": false,
  "$defs": {
    "tree": {
      "$id": "https://example.com/tree",
      "$dynamicAnchor": "node",
      "type": "object",
      "properties": {
        "data": true,
        "children": {"type": "array", "items": {"$dynamicRef": "#node"}}
      }
    }
  }
}"##;

const GENERIC_TREE: &str = r##"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "https://example.com/tree",
  "$dynamicAnchor": "node",
  "type": "object",
  "properties": {
    "data": true,
    "children": {"type": "array", "items": {"$dynamicRef": "#node"}}
  }
}"##;

#[test]
fn dynamic_ref_strict_tree_accepts_known_members() {
    let schema: JsonSchema = schema(STRICT_TREE);
    let instance: Value = json!({"children": [{"data": 1, "children": [{"data": 2}]}], "data": 0});
    let actual: ValidationResult = validate_usable(&schema, &instance);
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

/// The nested node resolves `$dynamicRef` to the strict tree (the outermost `node` anchor), so
/// its misspelled member is unevaluated; `children` then fails, so the root's `$ref` drops its
/// annotations and `children` is unevaluated at the root too.
#[test]
fn dynamic_ref_strict_tree_rejects_nested_unknown_member() {
    let schema: JsonSchema = schema(STRICT_TREE);
    let instance: Value = json!({"children": [{"daat": 1}]});
    let actual: ValidationResult = validate_usable(&schema, &instance);
    let expected: ValidationResult = Err(vec![
        unevaluated(
            "/children/0/daat",
            "/$ref/properties/children/items/$dynamicRef/unevaluatedProperties",
            "daat",
        )
        .with_absolute_keyword_location("https://example.com/strict-tree#/unevaluatedProperties"),
        unevaluated("/children", "/unevaluatedProperties", "children"),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn dynamic_ref_generic_tree_accepts_nested_unknown_member() {
    let schema: JsonSchema = schema(GENERIC_TREE);
    let instance: Value = json!({"children": [{"daat": 1}]});
    let actual: ValidationResult = validate_usable(&schema, &instance);
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn dynamic_ref_generic_tree_rejects_non_object_node() {
    let schema: JsonSchema = schema(GENERIC_TREE);
    let instance: Value = json!({"children": [{"children": [5]}]});
    let actual: ValidationResult = validate_usable(&schema, &instance);
    let expected: ValidationResult = Err(vec![
        ValidationError::new(
            ValidationErrorKind::ExpectedObject {
                got: "number".to_string(),
            },
            ptr("/children/0/children/0"),
            kl("/properties/children/items/$dynamicRef/properties/children/items/$dynamicRef/type"),
        )
        .with_absolute_keyword_location("https://example.com/tree#/type"),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn dynamic_ref_to_json_pointer_acts_like_ref() {
    let schema: JsonSchema = schema(
        r##"{"$defs":{"int":{"type":"integer"}},"properties":{"a":{"$dynamicRef":"#/$defs/int"}}}"##,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": "x"}));
    let expected: ValidationResult = Err(vec![expected_integer(
        "/a",
        "/properties/a/$dynamicRef/type",
        "string",
    )]);
    assert_eq!(expected, actual);
}

/// The initial target declares `$anchor`, not `$dynamicAnchor`, so the outer resource's
/// `$dynamicAnchor` of the same name is not consulted: the reference stays static.
#[test]
fn dynamic_ref_to_plain_anchor_acts_like_ref() {
    let schema: JsonSchema = schema(
        r##"{
  "$id": "https://example.com/outer",
  "$dynamicAnchor": "n",
  "type": "string",
  "properties": {"a": {"$ref": "inner"}},
  "$defs": {
    "inner": {
      "$id": "https://example.com/inner",
      "$defs": {"int": {"$anchor": "n", "type": "integer"}},
      "$dynamicRef": "#n"
    }
  }
}"##,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": "x"}));
    let expected: ValidationResult = Err(vec![
        expected_string("", "/type", "object"),
        expected_integer("/a", "/properties/a/$ref/$dynamicRef/type", "string")
            .with_absolute_keyword_location("https://example.com/inner#/$defs/int/type"),
    ]);
    assert_eq!(expected, actual);
}

// --- $recursiveRef / $recursiveAnchor (2019-09) ---

const RECURSIVE_STRICT_TREE: &str = r##"{
  "$schema": "https://json-schema.org/draft/2019-09/schema",
  "$id": "https://example.com/strict-tree",
  "$recursiveAnchor": true,
  "$ref": "tree",
  "unevaluatedProperties": false,
  "$defs": {
    "tree": {
      "$id": "https://example.com/tree",
      "$recursiveAnchor": true,
      "type": "object",
      "properties": {
        "data": true,
        "children": {"type": "array", "items": {"$recursiveRef": "#"}}
      }
    }
  }
}"##;

const RECURSIVE_STRICT_TREE_UNANCHORED: &str = r##"{
  "$schema": "https://json-schema.org/draft/2019-09/schema",
  "$id": "https://example.com/strict-tree",
  "$recursiveAnchor": true,
  "$ref": "tree",
  "unevaluatedProperties": false,
  "$defs": {
    "tree": {
      "$id": "https://example.com/tree",
      "type": "object",
      "properties": {
        "data": true,
        "children": {"type": "array", "items": {"$recursiveRef": "#"}}
      }
    }
  }
}"##;

#[test]
fn recursive_ref_strict_tree_accepts_known_members() {
    let schema: JsonSchema = schema(RECURSIVE_STRICT_TREE);
    let instance: Value = json!({"children": [{"data": 1}]});
    let actual: ValidationResult = validate_usable(&schema, &instance);
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn recursive_ref_strict_tree_rejects_nested_unknown_member() {
    let schema: JsonSchema = schema(RECURSIVE_STRICT_TREE);
    let instance: Value = json!({"children": [{"daat": 1}]});
    let actual: ValidationResult = validate_usable(&schema, &instance);
    let expected: ValidationResult = Err(vec![
        unevaluated(
            "/children/0/daat",
            "/$ref/properties/children/items/$recursiveRef/unevaluatedProperties",
            "daat",
        )
        .with_absolute_keyword_location("https://example.com/strict-tree#/unevaluatedProperties"),
        unevaluated("/children", "/unevaluatedProperties", "children"),
    ]);
    assert_eq!(expected, actual);
}

/// Without `$recursiveAnchor` on the target, `$recursiveRef` is a plain `$ref` to the generic
/// tree, so nested nodes are not strict.
#[test]
fn recursive_ref_without_anchor_acts_like_ref() {
    let schema: JsonSchema = schema(RECURSIVE_STRICT_TREE_UNANCHORED);
    let instance: Value = json!({"children": [{"daat": 1}]});
    let actual: ValidationResult = validate_usable(&schema, &instance);
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

// --- $recursiveRef / $recursiveAnchor are unknown keywords outside 2019-09 ---

/// A `$recursiveRef` to the document root, beside an integer property.
const RECURSIVE_REF_TO_ROOT: &str = r##"{
  "type": "object",
  "properties": {"v": {"type": "integer"}, "y": {"$recursiveRef": "#"}}
}"##;

/// A `$recursiveRef` to a `definitions` entry.
const RECURSIVE_REF_TO_DEFINITION: &str = r##"{
  "definitions": {"A": {"type": "string"}},
  "properties": {"x": {"$recursiveRef": "#/definitions/A"}}
}"##;

/// A `$recursiveRef` to a `$defs` entry.
const RECURSIVE_REF_TO_DEFS: &str = r##"{
  "$defs": {"A": {"type": "string"}},
  "properties": {"x": {"$recursiveRef": "#/$defs/A"}}
}"##;

/// Whether `instance` is valid against `json`, parsed as `version` when it has no `$schema`.
fn valid_in(json: &str, version: SpecVersion, instance: &Value) -> bool {
    compile(&schema_in(json, version)).is_valid(instance)
}

/// Whether `json`, parsed as `version` when it has no `$schema`, parses, builds a registry and
/// compiles.
fn usable_in(json: &str, version: SpecVersion) -> bool {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .default_spec_version(version)
        .build();
    Schema::new_from_str(json, &settings).is_ok_and(|schema: Schema| {
        Registry::new(&schema)
            .is_ok_and(|registry: Registry<'_>| CompiledSchema::new(&registry).is_ok())
    })
}

#[test]
fn recursive_ref_to_root_applies_in_2019_09() {
    let expected: bool = false;
    let actual: bool = valid_in(
        RECURSIVE_REF_TO_ROOT,
        SpecVersion::Draft201909,
        &json!({"y": {"v": "x"}}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn recursive_ref_to_root_is_ignored_in_2020_12() {
    let expected: bool = true;
    let actual: bool = valid_in(
        RECURSIVE_REF_TO_ROOT,
        SpecVersion::Draft202012,
        &json!({"y": {"v": "x"}}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn recursive_ref_is_ignored_without_schema_or_settings() {
    let schema: JsonSchema = schema(RECURSIVE_REF_TO_ROOT);
    let actual: ValidationResult = validate_usable(&schema, &json!({"y": {"v": "x"}}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn recursive_ref_to_root_is_ignored_in_draft7() {
    let expected: bool = true;
    let actual: bool = valid_in(
        RECURSIVE_REF_TO_ROOT,
        SpecVersion::Draft07,
        &json!({"y": {"v": "x"}}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn recursive_ref_to_definition_applies_in_2019_09() {
    let expected: bool = false;
    let actual: bool = valid_in(
        RECURSIVE_REF_TO_DEFINITION,
        SpecVersion::Draft201909,
        &json!({"x": 1}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn recursive_ref_to_definition_is_ignored_in_2020_12() {
    let expected: bool = true;
    let actual: bool = valid_in(
        RECURSIVE_REF_TO_DEFINITION,
        SpecVersion::Draft202012,
        &json!({"x": 1}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn recursive_ref_to_defs_applies_in_2019_09() {
    let expected: bool = false;
    let actual: bool = valid_in(
        RECURSIVE_REF_TO_DEFS,
        SpecVersion::Draft201909,
        &json!({"x": 1}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn recursive_ref_to_defs_is_ignored_in_2020_12() {
    let expected: bool = true;
    let actual: bool = valid_in(
        RECURSIVE_REF_TO_DEFS,
        SpecVersion::Draft202012,
        &json!({"x": 1}),
    );
    assert_eq!(expected, actual);
}

/// The strict tree of 2019-09 read as 2020-12: `$recursiveAnchor` does not extend the dynamic
/// scope and `$recursiveRef` does not apply, so a nested node is unconstrained.
#[test]
fn recursive_anchor_and_ref_across_resources_are_ignored_in_2020_12() {
    let json: String = RECURSIVE_STRICT_TREE.replace(
        "https://json-schema.org/draft/2019-09/schema",
        "https://json-schema.org/draft/2020-12/schema",
    );
    let schema: JsonSchema = schema(&json);
    let instance: Value = json!({"children": [{"daat": 1, "children": 5}]});
    let actual: ValidationResult = validate_usable(&schema, &instance);
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

/// A `$recursiveRef` that resolves to nothing is an error where it is a keyword.
#[test]
fn dangling_recursive_ref_is_unusable_in_2019_09() {
    let expected: bool = false;
    let actual: bool = usable_in(
        r##"{"properties": {"x": {"$recursiveRef": "#/$defs/missing"}}}"##,
        SpecVersion::Draft201909,
    );
    assert_eq!(expected, actual);
}

/// A `$recursiveRef` that resolves to nothing is an unknown keyword's value in 2020-12.
#[test]
fn dangling_recursive_ref_is_usable_in_2020_12() {
    let expected: bool = true;
    let actual: bool = usable_in(
        r##"{"properties": {"x": {"$recursiveRef": "#/$defs/missing"}}}"##,
        SpecVersion::Draft202012,
    );
    assert_eq!(expected, actual);
}

#[test]
fn non_string_recursive_ref_is_unusable_in_2019_09() {
    let expected: bool = false;
    let actual: bool = usable_in(
        r#"{"properties": {"x": {"$recursiveRef": 5}}}"#,
        SpecVersion::Draft201909,
    );
    assert_eq!(expected, actual);
}

#[test]
fn non_string_recursive_ref_is_usable_in_2020_12() {
    let expected: bool = true;
    let actual: bool = usable_in(
        r#"{"properties": {"x": {"$recursiveRef": 5}}}"#,
        SpecVersion::Draft202012,
    );
    assert_eq!(expected, actual);
}

/// A 2019-09 resource embedded in a 2020-12 document keeps its `$recursiveRef`.
#[test]
fn recursive_ref_applies_in_2019_09_resource_embedded_in_2020_12() {
    let json: &str = r##"{
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "$ref": "https://example.com/old",
      "$defs": {
        "old": {
          "$schema": "https://json-schema.org/draft/2019-09/schema",
          "$id": "https://example.com/old",
          "$defs": {"A": {"type": "string"}},
          "properties": {"x": {"$recursiveRef": "#/$defs/A"}}
        }
      }
    }"##;
    let expected: bool = false;
    let actual: bool = valid_in(json, SpecVersion::Draft202012, &json!({"x": 1}));
    assert_eq!(expected, actual);
}

/// A 2020-12 resource embedded in a 2019-09 document ignores its `$recursiveRef`.
#[test]
fn recursive_ref_is_ignored_in_2020_12_resource_embedded_in_2019_09() {
    let json: &str = r##"{
      "$schema": "https://json-schema.org/draft/2019-09/schema",
      "$ref": "https://example.com/new",
      "$defs": {
        "new": {
          "$schema": "https://json-schema.org/draft/2020-12/schema",
          "$id": "https://example.com/new",
          "$defs": {"A": {"type": "string"}},
          "properties": {"x": {"$recursiveRef": "#/$defs/A"}}
        }
      }
    }"##;
    let expected: bool = true;
    let actual: bool = valid_in(json, SpecVersion::Draft201909, &json!({"x": 1}));
    assert_eq!(expected, actual);
}

// --- $recursiveAnchor counts only in a 2019-09 resource ---

const SCHEMA_2019_09_URI: &str = "https://json-schema.org/draft/2019-09/schema";
const SCHEMA_2020_12_URI: &str = "https://json-schema.org/draft/2020-12/schema";

/// A 2019-09 root with `"$recursiveAnchor": true` that requires `r`, whose `next` is a
/// `$recursiveRef` to a resource of `target_schema` with `"$recursiveAnchor": true` and no
/// constraint. The reference is dynamic (to the root) only where the target's draft defines
/// `$recursiveAnchor`.
fn recursive_ref_to_resource_of(target_schema: &str) -> String {
    format!(
        r#"{{
          "$schema": "{SCHEMA_2019_09_URI}",
          "$id": "https://example.com/root",
          "$recursiveAnchor": true,
          "required": ["r"],
          "properties": {{"next": {{"$recursiveRef": "new"}}}},
          "$defs": {{"new": {{
            "$schema": "{target_schema}",
            "$id": "https://example.com/new",
            "$recursiveAnchor": true
          }}}}
        }}"#
    )
}

/// A root of `root_schema` with `"$recursiveAnchor": true` that requires `r`, whose `inner` is a
/// 2019-09 resource with `"$recursiveAnchor": true` and a `$recursiveRef: "#"` at `next`. The
/// reference reaches the root only where the root's draft defines `$recursiveAnchor`; otherwise
/// the outermost anchored resource is `inner`, which requires nothing.
fn recursive_ref_inside_root_of(root_schema: &str) -> String {
    format!(
        r##"{{
          "$schema": "{root_schema}",
          "$id": "https://example.com/root",
          "$recursiveAnchor": true,
          "required": ["r"],
          "properties": {{"inner": {{"$ref": "inner"}}}},
          "$defs": {{"inner": {{
            "$schema": "{SCHEMA_2019_09_URI}",
            "$id": "https://example.com/inner",
            "$recursiveAnchor": true,
            "properties": {{"next": {{"$recursiveRef": "#"}}}}
          }}}}
        }}"##
    )
}

#[test]
fn recursive_ref_to_2019_09_anchored_target_is_dynamic() {
    let expected: bool = false;
    let actual: bool = compile(&schema(&recursive_ref_to_resource_of(SCHEMA_2019_09_URI)))
        .is_valid(&json!({"r": 1, "next": {}}));
    assert_eq!(expected, actual);
}

/// `$recursiveAnchor` is an unknown keyword in the 2020-12 target, so the reference is static.
#[test]
fn recursive_ref_to_2020_12_target_with_recursive_anchor_is_static() {
    let expected: bool = true;
    let actual: bool = compile(&schema(&recursive_ref_to_resource_of(SCHEMA_2020_12_URI)))
        .is_valid(&json!({"r": 1, "next": {}}));
    assert_eq!(expected, actual);
}

/// `$recursiveAnchor` is an unknown keyword in draft 7 too.
#[test]
fn recursive_ref_to_draft7_target_with_recursive_anchor_is_static() {
    let expected: bool = true;
    let actual: bool = compile(&schema(&recursive_ref_to_resource_of(
        "http://json-schema.org/draft-07/schema#",
    )))
    .is_valid(&json!({"r": 1, "next": {}}));
    assert_eq!(expected, actual);
}

#[test]
fn recursive_ref_reaches_an_anchored_2019_09_root() {
    let expected: bool = false;
    let actual: bool = compile(&schema(&recursive_ref_inside_root_of(SCHEMA_2019_09_URI)))
        .is_valid(&json!({"r": 1, "inner": {"next": {}}}));
    assert_eq!(expected, actual);
}

/// The 2020-12 root's `$recursiveAnchor` is an unknown keyword, so it does not extend the
/// dynamic scope: the reference stays at `inner`.
#[test]
fn recursive_ref_skips_a_2020_12_root_with_recursive_anchor() {
    let expected: bool = true;
    let actual: bool = compile(&schema(&recursive_ref_inside_root_of(SCHEMA_2020_12_URI)))
        .is_valid(&json!({"r": 1, "inner": {"next": {}}}));
    assert_eq!(expected, actual);
}

// --- unevaluatedProperties ---

#[test]
fn unevaluated_properties_false_rejects_unknown_member() {
    let schema: JsonSchema = schema(r#"{"properties":{"a":{}},"unevaluatedProperties":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1, "b": 2}));
    let expected: ValidationResult = Err(vec![unevaluated("/b", "/unevaluatedProperties", "b")]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_false_accepts_known_member() {
    let schema: JsonSchema = schema(r#"{"properties":{"a":{}},"unevaluatedProperties":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_schema_rejects_bad_member() {
    let schema: JsonSchema = schema(r#"{"unevaluatedProperties":{"type":"integer"}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": "x"}));
    let expected: ValidationResult = Err(vec![expected_integer(
        "/a",
        "/unevaluatedProperties/type",
        "string",
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_schema_accepts_good_member() {
    let schema: JsonSchema = schema(r#"{"unevaluatedProperties":{"type":"integer"}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_sees_through_all_of() {
    let schema: JsonSchema =
        schema(r#"{"allOf":[{"properties":{"a":{}}}],"unevaluatedProperties":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1, "b": 1}));
    let expected: ValidationResult = Err(vec![unevaluated("/b", "/unevaluatedProperties", "b")]);
    assert_eq!(expected, actual);
}

const UNEVALUATED_ANY_OF: &str = r#"{
  "anyOf": [{"properties": {"a": {"type": "integer"}}}, {"properties": {"b": {}}}],
  "unevaluatedProperties": false
}"#;

#[test]
fn unevaluated_properties_sees_every_passing_any_of_branch() {
    let schema: JsonSchema = schema(UNEVALUATED_ANY_OF);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1, "b": 1}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_ignores_failing_any_of_branch() {
    let schema: JsonSchema = schema(UNEVALUATED_ANY_OF);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": "x", "b": 1}));
    let expected: ValidationResult = Err(vec![unevaluated("/a", "/unevaluatedProperties", "a")]);
    assert_eq!(expected, actual);
}

const UNEVALUATED_ONE_OF: &str = r#"{
  "oneOf": [
    {"properties": {"a": {}}, "required": ["a"]},
    {"properties": {"b": {}}, "required": ["b"]}
  ],
  "unevaluatedProperties": false
}"#;

#[test]
fn unevaluated_properties_sees_through_one_of() {
    let schema: JsonSchema = schema(UNEVALUATED_ONE_OF);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_rejects_member_outside_one_of_match() {
    let schema: JsonSchema = schema(UNEVALUATED_ONE_OF);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1, "c": 1}));
    let expected: ValidationResult = Err(vec![unevaluated("/c", "/unevaluatedProperties", "c")]);
    assert_eq!(expected, actual);
}

const UNEVALUATED_IF: &str = r#"{
  "if": {"properties": {"kind": {"const": "x"}}, "required": ["kind"]},
  "then": {"properties": {"x": {}}},
  "else": {"properties": {"y": {}}},
  "unevaluatedProperties": false
}"#;

#[test]
fn unevaluated_properties_sees_through_if_and_then() {
    let schema: JsonSchema = schema(UNEVALUATED_IF);
    let actual: ValidationResult = validate_usable(&schema, &json!({"kind": "x", "x": 1}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_ignores_else_when_if_passes() {
    let schema: JsonSchema = schema(UNEVALUATED_IF);
    let actual: ValidationResult = validate_usable(&schema, &json!({"kind": "x", "y": 1}));
    let expected: ValidationResult = Err(vec![unevaluated("/y", "/unevaluatedProperties", "y")]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_sees_through_else() {
    let schema: JsonSchema = schema(UNEVALUATED_IF);
    let actual: ValidationResult = validate_usable(&schema, &json!({"y": 1}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_ignores_failing_if() {
    let schema: JsonSchema = schema(UNEVALUATED_IF);
    let actual: ValidationResult = validate_usable(&schema, &json!({"kind": "z", "y": 1}));
    let expected: ValidationResult =
        Err(vec![unevaluated("/kind", "/unevaluatedProperties", "kind")]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_sees_through_ref() {
    let schema: JsonSchema = schema(
        r##"{"$defs":{"base":{"properties":{"a":{}}}},"$ref":"#/$defs/base","unevaluatedProperties":false}"##,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1, "b": 1}));
    let expected: ValidationResult = Err(vec![unevaluated("/b", "/unevaluatedProperties", "b")]);
    assert_eq!(expected, actual);
}

const UNEVALUATED_DEPENDENT: &str = r#"{
  "properties": {"a": {}},
  "dependentSchemas": {"a": {"properties": {"b": {}}}},
  "unevaluatedProperties": false
}"#;

#[test]
fn unevaluated_properties_sees_through_dependent_schemas() {
    let schema: JsonSchema = schema(UNEVALUATED_DEPENDENT);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1, "b": 1}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_ignores_untriggered_dependent_schema() {
    let schema: JsonSchema = schema(UNEVALUATED_DEPENDENT);
    let actual: ValidationResult = validate_usable(&schema, &json!({"b": 1}));
    let expected: ValidationResult = Err(vec![unevaluated("/b", "/unevaluatedProperties", "b")]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_does_not_see_through_not() {
    let schema: JsonSchema =
        schema(r#"{"not":{"not":{"properties":{"a":{}}}},"unevaluatedProperties":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Err(vec![unevaluated("/a", "/unevaluatedProperties", "a")]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_sees_pattern_and_additional_properties() {
    let schema: JsonSchema = schema(
        r#"{"patternProperties":{"^p":{}},"additionalProperties":{"type":"integer"},"unevaluatedProperties":false}"#,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!({"other": 1, "pa": "s"}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_nested_reports_each_level() {
    let schema: JsonSchema = schema(
        r#"{
  "properties": {"inner": {"properties": {"x": {}}, "unevaluatedProperties": false}},
  "unevaluatedProperties": false
}"#,
    );
    let actual: ValidationResult =
        validate_usable(&schema, &json!({"inner": {"x": 1, "y": 2}, "z": 3}));
    let expected: ValidationResult = Err(vec![
        unevaluated("/inner/y", "/properties/inner/unevaluatedProperties", "y"),
        unevaluated("/z", "/unevaluatedProperties", "z"),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_inner_does_not_see_outer_siblings() {
    let schema: JsonSchema =
        schema(r#"{"properties":{"a":{}},"allOf":[{"unevaluatedProperties":false}]}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Err(vec![unevaluated(
        "/a",
        "/allOf/0/unevaluatedProperties",
        "a",
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_ignored_in_draft_7() {
    let schema: JsonSchema = schema_in(r#"{"unevaluatedProperties":false}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_applies_in_2019_09() {
    let schema: JsonSchema = schema_in(
        r#"{"unevaluatedProperties":false}"#,
        SpecVersion::Draft201909,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    let expected: ValidationResult = Err(vec![unevaluated("/a", "/unevaluatedProperties", "a")]);
    assert_eq!(expected, actual);
}

// --- unevaluatedItems ---

#[test]
fn unevaluated_items_false_after_prefix_items_rejects_extra() {
    let schema: JsonSchema =
        schema(r#"{"prefixItems":[{"type":"integer"}],"unevaluatedItems":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, 2]));
    let expected: ValidationResult = Err(vec![false_schema("/1", "/unevaluatedItems")]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_items_false_after_prefix_items_accepts_prefix() {
    let schema: JsonSchema =
        schema(r#"{"prefixItems":[{"type":"integer"}],"unevaluatedItems":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_items_false_after_items_accepts_all() {
    let schema: JsonSchema = schema(r#"{"items":{"type":"integer"},"unevaluatedItems":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, 2]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_items_schema_rejects_bad_item() {
    let schema: JsonSchema = schema(r#"{"unevaluatedItems":{"type":"integer"}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, "x"]));
    let expected: ValidationResult = Err(vec![expected_integer(
        "/1",
        "/unevaluatedItems/type",
        "string",
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_items_sees_contains_in_2020_12() {
    let schema: JsonSchema = schema(r#"{"contains":{"type":"string"},"unevaluatedItems":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(["a", "b"]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_items_rejects_non_contained_in_2020_12() {
    let schema: JsonSchema = schema(r#"{"contains":{"type":"string"},"unevaluatedItems":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(["a", 1]));
    let expected: ValidationResult = Err(vec![false_schema("/1", "/unevaluatedItems")]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_items_ignores_contains_in_2019_09() {
    let schema: JsonSchema = schema_in(
        r#"{"contains":{"type":"string"},"unevaluatedItems":false}"#,
        SpecVersion::Draft201909,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!(["a"]));
    let expected: ValidationResult = Err(vec![false_schema("/0", "/unevaluatedItems")]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_items_after_array_items_in_2019_09() {
    let schema: JsonSchema = schema_in(
        r#"{"items":[{"type":"integer"}],"unevaluatedItems":false}"#,
        SpecVersion::Draft201909,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!([1, 2]));
    let expected: ValidationResult = Err(vec![false_schema("/1", "/unevaluatedItems")]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_items_sees_additional_items_in_2019_09() {
    let schema: JsonSchema = schema_in(
        r#"{"items":[{"type":"integer"}],"additionalItems":true,"unevaluatedItems":false}"#,
        SpecVersion::Draft201909,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!([1, 2]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_items_sees_through_all_of() {
    let schema: JsonSchema =
        schema(r#"{"allOf":[{"prefixItems":[true]}],"unevaluatedItems":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!([1, 2]));
    let expected: ValidationResult = Err(vec![false_schema("/1", "/unevaluatedItems")]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_items_ignored_in_draft_7() {
    let schema: JsonSchema = schema_in(r#"{"unevaluatedItems":false}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!([1]));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

// --- format ---

#[test]
fn format_is_annotation_in_2020_12() {
    let schema: JsonSchema = schema(r#"{"format":"date"}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!("nope"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn format_is_annotation_in_2019_09() {
    let schema: JsonSchema = schema_in(r#"{"format":"date"}"#, SpecVersion::Draft201909);
    let actual: ValidationResult = validate_usable(&schema, &json!("nope"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn format_is_asserted_in_draft_7() {
    let schema: JsonSchema = schema_in(r#"{"format":"date"}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!("nope"));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::InvalidFormat {
            format: "date".to_string(),
            value: Value::String("nope".to_string()),
        },
        root(),
        kl("/format"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn format_asserted_in_draft_7_accepts_valid_value() {
    let schema: JsonSchema = schema_in(r#"{"format":"date"}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!("2024-01-31"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn format_assertion_setting_asserts_in_2020_12() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .format_mode(FormatMode::Assertion)
        .build();
    let schema: JsonSchema = schema_with(r#"{"properties":{"d":{"format":"date"}}}"#, &settings);
    let actual: ValidationResult = validate_usable(&schema, &json!({"d": "nope"}));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::InvalidFormat {
            format: "date".to_string(),
            value: Value::String("nope".to_string()),
        },
        ptr("/d"),
        kl("/properties/d/format"),
    )]);
    assert_eq!(expected, actual);
}

/// `{"format":"uri-template"}` verdicts for `instances` in `version`, with `format` asserted.
fn uri_template_verdicts(version: SpecVersion, instances: &[&str]) -> Vec<bool> {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .default_spec_version(version)
        .format_mode(FormatMode::Assertion)
        .build();
    let schema: JsonSchema = schema_with(r#"{"format":"uri-template"}"#, &settings);
    instances
        .iter()
        .map(|instance| validate_usable(&schema, &json!(instance)).is_ok())
        .collect()
}

/// RFC 6570 section 2.1 with Verified Errata 6937, in every draft that defines `uri-template`:
/// `'` is a literal, `<` is not, and `'` is still not a variable-name character.
#[test]
fn uri_template_apostrophe_literal_in_every_draft_defining_it() {
    let instances: [&str; 4] = ["a'b", "{x}'s", "a<b", "{a'b}"];
    let versions: [SpecVersion; 4] = [
        SpecVersion::Draft06,
        SpecVersion::Draft07,
        SpecVersion::Draft201909,
        SpecVersion::Draft202012,
    ];
    let expected: Vec<(SpecVersion, Vec<bool>)> = versions
        .iter()
        .map(|&version| (version, vec![true, true, false, false]))
        .collect();
    let actual: Vec<(SpecVersion, Vec<bool>)> = versions
        .iter()
        .map(|&version| (version, uri_template_verdicts(version, &instances)))
        .collect();
    assert_eq!(expected, actual);
}

/// Draft 4 does not define `uri-template`, so it is an unknown format there and ignored.
#[test]
fn uri_template_is_unknown_format_in_draft_4() {
    let expected: Vec<bool> = vec![true, true];
    let actual: Vec<bool> = uri_template_verdicts(SpecVersion::Draft04, &["a'b", "a<b"]);
    assert_eq!(expected, actual);
}

/// Drafts 6 and 7 assert `format` by default, so `'` is checked without any setting.
#[test]
fn uri_template_apostrophe_literal_asserted_by_default_in_draft_7() {
    let schema: JsonSchema = schema_in(r#"{"format":"uri-template"}"#, SpecVersion::Draft07);
    let actual: (ValidationResult, ValidationResult) = (
        validate_usable(&schema, &json!("a'b")),
        validate_usable(&schema, &json!("a<b")),
    );
    let expected: (ValidationResult, ValidationResult) = (
        Ok(()),
        Err(vec![ValidationError::new(
            ValidationErrorKind::InvalidFormat {
                format: "uri-template".to_string(),
                value: Value::String("a<b".to_string()),
            },
            root(),
            kl("/format"),
        )]),
    );
    assert_eq!(expected, actual);
}

/// `{"format":"idn-hostname"}` verdicts for `instances` in `version`, with `format` asserted.
fn idn_hostname_verdicts(version: SpecVersion, instances: &[&str]) -> Vec<bool> {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .default_spec_version(version)
        .format_mode(FormatMode::Assertion)
        .build();
    let schema: JsonSchema = schema_with(r#"{"format":"idn-hostname"}"#, &settings);
    instances
        .iter()
        .map(|instance| validate_usable(&schema, &json!(instance)).is_ok())
        .collect()
}

/// UTS 46 mapping (fullwidth digits, an ignored zero width space) and the RFC 5893 Bidi rule,
/// in every draft that defines `idn-hostname`.
#[test]
fn idn_hostname_uts46_mapping_and_bidi_rule_in_every_draft_defining_it() {
    let instances: [&str; 4] = [
        "\u{ff11}\u{ff12}\u{ff13}",
        "a\u{200b}b",
        "a\u{5d0}",
        "1.\u{5d0}",
    ];
    let versions: [SpecVersion; 3] = [
        SpecVersion::Draft07,
        SpecVersion::Draft201909,
        SpecVersion::Draft202012,
    ];
    let expected: Vec<(SpecVersion, Vec<bool>)> = versions
        .iter()
        .map(|&version| (version, vec![true, true, false, false]))
        .collect();
    let actual: Vec<(SpecVersion, Vec<bool>)> = versions
        .iter()
        .map(|&version| (version, idn_hostname_verdicts(version, &instances)))
        .collect();
    assert_eq!(expected, actual);
}

/// Drafts 4 and 6 do not define `idn-hostname`, so it is an unknown format there and ignored.
#[test]
fn idn_hostname_is_unknown_format_in_drafts_4_and_6() {
    let instances: [&str; 2] = ["a\u{5d0}", "1.\u{5d0}"];
    let expected: Vec<(SpecVersion, Vec<bool>)> = vec![
        (SpecVersion::Draft04, vec![true, true]),
        (SpecVersion::Draft06, vec![true, true]),
    ];
    let actual: Vec<(SpecVersion, Vec<bool>)> = [SpecVersion::Draft04, SpecVersion::Draft06]
        .iter()
        .map(|&version| (version, idn_hostname_verdicts(version, &instances)))
        .collect();
    assert_eq!(expected, actual);
}

/// Draft 7 asserts `format` by default, so the Bidi rule is checked without any setting.
#[test]
fn idn_hostname_bidi_rule_asserted_by_default_in_draft_7() {
    let schema: JsonSchema = schema_in(r#"{"format":"idn-hostname"}"#, SpecVersion::Draft07);
    let actual: (ValidationResult, ValidationResult) = (
        validate_usable(&schema, &json!("\u{5d0}\u{5d1}")),
        validate_usable(&schema, &json!("a\u{5d0}")),
    );
    let expected: (ValidationResult, ValidationResult) = (
        Ok(()),
        Err(vec![ValidationError::new(
            ValidationErrorKind::InvalidFormat {
                format: "idn-hostname".to_string(),
                value: Value::String("a\u{5d0}".to_string()),
            },
            root(),
            kl("/format"),
        )]),
    );
    assert_eq!(expected, actual);
}

#[test]
fn format_annotation_setting_ignores_in_draft_7() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .default_spec_version(SpecVersion::Draft07)
        .format_mode(FormatMode::Annotation)
        .build();
    let schema: JsonSchema = schema_with(r#"{"format":"date"}"#, &settings);
    let actual: ValidationResult = validate_usable(&schema, &json!("nope"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unknown_format_ignored_when_asserting() {
    let schema: JsonSchema = schema_in(r#"{"format":"no-such-format"}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!("anything"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn format_ignores_non_string_when_asserting() {
    let schema: JsonSchema = schema_in(r#"{"format":"date"}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!(5));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn format_in_raw_subschema_is_asserted_in_draft_7() {
    let schema: JsonSchema =
        schema_in(r#"{"not":{"not":{"format":"ipv4"}}}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!("999.1.1.1"));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::NotSchemaMatched,
        root(),
        kl("/not"),
    )]);
    assert_eq!(expected, actual);
}

/// The drafts, oldest first.
const FORMAT_DRAFTS: [SpecVersion; 5] = [
    SpecVersion::Draft04,
    SpecVersion::Draft06,
    SpecVersion::Draft07,
    SpecVersion::Draft201909,
    SpecVersion::Draft202012,
];

/// Every built-in format: its name, the index in [`FORMAT_DRAFTS`] of the first draft whose
/// specification defines it (each later draft keeps it), a member and a non-member.
const FORMAT_SAMPLES: [(&str, usize, &str, &str); 19] = [
    (
        "date-time",
        0,
        "2024-01-31T08:30:06.25+05:30",
        "2024-01-31T08:30:06",
    ),
    (
        "email",
        0,
        "joe.bloggs@example.com",
        "joe.bloggs.example.com",
    ),
    ("hostname", 0, "www.example.com", "-www.example.com"),
    ("ipv4", 0, "192.168.0.1", "256.256.256.256"),
    ("ipv6", 0, "::ffff:192.168.0.1", "12345::"),
    ("uri", 0, "http://example.com/a?b=c#d", "//example.com/a"),
    ("json-pointer", 1, "/foo/0/a~1b", "foo/0"),
    ("uri-reference", 1, "../a/b?c", "\\\\WINDOWS\\share"),
    (
        "uri-template",
        1,
        "http://example.com/{id}",
        "http://example.com/{id",
    ),
    ("date", 2, "2024-02-29", "2023-02-29"),
    ("time", 2, "08:30:06Z", "08:30:06"),
    (
        "idn-email",
        2,
        "\u{c2e4}\u{b840}@example.com",
        "\u{c2e4}\u{b840}.example.com",
    ),
    (
        "idn-hostname",
        2,
        "\u{c2e4}\u{b840}.\u{d14c}\u{c2a4}\u{d2b8}",
        "a\u{5d0}",
    ),
    ("iri", 2, "http://\u{e9}xample.com/\u{3c0}", "/\u{3c0}"),
    ("iri-reference", 2, "/\u{3c0}?\u{e9}", "\\\\WINDOWS\\\u{e9}"),
    ("regex", 2, "^a+(b|c)$", "^(abc]"),
    ("relative-json-pointer", 2, "1/foo", "/foo"),
    ("duration", 3, "P4DT12H30M5S", "PT"),
    (
        "uuid",
        3,
        "2eb8aa08-aa98-11ea-b4aa-73b441d16380",
        "2eb8aa08aa9811eab4aa73b441d16380",
    ),
];

/// Per draft and format: whether the member and the non-member are valid against
/// `{"format": <name>}`, with `mode` (`None`: the draft's default).
fn format_matrix(mode: Option<FormatMode>) -> Vec<(SpecVersion, &'static str, bool, bool)> {
    let mut verdicts: Vec<(SpecVersion, &'static str, bool, bool)> = Vec::new();
    for version in FORMAT_DRAFTS {
        let settings: JsonSchemaSettings = JsonSchemaSettings {
            format_mode: mode,
            ..JsonSchemaSettings::builder()
                .default_spec_version(version)
                .build()
        };
        for (name, _, member, non_member) in FORMAT_SAMPLES {
            let schema: JsonSchema = schema_with(&json!({ "format": name }).to_string(), &settings);
            verdicts.push((
                version,
                name,
                validate_usable(&schema, &json!(member)).is_ok(),
                validate_usable(&schema, &json!(non_member)).is_ok(),
            ));
        }
    }
    verdicts
}

/// The verdicts [`format_matrix`] should give, where `asserts(draft index, first draft index)`
/// says whether the format is checked.
fn expected_format_matrix(
    asserts: impl Fn(usize, usize) -> bool,
) -> Vec<(SpecVersion, &'static str, bool, bool)> {
    let mut verdicts: Vec<(SpecVersion, &'static str, bool, bool)> = Vec::new();
    for (index, version) in FORMAT_DRAFTS.into_iter().enumerate() {
        for (name, first, _, _) in FORMAT_SAMPLES {
            verdicts.push((version, name, true, !asserts(index, first)));
        }
    }
    verdicts
}

/// Asserted, every format accepts its member everywhere and rejects its non-member in exactly
/// the drafts that define it; in an earlier draft it is an unknown format, which is ignored.
#[test]
fn every_format_asserted_rejects_non_members_only_in_drafts_defining_it() {
    let expected: Vec<(SpecVersion, &str, bool, bool)> =
        expected_format_matrix(|draft, first| draft >= first);
    let actual: Vec<(SpecVersion, &str, bool, bool)> = format_matrix(Some(FormatMode::Assertion));
    assert_eq!(expected, actual);
}

/// As an annotation, no format rejects anything, in any draft.
#[test]
fn every_format_as_annotation_accepts_every_string_in_every_draft() {
    let expected: Vec<(SpecVersion, &str, bool, bool)> = expected_format_matrix(|_, _| false);
    let actual: Vec<(SpecVersion, &str, bool, bool)> = format_matrix(Some(FormatMode::Annotation));
    assert_eq!(expected, actual);
}

/// With no setting, drafts 4, 6 and 7 assert every format they define, and 2019-09 and 2020-12
/// only annotate.
#[test]
fn every_format_follows_each_drafts_default_format_mode() {
    let expected: Vec<(SpecVersion, &str, bool, bool)> =
        expected_format_matrix(|draft, first| draft >= first && draft <= 2);
    let actual: Vec<(SpecVersion, &str, bool, bool)> = format_matrix(None);
    assert_eq!(expected, actual);
}

/// Whether `instance` is valid against `schema`, which names its draft in `$schema`.
fn is_valid_in_its_draft(schema: &Value, instance: &Value) -> bool {
    let schema: JsonSchema = schema_with(&schema.to_string(), &JsonSchemaSettings::default());
    validate_usable(&schema, instance).is_ok()
}

/// Draft 3 checks the formats its text (§5.23) gives a grammar for, by its own names.
#[test]
fn draft_3_checks_its_own_formats() {
    let samples: [(&str, &str, &str); 10] = [
        ("date-time", "2024-01-31T08:30:06Z", "2024-01-31"),
        ("date", "2024-02-29", "2023-02-29"),
        ("time", "08:30:06", "08:30:06Z"),
        ("regex", "^a+(b|c)$", "^(abc]"),
        ("color", "#ff0000", "puce"),
        ("uri", "http://example.com/", "//example.com/a"),
        ("email", "joe@example.com", "joe.example.com"),
        ("ip-address", "192.168.0.1", "256.256.256.256"),
        ("ipv6", "::1", "12345::"),
        ("host-name", "www.example.com", "-www.example.com"),
    ];
    let expected: Vec<(&str, bool, bool)> = samples
        .iter()
        .map(|(name, _, _): &(&str, &str, &str)| (*name, true, false))
        .collect();
    let actual: Vec<(&str, bool, bool)> = samples
        .iter()
        .map(|(name, member, non_member): &(&str, &str, &str)| {
            let schema: Value =
                json!({"$schema": "http://json-schema.org/draft-03/schema#", "format": name});
            (
                *name,
                is_valid_in_its_draft(&schema, &json!(member)),
                is_valid_in_its_draft(&schema, &json!(non_member)),
            )
        })
        .collect();
    assert_eq!(expected, actual);
}

/// `hostname` and `ipv4` are draft 4's names, unknown in draft 3.
#[test]
fn draft_3_does_not_check_draft_4s_names_of_its_formats() {
    let expected: [bool; 2] = [true, true];
    let actual: [bool; 2] = ["hostname", "ipv4"].map(|name| {
        let schema: Value =
            json!({"$schema": "http://json-schema.org/draft-03/schema#", "format": name});
        is_valid_in_its_draft(&schema, &json!("-not a member-"))
    });
    assert_eq!(expected, actual);
}

/// A document that names draft 5 is read by draft 4's keywords: a boolean `exclusiveMinimum`, an
/// array `required`, `id`, and no `const`.
#[test]
fn a_document_naming_draft_5_follows_draft_4s_keywords() {
    let schema: Value = json!({
        "$schema": "http://json-schema.org/draft-05/schema#",
        "required": ["a"],
        "properties": {
            "a": {"minimum": 1, "exclusiveMinimum": true},
            "b": {"const": 1},
            "c": {"$ref": "http://example.com/c", "type": "string"}
        },
        "definitions": {"c": {"id": "http://example.com/c", "type": "integer"}}
    });
    let expected: Vec<bool> = vec![true, false, false, true, true, false];
    let actual: Vec<bool> = [
        json!({"a": 2}),
        json!({"a": 1}),
        json!({}),
        json!({"a": 2, "b": 2}),
        json!({"a": 2, "c": 3}),
        json!({"a": 2, "c": "text"}),
    ]
    .iter()
    .map(|instance: &Value| is_valid_in_its_draft(&schema, instance))
    .collect();
    assert_eq!(expected, actual);
}

/// What draft 5 changed: `1.0` is an integer, and `uriref` is a format. Draft 4 has neither.
#[test]
fn draft_5_takes_integers_by_value_and_has_the_format_uriref() {
    let verdicts = |draft: &str| -> Vec<bool> {
        let uri: String = format!("http://json-schema.org/{draft}/schema#");
        vec![
            is_valid_in_its_draft(&json!({"$schema": uri, "type": "integer"}), &json!(1.0)),
            is_valid_in_its_draft(&json!({"$schema": uri, "type": "integer"}), &json!(1.5)),
            is_valid_in_its_draft(
                &json!({"$schema": uri, "format": "uriref"}),
                &json!("../a?b"),
            ),
            is_valid_in_its_draft(&json!({"$schema": uri, "format": "uriref"}), &json!("a b")),
        ]
    };
    let expected: (Vec<bool>, Vec<bool>) = (
        vec![false, false, true, true],
        vec![true, false, true, false],
    );
    let actual: (Vec<bool>, Vec<bool>) = (verdicts("draft-04"), verdicts("draft-05"));
    assert_eq!(expected, actual);
}

// --- contentEncoding / contentMediaType ---

fn invalid_encoding(value: &str) -> ValidationResult {
    Err(vec![ValidationError::new(
        ValidationErrorKind::InvalidContentEncoding {
            encoding: "base64".to_string(),
            value: value.to_string(),
        },
        root(),
        kl("/contentEncoding"),
    )])
}

fn invalid_media_type(value: &str) -> ValidationResult {
    Err(vec![ValidationError::new(
        ValidationErrorKind::InvalidContentMediaType {
            media_type: "application/json".to_string(),
            value: value.to_string(),
        },
        root(),
        kl("/contentMediaType"),
    )])
}

#[test]
fn content_encoding_is_asserted_in_draft_7() {
    let schema: JsonSchema = schema_in(r#"{"contentEncoding":"base64"}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!("eyJmb28i%iJiYXIifQ=="));
    let expected: ValidationResult = invalid_encoding("eyJmb28i%iJiYXIifQ==");
    assert_eq!(expected, actual);
}

#[test]
fn content_encoding_accepts_base64_in_draft_7() {
    let schema: JsonSchema = schema_in(r#"{"contentEncoding":"base64"}"#, SpecVersion::Draft07);
    let actual: ValidationResult = validate_usable(&schema, &json!("eyJmb28iOiAiYmFyIn0K"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn content_media_type_is_asserted_in_draft_7() {
    let schema: JsonSchema = schema_in(
        r#"{"contentMediaType":"application/json"}"#,
        SpecVersion::Draft07,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!("{:}"));
    let expected: ValidationResult = invalid_media_type("{:}");
    assert_eq!(expected, actual);
}

#[test]
fn content_media_type_accepts_json_in_draft_7() {
    let schema: JsonSchema = schema_in(
        r#"{"contentMediaType":"application/json"}"#,
        SpecVersion::Draft07,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!("{\"foo\": \"bar\"}"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn content_media_type_checks_the_decoded_content_in_draft_7() {
    let schema: JsonSchema = schema_in(
        r#"{"contentEncoding":"base64","contentMediaType":"application/json"}"#,
        SpecVersion::Draft07,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!("ezp9Cg=="));
    let expected: ValidationResult = invalid_media_type("ezp9Cg==");
    assert_eq!(expected, actual);
}

#[test]
fn content_that_does_not_decode_fails_only_its_encoding_in_draft_7() {
    let schema: JsonSchema = schema_in(
        r#"{"contentEncoding":"base64","contentMediaType":"application/json"}"#,
        SpecVersion::Draft07,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!("{}"));
    let expected: ValidationResult = invalid_encoding("{}");
    assert_eq!(expected, actual);
}

#[test]
fn content_keywords_ignore_non_strings_in_draft_7() {
    let schema: JsonSchema = schema_in(
        r#"{"contentEncoding":"base64","contentMediaType":"application/json"}"#,
        SpecVersion::Draft07,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!(100));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn content_media_type_under_an_unknown_encoding_is_an_annotation_in_draft_7() {
    let schema: JsonSchema = schema_in(
        r#"{"contentEncoding":"base32","contentMediaType":"application/json"}"#,
        SpecVersion::Draft07,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!("not json"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn content_keywords_are_annotations_in_2020_12() {
    let schema: JsonSchema =
        schema(r#"{"contentEncoding":"base64","contentMediaType":"application/json"}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!("{:}"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn content_keywords_are_annotations_in_2019_09() {
    let schema: JsonSchema = schema_in(
        r#"{"contentEncoding":"base64","contentMediaType":"application/json"}"#,
        SpecVersion::Draft201909,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!("{:}"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn content_assertion_setting_asserts_in_2020_12() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .content_mode(ContentMode::Assertion)
        .build();
    let schema: JsonSchema = schema_with(r#"{"contentEncoding":"base64"}"#, &settings);
    let actual: ValidationResult = validate_usable(&schema, &json!("%%%%"));
    let expected: ValidationResult = invalid_encoding("%%%%");
    assert_eq!(expected, actual);
}

#[test]
fn content_annotation_setting_ignores_in_draft_7() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .default_spec_version(SpecVersion::Draft07)
        .content_mode(ContentMode::Annotation)
        .build();
    let schema: JsonSchema = schema_with(r#"{"contentEncoding":"base64"}"#, &settings);
    let actual: ValidationResult = validate_usable(&schema, &json!("%%%%"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn content_keywords_are_not_keywords_in_draft_6() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .default_spec_version(SpecVersion::Draft06)
        .content_mode(ContentMode::Assertion)
        .build();
    let schema: JsonSchema = schema_with(r#"{"contentEncoding":"base64"}"#, &settings);
    let actual: ValidationResult = validate_usable(&schema, &json!("%%%%"));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn content_encoding_in_raw_subschema_is_asserted_in_draft_7() {
    let schema: JsonSchema = schema_in(
        r#"{"not":{"not":{"contentEncoding":"base64"}}}"#,
        SpecVersion::Draft07,
    );
    let actual: ValidationResult = validate_usable(&schema, &json!("%%%%"));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::NotSchemaMatched,
        root(),
        kl("/not"),
    )]);
    assert_eq!(expected, actual);
}

// --- Display of the validation errors ---

#[test]
fn display_invalid_format() {
    let error: ValidationError = ValidationError::new(
        ValidationErrorKind::InvalidFormat {
            format: "date".to_string(),
            value: Value::String("nope".to_string()),
        },
        ptr("/d"),
        kl("/properties/d/format"),
    );
    let actual: String = error.to_string();
    let expected: String = "/d: string \"nope\" is not a valid date".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_invalid_content_encoding() {
    let error: ValidationError = ValidationError::new(
        ValidationErrorKind::InvalidContentEncoding {
            encoding: "base64".to_string(),
            value: "%%".to_string(),
        },
        root(),
        kl("/contentEncoding"),
    );
    let actual: String = error.to_string();
    let expected: String = "root: string \"%%\" is not valid base64".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_invalid_content_media_type() {
    let error: ValidationError = ValidationError::new(
        ValidationErrorKind::InvalidContentMediaType {
            media_type: "application/json".to_string(),
            value: "{:}".to_string(),
        },
        root(),
        kl("/contentMediaType"),
    );
    let actual: String = error.to_string();
    let expected: String =
        "root: content of string \"{:}\" is not a valid application/json document".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_not_schema_matched() {
    let error: ValidationError =
        ValidationError::new(ValidationErrorKind::NotSchemaMatched, root(), kl("/not"));
    let actual: String = error.to_string();
    let expected: String = "root: instance matches the schema of not".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_too_few_properties() {
    let error: ValidationError = ValidationError::new(
        ValidationErrorKind::TooFewProperties {
            min_properties: 2,
            actual_count: 1,
        },
        root(),
        kl("/minProperties"),
    );
    let actual: String = error.to_string();
    let expected: String = "root: object has 1 propert(ies), minimum is 2".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_too_many_properties() {
    let error: ValidationError = ValidationError::new(
        ValidationErrorKind::TooManyProperties {
            max_properties: 1,
            actual_count: 3,
        },
        ptr("/o"),
        kl("/properties/o/maxProperties"),
    );
    let actual: String = error.to_string();
    let expected: String = "/o: object has 3 propert(ies), maximum is 1".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_missing_dependent_property() {
    let error: ValidationError = ValidationError::new(
        ValidationErrorKind::MissingDependentProperty {
            property: "b".to_string(),
            required_by: "a".to_string(),
        },
        root(),
        kl("/dependentRequired"),
    );
    let actual: String = error.to_string();
    let expected: String =
        "root: missing property \"b\", required when \"a\" is present".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_invalid_property_name() {
    let error: ValidationError = ValidationError::new(
        ValidationErrorKind::InvalidPropertyName {
            property: "abcd".to_string(),
        },
        ptr("/abcd"),
        kl("/propertyNames"),
    );
    let actual: String = error.to_string();
    let expected: String = "/abcd: property name \"abcd\" does not match propertyNames".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_too_few_contains() {
    let error: ValidationError = ValidationError::new(
        ValidationErrorKind::TooFewContains {
            min_contains: 2,
            match_count: 1,
        },
        root(),
        kl("/minContains"),
    );
    let actual: String = error.to_string();
    let expected: String = "root: 1 item(s) match contains, minimum is 2".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_too_many_contains() {
    let error: ValidationError = ValidationError::new(
        ValidationErrorKind::TooManyContains {
            max_contains: 1,
            match_count: 2,
        },
        ptr("/list"),
        kl("/properties/list/maxContains"),
    );
    let actual: String = error.to_string();
    let expected: String = "/list: 2 item(s) match contains, maximum is 1".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_disallowed_unevaluated_property() {
    let error: ValidationError = unevaluated("/b", "/unevaluatedProperties", "b");
    let actual: String = error.to_string();
    let expected: String = "/b: unevaluated property \"b\" not allowed".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_ref_cycle() {
    let error: ValidationError = ref_cycle("", "/$ref", "#");
    let actual: String = error.to_string();
    let expected: String =
        "root: $ref \"#\" loops back to itself without consuming the instance".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_depth_limit_exceeded() {
    let error: ValidationError = ValidationError::new(
        ValidationErrorKind::DepthLimitExceeded { limit: 512 },
        ptr("/0/0"),
        kl("/items/items"),
    );
    let actual: String = error.to_string();
    let expected: String = "/0/0: evaluation nested deeper than 512 levels".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_error_limit_reached() {
    let error: ValidationError = ValidationError::new(
        ValidationErrorKind::ErrorLimitReached { limit: 5 },
        ptr(""),
        kl(""),
    );
    let actual: String = error.to_string();
    let expected: String =
        "root: the error list is incomplete: more than 5 error(s) found".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_escapes_instance_location() {
    let error: ValidationError = expected_integer(
        "/a~1b/m~0n",
        "/properties/a~1b/properties/m~0n/type",
        "string",
    );
    let actual: String = error.to_string();
    let expected: String = "/a~1b/m~0n: expected integer, got string".to_string();
    assert_eq!(expected, actual);
}

// --- Compile errors ---

/// The regular expression engine's reason for refusing `pattern`.
fn regex_reason(pattern: &str) -> String {
    regress::Regex::with_flags(pattern, "u")
        .expect_err("invalid pattern")
        .to_string()
}

#[test]
fn compile_rejects_invalid_pattern_with_location() {
    let schema: JsonSchema = schema(r#"{"properties":{"a":{"pattern":"("}}}"#);
    let actual: Result<(), CompileErrors> = compile_result(&schema);
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::InvalidPattern {
            location: "/properties/a/pattern".to_string(),
            pattern: "(".to_string(),
            reason: regex_reason("("),
        }));
    assert_eq!(expected, actual);
}

#[test]
fn compile_rejects_invalid_pattern_properties_key_with_location() {
    let schema: JsonSchema = schema(r#"{"properties":{"o":{"patternProperties":{"[":{}}}}}"#);
    let actual: Result<(), CompileErrors> = compile_result(&schema);
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::InvalidPattern {
            location: "/properties/o/patternProperties/[".to_string(),
            pattern: "[".to_string(),
            reason: regex_reason("["),
        }));
    assert_eq!(expected, actual);
}

#[test]
fn compile_reports_every_invalid_pattern() {
    let schema: JsonSchema = schema(r#"{"pattern":"(","properties":{"a":{"pattern":"["}}}"#);
    let actual: Result<(), CompileErrors> = compile_result(&schema);
    let expected: Result<(), CompileErrors> = Err(CompileErrors::from_vec(vec![
        CompileError::InvalidPattern {
            location: "/pattern".to_string(),
            pattern: "(".to_string(),
            reason: regex_reason("("),
        },
        CompileError::InvalidPattern {
            location: "/properties/a/pattern".to_string(),
            pattern: "[".to_string(),
            reason: regex_reason("["),
        },
    ])
    .expect("non-empty"));
    assert_eq!(expected, actual);
}

#[test]
fn compile_rejects_invalid_raw_keyword_value() {
    let schema: JsonSchema = unchecked(r#"{"not":{"minContains":"x"}}"#);
    let actual: Result<(), CompileErrors> = compile_result(&schema);
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::InvalidKeywordValue {
            location: "/not".to_string(),
            keyword: "minContains".to_string(),
            expected: "a non-negative integer",
        }));
    assert_eq!(expected, actual);
}

#[test]
fn strict_parse_refuses_invalid_raw_keyword_value() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .disallow_unknown_fields(true)
        .build();
    let actual: bool = Schema::new_from_str(r#"{"not":{"minContains":"x"}}"#, &settings).is_ok();
    let expected: bool = false;
    assert_eq!(expected, actual);
}

#[test]
fn display_compile_error_invalid_pattern_at_root() {
    let error: CompileError = CompileError::InvalidPattern {
        location: String::new(),
        pattern: "(".to_string(),
        reason: "unbalanced".to_string(),
    };
    let actual: String = error.to_string();
    let expected: String = "root: invalid regular expression \"(\": unbalanced".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_compile_error_invalid_keyword_value() {
    let error: CompileError = CompileError::InvalidKeywordValue {
        location: "/not".to_string(),
        keyword: "minContains".to_string(),
        expected: "a non-negative integer",
    };
    let actual: String = error.to_string();
    let expected: String =
        "/not: the value of \"minContains\" must be a non-negative integer".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn display_compile_error_unknown_ref() {
    let error: CompileError = CompileError::UnknownRef {
        location: "/properties/a".to_string(),
        ref_str: "other.json".to_string(),
    };
    let actual: String = error.to_string();
    let expected: String =
        "/properties/a: $ref \"other.json\" is not in the schema's registry".to_string();
    assert_eq!(expected, actual);
}

#[test]
fn validate_reports_invalid_pattern_as_compile_error() {
    let schema: JsonSchema = schema(r#"{"properties":{"a":{"pattern":"("}}}"#);
    let actual: Result<(), ValidateError> = validate(&schema, &json!({"a": "x"}));
    let expected: Result<(), ValidateError> = Err(ValidateError::Schema(SchemaError::Compile(
        CompileErrors::new(CompileError::InvalidPattern {
            location: "/properties/a/pattern".to_string(),
            pattern: "(".to_string(),
            reason: regex_reason("("),
        }),
    )));
    assert_eq!(expected, actual);
}

#[test]
fn validate_reports_invalid_keyword_value_as_compile_error() {
    let schema: JsonSchema = unchecked(r#"{"not":{"minContains":"x"}}"#);
    let actual: Result<(), ValidateError> = validate(&schema, &json!(1));
    let expected: Result<(), ValidateError> = Err(ValidateError::Schema(SchemaError::Compile(
        CompileErrors::new(CompileError::InvalidKeywordValue {
            location: "/not".to_string(),
            keyword: "minContains".to_string(),
            expected: "a non-negative integer",
        }),
    )));
    assert_eq!(expected, actual);
}

// --- is_valid agrees with validate ---

#[test]
fn is_valid_equals_validate_is_ok() {
    let cases: Vec<(&str, Value)> = vec![
        (r#"{"const":5,"minimum":10}"#, json!(5)),
        (r#"{"enum":[1,20],"minimum":10}"#, json!(20)),
        (ANY_OF_SELF, json!({"x": 1})),
        (ANY_OF_SELF, json!("hi")),
        (ONE_OF_SELF, json!("hi")),
        (r##"{"allOf":[{"$ref":"#"}]}"##, json!(1)),
        (r##"{"not":{"$ref":"#"}}"##, json!(1)),
        (TREE, json!({"children": [{"children": [{"name": 5}]}]})),
        (TREE, json!({"children": [{"children": [{"name": "x"}]}]})),
        (IF_THEN_ELSE, json!(5)),
        (IF_THEN_ELSE, json!("x")),
        (PREFIX_ITEMS, json!([1, "a", 3])),
        (
            r#"{"contains":{"type":"integer"},"maxContains":1}"#,
            json!([1, 2]),
        ),
        (STRICT_TREE, json!({"children": [{"daat": 1}]})),
        (STRICT_TREE, json!({"children": [{"data": 1}]})),
        (UNEVALUATED_ANY_OF, json!({"a": "x", "b": 1})),
        (UNEVALUATED_IF, json!({"kind": "x", "x": 1})),
        (ADDITIONAL_FALSE, json!({"id": 1, "z": 1})),
    ];
    let expected: Vec<bool> = cases
        .iter()
        .map(|(json, instance)| validate_usable(&schema(json), instance).is_ok())
        .collect();
    let actual: Vec<bool> = cases
        .iter()
        .map(|(json, instance)| compile(&schema(json)).is_valid(instance))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn one_of_three_matching_branches_reports_match_count() {
    let schema: JsonSchema =
        schema(r#"{"oneOf":[{"type":"integer"},{"minimum":0},{"multipleOf":1}]}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(3));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::MultipleSubschemasMatched {
            subschema_count: 3,
            match_count: 3,
        },
        root(),
        kl("/oneOf"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn one_of_three_matching_branches_is_not_valid() {
    let schema: JsonSchema =
        schema(r#"{"oneOf":[{"type":"integer"},{"minimum":0},{"multipleOf":1}]}"#);
    let actual: bool = compile(&schema).is_valid(&json!(3));
    let expected: bool = false;
    assert_eq!(expected, actual);
}

#[test]
fn compiled_schema_validates_many_instances() {
    let schema: JsonSchema = schema(r#"{"type":"integer","minimum":0}"#);
    let compiled: CompiledSchema = compile(&schema);
    let actual: Vec<ValidationResult> = vec![
        compiled.validate(&json!(1)),
        compiled.validate(&json!(-1)),
        compiled.validate(&json!("x")),
    ];
    let expected: Vec<ValidationResult> = vec![
        Ok(()),
        Err(vec![below_minimum("", "/minimum", 0, -1)]),
        Err(vec![expected_integer("", "/type", "string")]),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn boolean_root_schema_false_rejects() {
    let schema: Schema =
        Schema::new_from_str("false", &JsonSchemaSettings::default()).expect("parse schema");
    let actual: ValidationResult = validate_usable(&schema, &json!(1));
    let expected: ValidationResult = Err(vec![false_schema("", "")]);
    assert_eq!(expected, actual);
}

// --- Instance paths with escaped keys ---

#[test]
fn instance_location_escapes_slash_in_key() {
    let schema: JsonSchema = schema(r#"{"properties":{"a/b":{"type":"integer"}}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a/b": "x"}));
    let expected: ValidationResult = Err(vec![expected_integer(
        "/a~1b",
        "/properties/a~1b/type",
        "string",
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn instance_location_escapes_tilde_in_key() {
    let schema: JsonSchema = schema(r#"{"properties":{"m~n":{"type":"integer"}}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"m~n": "x"}));
    let expected: ValidationResult = Err(vec![expected_integer(
        "/m~0n",
        "/properties/m~0n/type",
        "string",
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn instance_location_escapes_nested_keys() {
    let schema: JsonSchema =
        schema(r#"{"properties":{"a/b":{"properties":{"m~n":{"items":{"type":"integer"}}}}}}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a/b": {"m~n": [1, "x"]}}));
    let expected: ValidationResult = Err(vec![expected_integer(
        "/a~1b/m~0n/1",
        "/properties/a~1b/properties/m~0n/items/type",
        "string",
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn missing_required_path_escapes_key() {
    let schema: JsonSchema = schema(r#"{"required":["a/b"]}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({}));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::MissingRequired {
            property: "a/b".to_string(),
        },
        root(),
        kl("/required"),
    )]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_property_path_escapes_key() {
    let schema: JsonSchema = schema(r#"{"unevaluatedProperties":false}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!({"m~n": 1}));
    let expected: ValidationResult =
        Err(vec![unevaluated("/m~0n", "/unevaluatedProperties", "m~n")]);
    assert_eq!(expected, actual);
}

#[test]
fn escaped_pointer_segments_round_trip() {
    let actual: JsonPointer = JsonPointer::from(vec!["a/b".to_string(), "m~n".to_string()]);
    let expected: JsonPointer = ptr("/a~1b/m~0n");
    assert_eq!(expected, actual);
}

// --- Dynamic re-entry, unknown formats, raw keyword shapes ---

/// A `$ref` re-entered at the same instance after the dynamic scope gained a resource declaring
/// the anchor resolves `$dynamicRef` elsewhere, so it is not a loop: the second visit passes.
#[test]
fn ref_reentry_with_grown_dynamic_scope_is_not_a_cycle() {
    let schema: JsonSchema = schema(
        r#"{"$id":"https://ex.com/R","$ref":"T","$defs":{
            "T":{"$id":"https://ex.com/T","if":{"$dynamicRef":"Y#y"},"else":{"$ref":"W"}},
            "Y":{"$id":"https://ex.com/Y","$dynamicAnchor":"y","not":{}},
            "W":{"$id":"https://ex.com/W","$ref":"T","$defs":{"a":{"$dynamicAnchor":"y","type":"integer"}}}}}"#,
    );
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compile(&schema).validate(&json!(1));
    assert_eq!(expected, actual);
}

/// The same chain still ends in `RefCycle` when the dynamic scope gains nothing new.
#[test]
fn ref_reentry_with_unchanged_dynamic_scope_is_a_cycle() {
    let schema: JsonSchema = schema(
        r#"{"$id":"https://ex.com/R","$ref":"T","$defs":{
            "T":{"$id":"https://ex.com/T","if":{"$dynamicRef":"Y#y"},"else":{"$ref":"W"}},
            "Y":{"$id":"https://ex.com/Y","$dynamicAnchor":"y","not":{}},
            "W":{"$id":"https://ex.com/W","$ref":"T","$defs":{"a":{"$dynamicAnchor":"y","not":{}}}}}}"#,
    );
    let expected: ValidationResult = Err(vec![
        ValidationError::new(
            ValidationErrorKind::RefCycle {
                ref_str: "T".to_string(),
            },
            root(),
            kl("/$ref/else/$ref/$ref/else/$ref/$ref"),
        )
        .with_absolute_keyword_location("https://ex.com/W#/$ref"),
    ]);
    let actual: ValidationResult = compile(&schema).validate(&json!(1));
    assert_eq!(expected, actual);
}

/// The 2020-12 `format-assertion` vocabulary requires failing on an unknown format.
#[test]
fn unknown_format_under_format_assertion_vocabulary_fails_to_compile() {
    let meta: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://ex.com/meta",
        "$vocabulary": {
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/format-assertion": true
        }
    });
    let schema: JsonSchema =
        schema(r#"{"$schema":"https://ex.com/meta","format":"not-a-real-format"}"#);
    let registry: Registry<'_> = Registry::builder()
        .document("https://ex.com/meta", meta)
        .build(&schema)
        .expect("build registry");
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::UnknownFormat {
            location: String::new(),
            format: "not-a-real-format".to_string(),
        }));
    let actual: Result<(), CompileErrors> = CompiledSchema::new(&registry).map(|_| ());
    assert_eq!(expected, actual);
}

/// Outside that vocabulary an unknown format is ignored, even when formats are asserted.
#[test]
fn unknown_format_is_ignored_when_asserting() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .format_mode(FormatMode::Assertion)
        .build();
    let schema: JsonSchema = schema_with(r#"{"format":"not-a-real-format"}"#, &settings);
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compile(&schema).validate(&json!("x"));
    assert_eq!(expected, actual);
}

/// Compiles `json` under `settings` with formats asserted and unknown formats rejected.
fn compile_rejecting_unknown_formats(json: &str) -> Result<(), CompileErrors> {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .format_mode(FormatMode::Assertion)
        .unknown_formats(UnknownFormats::Reject)
        .build();
    let schema: JsonSchema = schema_with(json, &settings);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    CompiledSchema::new(&registry).map(|_| ())
}

#[test]
fn unknown_formats_reject_fails_to_compile_on_unknown_format() {
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::UnknownFormat {
            location: "/properties/a".to_string(),
            format: "not-a-real-format".to_string(),
        }));
    let actual: Result<(), CompileErrors> =
        compile_rejecting_unknown_formats(r#"{"properties":{"a":{"format":"not-a-real-format"}}}"#);
    assert_eq!(expected, actual);
}

#[test]
fn unknown_formats_reject_lists_every_unknown_format() {
    let expected: Result<(), CompileErrors> = Err(CompileErrors::from_vec(vec![
        CompileError::UnknownFormat {
            location: "/properties/b".to_string(),
            format: "int32".to_string(),
        },
        CompileError::UnknownFormat {
            location: "/properties/a".to_string(),
            format: "colour".to_string(),
        },
    ])
    .expect("non-empty"));
    let actual: Result<(), CompileErrors> = compile_rejecting_unknown_formats(
        r#"{"properties":{"a":{"format":"colour"},"b":{"format":"int32"}}}"#,
    );
    assert_eq!(expected, actual);
}

#[test]
fn unknown_formats_reject_compiles_known_format() {
    let expected: Result<(), CompileErrors> = Ok(());
    let actual: Result<(), CompileErrors> =
        compile_rejecting_unknown_formats(r#"{"format":"email"}"#);
    assert_eq!(expected, actual);
}

/// A format a later draft defines is unknown in a draft that does not.
#[test]
fn unknown_formats_reject_fails_on_format_the_draft_does_not_define() {
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::UnknownFormat {
            location: String::new(),
            format: "uuid".to_string(),
        }));
    let actual: Result<(), CompileErrors> = compile_rejecting_unknown_formats(
        r#"{"$schema":"http://json-schema.org/draft-07/schema#","format":"uuid"}"#,
    );
    assert_eq!(expected, actual);
}

/// A format the draft lists without a grammar is known, and accepts every string. The names other
/// drafts give a format stay unknown.
#[test]
fn unknown_formats_reject_compiles_every_format_the_draft_lists() {
    let names: [&str; 12] = [
        "color",
        "country",
        "host-name",
        "http://example.com/format",
        "image/png",
        "ip-address",
        "ipv4",
        "phone",
        "style",
        "uri-reference",
        "uriref",
        "utc-millisec",
    ];
    let early: Vec<&str> = vec![
        "color",
        "country",
        "image/png",
        "ip-address",
        "phone",
        "style",
        "utc-millisec",
    ];
    let expected: Vec<(&str, Vec<&str>)> = vec![
        ("draft-00", early.clone()),
        ("draft-01", early.clone()),
        ("draft-02", early),
        (
            "draft-03",
            vec![
                "color",
                "host-name",
                "ip-address",
                "phone",
                "style",
                "utc-millisec",
            ],
        ),
        ("draft-04", vec!["ipv4"]),
        ("draft-05", vec!["ipv4", "uriref"]),
        ("draft-06", vec!["ipv4", "uri-reference"]),
        ("draft-07", vec!["ipv4", "uri-reference"]),
    ];
    let actual: Vec<(&str, Vec<&str>)> = expected
        .iter()
        .map(|(draft, _)| {
            let known: Vec<&str> = names
                .into_iter()
                .filter(|name| {
                    let schema: Value = json!({
                        "$schema": format!("http://json-schema.org/{draft}/schema#"),
                        "format": name
                    });
                    compile_rejecting_unknown_formats(&schema.to_string()).is_ok()
                })
                .collect();
            (*draft, known)
        })
        .collect();
    assert_eq!(expected, actual);
}

/// An annotation-only format is never checked, so it is never rejected.
#[test]
fn unknown_formats_reject_ignores_unknown_format_when_formats_are_annotations() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .format_mode(FormatMode::Annotation)
        .unknown_formats(UnknownFormats::Reject)
        .build();
    let schema: JsonSchema = schema_with(r#"{"format":"not-a-real-format"}"#, &settings);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let expected: Result<(), CompileErrors> = Ok(());
    let actual: Result<(), CompileErrors> = CompiledSchema::new(&registry).map(|_| ());
    assert_eq!(expected, actual);
}

#[test]
fn unknown_formats_reject_accepts_user_format() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .format_mode(FormatMode::Assertion)
        .unknown_formats(UnknownFormats::Reject)
        .build();
    let schema: JsonSchema = schema_with(r#"{"format":"even-length"}"#, &settings);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let expected: Result<(), CompileErrors> = Ok(());
    let actual: Result<(), CompileErrors> = CompiledSchema::builder()
        .format("even-length", |s: &str| s.chars().count().is_multiple_of(2))
        .build(&registry)
        .map(|_| ());
    assert_eq!(expected, actual);
}

/// `Ignore` is the draft default: it does not lift the `format-assertion` vocabulary's rule.
#[test]
fn unknown_formats_ignore_keeps_format_assertion_vocabulary_rejection() {
    let meta: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://ex.com/meta",
        "$vocabulary": {
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/format-assertion": true
        }
    });
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .unknown_formats(UnknownFormats::Ignore)
        .build();
    let schema: JsonSchema = schema_with(
        r#"{"$schema":"https://ex.com/meta","format":"colour"}"#,
        &settings,
    );
    let registry: Registry<'_> = Registry::builder()
        .document("https://ex.com/meta", meta)
        .build(&schema)
        .expect("build registry");
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::UnknownFormat {
            location: String::new(),
            format: "colour".to_string(),
        }));
    let actual: Result<(), CompileErrors> = CompiledSchema::new(&registry).map(|_| ());
    assert_eq!(expected, actual);
}

#[test]
fn unknown_format_error_display() {
    let error: CompileError = CompileError::UnknownFormat {
        location: "/not".to_string(),
        format: "colour".to_string(),
    };
    let expected: String = "/not: unknown format \"colour\"".to_string();
    let actual: String = error.to_string();
    assert_eq!(expected, actual);
}

/// The compile errors for a raw keyword with a value of the wrong shape, by keyword.
fn raw_shape_error(schema_json: &str, keyword: &str, expected: &'static str) {
    let expected_result: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::InvalidKeywordValue {
            location: "/not".to_string(),
            keyword: keyword.to_string(),
            expected,
        }));
    let actual: Result<(), CompileErrors> = compile_result(&unchecked(schema_json));
    assert_eq!(expected_result, actual);
}

#[test]
fn raw_required_with_non_string_entry_fails_to_compile() {
    raw_shape_error(
        r#"{"not":{"required":["a",1]}}"#,
        "required",
        "an array of strings",
    );
}

#[test]
fn raw_unique_items_non_boolean_fails_to_compile() {
    raw_shape_error(
        r#"{"not":{"uniqueItems":"yes"}}"#,
        "uniqueItems",
        "a boolean",
    );
}

#[test]
fn raw_pattern_non_string_fails_to_compile() {
    raw_shape_error(r#"{"not":{"pattern":5}}"#, "pattern", "a string");
}

/// The registry reads `$ref` to resolve it, so it refuses the wrong type before compiling.
#[test]
fn raw_ref_non_string_fails_to_build_the_registry() {
    let expected: Result<(), RegistryErrors> =
        Err(RegistryErrors::new(RegistryError::InvalidKeywordValue {
            location: "/not".to_string(),
            keyword: "$ref".to_string(),
            expected: "a string",
        }));
    let actual: Result<(), RegistryErrors> =
        Registry::new(&unchecked(r#"{"not":{"$ref":5}}"#)).map(|_| ());
    assert_eq!(expected, actual);
}

#[test]
fn raw_format_non_string_fails_to_compile() {
    raw_shape_error(r#"{"not":{"format":5}}"#, "format", "a string");
}

#[test]
fn raw_dependencies_non_object_fails_to_compile() {
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::InvalidKeywordValue {
            location: "/not".to_string(),
            keyword: "dependencies".to_string(),
            expected: "an object whose values are schemas or arrays of strings",
        }));
    let actual: Result<(), CompileErrors> = compile_result(&unchecked(
        r#"{"$schema":"http://json-schema.org/draft-07/schema#","not":{"dependencies":5}}"#,
    ));
    assert_eq!(expected, actual);
}

#[test]
fn raw_dependencies_array_with_non_string_fails_to_compile() {
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::InvalidKeywordValue {
            location: "/not".to_string(),
            keyword: "dependencies".to_string(),
            expected: "an object whose values are schemas or arrays of strings",
        }));
    let actual: Result<(), CompileErrors> = compile_result(&unchecked(
        r#"{"$schema":"http://json-schema.org/draft-07/schema#","not":{"dependencies":{"a":["b",1]}}}"#,
    ));
    assert_eq!(expected, actual);
}

// --- Sorted-map fast paths: `properties`, `required`, `additionalProperties: false` ---

/// `count` names `p00`, `p01`, ... each mapped to `{"type": "integer"}`.
fn integer_properties(count: usize) -> String {
    let members: Vec<String> = (0..count)
        .map(|i| format!(r#""p{i:02}":{{"type":"integer"}}"#))
        .collect();
    format!(r#"{{"properties":{{{}}}}}"#, members.join(","))
}

/// `count` names `p00`, `p01`, ... each mapped to `true`, with `additionalProperties: false`.
fn closed_properties(count: usize) -> String {
    let members: Vec<String> = (0..count).map(|i| format!(r#""p{i:02}":true"#)).collect();
    format!(
        r#"{{"properties":{{{}}},"additionalProperties":false}}"#,
        members.join(",")
    )
}

/// Validates `instance` against `schema` with the sorted-map fast paths turned off, as when
/// `serde_json`'s `preserve_order` keeps maps in insertion order.
fn validate_unsorted(schema: &JsonSchema, instance: &Value) -> ValidationResult {
    let mut compiled: CompiledSchema = compile(schema);
    compiled.sorted_maps = false;
    compiled.validate(instance)
}

fn missing_required(property: &str) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::MissingRequired {
            property: property.to_string(),
        },
        root(),
        ptr("/required"),
    )
}

fn disallowed_additional(property: &str) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::DisallowedAdditionalProperty {
            property: property.to_string(),
        },
        root().push(property),
        ptr("/additionalProperties"),
    )
}

#[test]
fn properties_walk_with_sorted_keys_checks_named_members() {
    let s: JsonSchema = schema(&integer_properties(4));
    let instance: Value = json!({"p00": 1, "p01": "x", "p02": 2, "q": "y", "p03": "z"});
    let expected: ValidationResult = Err(vec![
        expected_integer("/p01", "/properties/p01/type", "string"),
        expected_integer("/p03", "/properties/p03/type", "string"),
    ]);
    let actual: ValidationResult = compile(&s).validate(&instance);
    assert_eq!(expected, actual);
}

#[test]
fn properties_search_when_object_is_much_smaller_than_list() {
    let s: JsonSchema = schema(&integer_properties(20));
    let instance: Value = json!({"a": "x", "p03": "y", "p17": "z"});
    let expected: ValidationResult = Err(vec![
        expected_integer("/p03", "/properties/p03/type", "string"),
        expected_integer("/p17", "/properties/p17/type", "string"),
    ]);
    let actual: ValidationResult = compile(&s).validate(&instance);
    assert_eq!(expected, actual);
}

#[test]
fn properties_lookup_when_object_is_much_larger_than_list() {
    let s: JsonSchema = schema(&integer_properties(1));
    let instance: Value =
        json!({"a": 1, "b": 2, "c": 3, "d": 4, "e": 5, "f": 6, "p00": "x", "z": 7});
    let expected: ValidationResult = Err(vec![expected_integer(
        "/p00",
        "/properties/p00/type",
        "string",
    )]);
    let actual: ValidationResult = compile(&s).validate(&instance);
    assert_eq!(expected, actual);
}

#[test]
fn properties_unsorted_maps_give_the_same_errors() {
    let s: JsonSchema = schema(&integer_properties(4));
    let instance: Value = json!({"p00": 1, "p01": "x", "p02": 2, "q": "y", "p03": "z"});
    let expected: ValidationResult = compile(&s).validate(&instance);
    let actual: ValidationResult = validate_unsorted(&s, &instance);
    assert_eq!(expected, actual);
}

#[test]
fn properties_walk_annotates_member_positions() {
    let s: JsonSchema =
        schema(r#"{"properties":{"a":true,"c":true,"e":true},"unevaluatedProperties":false}"#);
    let instance: Value = json!({"a": 1, "b": 2, "c": 3, "d": 4, "e": 5});
    let expected: ValidationResult = Err(vec![
        unevaluated("/b", "/unevaluatedProperties", "b"),
        unevaluated("/d", "/unevaluatedProperties", "d"),
    ]);
    let actual: ValidationResult = compile(&s).validate(&instance);
    assert_eq!(expected, actual);
}

#[test]
fn properties_search_annotates_member_positions() {
    let s: JsonSchema = schema(
        r#"{"properties":{"p0":true,"p1":true,"p2":true,"p3":true,"p4":true,"p5":true,
            "p6":true,"p7":true,"p8":true,"p9":true},"unevaluatedProperties":false}"#,
    );
    let instance: Value = json!({"a": 1, "p5": 2});
    let expected: ValidationResult = Err(vec![unevaluated("/a", "/unevaluatedProperties", "a")]);
    let actual: ValidationResult = compile(&s).validate(&instance);
    assert_eq!(expected, actual);
}

#[test]
fn required_all_present_passes() {
    let s: JsonSchema = schema(r#"{"required":["c","a","b","a"]}"#);
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compile(&s).validate(&json!({"a": 1, "b": 2, "c": 3, "d": 4}));
    assert_eq!(expected, actual);
}

#[test]
fn required_more_names_than_members_reports_in_schema_order() {
    let s: JsonSchema = schema(r#"{"required":["b","a","b","z"]}"#);
    let expected: ValidationResult = Err(vec![
        missing_required("b"),
        missing_required("b"),
        missing_required("z"),
    ]);
    let actual: ValidationResult = compile(&s).validate(&json!({"a": 1}));
    assert_eq!(expected, actual);
}

#[test]
fn required_sorted_walk_finds_missing_name() {
    let s: JsonSchema = schema(r#"{"required":["c","a"]}"#);
    let expected: ValidationResult = Err(vec![missing_required("c")]);
    let actual: ValidationResult = compile(&s).validate(&json!({"a": 1, "b": 2, "d": 3}));
    assert_eq!(expected, actual);
}

#[test]
fn required_lookup_when_object_is_much_larger_than_list() {
    let s: JsonSchema = schema(r#"{"required":["a"]}"#);
    let expected: ValidationResult = Err(vec![missing_required("a")]);
    let actual: ValidationResult =
        compile(&s).validate(&json!({"b": 1, "c": 2, "d": 3, "e": 4, "f": 5, "g": 6}));
    assert_eq!(expected, actual);
}

#[test]
fn required_verdicts_agree_with_and_without_sorted_maps() {
    let s: JsonSchema = schema(r#"{"required":["c","a"]}"#);
    let instances: [Value; 4] = [
        json!({"a": 1, "c": 2}),
        json!({"a": 1, "b": 2, "d": 3}),
        json!({"a": 1}),
        json!({"a": 1, "b": 1, "c": 1, "d": 1, "e": 1, "f": 1, "g": 1, "h": 1, "i": 1}),
    ];
    let sorted: CompiledSchema = compile(&s);
    let mut unsorted: CompiledSchema = compile(&s);
    unsorted.sorted_maps = false;
    let expected: (Vec<bool>, Vec<bool>) = (
        vec![true, false, false, true],
        vec![true, false, false, true],
    );
    let actual: (Vec<bool>, Vec<bool>) = (
        instances.iter().map(|i| sorted.is_valid(i)).collect(),
        instances.iter().map(|i| unsorted.is_valid(i)).collect(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn required_unsorted_maps_give_the_same_errors() {
    let s: JsonSchema = schema(r#"{"required":["b","a","b","z"]}"#);
    let instance: Value = json!({"a": 1});
    let expected: ValidationResult = compile(&s).validate(&instance);
    let actual: ValidationResult = validate_unsorted(&s, &instance);
    assert_eq!(expected, actual);
}

#[test]
fn no_additional_properties_sorted_walk_passes_known_members() {
    let s: JsonSchema = schema(&closed_properties(3));
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compile(&s).validate(&json!({"p00": 1, "p02": 2}));
    assert_eq!(expected, actual);
}

#[test]
fn no_additional_properties_sorted_walk_reports_unknown_members() {
    let s: JsonSchema = schema(&closed_properties(3));
    let expected: ValidationResult = Err(vec![
        disallowed_additional("a"),
        disallowed_additional("p01x"),
    ]);
    let actual: ValidationResult = compile(&s).validate(&json!({"a": 0, "p00": 1, "p01x": 2}));
    assert_eq!(expected, actual);
}

#[test]
fn no_additional_properties_lookup_when_object_is_much_smaller_than_list() {
    let s: JsonSchema = schema(&closed_properties(20));
    let expected: ValidationResult = Err(vec![disallowed_additional("zz")]);
    let actual: ValidationResult = compile(&s).validate(&json!({"p03": 1, "zz": 2}));
    assert_eq!(expected, actual);
}

#[test]
fn no_additional_properties_without_properties_rejects_every_member() {
    let s: JsonSchema = schema(r#"{"additionalProperties":false}"#);
    let expected: ValidationResult = Err(vec![disallowed_additional("a")]);
    let actual: ValidationResult = compile(&s).validate(&json!({"a": 1}));
    assert_eq!(expected, actual);
}

#[test]
fn no_additional_properties_unsorted_maps_give_the_same_errors() {
    let s: JsonSchema = schema(&closed_properties(20));
    let instance: Value = json!({"a": 0, "p03": 1, "zz": 2});
    let expected: ValidationResult = compile(&s).validate(&instance);
    let actual: ValidationResult = validate_unsorted(&s, &instance);
    assert_eq!(expected, actual);
}

// --- Array leaves: arrays of leaves decided in one leaf check ---

/// `schema` with its `list` property an array leaf, and the same with `uniqueItems`, which no
/// array leaf holds: the general path. Every instance below has unique items, so the two agree
/// unless the leaf check does.
fn array_leaf_pair(list: &str) -> (String, String) {
    let unique: String = format!("{},\"uniqueItems\":true}}", &list[..list.len() - 1]);
    (list.to_owned(), unique)
}

#[test]
fn array_leaf_matches_general_path_in_every_draft() {
    let list: &str = r#"{"items":{"type":"integer","minimum":0},"minItems":1,"maxItems":3}"#;
    let (leaf, general) = array_leaf_pair(list);
    let instances: Vec<Value> = vec![
        json!({"list": [1, 2]}),
        json!({"list": []}),
        json!({"list": [1, 2, 3, 4]}),
        json!({"list": [-1, "x", 2.5]}),
        json!({"list": "not an array"}),
        json!({"list": [[1], {"a": 1}]}),
        json!({}),
    ];
    let versions: [SpecVersion; 5] = [
        SpecVersion::Draft04,
        SpecVersion::Draft06,
        SpecVersion::Draft07,
        SpecVersion::Draft201909,
        SpecVersion::Draft202012,
    ];
    for version in versions {
        let leaf: JsonSchema =
            schema_in(&format!(r#"{{"properties":{{"list":{leaf}}}}}"#), version);
        let general: JsonSchema = schema_in(
            &format!(r#"{{"properties":{{"list":{general}}}}}"#),
            version,
        );
        let (leaf, general): (CompiledSchema, CompiledSchema) = (compile(&leaf), compile(&general));
        for instance in &instances {
            let expected: (ValidationResult, bool) =
                (general.validate(instance), general.is_valid(instance));
            let actual: (ValidationResult, bool) =
                (leaf.validate(instance), leaf.is_valid(instance));
            assert_eq!(expected, actual, "{version:?} on {instance}");
        }
    }
}

#[test]
fn array_leaf_in_items_matches_general_path() {
    let (leaf, general) = array_leaf_pair(r#"{"items":{"enum":["a","b"]},"maxItems":2}"#);
    let leaf: CompiledSchema = compile(&schema(&format!(r#"{{"items":{leaf}}}"#)));
    let general: CompiledSchema = compile(&schema(&format!(r#"{{"items":{general}}}"#)));
    let instances: Vec<Value> = vec![
        json!([["a"], ["a", "b"], []]),
        json!([["a"], ["c"], ["a", "b", "c"], "x"]),
    ];
    for instance in &instances {
        let expected: (ValidationResult, bool) =
            (general.validate(instance), general.is_valid(instance));
        let actual: (ValidationResult, bool) = (leaf.validate(instance), leaf.is_valid(instance));
        assert_eq!(expected, actual, "on {instance}");
    }
}

#[test]
fn array_leaf_under_unevaluated_items_keeps_annotations() {
    // The `allOf` branch is an array leaf; evaluated in place, its `items` still annotates
    // the items it passed, and a branch that fails annotates none.
    let schema: JsonSchema =
        schema(r#"{"allOf":[{"items":{"type":"integer"}}],"unevaluatedItems":false}"#);
    let compiled: CompiledSchema = compile(&schema);
    let expected: Vec<ValidationResult> = vec![
        Ok(()),
        Err(vec![
            expected_integer("/1", "/allOf/0/items/type", "string"),
            false_schema("/0", "/unevaluatedItems"),
            false_schema("/1", "/unevaluatedItems"),
        ]),
    ];
    let actual: Vec<ValidationResult> = vec![
        compiled.validate(&json!([1, 2])),
        compiled.validate(&json!([1, "x"])),
    ];
    assert_eq!(expected, actual);
}

/// Every child position with a reference to a leaf: of `type` alone, of several keywords, beside
/// a sibling, to an array of references, through two references, and around a loop; and unions
/// of strings, in place and through references. With `general`, each leaf also holds a
/// `maxProperties` that always passes, which no leaf holds, so every reference is followed in full.
fn reference_leaves(general: bool) -> String {
    let more: &str = if general {
        r#","maxProperties":1000"#
    } else {
        ""
    };
    format!(
        r##"{{
            "definitions":{{
                "integer":{{"type":"integer"{more}}},
                "word":{{"type":"string","minLength":2,"maxLength":3{more}}},
                "words":{{"type":"array","minItems":1,"items":{{"$ref":"#/definitions/word"}}{more}}},
                "chain":{{"$ref":"#/definitions/word"}},
                "mode":{{"oneOf":[{{"enum":["on","all"]{more}}},{{"enum":["off","a"],"minLength":2{more}}}]}},
                "modes":{{"type":"array","items":{{"$ref":"#/definitions/mode"}}{more}}},
                "loop":{{"$ref":"#/definitions/loop"}}
            }},
            "properties":{{
                "integer":{{"$ref":"#/definitions/integer"}},
                "word":{{"$ref":"#/definitions/word"}},
                "words":{{"$ref":"#/definitions/words"}},
                "beside":{{"$ref":"#/definitions/word","enum":["ab","a"]}},
                "chain":{{"$ref":"#/definitions/chain"}},
                "loop":{{"$ref":"#/definitions/loop"}},
                "mode":{{"anyOf":[{{"enum":["on","all"]{more}}},{{"enum":["off","a"],"minLength":2{more}}}],"maxLength":2}},
                "modes":{{"$ref":"#/definitions/modes"}},
                "tuple":{{"items":{{"$ref":"#/definitions/words"}}}},
                "map":{{"additionalProperties":{{"$ref":"#/definitions/integer"}}}},
                "next":{{"$ref":"#"}}
            }},
            "patternProperties":{{"^p":{{"$ref":"#/definitions/word"}}}},
            "additionalProperties":{{"$ref":"#/definitions/word"}}
        }}"##
    )
}

/// Objects that meet and break each part of [`reference_leaves`], alone and together.
fn reference_leaves_instances() -> Vec<Value> {
    vec![
        json!({"integer": 1, "word": "ab", "words": ["ab", "abc"], "beside": "ab", "chain": "ab"}),
        json!({"tuple": [["ab"], ["abc", "ab"]], "map": {"a": 1, "b": 2}, "p": "ab", "x": "ab"}),
        json!({"next": {"next": {"words": ["ab"], "integer": 1}}}),
        json!({"integer": "x"}),
        json!({"integer": 1.5, "word": "a", "words": [], "beside": "a", "chain": "abcd"}),
        json!({"word": 1, "words": ["ab", "a", 1, "abcd"], "beside": "abc", "x": "a", "y": 1}),
        json!({"tuple": [["ab"], "x", [], ["a"], [1, "ab"]], "map": {"a": "x", "b": 1, "c": []}}),
        json!({"p": "a", "px": 1, "word": "\u{e9}", "chain": "\u{1f600}\u{1f600}"}),
        json!({"mode": "on", "modes": ["on", "all", "off"]}),
        json!({"mode": "all", "modes": ["a", "x", 1, null, "on"]}),
        json!({"mode": "a", "modes": 1}),
        json!({"mode": "x", "integer": "x"}),
        json!({"mode": ["on"]}),
        json!({"loop": 1, "integer": "x"}),
        json!({"next": {"word": "a", "next": {"words": ["ab", 1], "integer": "x"}}}),
        json!([]),
    ]
}

#[test]
fn reference_leaves_give_the_errors_of_references_followed_in_full() {
    let instances: Vec<Value> = reference_leaves_instances();
    for version in VERSIONS {
        let schemas: [JsonSchema; 2] =
            [true, false].map(|general| schema_in(&reference_leaves(general), version));
        for limit in [None, Some(1), Some(2), Some(3)] {
            let [expected, actual]: [Vec<(bool, ValidationResult)>; 2] =
                schemas.each_ref().map(|schema| {
                    built_outcomes(
                        schema,
                        &CompiledSchema::builder().max_errors(limit.and_then(NonZeroUsize::new)),
                        &instances,
                    )
                });
            assert_eq!(expected, actual, "{version:?}, limit {limit:?}");
        }
    }
}

#[test]
fn a_reference_to_a_leaf_beside_another_reference_applies_both() {
    // Each second reference is static, so it compiles to a plain one.
    let schemas: [JsonSchema; 4] = [
        (SpecVersion::Draft201909, "$recursiveRef", "#"),
        (SpecVersion::Draft201909, "$recursiveRef", "#/$defs/closed"),
        (SpecVersion::Draft202012, "$dynamicRef", "#"),
        (SpecVersion::Draft202012, "$dynamicRef", "#/$defs/closed"),
    ]
    .map(|(version, keyword, target)| {
        schema_in(
            &format!(
                r##"{{
                    "$defs":{{
                        "object":{{"type":"object"}},
                        "closed":{{"properties":{{"v":{{"type":"string"}}}}}}
                    }},
                    "properties":{{
                        "v":{{"type":"string"}},
                        "next":{{"$ref":"#/$defs/object","{keyword}":"{target}"}}
                    }}
                }}"##
            ),
            version,
        )
    });
    let instances: [Value; 3] = [
        json!({"next": {"v": "x"}}),
        json!({"next": {"v": 1}}),
        json!({"next": 1}),
    ];
    let expected: [[bool; 3]; 4] = [[true, false, false]; 4];
    let actual: [[bool; 3]; 4] = schemas.map(|schema| {
        let compiled: CompiledSchema = compile(&schema);
        instances
            .each_ref()
            .map(|instance| compiled.is_valid(instance) && compiled.validate(instance).is_ok())
    });
    assert_eq!(expected, actual);
}

#[test]
fn reference_leaves_count_towards_the_depth_limit_as_references_followed_in_full() {
    let instances: Vec<Value> = reference_leaves_instances();
    let schemas: [JsonSchema; 2] = [true, false].map(|general| schema(&reference_leaves(general)));
    for max_depth in 1..=12 {
        let [expected, actual]: [Vec<(bool, ValidationResult)>; 2] =
            schemas.each_ref().map(|schema| {
                built_outcomes(
                    schema,
                    &CompiledSchema::builder().max_depth(Some(max_depth)),
                    &instances,
                )
            });
        assert_eq!(expected, actual, "depth {max_depth}");
    }
}

/// Unions of plain `type`s in every place a leaf check meets a child: a member, a member of a
/// closed object, an item, a branch, a member under `patternProperties` and behind a reference,
/// alone and beside a second reference. With `general`, each has a keyword that asserts nothing
/// here and takes it off the fast path.
fn type_unions(union: &str, general: bool) -> String {
    let more: &str = if general {
        r#","maxProperties":1000"#
    } else {
        ""
    };
    let union: String = format!("{union}{more}");
    format!(
        r##"{{
            "$defs":{{"union":{{{union}}},"object":{{"type":["object","null","integer"]}}}},
            "properties":{{
                "member":{{{union}}},
                "closed":{{"required":["b"],"properties":{{"a":{{{union}}},"b":{{}}}},"additionalProperties":false}},
                "items":{{"items":{{{union}}}}},
                "branch":{{"anyOf":[{{{union}}},{{"type":"array","items":{{"type":"array"}}}}]}},
                "reference":{{"$ref":"#/$defs/union"}},
                "references":{{"items":{{"$ref":"#/$defs/union"}}}},
                "beside":{{"$ref":"#/$defs/union","$dynamicRef":"#/$defs/object"}}
            }},
            "patternProperties":{{"^p":{{{union}}}}}
        }}"##
    )
}

#[test]
fn unions_of_types_give_the_verdicts_and_errors_of_the_general_path() {
    let unions: [&str; 7] = [
        r#""oneOf":[{"type":"null"},{"type":"object"}]"#,
        r#""oneOf":[{"type":"integer"},{"type":"number"}]"#,
        r#""oneOf":[{"type":["integer","number"]},{"type":"null"}]"#,
        r#""oneOf":[{"type":["string","null"]},{"type":["null","array"]}]"#,
        r#""anyOf":[{"type":"integer"},{"type":"number"}]"#,
        r#""anyOf":[{"type":["string","null"]},{"type":["null","array"]}]"#,
        r#""anyOf":[{"type":"boolean"}]"#,
    ];
    let values: [Value; 9] = [
        json!(null),
        json!(true),
        json!(1),
        json!(1.0),
        json!(1.5),
        json!("a"),
        json!([]),
        json!([[]]),
        json!({}),
    ];
    let mut instances: Vec<Value> = Vec::new();
    for value in &values {
        for name in ["member", "branch", "reference", "beside", "p"] {
            instances.push(json!({ name: value }));
        }
        for name in ["items", "references"] {
            instances.push(json!({ name: [null, value] }));
        }
        instances.push(json!({"closed": {"a": value}}));
        instances.push(json!({"closed": {"a": value, "b": 1}}));
        instances.push(json!({"closed": {"a": value, "b": 1, "c": 1}}));
    }
    for union in unions {
        let schemas: [JsonSchema; 2] =
            [true, false].map(|general| schema(&type_unions(union, general)));
        for max_depth in 1..=8 {
            let [expected, actual]: [Vec<(bool, ValidationResult)>; 2] =
                schemas.each_ref().map(|schema| {
                    built_outcomes(
                        schema,
                        &CompiledSchema::builder().max_depth(Some(max_depth)),
                        &instances,
                    )
                });
            assert_eq!(expected, actual, "{union} at depth {max_depth}");
        }
    }
}

#[test]
fn a_union_of_types_from_two_drafts_keeps_each_branchs_integer_rule() {
    // Draft 4 takes `1.0` for no integer, later drafts do. A member is where such a union is
    // checked as one `type`.
    let union = |keyword: &str, draft_4: &str, latest: &str| -> String {
        format!(
            r#"{{"$schema":"https://json-schema.org/draft/2020-12/schema","properties":{{"a":{{"{keyword}":[
                {{"$id":"http://example.com/4","id":"http://example.com/4","$schema":"http://json-schema.org/draft-04/schema#","type":"{draft_4}"}},
                {{"type":"{latest}"}}
            ]}}}}}}"#
        )
    };
    let instances: [Value; 3] = [json!({"a": 1}), json!({"a": 1.0}), json!({"a": "a"})];
    // Each keyword over a draft-4 branch and a later one, and what each instance gets.
    let cases: [(&str, &str, &str, [bool; 3]); 4] = [
        ("anyOf", "integer", "string", [true, false, true]),
        ("oneOf", "integer", "string", [true, false, true]),
        ("anyOf", "string", "integer", [true, true, true]),
        ("oneOf", "string", "integer", [true, true, true]),
    ];
    let expected: Vec<Vec<(bool, bool)>> = cases
        .iter()
        .map(|case| case.3.map(|valid| (valid, valid)).to_vec())
        .collect();
    let actual: Vec<Vec<(bool, bool)>> = cases
        .iter()
        .map(|(keyword, draft_4, latest, _)| {
            outcomes(&union(keyword, draft_4, latest), &instances, None)
                .into_iter()
                .map(|(valid, errors)| (valid, errors.is_ok()))
                .collect()
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_union_of_types_records_the_branch_of_an_object_and_an_array() {
    let schema: JsonSchema = schema(
        r##"{
            "$defs":{"union":{"anyOf":[{"type":"null"},{"type":"object"},{"type":"array"}]}},
            "properties":{"a":{"$ref":"#/$defs/union"}},
            "patternProperties":{"^p":{"$ref":"#/$defs/union"}},
            "additionalProperties":{"items":{"$ref":"#/$defs/union"}}
        }"##,
    );
    let compiled: CompiledSchema = compile(&schema);
    let expected: Vec<usize> = vec![0, 1, 1, 1, 2];
    let actual: Vec<usize> = [
        json!({"a": null, "p": null, "b": [null]}),
        json!({"a": {}}),
        json!({"a": []}),
        json!({"p": {}}),
        json!({"b": [{}, null, []]}),
    ]
    .iter()
    .map(|instance| {
        compiled
            .validate_recording_at(&[compiled.root], instance)
            .1
            .len()
    })
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_union_of_types_records_its_branch_for_each_way_of_reading_a_dynamic_scope() {
    let schema: JsonSchema = schema(
        r##"{
            "$defs":{
                "union":{"$dynamicAnchor":"T","oneOf":[{"type":"null"},{"type":"object"}]}
            },
            "properties":{
                "direct":{"oneOf":[{"type":"null"},{"type":"object"}]},
                "reference":{"$ref":"#/$defs/union"},
                "dynamic":{"$dynamicRef":"#T"}
            },
            "additionalProperties":{"items":{"$ref":"#/$defs/union"}}
        }"##,
    );
    let compiled: CompiledSchema = compile(&schema);
    let expected: Vec<(usize, usize)> = vec![(0, 0), (1, 1), (1, 1), (1, 1), (2, 2)];
    let actual: Vec<(usize, usize)> = [
        json!({"direct": null, "reference": null, "dynamic": null, "items": [null]}),
        json!({"direct": {}}),
        json!({"reference": {}}),
        json!({"dynamic": {}}),
        json!({"items": [{}, null, {}]}),
    ]
    .iter()
    .map(|instance| {
        let (_, recorded) = compiled.validate_recording_at(&[compiled.root], instance);
        let mut chosen: UnionChoices = UnionChoices::default();
        compiled.choose_in(compiled.root, &[], instance, &mut chosen);
        (recorded.len(), chosen.len())
    })
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_branch_with_a_rejecting_type_counts_towards_the_depth_limit() {
    // The first branch starts with a `type` that rejects the instance, and neither is a leaf: at
    // depth 1 the first is already too deep.
    let schema: JsonSchema = schema(
        r#"{"oneOf":[{"type":"object","properties":{"a":{}}},{"type":"integer","allOf":[{}]}]}"#,
    );
    let expected: Vec<(bool, Vec<String>)> =
        vec![(false, vec!["/oneOf/0".to_string()]), (true, vec![])];
    let actual: Vec<(bool, Vec<String>)> = (1..=2)
        .map(|max_depth| {
            let (valid, errors): (bool, ValidationResult) = built_outcomes(
                &schema,
                &CompiledSchema::builder().max_depth(Some(max_depth)),
                &[json!(1)],
            )
            .remove(0);
            let too_deep: Vec<String> = errors
                .err()
                .iter()
                .flat_map(|errors| errors.iter())
                .filter(|error| {
                    matches!(error.kind(), ValidationErrorKind::DepthLimitExceeded { .. })
                })
                .map(|error| error.keyword_location().to_string())
                .collect();
            (valid, too_deep)
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn string_leaves_give_the_verdicts_and_errors_of_the_general_path() {
    let mut keywords: Vec<String> = [
        r#""type":"string""#,
        r#""type":["integer","null"]"#,
        r#""enum":["ab","abcd",7]"#,
        r#""const":"ab""#,
        r#""pattern":"^a""#,
        r#""format":"date""#,
        r#""minimum":5"#,
        r#""type":"string","minLength":2,"maxLength":3"#,
        r#""type":"string","minLength":3,"maxLength":3,"pattern":"^a""#,
        r#""type":["string","null"],"maxLength":4,"enum":["ab","abcde",null]"#,
    ]
    .map(String::from)
    .to_vec();
    for limit in 0..=9 {
        keywords.push(format!(r#""minLength":{limit}"#));
        keywords.push(format!(r#""maxLength":{limit}"#));
    }
    // Of one to four bytes a code point, so each limit is met and broken with the byte length
    // deciding it and with the code points counted.
    let mut instances: Vec<Value> = vec![json!({"a": 7}), json!({"a": null}), json!({"a": []})];
    for character in ["a", "\u{e9}", "\u{20ac}", "\u{1f600}"] {
        instances.extend((0..=9).map(|count| json!({"a": character.repeat(count)})));
    }
    instances.extend(
        ["ab", "abc", "abcd", "abcde", "a\u{1f600}", "2024-02-30"].map(|s| json!({"a": s})),
    );
    for keywords in keywords {
        let [expected, actual]: [Vec<(bool, ValidationResult)>; 2] =
            [r#","maxProperties":1000"#, ""].map(|more| {
                built_outcomes(
                    &schema(&format!(r#"{{"properties":{{"a":{{{keywords}{more}}}}}}}"#)),
                    &CompiledSchema::builder(),
                    &instances,
                )
            });
        assert_eq!(expected, actual, "{keywords}");
    }
}

#[test]
fn reference_leaf_under_unevaluated_items_keeps_annotations() {
    let schema: JsonSchema = schema(
        r##"{"$defs":{"ints":{"items":{"type":"integer"}}},"properties":{"a":{"allOf":[{"$ref":"#/$defs/ints"}],"unevaluatedItems":false}}}"##,
    );
    let expected: Vec<bool> = vec![true, false];
    let compiled: CompiledSchema = compile(&schema);
    let actual: Vec<bool> = [json!({"a": [1, 2]}), json!({"a": [1, "x"]})]
        .iter()
        .map(|instance| compiled.is_valid(instance))
        .collect();
    assert_eq!(expected, actual);
}

/// `levels` objects nested under `next`, the innermost holding `list`.
fn nested_lists(levels: usize, list: &Value) -> Value {
    let mut value: Value = json!({"list": list});
    for _ in 1..levels {
        value = json!({"next": value});
    }
    value
}

#[test]
fn array_leaf_matches_general_path_at_the_depth_limit() {
    let (leaf, general) = array_leaf_pair(r#"{"items":{"type":"integer"}}"#);
    // Each object level costs two evaluation levels; the root reaches `a` through one `$ref`
    // or two, so `list` lands on either parity, the last level below the limit included.
    let recursive = |list: &str, root: &str| -> CompiledSchema {
        let a: String =
            format!(r##"{{"properties":{{"next":{{"$ref":"#/$defs/a"}},"list":{list}}}}}"##);
        let defs: String = format!(r##"{{"a":{a},"b":{{"$ref":"#/$defs/a"}}}}"##);
        compile(&schema(&format!(
            r##"{{"$defs":{defs},"$ref":"#/$defs/{root}"}}"##
        )))
    };
    let is_depth = |result: &ValidationResult| -> bool {
        let depth: ValidationErrorKind =
            ValidationErrorKind::DepthLimitExceeded { limit: DEPTH_LIMIT };
        result
            .as_ref()
            .is_err_and(|errors| errors.iter().any(|error| *error.kind() == depth))
    };
    let lists: [Value; 3] = [json!([1]), json!([]), json!(["x"])];
    for root in ["a", "b"] {
        let leaf: CompiledSchema = recursive(&leaf, root);
        let general: CompiledSchema = recursive(&general, root);
        let mut too_deep: bool = false;
        for levels in 1..=DEPTH_LIMIT / 2 + 2 {
            for list in &lists {
                let instance: Value = nested_lists(levels, list);
                let expected: (ValidationResult, bool) =
                    (general.validate(&instance), general.is_valid(&instance));
                let actual: (ValidationResult, bool) =
                    (leaf.validate(&instance), leaf.is_valid(&instance));
                too_deep |= is_depth(&expected.0);
                assert_eq!(expected, actual, "via {root}, {levels} levels, list {list}");
            }
        }
        assert!(
            too_deep,
            "via {root}, the deepest instances pass the depth limit"
        );
    }
}

/// Asserts that `wrapper` (a schema with `{list}` where the list schema goes) gives the same
/// errors and verdicts with `list` as with `list` plus `uniqueItems` (the general path), in
/// every draft of `versions`, and that `list` compiles to an array leaf there.
fn assert_array_leaf_matches_general_path(
    wrapper: &str,
    list: &str,
    versions: &[SpecVersion],
    instances: &[Value],
) {
    let (leaf, general) = array_leaf_pair(list);
    for &version in versions {
        let leaf: CompiledSchema = compile(&schema_in(&wrapper.replace("{list}", &leaf), version));
        let general: CompiledSchema =
            compile(&schema_in(&wrapper.replace("{list}", &general), version));
        let array_leaves: usize = leaf
            .nodes
            .iter()
            .filter(|node| node.leaf_levels == 2)
            .count();
        assert_eq!(1, array_leaves, "{version:?}: {list} is one array leaf");
        for instance in instances {
            let expected: (ValidationResult, bool) =
                (general.validate(instance), general.is_valid(instance));
            let actual: (ValidationResult, bool) =
                (leaf.validate(instance), leaf.is_valid(instance));
            assert_eq!(expected, actual, "{version:?} on {instance}");
        }
    }
}

#[test]
fn array_leaf_under_additional_properties_matches_general_path() {
    let list: &str = r#"{"items":{"type":"integer","minimum":0},"minItems":1,"maxItems":3}"#;
    let instances: Vec<Value> = vec![
        json!({"a": [1, 2], "b": [0]}),
        json!({"a": [1, 2], "b": []}),
        json!({"a": [1, 2, 3, 4], "b": [-1, "x"]}),
        json!({"a": "not an array", "b": [[1], {"a": 1}]}),
        json!({"known": "skipped", "a": [2.5]}),
        json!({}),
    ];
    assert_array_leaf_matches_general_path(
        r#"{"properties":{"known":{}},"additionalProperties":{list}}"#,
        list,
        &VERSIONS,
        &instances,
    );
    // Without `properties`, closed by `additionalProperties` alone.
    assert_array_leaf_matches_general_path(
        r#"{"additionalProperties":{list}}"#,
        list,
        &VERSIONS,
        &instances,
    );
}

// `patternProperties` never takes the array-leaf fast path (it evaluates each matched member
// in full), so this test pins only the verdict and errors there, not a fast path.
#[test]
fn array_leaf_under_pattern_properties_matches_general_path() {
    let list: &str = r#"{"items":{"type":"string","maxLength":2},"maxItems":2}"#;
    let instances: Vec<Value> = vec![
        json!({"l1": ["a", "bc"], "l2": [], "other": 1}),
        json!({"l1": ["abc"], "l2": ["a", "b", "c"]}),
        json!({"l1": [1, null], "l2": "not an array"}),
        json!({"other": [1, 2, 3]}),
        json!({}),
    ];
    // Alone, and beside `properties` and `additionalProperties` (a member both match).
    for wrapper in [
        r#"{"patternProperties":{"^l":{list}}}"#,
        r#"{"properties":{"l1":{"type":"array"}},"patternProperties":{"^l":{list}},"additionalProperties":false}"#,
    ] {
        assert_array_leaf_matches_general_path(wrapper, list, &VERSIONS, &instances);
    }
}

#[test]
fn array_leaf_of_empty_tuple_and_additional_items_matches_general_path() {
    // Array-form `items` with no schemas: `additionalItems` checks every item (drafts 4 to
    // 2019-09; 2020-12 has no array-form `items`).
    let drafts: [SpecVersion; 4] = [
        SpecVersion::Draft04,
        SpecVersion::Draft06,
        SpecVersion::Draft07,
        SpecVersion::Draft201909,
    ];
    let instances: Vec<Value> = vec![
        json!({"list": []}),
        json!({"list": [1, 2]}),
        json!({"list": [1, "x", 3]}),
        json!({"list": [1.5, null]}),
        json!({"list": {"0": 1}}),
        json!({}),
    ];
    for list in [
        r#"{"items":[],"additionalItems":{"type":"integer"},"maxItems":2}"#,
        r#"{"items":[],"additionalItems":false}"#,
    ] {
        assert_array_leaf_matches_general_path(
            r#"{"properties":{"list":{list}}}"#,
            list,
            &drafts,
            &instances,
        );
        assert_array_leaf_matches_general_path(
            r#"{"items":{list}}"#,
            list,
            &drafts,
            &[
                json!([[], [1], [1, 2]]),
                json!([[1, "x"], "not an array", [1, 2, 3]]),
            ],
        );
    }
}

#[test]
fn array_leaf_of_items_false_matches_general_path() {
    // Boolean schemas from draft 6 on.
    let drafts: [SpecVersion; 4] = [
        SpecVersion::Draft06,
        SpecVersion::Draft07,
        SpecVersion::Draft201909,
        SpecVersion::Draft202012,
    ];
    let instances: Vec<Value> = vec![
        json!({"list": []}),
        json!({"list": [1]}),
        json!({"list": [1, "x"]}),
        json!({"list": "not an array"}),
        json!({}),
    ];
    for list in [r#"{"items":false}"#, r#"{"items":false,"minItems":1}"#] {
        assert_array_leaf_matches_general_path(
            r#"{"properties":{"list":{list}}}"#,
            list,
            &drafts,
            &instances,
        );
        assert_array_leaf_matches_general_path(
            r#"{"additionalProperties":{list}}"#,
            list,
            &drafts,
            &instances,
        );
    }
}

// --- Fast paths of string keywords ---

#[test]
fn min_length_decided_from_byte_length_and_by_counting() {
    let s: JsonSchema = schema(r#"{"minLength":2}"#);
    let compiled: CompiledSchema = compile(&s);
    let expected: Vec<ValidationResult> = vec![
        Ok(()),
        Ok(()),
        Err(vec![ValidationError::new(
            ValidationErrorKind::TooShort {
                min_length: 2,
                actual_length: 1,
            },
            root(),
            kl("/minLength"),
        )]),
    ];
    let actual: Vec<ValidationResult> = vec![
        compiled.validate(&json!("abcdefgh")),
        compiled.validate(&json!("éé")),
        compiled.validate(&json!("😀")),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn simple_pattern_and_regex_fallback_report_alike() {
    let s: JsonSchema = schema(r#"{"items":{"pattern":"^[a-z]+$"}}"#);
    let expected: ValidationResult = Err(vec![
        ValidationError::new(
            ValidationErrorKind::PatternMismatch {
                pattern: "^[a-z]+$".into(),
                value: "ab1".to_string(),
            },
            ptr("/1"),
            kl("/items/pattern"),
        ),
        ValidationError::new(
            ValidationErrorKind::PatternMismatch {
                pattern: "^[a-z]+$".into(),
                value: "abé".to_string(),
            },
            ptr("/3"),
            kl("/items/pattern"),
        ),
    ]);
    let actual: ValidationResult = compile(&s).validate(&json!(["abc", "ab1", "ab", "abé"]));
    assert_eq!(expected, actual);
}

#[test]
fn property_names_reuses_its_buffer_for_each_name() {
    let s: JsonSchema = schema(r#"{"propertyNames":{"maxLength":2}}"#);
    let expected: ValidationResult = Err(vec![
        ValidationError::new(
            ValidationErrorKind::InvalidPropertyName {
                property: "abc".to_string(),
            },
            ptr("/abc"),
            kl("/propertyNames"),
        ),
        ValidationError::new(
            ValidationErrorKind::InvalidPropertyName {
                property: "long".to_string(),
            },
            ptr("/long"),
            kl("/propertyNames"),
        ),
    ]);
    let actual: ValidationResult =
        compile(&s).validate(&json!({"abc": 1, "ab": 2, "long": 3, "x": 4}));
    assert_eq!(expected, actual);
}

#[test]
fn shared_enum_list_reports_each_schema_alike() {
    let s: JsonSchema = schema(r#"{"properties":{"a":{"enum":["x",1]},"b":{"enum":["x",1]}}}"#);
    let not_in_enum = |path: &str| {
        ValidationError::new(
            ValidationErrorKind::NotInEnum {
                invalid_value: "2".to_string(),
                allowed: ["\"x\"".to_string(), "1".to_string()].into(),
            },
            ptr(path),
            kl(&format!("/properties{path}/enum")),
        )
    };
    let expected: ValidationResult = Err(vec![not_in_enum("/a"), not_in_enum("/b")]);
    let actual: ValidationResult = compile(&s).validate(&json!({"a": 2, "b": 2}));
    assert_eq!(expected, actual);
}

/// Where each `NotInEnum` error's `allowed` list lives, in error order.
fn allowed_lists(errors: &[ValidationError]) -> Vec<*const String> {
    errors
        .iter()
        .filter_map(|error| match error.kind() {
            ValidationErrorKind::NotInEnum { allowed, .. } => Some(allowed.as_ptr()),
            _ => None,
        })
        .collect()
}

/// Every error against one `enum` shares its list instead of copying it, so many errors
/// against a large `enum` cost linear memory.
#[test]
fn validate_enum_errors_share_one_allowed_list() {
    let compiled: CompiledSchema = compile(&schema(r#"{"items":{"enum":["a","b","c"]}}"#));
    let errors: Vec<ValidationError> = compiled
        .validate(&json!([1, 2, 3, 4]))
        .expect_err("no item is in the enum");
    let actual: Vec<*const String> = allowed_lists(&errors);
    let expected: Vec<*const String> = vec![actual[0]; 4];
    assert_eq!(expected, actual);
}

#[test]
fn iter_errors_enum_errors_share_one_allowed_list() {
    let compiled: CompiledSchema = compile(&schema(r#"{"items":{"enum":["a","b","c"]}}"#));
    let errors: Vec<ValidationError> = compiled.iter_errors(&json!([1, 2, 3, 4])).collect();
    let actual: Vec<*const String> = allowed_lists(&errors);
    let expected: Vec<*const String> = vec![actual[0]; 4];
    assert_eq!(expected, actual);
}

#[test]
fn validate_mut_with_defaults_enum_errors_share_one_allowed_list() {
    let compiled: CompiledSchema = compile_with_defaults(&schema(
        r#"{"properties":{"a":{"default":1}},"additionalProperties":{"enum":["a","b"]}}"#,
    ));
    let mut instance: Value = json!({"x": 1, "y": 2, "z": 3});
    let errors: Vec<ValidationError> = compiled
        .validate_mut(&mut instance)
        .expect_err("no extra property is in the enum");
    let actual: Vec<*const String> = allowed_lists(&errors);
    let expected: Vec<*const String> = vec![actual[0]; 3];
    assert_eq!(expected, actual);
}

/// Equal `enum` lists in different schemas are one list, shared by their errors too.
#[test]
fn equal_enum_lists_share_one_allowed_list() {
    let compiled: CompiledSchema = compile(&schema(
        r#"{"properties":{"a":{"enum":["x",1]},"b":{"enum":["x",1]}}}"#,
    ));
    let errors: Vec<ValidationError> = compiled
        .validate(&json!({"a": 2, "b": 2}))
        .expect_err("neither value is in the enum");
    let actual: Vec<*const String> = allowed_lists(&errors);
    let expected: Vec<*const String> = vec![actual[0]; 2];
    assert_eq!(expected, actual);
}

/// Different `enum` lists keep their own lists.
#[test]
fn different_enum_lists_keep_separate_allowed_lists() {
    let compiled: CompiledSchema = compile(&schema(
        r#"{"properties":{"a":{"enum":["x",1]},"b":{"enum":["y",1]}}}"#,
    ));
    let errors: Vec<ValidationError> = compiled
        .validate(&json!({"a": 2, "b": 2}))
        .expect_err("neither value is in the enum");
    let lists: Vec<*const String> = allowed_lists(&errors);
    let expected: bool = true;
    let actual: bool = lists.len() == 2 && lists[0] != lists[1];
    assert_eq!(expected, actual);
}

// --- ECMA-262 patterns the `u` grammar refuses ---

/// Where each `NotConst` error's `expected` string lives, in error order.
fn const_strings(errors: &[ValidationError]) -> Vec<*const u8> {
    errors
        .iter()
        .filter_map(|error| match error.kind() {
            ValidationErrorKind::NotConst { expected, .. } => Some(expected.as_ptr()),
            _ => None,
        })
        .collect()
}

/// Every error against one `const` shares its serialized value instead of serializing it
/// again, so many errors against a large `const` cost linear time and memory.
#[test]
fn validate_const_errors_share_one_expected_string() {
    let compiled: CompiledSchema = compile(&schema(r#"{"items":{"const":["a","b","c"]}}"#));
    let errors: Vec<ValidationError> = compiled
        .validate(&json!([1, 2, 3, 4]))
        .expect_err("no item equals the const");
    let actual: Vec<*const u8> = const_strings(&errors);
    let expected: Vec<*const u8> = vec![actual[0]; 4];
    assert_eq!(expected, actual);
}

#[test]
fn iter_errors_const_errors_share_one_expected_string() {
    let compiled: CompiledSchema = compile(&schema(r#"{"items":{"const":["a","b","c"]}}"#));
    let errors: Vec<ValidationError> = compiled.iter_errors(&json!([1, 2, 3, 4])).collect();
    let actual: Vec<*const u8> = const_strings(&errors);
    let expected: Vec<*const u8> = vec![actual[0]; 4];
    assert_eq!(expected, actual);
}

#[test]
fn validate_mut_with_defaults_const_errors_share_one_expected_string() {
    let compiled: CompiledSchema = compile_with_defaults(&schema(
        r#"{"properties":{"a":{"default":1}},"additionalProperties":{"const":{"k":[1,2]}}}"#,
    ));
    let mut instance: Value = json!({"x": 1, "y": 2, "z": 3});
    let errors: Vec<ValidationError> = compiled
        .validate_mut(&mut instance)
        .expect_err("no extra property equals the const");
    let actual: Vec<*const u8> = const_strings(&errors);
    let expected: Vec<*const u8> = vec![actual[0]; 3];
    assert_eq!(expected, actual);
}

/// Every draft with `const` (06 on) shares it, through `#/definitions` and `#/$defs` alike,
/// and the shared string is the serialized value.
#[test]
fn const_errors_share_one_expected_string_in_every_draft() {
    for (version, defs) in [
        (SpecVersion::Draft06, "definitions"),
        (SpecVersion::Draft07, "definitions"),
        (SpecVersion::Draft201909, "$defs"),
        (SpecVersion::Draft202012, "$defs"),
    ] {
        let compiled: CompiledSchema = compile(&schema_in(
            &format!(
                r##"{{"{defs}":{{"c":{{"const":{{"k":[1,"x"]}}}}}},"items":{{"$ref":"#/{defs}/c"}}}}"##
            ),
            version,
        ));
        let errors: Vec<ValidationError> = compiled
            .validate(&json!([1, 2, 3]))
            .expect_err("no item equals the const");
        let pointers: Vec<*const u8> = const_strings(&errors);
        let expected: (Vec<*const u8>, Vec<&str>) =
            (vec![pointers[0]; 3], vec![r#"{"k":[1,"x"]}"#; 3]);
        let actual: (Vec<*const u8>, Vec<&str>) = (
            pointers,
            errors
                .iter()
                .filter_map(|error| match error.kind() {
                    ValidationErrorKind::NotConst { expected, .. } => Some(&**expected),
                    _ => None,
                })
                .collect(),
        );
        assert_eq!(expected, actual, "{version:?}");
    }
}

/// The causes a failing `anyOf` reports against one `const` share it too.
#[test]
fn const_errors_under_a_failing_any_of_share_one_expected_string() {
    let compiled: CompiledSchema = compile(&schema(
        r#"{"items":{"anyOf":[{"const":"a"},{"type":"string"}]}}"#,
    ));
    let errors: Vec<ValidationError> = compiled
        .validate(&json!([1, 2, 3]))
        .expect_err("no item is a string");
    let actual: Vec<*const u8> = errors
        .iter()
        .flat_map(|error| match error.kind() {
            ValidationErrorKind::NoSubschemaMatched { causes, .. } => const_strings(causes),
            _ => Vec::new(),
        })
        .collect();
    let expected: Vec<*const u8> = vec![actual[0]; 3];
    assert_eq!(expected, actual);
}

/// Different `const` keywords keep their own strings.
#[test]
fn different_consts_keep_separate_expected_strings() {
    let compiled: CompiledSchema = compile(&schema(
        r#"{"properties":{"a":{"const":"x"},"b":{"const":"y"}}}"#,
    ));
    let errors: Vec<ValidationError> = compiled
        .validate(&json!({"a": 2, "b": 2}))
        .expect_err("neither value equals its const");
    let strings: Vec<*const u8> = const_strings(&errors);
    let expected: bool = true;
    let actual: bool = strings.len() == 2 && strings[0] != strings[1];
    assert_eq!(expected, actual);
}

/// A `const` that never fails is never serialized, and one that does is serialized as written.
#[test]
fn const_error_reports_the_serialized_value() {
    let compiled: CompiledSchema = compile(&schema(
        r#"{"properties":{"a":{"const":{"b":[1.5,null,"s"]}},"z":{"const":1}}}"#,
    ));
    let errors: Vec<ValidationError> = compiled
        .validate(&json!({"a": 2, "z": 1}))
        .expect_err("a misses its const");
    let expected: Vec<String> =
        vec![r#"/a: value 2 does not match const (expected: {"b":[1.5,null,"s"]})"#.to_string()];
    let actual: Vec<String> = errors.iter().map(ToString::to_string).collect();
    assert_eq!(expected, actual);
}

/// Where each `PatternMismatch` error's `pattern` lives, in error order.
fn pattern_strings(errors: &[ValidationError]) -> Vec<*const u8> {
    errors
        .iter()
        .filter_map(|error| match error.kind() {
            ValidationErrorKind::PatternMismatch { pattern, .. } => Some(pattern.as_ptr()),
            _ => None,
        })
        .collect()
}

/// Every error against one `pattern` shares its source instead of copying it.
#[test]
fn validate_pattern_errors_share_one_pattern_string() {
    let compiled: CompiledSchema = compile(&schema(r#"{"items":{"pattern":"^[a-z]+$"}}"#));
    let errors: Vec<ValidationError> = compiled
        .validate(&json!(["1", "2", "3", "4"]))
        .expect_err("no item matches");
    let actual: Vec<*const u8> = pattern_strings(&errors);
    let expected: Vec<*const u8> = vec![actual[0]; 4];
    assert_eq!(expected, actual);
}

#[test]
fn iter_errors_pattern_errors_share_one_pattern_string() {
    let compiled: CompiledSchema = compile(&schema(r#"{"items":{"pattern":"^[a-z]+$"}}"#));
    let errors: Vec<ValidationError> = compiled.iter_errors(&json!(["1", "2", "3", "4"])).collect();
    let actual: Vec<*const u8> = pattern_strings(&errors);
    let expected: Vec<*const u8> = vec![actual[0]; 4];
    assert_eq!(expected, actual);
}

/// Equal patterns in different schemas compile once, so their errors share one source too.
#[test]
fn equal_patterns_share_one_pattern_string() {
    let compiled: CompiledSchema = compile(&schema(
        r#"{"properties":{"a":{"pattern":"^x"},"b":{"pattern":"^x"}}}"#,
    ));
    let errors: Vec<ValidationError> = compiled
        .validate(&json!({"a": "y", "b": "y"}))
        .expect_err("neither value matches");
    let actual: Vec<*const u8> = pattern_strings(&errors);
    let expected: Vec<*const u8> = vec![actual[0]; 2];
    assert_eq!(expected, actual);
}

/// Different patterns keep their own sources.
#[test]
fn different_patterns_keep_separate_pattern_strings() {
    let compiled: CompiledSchema = compile(&schema(
        r#"{"properties":{"a":{"pattern":"^x"},"b":{"pattern":"^z"}}}"#,
    ));
    let errors: Vec<ValidationError> = compiled
        .validate(&json!({"a": "y", "b": "y"}))
        .expect_err("neither value matches");
    let strings: Vec<*const u8> = pattern_strings(&errors);
    let expected: bool = true;
    let actual: bool = strings.len() == 2 && strings[0] != strings[1];
    assert_eq!(expected, actual);
}

/// Parses the schema `value` with the default settings.
fn schema_value(value: &Value) -> JsonSchema {
    schema(&value.to_string())
}

/// `{"pattern": pattern}` validating the string `text`.
fn pattern_result(pattern: &str, text: &str) -> Result<(), ValidateError> {
    validate(&schema_value(&json!({ "pattern": pattern })), &json!(text))
}

/// `{"patternProperties": {pattern: {"type": "integer"}}}` validating `{key: "x"}`.
fn pattern_properties_result(pattern: &str, key: &str) -> Result<(), ValidateError> {
    let schema: JsonSchema =
        schema_value(&json!({ "patternProperties": { pattern: { "type": "integer" } } }));
    validate(&schema, &json!({ key: "x" }))
}

/// A draft 7 `{"format": "regex"}` (asserted by default) validating the string `value`.
fn format_regex_result(value: &str) -> ValidationResult {
    validate_usable(
        &schema_in(r#"{"format":"regex"}"#, SpecVersion::Draft07),
        &json!(value),
    )
}

/// The error of a `pattern` (at `location`, `/pattern`) or `patternProperties` key that does not
/// compile.
fn invalid_pattern_in_schema(pattern: &str, location: &JsonPointer) -> Result<(), ValidateError> {
    Err(ValidateError::Schema(SchemaError::Compile(
        CompileErrors::new(CompileError::InvalidPattern {
            location: location.to_string(),
            pattern: pattern.to_string(),
            reason: regex_reason(pattern),
        }),
    )))
}

/// The location of the `patternProperties` key `pattern`.
fn pattern_properties_key(pattern: &str) -> JsonPointer {
    root().push("patternProperties").push(pattern)
}

fn invalid_regex_format(value: &str) -> ValidationResult {
    Err(vec![ValidationError::new(
        ValidationErrorKind::InvalidFormat {
            format: "regex".to_string(),
            value: Value::String(value.to_string()),
        },
        root(),
        kl("/format"),
    )])
}

#[test]
fn pattern_accepts_escaped_hyphen() {
    let actual: Result<(), ValidateError> = pattern_result(r"^a\-b$", "a-b");
    let expected: Result<(), ValidateError> = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn pattern_accepts_escaped_colon() {
    let actual: Result<(), ValidateError> = pattern_result(r"\:", "x:y");
    let expected: Result<(), ValidateError> = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn pattern_accepts_escaped_quote() {
    let actual: Result<(), ValidateError> = pattern_result(r#"\""#, r#"say "hi""#);
    let expected: Result<(), ValidateError> = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn pattern_accepts_lone_brace() {
    let actual: Result<(), ValidateError> = pattern_result("^a{$", "a{");
    let expected: Result<(), ValidateError> = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn pattern_accepts_lone_bracket() {
    let actual: Result<(), ValidateError> = pattern_result("^]$", "]");
    let expected: Result<(), ValidateError> = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn pattern_rejects_escaped_underscore() {
    let actual: Result<(), ValidateError> = pattern_result(r"a\_b", "a_b");
    let expected: Result<(), ValidateError> = invalid_pattern_in_schema(r"a\_b", &ptr("/pattern"));
    assert_eq!(expected, actual);
}

#[test]
fn pattern_rejects_escaped_letter_a() {
    let actual: Result<(), ValidateError> = pattern_result(r"\a", "a");
    let expected: Result<(), ValidateError> = invalid_pattern_in_schema(r"\a", &ptr("/pattern"));
    assert_eq!(expected, actual);
}

#[test]
fn pattern_rejects_escaped_letter_e() {
    let actual: Result<(), ValidateError> = pattern_result(r"\e", "e");
    let expected: Result<(), ValidateError> = invalid_pattern_in_schema(r"\e", &ptr("/pattern"));
    assert_eq!(expected, actual);
}

#[test]
fn pattern_properties_accepts_escaped_hyphen() {
    let actual: Result<(), ValidateError> = pattern_properties_result(r"^a\-b$", "a-b");
    let expected: Result<(), ValidateError> = Err(ValidateError::Instance(vec![expected_integer(
        "/a-b",
        "/patternProperties/^a\\-b$/type",
        "string",
    )]));
    assert_eq!(expected, actual);
}

#[test]
fn pattern_properties_accepts_escaped_colon() {
    let actual: Result<(), ValidateError> = pattern_properties_result(r"\:", "x:y");
    let expected: Result<(), ValidateError> = Err(ValidateError::Instance(vec![expected_integer(
        "/x:y",
        "/patternProperties/\\:/type",
        "string",
    )]));
    assert_eq!(expected, actual);
}

#[test]
fn pattern_properties_accepts_escaped_quote() {
    let actual: Result<(), ValidateError> = pattern_properties_result(r#"\""#, r#"say "hi""#);
    let expected: Result<(), ValidateError> = Err(ValidateError::Instance(vec![expected_integer(
        r#"/say "hi""#,
        "/patternProperties/\\\"/type",
        "string",
    )]));
    assert_eq!(expected, actual);
}

#[test]
fn pattern_properties_accepts_lone_brace() {
    let actual: Result<(), ValidateError> = pattern_properties_result("^a{$", "a{");
    let expected: Result<(), ValidateError> = Err(ValidateError::Instance(vec![expected_integer(
        "/a{",
        "/patternProperties/^a{$/type",
        "string",
    )]));
    assert_eq!(expected, actual);
}

#[test]
fn pattern_properties_accepts_lone_bracket() {
    let actual: Result<(), ValidateError> = pattern_properties_result("^]$", "]");
    let expected: Result<(), ValidateError> = Err(ValidateError::Instance(vec![expected_integer(
        "/]",
        "/patternProperties/^]$/type",
        "string",
    )]));
    assert_eq!(expected, actual);
}

#[test]
fn pattern_properties_rejects_escaped_underscore() {
    let actual: Result<(), ValidateError> = pattern_properties_result(r"a\_b", "a_b");
    let expected: Result<(), ValidateError> =
        invalid_pattern_in_schema(r"a\_b", &pattern_properties_key(r"a\_b"));
    assert_eq!(expected, actual);
}

#[test]
fn pattern_properties_rejects_escaped_letter_a() {
    let actual: Result<(), ValidateError> = pattern_properties_result(r"\a", "a");
    let expected: Result<(), ValidateError> =
        invalid_pattern_in_schema(r"\a", &pattern_properties_key(r"\a"));
    assert_eq!(expected, actual);
}

#[test]
fn pattern_properties_rejects_escaped_letter_e() {
    let actual: Result<(), ValidateError> = pattern_properties_result(r"\e", "e");
    let expected: Result<(), ValidateError> =
        invalid_pattern_in_schema(r"\e", &pattern_properties_key(r"\e"));
    assert_eq!(expected, actual);
}

/// The error of a `pattern` (at `location`) that quantifies an assertion: `regress` accepts a
/// quantified `\b` or `\B`, so the reason is the one it gives for `^*`.
fn quantified_assertion_in_schema(
    pattern: &str,
    location: &JsonPointer,
) -> Result<(), ValidateError> {
    Err(ValidateError::Schema(SchemaError::Compile(
        CompileErrors::new(CompileError::InvalidPattern {
            location: location.to_string(),
            pattern: pattern.to_string(),
            reason: regex_reason("^*"),
        }),
    )))
}

#[test]
fn pattern_rejects_quantified_word_boundary() {
    let actual: Result<(), ValidateError> = pattern_result(r"a\b+", "a");
    let expected: Result<(), ValidateError> =
        quantified_assertion_in_schema(r"a\b+", &ptr("/pattern"));
    assert_eq!(expected, actual);
}

#[test]
fn pattern_rejects_braced_quantified_non_word_boundary() {
    let actual: Result<(), ValidateError> = pattern_result(r"\B{2}", "a");
    let expected: Result<(), ValidateError> =
        quantified_assertion_in_schema(r"\B{2}", &ptr("/pattern"));
    assert_eq!(expected, actual);
}

#[test]
fn pattern_rejects_quantified_anchor() {
    let actual: Result<(), ValidateError> = pattern_result("^*", "a");
    let expected: Result<(), ValidateError> =
        quantified_assertion_in_schema("^*", &ptr("/pattern"));
    assert_eq!(expected, actual);
}

#[test]
fn pattern_accepts_quantified_group_holding_word_boundary() {
    let actual: Result<(), ValidateError> = pattern_result(r"(?:\b)+a", "a");
    let expected: Result<(), ValidateError> = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn pattern_properties_rejects_quantified_word_boundary() {
    let actual: Result<(), ValidateError> = pattern_properties_result(r"\b*", "a");
    let expected: Result<(), ValidateError> =
        quantified_assertion_in_schema(r"\b*", &pattern_properties_key(r"\b*"));
    assert_eq!(expected, actual);
}

#[test]
fn pattern_properties_rejects_lazy_quantified_non_word_boundary() {
    let actual: Result<(), ValidateError> = pattern_properties_result(r"\B+?", "a");
    let expected: Result<(), ValidateError> =
        quantified_assertion_in_schema(r"\B+?", &pattern_properties_key(r"\B+?"));
    assert_eq!(expected, actual);
}

#[test]
fn pattern_properties_accepts_backspace_class_quantified() {
    let actual: Result<(), ValidateError> = pattern_properties_result(r"^[\b]*a$", "a");
    let expected: Result<(), ValidateError> = Err(ValidateError::Instance(vec![expected_integer(
        "/a",
        "/patternProperties/^[\\b]*a$/type",
        "string",
    )]));
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_accepts_escaped_hyphen() {
    let actual: ValidationResult = format_regex_result(r"^a\-b$");
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_accepts_escaped_colon() {
    let actual: ValidationResult = format_regex_result(r"\:");
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_accepts_escaped_quote() {
    let actual: ValidationResult = format_regex_result(r#"\""#);
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_accepts_lone_brace() {
    let actual: ValidationResult = format_regex_result("^a{$");
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_accepts_lone_bracket() {
    let actual: ValidationResult = format_regex_result("^]$");
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_rejects_escaped_underscore() {
    let actual: ValidationResult = format_regex_result(r"a\_b");
    let expected: ValidationResult = invalid_regex_format(r"a\_b");
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_rejects_escaped_letter_a() {
    let actual: ValidationResult = format_regex_result(r"\a");
    let expected: ValidationResult = invalid_regex_format(r"\a");
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_rejects_escaped_letter_e() {
    let actual: ValidationResult = format_regex_result(r"\e");
    let expected: ValidationResult = invalid_regex_format(r"\e");
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_rejects_quantified_word_boundary() {
    let actual: ValidationResult = format_regex_result(r"a\b+");
    let expected: ValidationResult = invalid_regex_format(r"a\b+");
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_rejects_braced_quantified_non_word_boundary() {
    let actual: ValidationResult = format_regex_result(r"\B{2}");
    let expected: ValidationResult = invalid_regex_format(r"\B{2}");
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_rejects_optional_word_boundary() {
    let actual: ValidationResult = format_regex_result(r"\b?");
    let expected: ValidationResult = invalid_regex_format(r"\b?");
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_rejects_quantified_anchor() {
    let actual: ValidationResult = format_regex_result("^*");
    let expected: ValidationResult = invalid_regex_format("^*");
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_rejects_quantified_lookahead() {
    let actual: ValidationResult = format_regex_result("(?=a)*");
    let expected: ValidationResult = invalid_regex_format("(?=a)*");
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_rejects_quantified_lookbehind() {
    let actual: ValidationResult = format_regex_result("(?<=a)*");
    let expected: ValidationResult = invalid_regex_format("(?<=a)*");
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_accepts_escaped_backslash_before_quantified_b() {
    let actual: ValidationResult = format_regex_result(r"\\b+");
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_accepts_word_boundary_before_lone_brace() {
    let actual: ValidationResult = format_regex_result(r"\b{,2}");
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

// --- User-defined formats ---

/// Compiles `json` (formats asserted when `assert` is set) with the user format `even-length`
/// (a string of an even number of characters).
fn compile_with_even_length(json: &str, assert: bool) -> CompiledSchema {
    let settings: JsonSchemaSettings = if assert {
        JsonSchemaSettings::builder()
            .format_mode(FormatMode::Assertion)
            .build()
    } else {
        JsonSchemaSettings::default()
    };
    let schema: JsonSchema = schema_with(json, &settings);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    CompiledSchema::builder()
        .format("even-length", |s: &str| s.chars().count().is_multiple_of(2))
        .build(&registry)
        .expect("compile")
}

#[test]
fn user_format_rejects_non_member_when_asserted() {
    let compiled: CompiledSchema =
        compile_with_even_length(r#"{"properties":{"a":{"format":"even-length"}}}"#, true);
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::InvalidFormat {
            format: "even-length".to_string(),
            value: Value::String("abc".to_string()),
        },
        ptr("/a"),
        kl("/properties/a/format"),
    )]);
    let actual: ValidationResult = compiled.validate(&json!({"a": "abc"}));
    assert_eq!(expected, actual);
}

#[test]
fn user_format_accepts_member_when_asserted() {
    let compiled: CompiledSchema = compile_with_even_length(r#"{"format":"even-length"}"#, true);
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!("ab"));
    assert_eq!(expected, actual);
}

#[test]
fn user_format_ignores_non_string() {
    let compiled: CompiledSchema = compile_with_even_length(r#"{"format":"even-length"}"#, true);
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!(123));
    assert_eq!(expected, actual);
}

/// 2020-12 records formats as annotations by default, so a user format is not checked.
#[test]
fn user_format_is_not_checked_when_formats_are_annotations() {
    let compiled: CompiledSchema = compile_with_even_length(r#"{"format":"even-length"}"#, false);
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!("abc"));
    assert_eq!(expected, actual);
}

#[test]
fn user_format_replaces_builtin_format_of_same_name() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .format_mode(FormatMode::Assertion)
        .build();
    let schema: JsonSchema = schema_with(r#"{"format":"email"}"#, &settings);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let compiled: CompiledSchema = CompiledSchema::builder()
        .format("email", |_: &str| true)
        .build(&registry)
        .expect("compile");
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!("not an email"));
    assert_eq!(expected, actual);
}

#[test]
fn user_format_registered_twice_keeps_last_check() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .format_mode(FormatMode::Assertion)
        .build();
    let schema: JsonSchema = schema_with(r#"{"format":"x"}"#, &settings);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let compiled: CompiledSchema = CompiledSchema::builder()
        .format("x", |_: &str| false)
        .format("x", |_: &str| true)
        .build(&registry)
        .expect("compile");
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!("anything"));
    assert_eq!(expected, actual);
}

/// The `format-assertion` vocabulary rejects unknown formats, but a user format is known.
#[test]
fn user_format_is_known_under_format_assertion_vocabulary() {
    let meta: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://ex.com/meta",
        "$vocabulary": {
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/format-assertion": true
        }
    });
    let schema: JsonSchema = schema(r#"{"$schema":"https://ex.com/meta","format":"even-length"}"#);
    let registry: Registry<'_> = Registry::builder()
        .document("https://ex.com/meta", meta)
        .build(&schema)
        .expect("build registry");
    let compiled: CompiledSchema = CompiledSchema::builder()
        .format("even-length", |s: &str| s.chars().count().is_multiple_of(2))
        .build(&registry)
        .expect("compile");
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::InvalidFormat {
            format: "even-length".to_string(),
            value: Value::String("abc".to_string()),
        },
        root(),
        kl("/format"),
    )]);
    let actual: ValidationResult = compiled.validate(&json!("abc"));
    assert_eq!(expected, actual);
}

/// Compiles `json` (formats asserted) with the user format `int32` over every instance type.
fn compile_with_int32(json: &str) -> CompiledSchema {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .format_mode(FormatMode::Assertion)
        .build();
    let schema: JsonSchema = schema_with(json, &settings);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    CompiledSchema::builder()
        .value_format("int32", |v: &Value| {
            v.as_i64().is_some_and(|n| i32::try_from(n).is_ok())
        })
        .build(&registry)
        .expect("compile")
}

#[test]
fn value_format_accepts_member_number() {
    let compiled: CompiledSchema = compile_with_int32(r#"{"format":"int32"}"#);
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!(-7));
    assert_eq!(expected, actual);
}

#[test]
fn value_format_rejects_non_member_number() {
    let compiled: CompiledSchema = compile_with_int32(r#"{"properties":{"a":{"format":"int32"}}}"#);
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::InvalidFormat {
            format: "int32".to_string(),
            value: json!(4_294_967_296_i64),
        },
        ptr("/a"),
        kl("/properties/a/format"),
    )]);
    let actual: ValidationResult = compiled.validate(&json!({"a": 4_294_967_296_i64}));
    assert_eq!(expected, actual);
}

/// A value format sees strings too: this one rejects them.
#[test]
fn value_format_checks_strings() {
    let compiled: CompiledSchema = compile_with_int32(r#"{"format":"int32"}"#);
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::InvalidFormat {
            format: "int32".to_string(),
            value: json!("7"),
        },
        root(),
        kl("/format"),
    )]);
    let actual: ValidationResult = compiled.validate(&json!("7"));
    assert_eq!(expected, actual);
}

#[test]
fn value_format_is_valid_matches_validate() {
    let compiled: CompiledSchema = compile_with_int32(r#"{"items":{"format":"int32"}}"#);
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        compiled.is_valid(&json!([1, 2, 3])),
        compiled.is_valid(&json!([1, 2.5, 3])),
    );
    assert_eq!(expected, actual);
}

/// 2020-12 records formats as annotations by default, so a value format is not checked.
#[test]
fn value_format_is_not_checked_when_formats_are_annotations() {
    let schema: JsonSchema = schema(r#"{"format":"int32"}"#);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let compiled: CompiledSchema = CompiledSchema::builder()
        .value_format("int32", |_: &Value| false)
        .build(&registry)
        .expect("compile");
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!(1.5));
    assert_eq!(expected, actual);
}

/// A later registration of the same name replaces the earlier one, whichever kind it is.
#[test]
fn value_format_replaces_string_format_of_same_name() {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .format_mode(FormatMode::Assertion)
        .build();
    let schema: JsonSchema = schema_with(r#"{"format":"x"}"#, &settings);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let compiled: CompiledSchema = CompiledSchema::builder()
        .format("x", |_: &str| true)
        .value_format("x", |v: &Value| v.is_null())
        .build(&registry)
        .expect("compile");
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        compiled.is_valid(&json!(null)),
        compiled.is_valid(&json!("a")),
    );
    assert_eq!(expected, actual);
}

#[test]
fn invalid_format_on_non_string_display() {
    let kind: ValidationErrorKind = ValidationErrorKind::InvalidFormat {
        format: "int32".to_string(),
        value: json!(4_294_967_296_i64),
    };
    let expected: String = "4294967296 is not a valid int32".to_string();
    let actual: String = kind.to_string();
    assert_eq!(expected, actual);
}

// --- Keyword locations ---

#[test]
fn absolute_location_is_omitted_without_an_absolute_id() {
    let schema: JsonSchema = schema(r##"{"$ref":"#/$defs/a","$defs":{"a":{"minimum":2}}}"##);
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::BelowMinimum {
            minimum: num(2),
            actual: num(1),
        },
        root(),
        kl("/$ref/minimum"),
    )]);
    let actual: ValidationResult = validate_usable(&schema, &json!(1));
    assert_eq!(expected, actual);
}

#[test]
fn absolute_location_uses_the_target_resource_id() {
    let schema: JsonSchema = schema(
        r#"{"$id":"https://ex.com/root","$ref":"item","$defs":{"item":{"$id":"item","minimum":2}}}"#,
    );
    let expected: ValidationResult = Err(vec![
        ValidationError::new(
            ValidationErrorKind::BelowMinimum {
                minimum: num(2),
                actual: num(1),
            },
            root(),
            kl("/$ref/minimum"),
        )
        .with_absolute_keyword_location("https://ex.com/item#/minimum"),
    ]);
    let actual: ValidationResult = validate_usable(&schema, &json!(1));
    assert_eq!(expected, actual);
}

#[test]
fn one_of_without_match_reports_causes() {
    let schema: JsonSchema = schema(r#"{"oneOf":[{"type":"string"},{"minimum":5}]}"#);
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::NoSubschemaMatched {
            subschema_count: 2,
            causes: vec![
                expected_string("", "/oneOf/0/type", "number"),
                below_minimum("", "/oneOf/1/minimum", 5, 1),
            ],
        },
        root(),
        kl("/oneOf"),
    )]);
    let actual: ValidationResult = validate_usable(&schema, &json!(1));
    assert_eq!(expected, actual);
}

#[test]
fn dependencies_schema_form_location_names_dependencies_in_2020_12() {
    let schema: JsonSchema = schema(r#"{"dependencies":{"a":{"required":["b"]}}}"#);
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::MissingRequired {
            property: "b".to_string(),
        },
        root(),
        kl("/dependencies/a/required"),
    )]);
    let actual: ValidationResult = validate_usable(&schema, &json!({"a": 1}));
    assert_eq!(expected, actual);
}

// --- Discriminated unions: only the branch the tag picks is evaluated ---

/// A `oneOf` of two shapes told apart by `kind`.
const SHAPES: &str = r#"{"oneOf":[
    {"properties":{"kind":{"const":"circle"},"r":{"type":"number"}},"required":["kind","r"]},
    {"properties":{"kind":{"const":"square"},"side":{"type":"number"}},"required":["kind","side"]}
]}"#;

fn not_const(path: &str, keyword_location: &str, expected: &str, actual: &str) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::NotConst {
            expected: expected.into(),
            actual: actual.to_string(),
        },
        ptr(path),
        ptr(keyword_location),
    )
}

fn expected_number(path: &str, keyword_location: &str, got: &str) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::ExpectedNumber {
            got: got.to_string(),
        },
        ptr(path),
        ptr(keyword_location),
    )
}

fn missing_required_at(keyword_location: &str, property: &str) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::MissingRequired {
            property: property.to_string(),
        },
        root(),
        ptr(keyword_location),
    )
}

#[test]
fn discriminated_one_of_accepts_the_branch_its_tag_picks() {
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult =
        validate_usable(&schema(SHAPES), &json!({"kind": "square", "side": 2}));
    assert_eq!(expected, actual);
}

#[test]
fn discriminated_one_of_reports_every_branch_when_the_picked_branch_fails() {
    let expected: ValidationResult = Err(vec![no_subschema_matched(
        "",
        "/oneOf",
        2,
        vec![
            missing_required_at("/oneOf/0/required", "r"),
            not_const(
                "/kind",
                "/oneOf/0/properties/kind/const",
                "\"circle\"",
                "\"square\"",
            ),
            expected_number("/side", "/oneOf/1/properties/side/type", "string"),
        ],
    )]);
    let actual: ValidationResult =
        validate_usable(&schema(SHAPES), &json!({"kind": "square", "side": "x"}));
    assert_eq!(expected, actual);
}

#[test]
fn discriminated_one_of_with_an_unknown_tag_reports_every_branch() {
    let expected: ValidationResult = Err(vec![no_subschema_matched(
        "",
        "/oneOf",
        2,
        vec![
            missing_required_at("/oneOf/0/required", "r"),
            not_const(
                "/kind",
                "/oneOf/0/properties/kind/const",
                "\"circle\"",
                "\"oval\"",
            ),
            missing_required_at("/oneOf/1/required", "side"),
            not_const(
                "/kind",
                "/oneOf/1/properties/kind/const",
                "\"square\"",
                "\"oval\"",
            ),
        ],
    )]);
    let actual: ValidationResult = validate_usable(&schema(SHAPES), &json!({"kind": "oval"}));
    assert_eq!(expected, actual);
}

#[test]
fn discriminated_one_of_is_valid_rejects_a_failing_picked_branch() {
    let expected: bool = false;
    let actual: bool = compile(&schema(SHAPES)).is_valid(&json!({"kind": "circle", "r": "x"}));
    assert_eq!(expected, actual);
}

#[test]
fn discriminated_one_of_without_the_tag_evaluates_every_branch() {
    let schema: JsonSchema = schema(
        r#"{"oneOf":[{"properties":{"kind":{"const":"a"}}},{"properties":{"kind":{"const":"b"}}}]}"#,
    );
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::MultipleSubschemasMatched {
            subschema_count: 2,
            match_count: 2,
        },
        root(),
        kl("/oneOf"),
    )]);
    let actual: ValidationResult = validate_usable(&schema, &json!({}));
    assert_eq!(expected, actual);
}

#[test]
fn discriminated_any_of_annotates_from_the_picked_branch() {
    let schema: JsonSchema = schema(
        r#"{"anyOf":[
            {"properties":{"kind":{"const":"a"},"x":true}},
            {"properties":{"kind":{"const":"b"},"y":true}}
        ],"unevaluatedProperties":false}"#,
    );
    let expected: ValidationResult = Err(vec![unevaluated("/x", "/unevaluatedProperties", "x")]);
    let actual: ValidationResult = validate_usable(&schema, &json!({"kind": "b", "x": 1, "y": 1}));
    assert_eq!(expected, actual);
}

#[test]
fn discriminated_any_of_through_refs_accepts_the_picked_branch() {
    let schema: JsonSchema = schema(
        r##"{"anyOf":[{"$ref":"#/$defs/A"},{"$ref":"#/$defs/B"}],"$defs":{
            "A":{"properties":{"kind":{"enum":["a1","a2"]},"n":{"type":"integer"}}},
            "B":{"allOf":[{"properties":{"kind":{"const":"b"}}}],"properties":{"n":{"type":"string"}}}
        }}"##,
    );
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = validate_usable(&schema, &json!({"kind": "a2", "n": 1}));
    assert_eq!(expected, actual);
}

/// A union of single-string enums: the instance itself is the tag.
const PARENS: &str = r#"{"oneOf":[{"enum":["always"],"description":"a"},{"const":"avoid"}]}"#;

fn not_in_enum_at(
    keyword_location: &str,
    invalid_value: &str,
    allowed: &[&str],
) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::NotInEnum {
            invalid_value: invalid_value.to_string(),
            allowed: allowed.iter().map(|s| (*s).to_string()).collect(),
        },
        root(),
        kl(keyword_location),
    )
}

#[test]
fn union_discriminated_by_the_instance_accepts_each_listed_string() {
    let expected: (ValidationResult, ValidationResult) = (Ok(()), Ok(()));
    let actual: (ValidationResult, ValidationResult) = (
        validate_usable(&schema(PARENS), &json!("always")),
        validate_usable(&schema(PARENS), &json!("avoid")),
    );
    assert_eq!(expected, actual);
}

#[test]
fn union_discriminated_by_the_instance_reports_every_branch_for_an_unlisted_string() {
    let expected: ValidationResult = Err(vec![no_subschema_matched(
        "",
        "/oneOf",
        2,
        vec![
            not_in_enum_at("/oneOf/0/enum", "\"never\"", &["\"always\""]),
            not_const("", "/oneOf/1/const", "\"avoid\"", "\"never\""),
        ],
    )]);
    let actual: ValidationResult = validate_usable(&schema(PARENS), &json!("never"));
    assert_eq!(expected, actual);
}

#[test]
fn union_discriminated_by_the_instance_reports_every_branch_for_a_non_string() {
    let expected: ValidationResult = Err(vec![no_subschema_matched(
        "",
        "/oneOf",
        2,
        vec![
            not_in_enum_at("/oneOf/0/enum", "1", &["\"always\""]),
            not_const("", "/oneOf/1/const", "\"avoid\"", "1"),
        ],
    )]);
    let actual: ValidationResult = validate_usable(&schema(PARENS), &json!(1));
    assert_eq!(expected, actual);
}

/// `compiled` with every `anyOf` / `oneOf` discriminator removed, so each union evaluates every
/// branch: the slow path the discriminator must agree with.
fn without_discriminators(mut compiled: CompiledSchema) -> CompiledSchema {
    for node in &mut compiled.nodes {
        // Only a discriminated union is a leaf, and what leads to one is again evaluated in full.
        if !node.is_leaf() {
            node.leaf_levels = 0;
        }
        for keyword in &mut node.keywords {
            if let Keyword::AnyOf(union) | Keyword::OneOf(union) = keyword {
                union.discriminator = None;
            }
        }
    }
    compiled
}

/// Whether the root of `compiled` has an `anyOf` / `oneOf` with a discriminator.
fn root_union_is_discriminated(compiled: &CompiledSchema) -> bool {
    compiled
        .node(compiled.root)
        .keywords
        .iter()
        .any(|keyword| match keyword {
            Keyword::AnyOf(union) | Keyword::OneOf(union) => union.discriminator.is_some(),
            _ => false,
        })
}

/// Whether some node of `compiled`, the root or deeper, has an `anyOf` / `oneOf` with a
/// discriminator.
fn some_union_is_discriminated(compiled: &CompiledSchema) -> bool {
    compiled.nodes.iter().any(|node| {
        node.keywords.iter().any(|keyword| match keyword {
            Keyword::AnyOf(union) | Keyword::OneOf(union) => union.discriminator.is_some(),
            _ => false,
        })
    })
}

/// A union whose first branch has `enum` beside `$ref`: Drafts 4 to 7 ignore the sibling, so
/// that branch takes any instance and the union is not discriminated; 2019-09 on apply it.
const REF_SIBLING_UNION: &str = r##"{"anyOf":[{"$ref":"#/definitions/x","enum":["a"]},{"enum":["b"]}],"definitions":{"x":{}}}"##;

/// Unions the instance itself discriminates, each with whether a discriminator is built for it
/// (in Draft 2020-12).
const INSTANCE_UNIONS: [(&str, bool); 9] = [
    (REF_SIBLING_UNION, true),
    // Not at the root: the union of each array item.
    (r#"{"items":{"oneOf":[{"const":"a"},{"const":"b"}]}}"#, true),
    (r#"{"oneOf":[{"enum":["a","b"]},{"enum":["c"]}]}"#, true),
    (
        r#"{"anyOf":[{"type":"string","enum":["a"]},{"type":"string","enum":["b"]}]}"#,
        true,
    ),
    (
        r#"{"oneOf":[{"type":"string","const":"a"},{"type":"string","enum":["b","c"]}]}"#,
        true,
    ),
    (
        r#"{"anyOf":[{"enum":["a"],"minLength":2},{"enum":["b"]}]}"#,
        true,
    ),
    (r#"{"oneOf":[{"const":"a"},{"const":"b"}]}"#, true),
    (
        r#"{"anyOf":[{"type":"string","enum":["a"]},{"type":"null"}]}"#,
        false,
    ),
    (
        r#"{"oneOf":[{"type":"string","enum":["a","b"]},{"type":"string","enum":["b"]}]}"#,
        false,
    ),
];

const VERSIONS: [SpecVersion; 5] = [
    SpecVersion::Draft04,
    SpecVersion::Draft06,
    SpecVersion::Draft07,
    SpecVersion::Draft201909,
    SpecVersion::Draft202012,
];

#[test]
fn union_discriminated_by_the_instance_is_built_for_non_object_branches() {
    let expected: Vec<bool> = INSTANCE_UNIONS.iter().map(|(_, built)| *built).collect();
    let actual: Vec<bool> = INSTANCE_UNIONS
        .iter()
        .map(|(json, _)| some_union_is_discriminated(&compile(&schema(json))))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn union_with_a_ref_sibling_is_discriminated_only_where_siblings_apply() {
    let expected: Vec<bool> = vec![false, false, false, true, true];
    let actual: Vec<bool> = VERSIONS
        .iter()
        .map(|version| {
            root_union_is_discriminated(&compile(&schema_in(REF_SIBLING_UNION, *version)))
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn union_discriminated_by_the_instance_matches_the_undiscriminated_union() {
    // The same compiled schema with its discriminators removed evaluates every branch. Both
    // must give the same verdict and the same errors, byte for byte, per instance and draft.
    let instances: [Value; 10] = [
        json!("a"),
        json!("b"),
        json!("c"),
        json!("d"),
        json!(1),
        json!(null),
        json!({"a": 1}),
        json!(["a"]),
        json!(["b", "c"]),
        json!(["a", 1, null]),
    ];
    let outcomes = |compiled: &CompiledSchema| -> Vec<(bool, ValidationResult)> {
        instances
            .iter()
            .map(|instance| (compiled.is_valid(instance), compiled.validate(instance)))
            .collect()
    };
    for (json, _) in INSTANCE_UNIONS {
        for version in VERSIONS {
            let compiled: CompiledSchema = compile(&schema_in(json, version));
            let actual: Vec<(bool, ValidationResult)> = outcomes(&compiled);
            let expected: Vec<(bool, ValidationResult)> =
                outcomes(&without_discriminators(compiled));
            assert_eq!(expected, actual, "{json} in {version:?}");
        }
    }
}

#[test]
fn draft4_union_of_consts_is_not_discriminated() {
    // Draft 4 has no `const`: both branches accept anything, so `"a"` passes two `oneOf`
    // branches and fails.
    let compiled: CompiledSchema = compile(&schema_in(
        r#"{"oneOf":[{"const":"a"},{"const":"b"}]}"#,
        SpecVersion::Draft04,
    ));
    let expected: (bool, bool, ValidationResult) = (
        false,
        false,
        Err(vec![ValidationError::new(
            ValidationErrorKind::MultipleSubschemasMatched {
                subschema_count: 2,
                match_count: 2,
            },
            root(),
            kl("/oneOf"),
        )]),
    );
    let actual: (bool, bool, ValidationResult) = (
        root_union_is_discriminated(&compiled),
        compiled.is_valid(&json!("a")),
        compiled.validate(&json!("a")),
    );
    assert_eq!(expected, actual);
}

#[test]
fn union_discriminated_by_the_instance_reports_every_branch_when_the_picked_branch_fails() {
    let expected: ValidationResult = Err(vec![no_subschema_matched(
        "",
        "/anyOf",
        2,
        vec![
            ValidationError::new(
                ValidationErrorKind::TooShort {
                    min_length: 2,
                    actual_length: 1,
                },
                root(),
                kl("/anyOf/0/minLength"),
            ),
            not_in_enum_at("/anyOf/1/enum", "\"a\"", &["\"b\""]),
        ],
    )]);
    let actual: ValidationResult = validate_usable(
        &schema(r#"{"anyOf":[{"enum":["a"],"minLength":2},{"enum":["b"]}]}"#),
        &json!("a"),
    );
    assert_eq!(expected, actual);
}

// --- Custom keywords ---

/// `"maxDecimals": n`: a number has at most `n` digits after the decimal point.
struct MaxDecimals(usize);

impl CustomKeyword for MaxDecimals {
    fn validate(&self, instance: &Value) -> Result<(), String> {
        let Value::Number(n) = instance else {
            return Ok(());
        };
        let text: String = n.to_string();
        let decimals: usize = text.split_once('.').map_or(0, |(_, d)| d.len());
        if decimals <= self.0 {
            Ok(())
        } else {
            Err(format!("{n} has more than {} decimals", self.0))
        }
    }
}

/// Builds [`MaxDecimals`] from a non-negative integer.
fn max_decimals(value: &Value) -> Result<Box<dyn CustomKeyword>, String> {
    let n: u64 = value
        .as_u64()
        .ok_or_else(|| "expected a non-negative integer".to_string())?;
    let n: usize = usize::try_from(n).map_err(|e| e.to_string())?;
    Ok(Box::new(MaxDecimals(n)))
}

/// The result of compiling `schema` with the custom keyword `maxDecimals`.
fn compile_with_max_decimals_result(schema: &JsonSchema) -> Result<CompiledSchema, CompileErrors> {
    let registry: Registry<'_> = Registry::new(schema).expect("build registry");
    CompiledSchema::builder()
        .keyword("maxDecimals", max_decimals)
        .build(&registry)
}

/// Compiles `schema` with the custom keyword `maxDecimals`.
fn compile_with_max_decimals(schema: &JsonSchema) -> CompiledSchema {
    compile_with_max_decimals_result(schema).expect("compile")
}

/// The custom keyword's error for `value` failing `"maxDecimals": max`.
fn max_decimals_error(
    value: &str,
    max: usize,
    instance: JsonPointer,
    keyword: JsonPointer,
) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::Custom {
            keyword: "maxDecimals".to_string(),
            message: format!("{value} has more than {max} decimals"),
        },
        instance,
        keyword,
    )
}

#[test]
fn custom_keyword_accepts_satisfying_instance() {
    let compiled: CompiledSchema = compile_with_max_decimals(&schema(r#"{"maxDecimals":2}"#));
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!(1.25));
    assert_eq!(expected, actual);
}

#[test]
fn custom_keyword_rejects_instance_with_its_message_and_location() {
    let compiled: CompiledSchema =
        compile_with_max_decimals(&schema(r#"{"properties":{"a":{"maxDecimals":2}}}"#));
    let expected: ValidationResult = Err(vec![max_decimals_error(
        "1.125",
        2,
        ptr("/a"),
        kl("/properties/a/maxDecimals"),
    )]);
    let actual: ValidationResult = compiled.validate(&json!({"a": 1.125}));
    assert_eq!(expected, actual);
}

#[test]
fn custom_keyword_reports_every_failing_instance() {
    let compiled: CompiledSchema =
        compile_with_max_decimals(&schema(r#"{"items":{"maxDecimals":0}}"#));
    let expected: ValidationResult = Err(vec![
        max_decimals_error("1.5", 0, ptr("/0"), kl("/items/maxDecimals")),
        max_decimals_error("2.5", 0, ptr("/2"), kl("/items/maxDecimals")),
    ]);
    let actual: ValidationResult = compiled.validate(&json!([1.5, 2, 2.5]));
    assert_eq!(expected, actual);
}

#[test]
fn custom_keyword_is_valid_matches_validate() {
    let compiled: CompiledSchema =
        compile_with_max_decimals(&schema(r#"{"items":{"maxDecimals":1}}"#));
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        compiled.is_valid(&json!([1.5, 2, 3.25e1])),
        compiled.is_valid(&json!([1.5, 2.25])),
    );
    assert_eq!(expected, actual);
}

/// A branch a custom keyword rejects inside a valid instance leaves no error.
#[test]
fn custom_keyword_rejected_any_of_branch_leaves_instance_valid() {
    let compiled: CompiledSchema = compile_with_max_decimals(&schema(
        r#"{"anyOf":[{"maxDecimals":0},{"type":"number"}]}"#,
    ));
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!(1.5));
    assert_eq!(expected, actual);
}

#[test]
fn custom_keyword_under_not_inverts() {
    let compiled: CompiledSchema =
        compile_with_max_decimals(&schema(r#"{"not":{"maxDecimals":0}}"#));
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (compiled.is_valid(&json!(1.5)), compiled.is_valid(&json!(2)));
    assert_eq!(expected, actual);
}

#[test]
fn custom_keyword_runs_with_standard_siblings() {
    let compiled: CompiledSchema =
        compile_with_max_decimals(&schema(r#"{"minimum":10,"maxDecimals":0}"#));
    let expected: ValidationResult = Err(vec![
        ValidationError::new(
            ValidationErrorKind::BelowMinimum {
                minimum: Number::from(10),
                actual: Number::from_f64(2.5).expect("finite"),
            },
            root(),
            kl("/minimum"),
        ),
        max_decimals_error("2.5", 0, root(), kl("/maxDecimals")),
    ]);
    let actual: ValidationResult = compiled.validate(&json!(2.5));
    assert_eq!(expected, actual);
}

/// Without a custom keyword registered, an unknown keyword is ignored, as the specification
/// requires.
#[test]
fn unknown_keyword_is_ignored_without_custom_keyword() {
    let compiled: CompiledSchema = compile(&schema(r#"{"maxDecimals":0}"#));
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!(1.5));
    assert_eq!(expected, actual);
}

/// Drafts 4 to 7 ignore `$ref`'s siblings, custom keywords included.
#[test]
fn custom_keyword_beside_ref_is_ignored_in_draft7() {
    let compiled: CompiledSchema = compile_with_max_decimals(&schema_in(
        r##"{"definitions":{"n":{"type":"number"}},"$ref":"#/definitions/n","maxDecimals":0}"##,
        SpecVersion::Draft07,
    ));
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!(1.5));
    assert_eq!(expected, actual);
}

#[test]
fn custom_keyword_beside_ref_runs_in_2020_12() {
    let compiled: CompiledSchema = compile_with_max_decimals(&schema(
        r##"{"$defs":{"n":{"type":"number"}},"$ref":"#/$defs/n","maxDecimals":0}"##,
    ));
    let expected: ValidationResult = Err(vec![max_decimals_error(
        "1.5",
        0,
        root(),
        kl("/maxDecimals"),
    )]);
    let actual: ValidationResult = compiled.validate(&json!(1.5));
    assert_eq!(expected, actual);
}

#[test]
fn custom_keyword_runs_in_draft4() {
    let compiled: CompiledSchema =
        compile_with_max_decimals(&schema_in(r#"{"maxDecimals":0}"#, SpecVersion::Draft04));
    let expected: bool = false;
    let actual: bool = compiled.is_valid(&json!(1.5));
    assert_eq!(expected, actual);
}

#[test]
fn custom_keyword_invalid_value_is_compile_error() {
    let actual: Result<(), CompileErrors> =
        compile_with_max_decimals_result(&schema(r#"{"properties":{"a":{"maxDecimals":"two"}}}"#))
            .map(|_| ());
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::InvalidCustomKeyword {
            location: "/properties/a".to_string(),
            keyword: "maxDecimals".to_string(),
            reason: "expected a non-negative integer".to_string(),
        }));
    assert_eq!(expected, actual);
}

#[test]
fn custom_keyword_invalid_value_display() {
    let error: CompileError = CompileError::InvalidCustomKeyword {
        location: "/properties/a".to_string(),
        keyword: "maxDecimals".to_string(),
        reason: "expected a non-negative integer".to_string(),
    };
    let expected: &str = r#"/properties/a: invalid "maxDecimals": expected a non-negative integer"#;
    let actual: String = error.to_string();
    assert_eq!(expected, actual);
}

/// `const` is a keyword of draft 6 onwards, so it cannot be custom even in draft 4.
#[test]
fn custom_keyword_with_standard_name_is_compile_error() {
    let schema: JsonSchema = schema_in(r#"{"const":1}"#, SpecVersion::Draft04);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let actual: Result<(), CompileErrors> = CompiledSchema::builder()
        .keyword("const", max_decimals)
        .build(&registry)
        .map(|_| ());
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::StandardKeywordName {
            keyword: "const".to_string(),
        }));
    assert_eq!(expected, actual);
}

#[test]
fn custom_keyword_with_standard_name_display() {
    let error: CompileError = CompileError::StandardKeywordName {
        keyword: "const".to_string(),
    };
    let expected: &str = r#"custom keyword "const" is a standard JSON Schema keyword"#;
    let actual: String = error.to_string();
    assert_eq!(expected, actual);
}

#[test]
fn custom_keyword_defined_twice_keeps_last_factory() {
    let schema: JsonSchema = schema(r#"{"maxDecimals":0}"#);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let compiled: CompiledSchema = CompiledSchema::builder()
        .keyword(
            "maxDecimals",
            |_: &Value| -> Result<Box<dyn CustomKeyword>, String> {
                Err("first factory".to_string())
            },
        )
        .keyword("maxDecimals", max_decimals)
        .build(&registry)
        .expect("compile");
    let expected: bool = false;
    let actual: bool = compiled.is_valid(&json!(1.5));
    assert_eq!(expected, actual);
}

/// A custom keyword that only implements `validate` and one that overrides `is_valid` agree.
#[test]
fn custom_keyword_overridden_is_valid_is_used_by_is_valid() {
    struct Never;
    impl CustomKeyword for Never {
        fn validate(&self, _: &Value) -> Result<(), String> {
            Err("never".to_string())
        }
        fn is_valid(&self, _: &Value) -> bool {
            false
        }
    }
    let schema: JsonSchema = schema(r#"{"never":true}"#);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let compiled: CompiledSchema = CompiledSchema::builder()
        .keyword(
            "never",
            |_: &Value| -> Result<Box<dyn CustomKeyword>, String> { Ok(Box::new(Never)) },
        )
        .build(&registry)
        .expect("compile");
    let expected: (bool, ValidationResult) = (
        false,
        Err(vec![ValidationError::new(
            ValidationErrorKind::Custom {
                keyword: "never".to_string(),
                message: "never".to_string(),
            },
            root(),
            kl("/never"),
        )]),
    );
    let actual: (bool, ValidationResult) =
        (compiled.is_valid(&json!(1)), compiled.validate(&json!(1)));
    assert_eq!(expected, actual);
}

#[test]
fn custom_keyword_error_display_is_its_message() {
    let kind: ValidationErrorKind = ValidationErrorKind::Custom {
        keyword: "maxDecimals".to_string(),
        message: "1.125 has more than 2 decimals".to_string(),
    };
    let expected: &str = "1.125 has more than 2 decimals";
    let actual: String = kind.to_string();
    assert_eq!(expected, actual);
}

/// The metaschema of a custom vocabulary, requiring `vocabulary`.
fn custom_vocabulary_metaschema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://ex.com/meta",
        "$vocabulary": {
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/validation": true,
            "https://ex.com/vocab/decimals": true
        }
    })
}

#[test]
fn custom_vocabulary_declared_runs_its_keyword() {
    let schema: JsonSchema = schema(r#"{"$schema":"https://ex.com/meta","maxDecimals":0}"#);
    let registry: Registry<'_> = Registry::builder()
        .document("https://ex.com/meta", custom_vocabulary_metaschema())
        .vocabulary("https://ex.com/vocab/decimals")
        .build(&schema)
        .expect("build registry");
    let compiled: CompiledSchema = CompiledSchema::builder()
        .keyword("maxDecimals", max_decimals)
        .build(&registry)
        .expect("compile");
    let expected: bool = false;
    let actual: bool = compiled.is_valid(&json!(1.5));
    assert_eq!(expected, actual);
}

#[test]
fn custom_vocabulary_undeclared_is_unsupported() {
    let schema: JsonSchema = schema(r#"{"$schema":"https://ex.com/meta","maxDecimals":0}"#);
    let actual: Result<(), RegistryErrors> = Registry::builder()
        .document("https://ex.com/meta", custom_vocabulary_metaschema())
        .build(&schema)
        .map(|_| ());
    let expected: Result<(), RegistryErrors> =
        Err(RegistryErrors::new(RegistryError::UnsupportedVocabulary {
            metaschema: "https://ex.com/meta".to_string(),
            vocabulary: "https://ex.com/vocab/decimals".to_string(),
        }));
    assert_eq!(expected, actual);
}

/// Two schema objects with the same custom keyword and value compile to equal validation.
#[test]
fn custom_keyword_same_value_is_same_validation() {
    let a: CompiledSchema = compile_with_max_decimals(&schema(r#"{"maxDecimals":1}"#));
    let b: CompiledSchema = compile_with_max_decimals(&schema(r#"{"maxDecimals":1}"#));
    let c: CompiledSchema = compile_with_max_decimals(&schema(r#"{"maxDecimals":2}"#));
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        a.same_validation(&b, str::to_string),
        a.same_validation(&c, str::to_string),
    );
    assert_eq!(expected, actual);
}

// --- Custom content encodings and media types ---

/// Decodes hexadecimal (two digits per byte, either case), or `None` for a string that is not.
fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Whether `content` is UTF-8 text without a double quote (a toy CSV check).
fn plain_csv(content: &[u8]) -> bool {
    std::str::from_utf8(content).is_ok_and(|text| !text.contains('"'))
}

/// A draft 7 schema (content keywords asserted) compiled with `builder`.
fn compile_content(json: &str, builder: &CompiledSchemaBuilder) -> CompiledSchema {
    let schema: JsonSchema = schema_in(json, SpecVersion::Draft07);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    builder.build(&registry).expect("compile")
}

/// The builder with the `hex` encoding.
fn with_hex() -> CompiledSchemaBuilder {
    CompiledSchema::builder().content_encoding("hex", decode_hex)
}

/// `value` failing `contentEncoding: encoding` at the root.
fn encoding_error(encoding: &str, value: &str) -> ValidationResult {
    Err(vec![ValidationError::new(
        ValidationErrorKind::InvalidContentEncoding {
            encoding: encoding.to_string(),
            value: value.to_string(),
        },
        root(),
        kl("/contentEncoding"),
    )])
}

/// `value` failing `contentMediaType: media_type` at the root.
fn media_type_error(media_type: &str, value: &str) -> ValidationResult {
    Err(vec![ValidationError::new(
        ValidationErrorKind::InvalidContentMediaType {
            media_type: media_type.to_string(),
            value: value.to_string(),
        },
        root(),
        kl("/contentMediaType"),
    )])
}

#[test]
fn custom_content_encoding_accepts_decodable_string() {
    let compiled: CompiledSchema = compile_content(r#"{"contentEncoding":"hex"}"#, &with_hex());
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!("7b7D"));
    assert_eq!(expected, actual);
}

#[test]
fn custom_content_encoding_rejects_undecodable_string() {
    let compiled: CompiledSchema = compile_content(r#"{"contentEncoding":"hex"}"#, &with_hex());
    let expected: ValidationResult = encoding_error("hex", "7g");
    let actual: ValidationResult = compiled.validate(&json!("7g"));
    assert_eq!(expected, actual);
}

#[test]
fn custom_content_encoding_name_is_case_insensitive() {
    let compiled: CompiledSchema = compile_content(r#"{"contentEncoding":"HEX"}"#, &with_hex());
    let expected: ValidationResult = encoding_error("HEX", "7g");
    let actual: ValidationResult = compiled.validate(&json!("7g"));
    assert_eq!(expected, actual);
}

#[test]
fn custom_content_encoding_is_decoded_for_the_media_type() {
    let compiled: CompiledSchema = compile_content(
        r#"{"contentEncoding":"hex","contentMediaType":"application/json"}"#,
        &with_hex(),
    );
    let expected: (bool, ValidationResult) = (true, media_type_error("application/json", "7b"));
    let actual: (bool, ValidationResult) = (
        compiled.is_valid(&json!("7b7d")),
        compiled.validate(&json!("7b")),
    );
    assert_eq!(expected, actual);
}

#[test]
fn custom_content_encoding_ignores_non_strings() {
    let compiled: CompiledSchema = compile_content(r#"{"contentEncoding":"hex"}"#, &with_hex());
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!(17));
    assert_eq!(expected, actual);
}

#[test]
fn custom_content_encoding_is_an_annotation_where_content_is_not_asserted() {
    let schema: JsonSchema = schema_in(r#"{"contentEncoding":"hex"}"#, SpecVersion::Draft202012);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let compiled: CompiledSchema = with_hex().build(&registry).expect("compile");
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!("zz"));
    assert_eq!(expected, actual);
}

#[test]
fn custom_content_encoding_replaces_built_in_encoding() {
    let builder: CompiledSchemaBuilder =
        CompiledSchema::builder().content_encoding("base64", |s: &str| Some(s.as_bytes().to_vec()));
    let compiled: CompiledSchema = compile_content(r#"{"contentEncoding":"base64"}"#, &builder);
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!("not base64!"));
    assert_eq!(expected, actual);
}

#[test]
fn custom_content_encoding_registered_twice_keeps_the_last() {
    let builder: CompiledSchemaBuilder = CompiledSchema::builder()
        .content_encoding("hex", |_: &str| None)
        .content_encoding("HEX", decode_hex);
    let compiled: CompiledSchema = compile_content(r#"{"contentEncoding":"hex"}"#, &builder);
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!("00"));
    assert_eq!(expected, actual);
}

#[test]
fn without_content_encoding_makes_built_in_encoding_an_annotation() {
    let builder: CompiledSchemaBuilder =
        CompiledSchema::builder().without_content_encoding("Base64");
    let compiled: CompiledSchema = compile_content(r#"{"contentEncoding":"base64"}"#, &builder);
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!("not base64!"));
    assert_eq!(expected, actual);
}

/// A media type under an encoding the builder removes cannot be read, so it is not checked
/// either.
#[test]
fn without_content_encoding_leaves_media_type_beside_it_unchecked() {
    let builder: CompiledSchemaBuilder =
        CompiledSchema::builder().without_content_encoding("base64");
    let compiled: CompiledSchema = compile_content(
        r#"{"contentEncoding":"base64","contentMediaType":"application/json"}"#,
        &builder,
    );
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!("ezp9Cg=="));
    assert_eq!(expected, actual);
}

#[test]
fn without_content_encoding_removes_a_registered_encoding() {
    let builder: CompiledSchemaBuilder = with_hex().without_content_encoding("hex");
    let compiled: CompiledSchema = compile_content(r#"{"contentEncoding":"hex"}"#, &builder);
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!("zz"));
    assert_eq!(expected, actual);
}

#[test]
fn custom_content_media_type_accepts_matching_content() {
    let builder: CompiledSchemaBuilder =
        CompiledSchema::builder().content_media_type("text/csv", plain_csv);
    let compiled: CompiledSchema = compile_content(r#"{"contentMediaType":"text/csv"}"#, &builder);
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!("a,b\n1,2"));
    assert_eq!(expected, actual);
}

#[test]
fn custom_content_media_type_rejects_other_content() {
    let builder: CompiledSchemaBuilder =
        CompiledSchema::builder().content_media_type("text/csv", plain_csv);
    let compiled: CompiledSchema = compile_content(r#"{"contentMediaType":"text/csv"}"#, &builder);
    let expected: ValidationResult = media_type_error("text/csv", "a,\"b");
    let actual: ValidationResult = compiled.validate(&json!("a,\"b"));
    assert_eq!(expected, actual);
}

#[test]
fn custom_content_media_type_matches_without_parameters_and_case() {
    let builder: CompiledSchemaBuilder =
        CompiledSchema::builder().content_media_type("text/csv; header=present", plain_csv);
    let compiled: CompiledSchema = compile_content(
        r#"{"contentMediaType":"Text/CSV; charset=utf-8"}"#,
        &builder,
    );
    let expected: ValidationResult = media_type_error("Text/CSV; charset=utf-8", "\"");
    let actual: ValidationResult = compiled.validate(&json!("\""));
    assert_eq!(expected, actual);
}

#[test]
fn custom_content_media_type_checks_decoded_content() {
    let builder: CompiledSchemaBuilder =
        CompiledSchema::builder().content_media_type("text/csv", plain_csv);
    let compiled: CompiledSchema = compile_content(
        r#"{"contentEncoding":"base64","contentMediaType":"text/csv"}"#,
        &builder,
    );
    // `ImEi` is base64 for `"a"`.
    let expected: ValidationResult = media_type_error("text/csv", "ImEi");
    let actual: ValidationResult = compiled.validate(&json!("ImEi"));
    assert_eq!(expected, actual);
}

#[test]
fn custom_content_media_type_replaces_built_in_json_check() {
    let builder: CompiledSchemaBuilder =
        CompiledSchema::builder().content_media_type("application/json", |c: &[u8]| c == b"{:}");
    let compiled: CompiledSchema =
        compile_content(r#"{"contentMediaType":"application/json"}"#, &builder);
    let expected: (bool, ValidationResult) = (true, media_type_error("application/json", "{}"));
    let actual: (bool, ValidationResult) = (
        compiled.is_valid(&json!("{:}")),
        compiled.validate(&json!("{}")),
    );
    assert_eq!(expected, actual);
}

#[test]
fn without_content_media_type_makes_built_in_json_an_annotation() {
    let builder: CompiledSchemaBuilder =
        CompiledSchema::builder().without_content_media_type("application/json");
    let compiled: CompiledSchema =
        compile_content(r#"{"contentMediaType":"application/json"}"#, &builder);
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!("{:}"));
    assert_eq!(expected, actual);
}

/// Removing `application/json` removes that one media type: other `+json` types keep the
/// built-in check.
#[test]
fn without_content_media_type_keeps_json_suffix_types_checked() {
    let builder: CompiledSchemaBuilder =
        CompiledSchema::builder().without_content_media_type("application/json");
    let compiled: CompiledSchema =
        compile_content(r#"{"contentMediaType":"application/geo+json"}"#, &builder);
    let expected: ValidationResult = media_type_error("application/geo+json", "{:}");
    let actual: ValidationResult = compiled.validate(&json!("{:}"));
    assert_eq!(expected, actual);
}

/// Compilations from one builder share its codecs and compare equal; a different builder's
/// codec is a different check.
#[test]
fn custom_content_codecs_compare_by_registration() {
    let builder: CompiledSchemaBuilder = with_hex();
    let a: CompiledSchema = compile_content(r#"{"contentEncoding":"hex"}"#, &builder);
    let b: CompiledSchema = compile_content(r#"{"contentEncoding":"hex"}"#, &builder);
    let c: CompiledSchema = compile_content(r#"{"contentEncoding":"hex"}"#, &with_hex());
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        a.same_validation(&b, str::to_string),
        a.same_validation(&c, str::to_string),
    );
    assert_eq!(expected, actual);
}

#[test]
#[cfg(feature = "linear-regex")]
fn compiled_schema_builder_debug_lists_content_codecs() {
    let builder: CompiledSchemaBuilder = with_hex().without_content_media_type("Application/JSON");
    let expected: &str = r#"CompiledSchemaBuilder { formats: [], keywords: [], content: ContentCodecs { encodings: [("hex", true)], media_types: [("application/json", false)] }, regex_engine: Ecma, regex_size_limit: None, max_depth: None, max_errors: None, error_limit: ErrorLimit(1000000), annotations: false, mutations: Mutations { coerce_types: None, remove_additional: None, apply_defaults: false } }"#;
    let actual: String = format!("{builder:?}");
    assert_eq!(expected, actual);
}

#[test]
#[cfg(not(feature = "linear-regex"))]
fn compiled_schema_builder_debug_lists_content_codecs_without_linear_regex() {
    let builder: CompiledSchemaBuilder = with_hex().without_content_media_type("Application/JSON");
    let expected: &str = r#"CompiledSchemaBuilder { formats: [], keywords: [], content: ContentCodecs { encodings: [("hex", true)], media_types: [("application/json", false)] }, max_depth: None, max_errors: None, error_limit: ErrorLimit(1000000), annotations: false, mutations: Mutations { coerce_types: None, remove_additional: None, apply_defaults: false } }"#;
    let actual: String = format!("{builder:?}");
    assert_eq!(expected, actual);
}

// --- Untrusted-schema limits ---

#[cfg(feature = "linear-regex")]
use super::RegexEngine;

/// `schema` (draft 2020-12) compiled with `builder`, or its compile errors.
fn compile_with(
    json: &str,
    builder: &CompiledSchemaBuilder,
) -> Result<CompiledSchema, CompileErrors> {
    let schema: JsonSchema = schema(json);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    builder.build(&registry)
}

#[cfg(feature = "linear-regex")]
fn linear() -> CompiledSchemaBuilder {
    CompiledSchema::builder().regex_engine(RegexEngine::Linear)
}

#[test]
#[cfg(feature = "linear-regex")]
fn regex_engine_defaults_to_ecma() {
    let expected: RegexEngine = RegexEngine::Ecma;
    let actual: RegexEngine = RegexEngine::default();
    assert_eq!(expected, actual);
}

/// The default engine runs backreferences, as ECMA-262 requires.
#[test]
fn ecma_engine_matches_backreference() {
    let compiled: CompiledSchema =
        compile_with(r#"{"pattern":"^(a)\\1$"}"#, &CompiledSchema::builder()).expect("compile");
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        compiled.is_valid(&json!("aa")),
        compiled.is_valid(&json!("ab")),
    );
    assert_eq!(expected, actual);
}

/// An optional lone surrogate escape matches zero times; one that must match once cannot
/// (issue #621).
fn lone_surrogate_verdicts(builder: &CompiledSchemaBuilder) -> Vec<bool> {
    [
        (r#"{"pattern":"^a\\ud83d*$"}"#, "a"),
        (r#"{"pattern":"^\\ud83d?$"}"#, ""),
        (r#"{"pattern":"^a\\ud83d+$"}"#, "a"),
        (r#"{"pattern":"^\\ud83d\\ude00?$"}"#, "\u{1F600}"),
        (r#"{"patternProperties":{"^a\\ud83d*$":false}}"#, "a"),
    ]
    .iter()
    .map(|(json, text)| {
        let compiled: CompiledSchema = compile_with(json, builder).expect("compile");
        let instance: Value = if json.contains("patternProperties") {
            json!({ *text: 1 })
        } else {
            json!(text)
        };
        compiled.is_valid(&instance)
    })
    .collect()
}

#[test]
fn ecma_engine_matches_optional_lone_surrogate_zero_times() {
    let expected: Vec<bool> = vec![true, true, false, true, false];
    let actual: Vec<bool> = lone_surrogate_verdicts(&CompiledSchema::builder());
    assert_eq!(expected, actual);
}

#[test]
#[cfg(feature = "linear-regex")]
fn linear_engine_matches_optional_lone_surrogate_zero_times() {
    let expected: Vec<bool> = vec![true, true, false, true, false];
    let actual: Vec<bool> = lone_surrogate_verdicts(&linear());
    assert_eq!(expected, actual);
}

#[test]
#[cfg(feature = "linear-regex")]
fn linear_engine_matches_pattern() {
    let compiled: CompiledSchema =
        compile_with(r#"{"pattern":"^\\d{3}-[a-z]+$"}"#, &linear()).expect("compile");
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        compiled.is_valid(&json!("123-abc")),
        compiled.is_valid(&json!("12-abc")),
    );
    assert_eq!(expected, actual);
}

#[test]
#[cfg(feature = "linear-regex")]
fn linear_engine_matches_pattern_properties() {
    let compiled: CompiledSchema = compile_with(
        r#"{"patternProperties":{"^x-":{"type":"string"}},"additionalProperties":false}"#,
        &linear(),
    )
    .expect("compile");
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        compiled.is_valid(&json!({"x-a": "s"})),
        compiled.is_valid(&json!({"y": "s"})),
    );
    assert_eq!(expected, actual);
}

/// A pattern that backtracks exponentially under ECMA-262 decides at once under the linear
/// engine.
#[test]
#[cfg(feature = "linear-regex")]
fn linear_engine_decides_catastrophic_pattern() {
    let compiled: CompiledSchema =
        compile_with(r#"{"pattern":"^(a+)+$"}"#, &linear()).expect("compile");
    let text: String = format!("{}b", "a".repeat(64));
    let expected: bool = false;
    let actual: bool = compiled.is_valid(&Value::String(text));
    assert_eq!(expected, actual);
}

#[test]
#[cfg(feature = "linear-regex")]
fn linear_engine_refuses_backreference_with_location() {
    let actual: Result<(), CompileErrors> =
        compile_with(r#"{"properties":{"a":{"pattern":"(a)\\1"}}}"#, &linear()).map(|_| ());
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::InvalidPattern {
            location: "/properties/a/pattern".to_string(),
            pattern: r"(a)\1".to_string(),
            reason: "backreferences are not supported by the linear engine".to_string(),
        }));
    assert_eq!(expected, actual);
}

#[test]
#[cfg(feature = "linear-regex")]
fn linear_engine_refuses_lookaround_in_pattern_properties_key() {
    let actual: Result<(), CompileErrors> =
        compile_with(r#"{"patternProperties":{"a(?=b)":{}}}"#, &linear()).map(|_| ());
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::InvalidPattern {
            location: "/patternProperties/a(?=b)".to_string(),
            pattern: "a(?=b)".to_string(),
            reason: "lookaround is not supported by the linear engine".to_string(),
        }));
    assert_eq!(expected, actual);
}

/// A pattern ECMA-262 rejects is rejected with the ECMA-262 reason under either engine.
#[test]
#[cfg(feature = "linear-regex")]
fn linear_engine_reports_invalid_pattern_as_ecma() {
    let actual: Result<(), CompileErrors> =
        compile_with(r#"{"pattern":"("}"#, &linear()).map(|_| ());
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::InvalidPattern {
            location: "/pattern".to_string(),
            pattern: "(".to_string(),
            reason: regex_reason("("),
        }));
    assert_eq!(expected, actual);
}

/// A quantified `\b`, which ECMA-262 rejects, is rejected under the linear engine too.
#[test]
#[cfg(feature = "linear-regex")]
fn linear_engine_rejects_quantified_word_boundary() {
    let actual: Result<(), CompileErrors> =
        compile_with(r#"{"pattern":"a\\b+"}"#, &linear()).map(|_| ());
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::InvalidPattern {
            location: "/pattern".to_string(),
            pattern: r"a\b+".to_string(),
            reason: regex_reason("^*"),
        }));
    assert_eq!(expected, actual);
}

#[test]
#[cfg(feature = "linear-regex")]
fn regex_size_limit_refuses_pattern_over_limit() {
    let actual: Result<(), CompileErrors> = compile_with(
        r#"{"pattern":"a{1000}"}"#,
        &linear().regex_size_limit(Some(100)),
    )
    .map(|_| ());
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::InvalidPattern {
            location: "/pattern".to_string(),
            pattern: "a{1000}".to_string(),
            reason: "the compiled pattern exceeds the size limit of 100 bytes".to_string(),
        }));
    assert_eq!(expected, actual);
}

#[test]
#[cfg(feature = "linear-regex")]
fn regex_size_limit_accepts_pattern_within_limit() {
    let actual: Result<(), CompileErrors> = compile_with(
        r#"{"pattern":"a{1000}"}"#,
        &linear().regex_size_limit(Some(10_000_000)),
    )
    .map(|_| ());
    let expected: Result<(), CompileErrors> = Ok(());
    assert_eq!(expected, actual);
}

/// With no limit set, the linear engine keeps its built-in 10 MiB cap: `(?:a{1000}){600}` compiles
/// to more than that.
#[test]
#[cfg(feature = "linear-regex")]
fn regex_size_limit_none_keeps_default_cap() {
    let actual: Result<(), CompileErrors> = compile_with(
        r#"{"pattern":"(?:a{1000}){600}"}"#,
        &linear().regex_size_limit(None),
    )
    .map(|_| ());
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::InvalidPattern {
            location: "/pattern".to_string(),
            pattern: "(?:a{1000}){600}".to_string(),
            reason: "the compiled pattern exceeds the size limit of 10485760 bytes".to_string(),
        }));
    assert_eq!(expected, actual);
}

/// A pattern under the default cap (`(?:a{1000}){200}`) compiles.
#[test]
#[cfg(feature = "linear-regex")]
fn regex_default_cap_accepts_pattern_under_it() {
    let actual: Result<(), CompileErrors> =
        compile_with(r#"{"pattern":"(?:a{1000}){200}"}"#, &linear()).map(|_| ());
    let expected: Result<(), CompileErrors> = Ok(());
    assert_eq!(expected, actual);
}

/// A limit above the default raises the cap: the pattern the default refuses compiles.
#[test]
#[cfg(feature = "linear-regex")]
fn regex_size_limit_raises_cap_above_default() {
    let actual: Result<(), CompileErrors> = compile_with(
        r#"{"pattern":"(?:a{1000}){600}"}"#,
        &linear().regex_size_limit(Some(40_000_000)),
    )
    .map(|_| ());
    let expected: Result<(), CompileErrors> = Ok(());
    assert_eq!(expected, actual);
}

/// A long string that fills the lazy DFA's bounded cache still gets the exact verdict: a full
/// cache changes speed, never the answer. The `é` keeps the pattern out of the ASCII automaton, so
/// `regex` decides, and the a/b run (the binary numbers 0 to 3999) is aperiodic, so nearly every
/// position is a new DFA state.
#[test]
#[cfg(feature = "linear-regex")]
fn linear_engine_full_dfa_cache_keeps_verdicts() {
    let compiled: CompiledSchema =
        compile_with(r#"{"pattern":"^é(a|b)*a(a|b){30}c$"}"#, &linear()).expect("compile");
    let run: String = (0_u32..4000)
        .map(|n: u32| {
            format!("{n:016b}")
                .chars()
                .map(|bit: char| if bit == '1' { 'a' } else { 'b' })
                .collect::<String>()
        })
        .collect();
    let matching: String = format!("é{run}a{}c", "b".repeat(30));
    let failing: String = format!("é{run}b{}c", "b".repeat(30));
    let actual: (bool, bool) = (
        compiled.is_valid(&Value::String(matching)),
        compiled.is_valid(&Value::String(failing)),
    );
    let expected: (bool, bool) = (true, false);
    assert_eq!(expected, actual);
}

/// The size limit is the linear engine's: the ECMA-262 engine compiles the same pattern.
#[test]
#[cfg(feature = "linear-regex")]
fn regex_size_limit_does_not_apply_to_ecma_engine() {
    let actual: Result<(), CompileErrors> = compile_with(
        r#"{"pattern":"a{1000}"}"#,
        &CompiledSchema::builder().regex_size_limit(Some(100)),
    )
    .map(|_| ());
    let expected: Result<(), CompileErrors> = Ok(());
    assert_eq!(expected, actual);
}

/// The `regex` format checks its strings as ECMA-262 whatever the engine: a backreference is a
/// valid regular expression.
#[test]
#[cfg(feature = "linear-regex")]
fn regex_format_is_ecma_under_linear_engine() {
    let compiled: CompiledSchema = compile_with(
        r#"{"$schema":"http://json-schema.org/draft-07/schema#","format":"regex"}"#,
        &linear(),
    )
    .expect("compile");
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        compiled.is_valid(&json!(r"(a)\1")),
        compiled.is_valid(&json!("(")),
    );
    assert_eq!(expected, actual);
}

/// With `max_depth(Some(4))`, two nested arrays (four levels) fit.
#[test]
fn max_depth_accepts_nesting_within_limit() {
    let compiled: CompiledSchema = compile_with(
        r##"{"items":{"$ref":"#"}}"##,
        &CompiledSchema::builder().max_depth(Some(4)),
    )
    .expect("compile");
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&nested_arrays(2));
    assert_eq!(expected, actual);
}

#[test]
fn max_depth_rejects_nesting_past_limit() {
    let compiled: CompiledSchema = compile_with(
        r##"{"items":{"$ref":"#"}}"##,
        &CompiledSchema::builder().max_depth(Some(4)),
    )
    .expect("compile");
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::DepthLimitExceeded { limit: 4 },
        zeros(2),
        kl(&"/items/$ref".repeat(2)),
    )]);
    let actual: ValidationResult = compiled.validate(&nested_arrays(3));
    assert_eq!(expected, actual);
}

/// A limit above the built-in guard is lowered to it.
#[test]
fn max_depth_above_guard_is_lowered_to_guard() {
    let compiled: CompiledSchema = compile_with(
        r##"{"items":{"$ref":"#"}}"##,
        &CompiledSchema::builder().max_depth(Some(usize::MAX)),
    )
    .expect("compile");
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::DepthLimitExceeded { limit: DEPTH_LIMIT },
        zeros(DEPTH_LIMIT / 2),
        kl(&"/items/$ref".repeat(DEPTH_LIMIT / 2)),
    )]);
    let actual: ValidationResult = compiled.validate(&nested_arrays(DEPTH_LIMIT / 2 + 1));
    assert_eq!(expected, actual);
}

/// `is_valid` stops at the limit too.
#[test]
fn max_depth_rejects_in_is_valid() {
    let compiled: CompiledSchema = compile_with(
        r##"{"items":{"$ref":"#"}}"##,
        &CompiledSchema::builder().max_depth(Some(4)),
    )
    .expect("compile");
    let expected: bool = false;
    let actual: bool = compiled.is_valid(&nested_arrays(3));
    assert_eq!(expected, actual);
}

// --- Error limits and the lazy error iterator ---

/// `schema` compiled with `max_errors(Some(limit))`.
fn compile_limited(json: &str, limit: usize) -> CompiledSchema {
    compile_with(
        json,
        &CompiledSchema::builder().max_errors(std::num::NonZeroUsize::new(limit)),
    )
    .expect("compile")
}

/// `n` errors of `{"items":{"type":"string"}}` on `[1, 2, ...]`.
fn string_item_errors(n: usize) -> Vec<ValidationError> {
    (0..n)
        .map(|index| {
            ValidationError::new(
                ValidationErrorKind::ExpectedString {
                    got: "number".to_string(),
                },
                JsonPointer::from(vec![index.to_string()]),
                kl("/items/type"),
            )
        })
        .collect()
}

#[test]
fn max_errors_reports_first_errors() {
    let compiled: CompiledSchema = compile_limited(r#"{"items":{"type":"string"}}"#, 2);
    let expected: ValidationResult = Err(string_item_errors(2));
    let actual: ValidationResult = compiled.validate(&json!([1, 2, 3, 4]));
    assert_eq!(expected, actual);
}

#[test]
fn max_errors_above_error_count_reports_every_error() {
    let compiled: CompiledSchema = compile_limited(r#"{"items":{"type":"string"}}"#, 10);
    let expected: ValidationResult = Err(string_item_errors(4));
    let actual: ValidationResult = compiled.validate(&json!([1, 2, 3, 4]));
    assert_eq!(expected, actual);
}

#[test]
fn max_errors_accepts_valid_instance() {
    let compiled: CompiledSchema = compile_limited(r#"{"items":{"type":"string"}}"#, 1);
    let expected: ValidationResult = Ok(());
    let actual: ValidationResult = compiled.validate(&json!(["a", "b"]));
    assert_eq!(expected, actual);
}

/// The limit takes the first errors of the full result, whose `additionalProperties` errors
/// come ahead of the `properties` ones.
#[test]
fn max_errors_keeps_full_result_order_for_closed_properties() {
    let json: &str = r#"{"properties":{"a":{"type":"string"},"b":{"type":"string"}},"additionalProperties":false}"#;
    let instance: Value = json!({"a": 1, "b": 2, "c": 3});
    let mut full: Vec<ValidationError> = compile(&schema(json))
        .validate(&instance)
        .expect_err("invalid");
    full.truncate(2);
    let expected: ValidationResult = Err(full);
    let actual: ValidationResult = compile_limited(json, 2).validate(&instance);
    assert_eq!(expected, actual);
}

/// With the depth limit 4, the first item fails `type` before the second nests past the limit.
const TYPE_THEN_DEPTH: &str = r##"{"prefixItems":[{"type":"string"}],"items":{"$ref":"#/$defs/deep"},"$defs":{"deep":{"items":{"$ref":"#/$defs/deep"}}}}"##;

/// `[1, [[[[]]]]]`: its first item fails `type`, its second nests past the depth limit 4.
fn type_then_depth_instance() -> Value {
    json!([1, nested_arrays(4)])
}

fn type_then_depth_errors() -> Vec<ValidationError> {
    vec![
        ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "number".to_string(),
            },
            ptr("/0"),
            kl("/prefixItems/0/type"),
        ),
        ValidationError::new(
            ValidationErrorKind::DepthLimitExceeded { limit: 4 },
            ptr("/1/0"),
            kl("/items/$ref/items/$ref"),
        ),
    ]
}

/// Under a limit, the depth guard's error follows the errors found before it fired.
#[test]
fn max_errors_keeps_errors_found_before_depth_guard() {
    let compiled: CompiledSchema = compile_with(
        TYPE_THEN_DEPTH,
        &CompiledSchema::builder()
            .max_depth(Some(4))
            .max_errors(std::num::NonZeroUsize::new(5)),
    )
    .expect("compile");
    let expected: ValidationResult = Err(type_then_depth_errors());
    let actual: ValidationResult = compiled.validate(&type_then_depth_instance());
    assert_eq!(expected, actual);
}

/// Without a limit, the depth guard's error is the whole result.
#[test]
fn depth_guard_error_is_whole_result_without_limit() {
    let compiled: CompiledSchema = compile_with(
        TYPE_THEN_DEPTH,
        &CompiledSchema::builder().max_depth(Some(4)),
    )
    .expect("compile");
    let expected: ValidationResult = Err(type_then_depth_errors().split_off(1));
    let actual: ValidationResult = compiled.validate(&type_then_depth_instance());
    assert_eq!(expected, actual);
}

#[test]
fn iter_errors_collects_validate_errors() {
    let compiled: CompiledSchema = compile(&schema(r#"{"items":{"type":"string"}}"#));
    let expected: Vec<ValidationError> = string_item_errors(4);
    let actual: Vec<ValidationError> = compiled.iter_errors(&json!([1, 2, 3, 4])).collect();
    assert_eq!(expected, actual);
}

#[test]
fn iter_errors_take_one_gives_first_error() {
    let compiled: CompiledSchema = compile(&schema(r#"{"items":{"type":"string"}}"#));
    let expected: Vec<ValidationError> = string_item_errors(1);
    let actual: Vec<ValidationError> = compiled.iter_errors(&json!([1, 2, 3, 4])).take(1).collect();
    assert_eq!(expected, actual);
}

#[test]
fn iter_errors_take_two_gives_first_errors() {
    let compiled: CompiledSchema = compile(&schema(r#"{"items":{"type":"string"}}"#));
    let expected: Vec<ValidationError> = string_item_errors(2);
    let actual: Vec<ValidationError> = compiled.iter_errors(&json!([1, 2, 3, 4])).take(2).collect();
    assert_eq!(expected, actual);
}

#[test]
fn iter_errors_gives_nothing_for_valid_instance() {
    let compiled: CompiledSchema = compile(&schema(r#"{"items":{"type":"string"}}"#));
    let expected: Vec<ValidationError> = Vec::new();
    let actual: Vec<ValidationError> = compiled.iter_errors(&json!(["a"])).collect();
    assert_eq!(expected, actual);
}

/// The iterator honours `max_errors` past its first error.
#[test]
fn iter_errors_honours_max_errors() {
    let compiled: CompiledSchema = compile_limited(r#"{"items":{"type":"string"}}"#, 3);
    let expected: Vec<ValidationError> = string_item_errors(3);
    let actual: Vec<ValidationError> = compiled.iter_errors(&json!([1, 2, 3, 4])).collect();
    assert_eq!(expected, actual);
}

/// An error found before the depth guard fired comes ahead of the guard's.
#[test]
fn iter_errors_keeps_error_found_before_depth_guard() {
    let compiled: CompiledSchema = compile_with(
        TYPE_THEN_DEPTH,
        &CompiledSchema::builder().max_depth(Some(4)),
    )
    .expect("compile");
    let expected: Vec<ValidationError> = type_then_depth_errors();
    let actual: Vec<ValidationError> = compiled.iter_errors(&type_then_depth_instance()).collect();
    assert_eq!(expected, actual);
}

/// When the depth guard's error comes first, it is the only error.
#[test]
fn iter_errors_gives_depth_guard_error_once() {
    let compiled: CompiledSchema = compile_with(
        r##"{"items":{"$ref":"#"}}"##,
        &CompiledSchema::builder().max_depth(Some(4)),
    )
    .expect("compile");
    let expected: Vec<ValidationError> = vec![ValidationError::new(
        ValidationErrorKind::DepthLimitExceeded { limit: 4 },
        zeros(2),
        kl(&"/items/$ref".repeat(2)),
    )];
    let actual: Vec<ValidationError> = compiled.iter_errors(&nested_arrays(3)).collect();
    assert_eq!(expected, actual);
}

// --- Masked errors ---

fn number(n: i64) -> Number {
    Number::from(n)
}

/// Each kind whose message quotes the instance's value, masked.
#[test]
fn masked_kinds_leave_out_instance_values() {
    let kinds: Vec<ValidationErrorKind> = vec![
        ValidationErrorKind::DuplicateArrayItems {
            duplicate_value: "\"secret\"".to_string(),
        },
        ValidationErrorKind::NotInEnum {
            invalid_value: "\"secret\"".to_string(),
            allowed: ["\"a\"".to_string(), "\"b\"".to_string()].into(),
        },
        ValidationErrorKind::NotConst {
            expected: "\"a\"".into(),
            actual: "\"secret\"".to_string(),
        },
        ValidationErrorKind::BelowMinimum {
            minimum: number(10),
            actual: number(7),
        },
        ValidationErrorKind::AboveMaximum {
            maximum: number(10),
            actual: number(17),
        },
        ValidationErrorKind::NotAboveExclusiveMinimum {
            exclusive_minimum: number(10),
            actual: number(7),
        },
        ValidationErrorKind::NotBelowExclusiveMaximum {
            exclusive_maximum: number(10),
            actual: number(17),
        },
        ValidationErrorKind::NotMultipleOf {
            multiple_of: number(3),
            actual: number(7),
        },
        ValidationErrorKind::PatternMismatch {
            pattern: "^a".into(),
            value: "secret".to_string(),
        },
        ValidationErrorKind::InvalidFormat {
            format: "email".to_string(),
            value: json!("secret"),
        },
        ValidationErrorKind::InvalidFormat {
            format: "int32".to_string(),
            value: json!(7_000_000_000_i64),
        },
        ValidationErrorKind::Custom {
            keyword: "maxDecimals".to_string(),
            message: "7.123 has too many decimals".to_string(),
        },
        ValidationErrorKind::InvalidContentEncoding {
            encoding: "base64".to_string(),
            value: "secret".to_string(),
        },
        ValidationErrorKind::InvalidContentMediaType {
            media_type: "application/json".to_string(),
            value: "secret".to_string(),
        },
    ];
    let expected: Vec<String> = [
        "array has duplicate items",
        "value not in enum (allowed: \"a\", \"b\")",
        "value does not match const (expected: \"a\")",
        "value is below minimum 10",
        "value is above maximum 10",
        "value is not above exclusiveMinimum 10",
        "value is not below exclusiveMaximum 10",
        "value is not a multiple of 3",
        "string does not match pattern \"^a\"",
        "string is not a valid email",
        "value is not a valid int32",
        "value fails keyword \"maxDecimals\"",
        "string is not valid base64",
        "content of string is not a valid application/json document",
    ]
    .map(str::to_string)
    .to_vec();
    let actual: Vec<String> = kinds.iter().map(|kind| kind.masked().to_string()).collect();
    assert_eq!(expected, actual);
}

/// A kind whose message holds none of the instance's values is displayed as usual.
#[test]
fn masked_kind_without_instance_value_is_unchanged() {
    let kind: ValidationErrorKind = ValidationErrorKind::MissingRequired {
        property: "name".to_string(),
    };
    let expected: String = kind.to_string();
    let actual: String = kind.masked().to_string();
    assert_eq!(expected, actual);
}

#[test]
fn masked_error_keeps_instance_location() {
    let compiled: CompiledSchema = compile(&schema(r#"{"properties":{"age":{"maximum":10}}}"#));
    let expected: Vec<String> = vec!["/age: value is above maximum 10".to_string()];
    let actual: Vec<String> = compiled
        .iter_errors(&json!({"age": 15}))
        .map(|error: ValidationError| error.masked().to_string())
        .collect();
    assert_eq!(expected, actual);
}

// --- apply_defaults ---

/// Validates `instance` against `schema` with defaults applied: the verdict and the instance
/// as it was left.
fn with_defaults(schema: &JsonSchema, mut instance: Value) -> (bool, Value) {
    let verdict: bool = compile_with_defaults(schema)
        .validate_mut(&mut instance)
        .is_ok();
    (verdict, instance)
}

#[test]
fn defaults_fill_missing_property() {
    let expected: (bool, Value) = (true, json!({"a": 1}));
    let actual: (bool, Value) = with_defaults(
        &schema(r#"{"properties":{"a":{"type":"integer","default":1}}}"#),
        json!({}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_fill_missing_property_with_null() {
    let expected: (bool, Value) = (true, json!({"z": null}));
    let actual: (bool, Value) = with_defaults(
        &schema(r#"{"properties":{"z":{"type":["string","null"],"default":null}}}"#),
        json!({}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_without_default_leave_property_missing() {
    let expected: (bool, Value) = (true, json!({}));
    let actual: (bool, Value) = with_defaults(
        &schema(r#"{"properties":{"z":{"type":["string","null"]}}}"#),
        json!({}),
    );
    assert_eq!(expected, actual);
}

/// A `null` default is inserted even where `null` is invalid; validation then reports it.
#[test]
fn defaults_insert_null_that_fails_type() {
    let expected: (bool, Value) = (false, json!({"z": null}));
    let actual: (bool, Value) = with_defaults(
        &schema(r#"{"properties":{"z":{"type":"string","default":null}}}"#),
        json!({}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_keep_present_property_over_null_default() {
    let expected: (bool, Value) = (true, json!({"z": "a"}));
    let actual: (bool, Value) = with_defaults(
        &schema(r#"{"properties":{"z":{"type":["string","null"],"default":null}}}"#),
        json!({"z": "a"}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_null_come_from_ref_target_in_defs_and_definitions() {
    for json in [
        r##"{"properties":{"a":{"$ref":"#/$defs/d"}},"$defs":{"d":{"default":null}}}"##,
        r##"{"properties":{"a":{"$ref":"#/definitions/d"}},"definitions":{"d":{"default":null}}}"##,
    ] {
        let expected: (bool, Value) = (true, json!({"a": null}));
        let actual: (bool, Value) = with_defaults(&schema(json), json!({}));
        assert_eq!(expected, actual, "{json}");
    }
}

#[test]
fn defaults_null_of_property_wins_over_ref_target() {
    let expected: (bool, Value) = (true, json!({"a": null}));
    let actual: (bool, Value) = with_defaults(
        &schema(
            r##"{"properties":{"a":{"$ref":"#/$defs/d","default":null}},"$defs":{"d":{"default":"x"}}}"##,
        ),
        json!({}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_fill_null_in_every_draft() {
    for version in [
        SpecVersion::Draft04,
        SpecVersion::Draft06,
        SpecVersion::Draft07,
        SpecVersion::Draft201909,
        SpecVersion::Draft202012,
    ] {
        let expected: (bool, Value) = (true, json!({"z": null}));
        let actual: (bool, Value) = with_defaults(
            &schema_in(r#"{"properties":{"z":{"default":null}}}"#, version),
            json!({}),
        );
        assert_eq!(expected, actual, "{version:?}");
    }
}

#[test]
fn defaults_keep_present_property() {
    let expected: (bool, Value) = (true, json!({"a": 2}));
    let actual: (bool, Value) = with_defaults(
        &schema(r#"{"properties":{"a":{"type":"integer","default":1}}}"#),
        json!({"a": 2}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_fill_nested_object_that_is_present() {
    let expected: (bool, Value) = (true, json!({"o": {"x": 1}}));
    let actual: (bool, Value) = with_defaults(
        &schema(r#"{"properties":{"o":{"properties":{"x":{"default":1}}}}}"#),
        json!({"o": {}}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_skip_nested_object_that_is_missing() {
    let expected: (bool, Value) = (true, json!({}));
    let actual: (bool, Value) = with_defaults(
        &schema(r#"{"properties":{"o":{"properties":{"x":{"default":1}}}}}"#),
        json!({}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_come_from_ref_target() {
    let expected: (bool, Value) = (true, json!({"a": "x"}));
    let actual: (bool, Value) = with_defaults(
        &schema(r##"{"properties":{"a":{"$ref":"#/$defs/d"}},"$defs":{"d":{"default":"x"}}}"##),
        json!({}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_of_property_win_over_ref_target() {
    let expected: (bool, Value) = (true, json!({"a": "own"}));
    let actual: (bool, Value) = with_defaults(
        &schema(
            r##"{"properties":{"a":{"$ref":"#/$defs/d","default":"own"}},"$defs":{"d":{"default":"x"}}}"##,
        ),
        json!({}),
    );
    assert_eq!(expected, actual);
}

/// Before 2019-09 `$ref` ignores its siblings, `default` included.
#[test]
fn defaults_ignore_ref_sibling_in_draft7() {
    let expected: (bool, Value) = (true, json!({}));
    let actual: (bool, Value) = with_defaults(
        &schema_in(
            r##"{"properties":{"a":{"$ref":"#/definitions/d","default":1}},"definitions":{"d":{}}}"##,
            SpecVersion::Draft07,
        ),
        json!({}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_apply_through_all_of() {
    let expected: (bool, Value) = (true, json!({"a": 1}));
    let actual: (bool, Value) = with_defaults(
        &schema(r#"{"allOf":[{"properties":{"a":{"default":1}}}]}"#),
        json!({}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_skip_any_of_branches() {
    let expected: (bool, Value) = (true, json!({}));
    let actual: (bool, Value) = with_defaults(
        &schema(r#"{"anyOf":[{"properties":{"a":{"default":1}}}]}"#),
        json!({}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_skip_conditional_branches() {
    let expected: (bool, Value) = (true, json!({}));
    let actual: (bool, Value) = with_defaults(
        &schema(r#"{"if":true,"then":{"properties":{"a":{"default":1}}}}"#),
        json!({}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_apply_to_every_item() {
    let expected: (bool, Value) = (true, json!([{"a": 1}, {"a": 2}]));
    let actual: (bool, Value) = with_defaults(
        &schema(r#"{"items":{"properties":{"a":{"default":1}}}}"#),
        json!([{}, {"a": 2}]),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_apply_to_tuple_items_by_position() {
    let expected: (bool, Value) = (true, json!([{"a": 1}, {"b": 2}, {"b": 2}]));
    let actual: (bool, Value) = with_defaults(
        &schema(
            r#"{"prefixItems":[{"properties":{"a":{"default":1}}}],"items":{"properties":{"b":{"default":2}}}}"#,
        ),
        json!([{}, {}, {}]),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_leave_missing_tuple_items_missing() {
    let expected: (bool, Value) = (true, json!([]));
    let actual: (bool, Value) =
        with_defaults(&schema(r#"{"prefixItems":[{"default":1}]}"#), json!([]));
    assert_eq!(expected, actual);
}

#[test]
fn defaults_apply_through_pattern_properties() {
    let expected: (bool, Value) = (true, json!({"x1": {"a": 1}, "y": {}}));
    let actual: (bool, Value) = with_defaults(
        &schema(r#"{"patternProperties":{"^x":{"properties":{"a":{"default":1}}}}}"#),
        json!({"x1": {}, "y": {}}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_apply_through_additional_properties() {
    let expected: (bool, Value) = (true, json!({"k": {}, "other": {"a": 1}}));
    let actual: (bool, Value) = with_defaults(
        &schema(
            r#"{"properties":{"k":{}},"additionalProperties":{"properties":{"a":{"default":1}}}}"#,
        ),
        json!({"k": {}, "other": {}}),
    );
    assert_eq!(expected, actual);
}

/// The instance is validated with its defaults in place, so a default the schema rejects is
/// an error.
#[test]
fn defaults_that_do_not_conform_fail_validation() {
    let expected: (bool, Value) = (false, json!({"a": 1}));
    let actual: (bool, Value) = with_defaults(
        &schema(r#"{"properties":{"a":{"type":"string","default":1}}}"#),
        json!({}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_report_errors_of_instance_with_defaults() {
    let mut instance: Value = json!({});
    let expected: ValidationResult =
        Err(vec![expected_string("/a", "/properties/a/type", "number")]);
    let actual: ValidationResult = compile_with_defaults(&schema(
        r#"{"properties":{"a":{"type":"string","default":1}}}"#,
    ))
    .validate_mut(&mut instance);
    assert_eq!(expected, actual);
}

/// A default is inserted whole: a recursive schema does not fill the inserted value in again.
#[test]
fn defaults_are_not_applied_inside_a_default() {
    let expected: (bool, Value) = (true, json!({"a": {}}));
    let actual: (bool, Value) = with_defaults(
        &schema(
            r##"{"$ref":"#/$defs/n","$defs":{"n":{"properties":{"a":{"$ref":"#/$defs/n","default":{}}}}}}"##,
        ),
        json!({}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn defaults_leave_non_object_instance_unchanged() {
    let expected: (bool, Value) = (true, json!(5));
    let actual: (bool, Value) =
        with_defaults(&schema(r#"{"properties":{"a":{"default":1}}}"#), json!(5));
    assert_eq!(expected, actual);
}

/// Which of 99, 100 and 101 `schema` accepts.
fn accepts_99_100_101(schema: &JsonSchema) -> [bool; 3] {
    let compiled: CompiledSchema = compile(schema);
    [json!(99), json!(100), json!(101)].map(|n| compiled.is_valid(&n))
}

#[test]
fn draft4_boolean_bound_read_straight_through_serde_is_exclusive() {
    let schema: JsonSchema = unchecked(
        r#"{"$schema":"http://json-schema.org/draft-04/schema#","not":{"minimum":100,"exclusiveMinimum":true}}"#,
    );
    let actual: [bool; 3] = accepts_99_100_101(&schema);
    let expected: [bool; 3] = [true, true, false];
    assert_eq!(expected, actual);
}

#[test]
fn draft4_boolean_bound_built_in_code_is_exclusive() {
    let schema: JsonSchema = JsonSchema {
        schema: Some("http://json-schema.org/draft-04/schema#".to_string()),
        minimum: Some(Number::from(100)),
        extensions: [("exclusiveMinimum".to_string(), json!(true))]
            .into_iter()
            .collect(),
        ..JsonSchema::default()
    };
    let actual: [bool; 3] = accepts_99_100_101(&schema);
    let expected: [bool; 3] = [false, false, true];
    assert_eq!(expected, actual);
}

#[test]
fn draft4_false_boolean_bound_read_straight_through_serde_is_inclusive() {
    let schema: JsonSchema = unchecked(
        r#"{"$schema":"http://json-schema.org/draft-04/schema#","maximum":100,"exclusiveMaximum":false}"#,
    );
    let actual: [bool; 3] = accepts_99_100_101(&schema);
    let expected: [bool; 3] = [true, true, false];
    assert_eq!(expected, actual);
}

#[test]
fn draft4_wrong_typed_bound_read_straight_through_serde_is_refused() {
    let schema: JsonSchema = unchecked(
        r#"{"$schema":"http://json-schema.org/draft-04/schema#","not":{"maximum":1,"exclusiveMaximum":"x"}}"#,
    );
    let actual: Result<(), CompileErrors> = compile_result(&schema);
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::InvalidKeywordValue {
            location: "/not".to_string(),
            keyword: "exclusiveMaximum".to_string(),
            expected: "a boolean",
        }));
    assert_eq!(expected, actual);
}

#[test]
fn wrong_typed_model_keyword_read_straight_through_serde_is_refused() {
    let schema: JsonSchema = unchecked(r#"{"minLength":"x"}"#);
    let actual: Result<(), CompileErrors> = compile_result(&schema);
    let expected: Result<(), CompileErrors> =
        Err(CompileErrors::new(CompileError::InvalidKeywordValue {
            location: String::new(),
            keyword: "minLength".to_string(),
            expected: "a non-negative integer",
        }));
    assert_eq!(expected, actual);
}

// --- enum: lists indexed by hash ---

/// Whether `instance` is in an `enum` of `values` (JSON text, so numbers keep their spelling),
/// checking that `is_valid` and `validate` agree.
fn in_enum(values: &str, instance: &str) -> bool {
    let compiled: CompiledSchema = compile(&schema(&format!(r#"{{"enum":{values}}}"#)));
    let instance: Value = serde_json::from_str(instance).expect("instance JSON");
    let valid: bool = compiled.is_valid(&instance);
    assert_eq!(valid, compiled.validate(&instance).is_ok(), "{instance}");
    valid
}

/// The JSON text of the integers `0..count`, then `extra`.
fn integer_list(count: usize, extra: &[&str]) -> String {
    let values: Vec<String> = (0..count)
        .map(|i| i.to_string())
        .chain(extra.iter().map(ToString::to_string))
        .collect();
    format!("[{}]", values.join(","))
}

#[test]
fn indexed_numeric_enum_accepts_every_value_in_either_spelling() {
    let values: String = integer_list(20, &[]);
    let expected: Vec<bool> = vec![true; 40];
    let actual: Vec<bool> = (0..20)
        .flat_map(|i| [format!("{i}"), format!("{i}.0")])
        .map(|instance| in_enum(&values, &instance))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn indexed_numeric_enum_rejects_values_outside_it() {
    let values: String = integer_list(20, &["2.5", "-0.0"]);
    let instances: [&str; 6] = ["20", "-1", "2.25", "2.5", "0", "-0"];
    let expected: Vec<bool> = vec![false, false, false, true, true, true];
    let actual: Vec<bool> = instances
        .iter()
        .map(|instance| in_enum(&values, instance))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn indexed_numeric_enum_keeps_integers_beyond_f64_exact() {
    let values: String = integer_list(
        10,
        &[
            "9007199254740993",
            "18446744073709551615",
            "-9223372036854775808",
        ],
    );
    let instances: [&str; 6] = [
        "9007199254740993",
        "9007199254740992",
        "18446744073709551615",
        "18446744073709551614",
        "-9223372036854775808",
        "-9223372036854775807",
    ];
    let expected: Vec<bool> = vec![true, false, true, false, true, false];
    let actual: Vec<bool> = instances
        .iter()
        .map(|instance| in_enum(&values, instance))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn indexed_numeric_enum_tells_close_floats_apart() {
    let values: String = integer_list(10, &["0.1", "0.30000000000000004", "1e300", "-1.5e-300"]);
    let instances: [&str; 6] = [
        "0.1",
        "0.3",
        "0.30000000000000004",
        "1e300",
        "1e299",
        "-1.5e-300",
    ];
    let expected: Vec<bool> = vec![true, false, true, true, false, true];
    let actual: Vec<bool> = instances
        .iter()
        .map(|instance| in_enum(&values, instance))
        .collect();
    assert_eq!(expected, actual);
}

/// Decimals past `f64` precision are told apart only where numbers are kept exactly.
#[test]
fn indexed_numeric_enum_tells_high_precision_decimals_apart() {
    let values: String = integer_list(10, &["0.30000000000000000001"]);
    let instances: [&str; 2] = ["0.30000000000000000001", "0.3"];
    let expected: Vec<bool> = vec![true, !cfg!(feature = "arbitrary-precision")];
    let actual: Vec<bool> = instances
        .iter()
        .map(|instance| in_enum(&values, instance))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn indexed_enum_compares_objects_and_arrays_by_json_equality() {
    let objects: Vec<String> = (0..10)
        .map(|i| format!(r#"{{"k":{i},"v":[{i},"s",{{"x":null,"y":true}}]}}"#))
        .collect();
    let values: String = format!("[{},[1,2],[]]", objects.join(","));
    let instances: [&str; 8] = [
        r#"{"v":[3.0,"s",{"y":true,"x":null}],"k":3}"#,
        r#"{"k":3,"v":[3,"s",{"x":null,"y":true}],"z":1}"#,
        r#"{"k":3,"v":[3,"s",{"x":null}]}"#,
        r#"{"k":3,"v":["s",3,{"x":null,"y":true}]}"#,
        "[1.0,2]",
        "[2,1]",
        "[]",
        "{}",
    ];
    let expected: Vec<bool> = vec![true, false, false, false, true, false, true, false];
    let actual: Vec<bool> = instances
        .iter()
        .map(|instance| in_enum(&values, instance))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn indexed_enum_mixes_strings_with_other_kinds() {
    let values: &str = r#"["a","b",null,true,0,1,2,3,4,5,6,[0],{"a":"b"}]"#;
    let instances: [&str; 9] = [
        r#""a""#,
        r#""c""#,
        "null",
        "true",
        "false",
        "6.0",
        "7",
        "[0.0]",
        r#"{"a":"b"}"#,
    ];
    let expected: Vec<bool> = vec![true, false, true, true, false, true, false, true, true];
    let actual: Vec<bool> = instances
        .iter()
        .map(|instance| in_enum(values, instance))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn indexed_enum_error_lists_the_values_as_written() {
    let schema: JsonSchema = schema(r#"{"enum":[1,2.0,3,4,5,6,7,8,9,{"b":1,"a":2}]}"#);
    let actual: ValidationResult = validate_usable(&schema, &json!(10));
    let expected: ValidationResult = Err(vec![ValidationError::new(
        ValidationErrorKind::NotInEnum {
            invalid_value: "10".to_string(),
            allowed: [
                "1",
                "2.0",
                "3",
                "4",
                "5",
                "6",
                "7",
                "8",
                "9",
                r#"{"a":2,"b":1}"#,
            ]
            .map(ToString::to_string)
            .into(),
        },
        root(),
        kl("/enum"),
    )]);
    assert_eq!(expected, actual);
}

// --- properties under unevaluatedProperties: names looked up in large objects ---

/// An object of `count` members `p000`, `p001`, ..., each the integer of its number.
fn wide_object(count: usize) -> Value {
    Value::Object((0..count).map(|i| (format!("p{i:03}"), json!(i))).collect())
}

/// `allOf` of one `properties` schema per member of [`wide_object`] (`{"type": "integer"}`)
/// except `skip`, next to `unevaluatedProperties: false`, under `keyword` (`allOf`, `anyOf`).
fn single_property_branches(keyword: &str, count: usize, skip: Option<usize>) -> String {
    let branches: Vec<String> = (0..count)
        .filter(|i| Some(*i) != skip)
        .map(|i| format!(r#"{{"properties":{{"p{i:03}":{{"type":"integer"}}}}}}"#))
        .collect();
    format!(
        r#"{{"{keyword}":[{}],"unevaluatedProperties":false}}"#,
        branches.join(",")
    )
}

/// The result of `instance` against `schema`, the same with sorted and unsorted maps, and
/// `is_valid` agreeing with it.
fn validate_both_ways(schema: &JsonSchema, instance: &Value) -> ValidationResult {
    let compiled: CompiledSchema = compile(schema);
    let result: ValidationResult = compiled.validate(instance);
    assert_eq!(result.is_ok(), compiled.is_valid(instance));
    assert_eq!(result, validate_unsorted(schema, instance));
    result
}

#[test]
fn unevaluated_properties_sees_each_of_many_single_property_branches() {
    let schema: JsonSchema = schema(&single_property_branches("allOf", 200, None));
    let actual: ValidationResult = validate_both_ways(&schema, &wide_object(200));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_sees_each_of_many_passing_any_of_branches() {
    let schema: JsonSchema = schema(&single_property_branches("anyOf", 200, None));
    let actual: ValidationResult = validate_both_ways(&schema, &wide_object(200));
    let expected: ValidationResult = Ok(());
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_rejects_the_member_no_branch_names() {
    let schema: JsonSchema = schema(&single_property_branches("allOf", 200, Some(57)));
    let actual: ValidationResult = validate_both_ways(&schema, &wide_object(200));
    let expected: ValidationResult =
        Err(vec![unevaluated("/p057", "/unevaluatedProperties", "p057")]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_rejects_the_member_no_branch_names_in_2019_09() {
    let schema: JsonSchema = schema_in(
        &single_property_branches("allOf", 100, Some(99)),
        SpecVersion::Draft201909,
    );
    let actual: ValidationResult = validate_both_ways(&schema, &wide_object(100));
    let expected: ValidationResult =
        Err(vec![unevaluated("/p099", "/unevaluatedProperties", "p099")]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_reports_failing_branches_in_member_order() {
    // The fourth branch names three members; by then the object is indexed.
    let mut branches: Vec<String> = (0..3)
        .map(|i| format!(r#"{{"properties":{{"p{i:03}":{{}}}}}}"#))
        .collect();
    branches.push(
        r#"{"properties":{"p100":{"type":"string"},"p005":{"type":"string"},"p040":{"type":"string"},"absent":{}}}"#
            .to_string(),
    );
    let schema: JsonSchema = schema(&format!(
        r#"{{"allOf":[{}],"unevaluatedProperties":true}}"#,
        branches.join(",")
    ));
    let actual: ValidationResult = validate_both_ways(&schema, &wide_object(120));
    let expected: ValidationResult = Err(vec![
        expected_string("/p005", "/allOf/3/properties/p005/type", "number"),
        expected_string("/p040", "/allOf/3/properties/p040/type", "number"),
        expected_string("/p100", "/allOf/3/properties/p100/type", "number"),
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_marks_only_the_named_members_of_a_wide_object() {
    // Members `p000`..`p099` are named; `p100`..`p104` reach `unevaluatedProperties`, a schema
    // that fails on odd numbers.
    let branches: Vec<String> = (0..100)
        .map(|i| format!(r#"{{"properties":{{"p{i:03}":{{"type":"integer"}}}}}}"#))
        .collect();
    let schema: JsonSchema = schema(&format!(
        r#"{{"allOf":[{}],"unevaluatedProperties":{{"multipleOf":2}}}}"#,
        branches.join(",")
    ));
    let actual: Vec<String> = validate_both_ways(&schema, &wide_object(105))
        .expect_err("invalid")
        .iter()
        .map(ToString::to_string)
        .collect();
    let expected: Vec<String> = vec![
        "/p101: value 101 is not a multiple of 2".to_string(),
        "/p103: value 103 is not a multiple of 2".to_string(),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn unevaluated_properties_indexes_nested_wide_objects_apart() {
    // Each of the outer object's members is an object checked the same way, with one extra
    // member in `p010`: its branch fails, so the outer object leaves `p010` unevaluated too.
    let inner: String = single_property_branches("allOf", 70, None);
    let outer_branches: Vec<String> = (0..70)
        .map(|i| format!(r##"{{"properties":{{"p{i:03}":{{"$ref":"#/$defs/inner"}}}}}}"##))
        .collect();
    let schema: JsonSchema = schema(&format!(
        r#"{{"$defs":{{"inner":{inner}}},"allOf":[{}],"unevaluatedProperties":false}}"#,
        outer_branches.join(",")
    ));
    let mut instance: Value = Value::Object(
        (0..70)
            .map(|i| (format!("p{i:03}"), wide_object(70)))
            .collect(),
    );
    instance["p010"]["zz"] = json!(1);
    let actual: ValidationResult = validate_both_ways(&schema, &instance);
    let expected: ValidationResult = Err(vec![
        unevaluated(
            "/p010/zz",
            "/allOf/10/properties/p010/$ref/unevaluatedProperties",
            "zz",
        ),
        unevaluated("/p010", "/unevaluatedProperties", "p010"),
    ]);
    assert_eq!(expected, actual);
}

/// The diagnostic names of the errors `instance` gets from `json`, read with `version`.
fn false_schema_names(json: &str, version: SpecVersion, instance: &Value) -> Vec<&'static str> {
    use crate::diagnostics::HasDiagnostic as _;
    validate_usable(&schema_in(json, version), instance)
        .expect_err("the instance is invalid")
        .iter()
        .map(|error: &ValidationError| error.diagnostic().name)
        .collect()
}

#[test]
fn false_root_is_false_schema() {
    use crate::diagnostics::HasDiagnostic as _;
    let schema: Schema =
        Schema::new_from_str("false", &JsonSchemaSettings::default()).expect("parse schema");
    let actual: Vec<&str> = validate_usable(&schema, &json!(1))
        .expect_err("false rejects every instance")
        .iter()
        .map(|error: &ValidationError| error.diagnostic().name)
        .collect();
    assert_eq!(vec!["false-schema"], actual);
}

#[test]
fn false_property_schema_reached_through_ref_is_properties() {
    let actual: Vec<&str> = false_schema_names(
        r##"{"$defs":{"a":{"properties":{"x":false}}},"$ref":"#/$defs/a"}"##,
        SpecVersion::Draft202012,
        &json!({"x": 1}),
    );
    assert_eq!(vec!["properties"], actual);
}

#[test]
fn false_items_under_a_definition_named_like_a_keyword_is_items() {
    let actual: Vec<&str> = false_schema_names(
        r##"{"$defs":{"properties":{"items":false}},"$ref":"#/$defs/properties"}"##,
        SpecVersion::Draft202012,
        &json!([1]),
    );
    assert_eq!(vec!["items"], actual);
}

#[test]
fn false_schema_of_a_property_with_escaped_characters_is_properties() {
    let actual: Vec<&str> = false_schema_names(
        r#"{"properties":{"a~b/items":false}}"#,
        SpecVersion::Draft202012,
        &json!({"a~b/items": 1}),
    );
    assert_eq!(vec!["properties"], actual);
}

#[test]
fn validate_error_problems_give_each_instance_error_its_own_code() {
    use crate::diagnostics::HasDiagnostic as _;
    let schema: JsonSchema = schema(
        r#"{"properties":{"a":{"type":"string"},"b":false},"required":["c"],"minProperties":5}"#,
    );
    let error: ValidateError =
        validate(&schema, &json!({"a": 1, "b": 2})).expect_err("the instance is invalid");
    let mut actual: Vec<(&str, String)> = error
        .problems()
        .into_iter()
        .map(|(diagnostic, message)| (diagnostic.name, message))
        .collect();
    actual.sort();
    let ValidateError::Instance(errors) = &error else {
        panic!("an instance error");
    };
    let mut expected: Vec<(&str, String)> = errors
        .iter()
        .map(|error: &ValidationError| (error.diagnostic().name, error.to_string()))
        .collect();
    expected.sort();
    assert_eq!(expected, actual);
    let mut names: Vec<&str> = actual.iter().map(|(name, _)| *name).collect();
    names.sort_unstable();
    assert_eq!(
        vec!["min-properties", "properties", "required", "type"],
        names
    );
}

#[test]
fn validate_error_problems_flatten_a_wrapped_schema_error() {
    use crate::diagnostics::HasDiagnostic as _;
    let schema: JsonSchema = unchecked(r#"{"minProperties":"x","maxLength":"y"}"#);
    let error: ValidateError = validate(&schema, &json!({})).expect_err("the schema is unusable");
    let ValidateError::Schema(inner) = &error else {
        panic!("a schema error");
    };
    let expected: Vec<(&str, String)> = inner
        .problems()
        .into_iter()
        .map(|(diagnostic, message)| (diagnostic.code, message))
        .collect();
    let actual: Vec<(&str, String)> = error
        .problems()
        .into_iter()
        .map(|(diagnostic, message)| (diagnostic.code, message))
        .collect();
    assert_eq!(expected, actual);
    assert_eq!(2, actual.len());
}

#[test]
fn false_subschema_under_all_of_is_false_schema() {
    let actual: Vec<&str> =
        false_schema_names(r#"{"allOf":[false]}"#, SpecVersion::Draft202012, &json!(1));
    assert_eq!(vec!["false-schema"], actual);
}

#[test]
fn items_false_is_items() {
    let actual: Vec<&str> = false_schema_names(
        r#"{"prefixItems":[{}],"items":false}"#,
        SpecVersion::Draft202012,
        &json!([1, 2]),
    );
    assert_eq!(vec!["items"], actual);
}

#[test]
fn false_tuple_entry_of_items_is_items() {
    let actual: Vec<&str> = false_schema_names(
        r#"{"items":[{}, false]}"#,
        SpecVersion::Draft07,
        &json!([1, 2]),
    );
    assert_eq!(vec!["items"], actual);
}

#[test]
fn false_prefix_items_entry_is_prefix_items() {
    let actual: Vec<&str> = false_schema_names(
        r#"{"prefixItems":[{}, false]}"#,
        SpecVersion::Draft202012,
        &json!([1, 2]),
    );
    assert_eq!(vec!["prefix-items"], actual);
}

#[test]
fn additional_items_false_is_additional_items() {
    let actual: Vec<&str> = false_schema_names(
        r#"{"items":[{}],"additionalItems":false}"#,
        SpecVersion::Draft07,
        &json!([1, 2]),
    );
    assert_eq!(vec!["additional-items"], actual);
}

#[test]
fn unevaluated_items_false_is_unevaluated_items() {
    let actual: Vec<&str> = false_schema_names(
        r#"{"prefixItems":[{}],"unevaluatedItems":false}"#,
        SpecVersion::Draft202012,
        &json!([1, 2]),
    );
    assert_eq!(vec!["unevaluated-items"], actual);
}

#[test]
fn false_property_schema_is_properties() {
    let actual: Vec<&str> = false_schema_names(
        r#"{"properties":{"a":false}}"#,
        SpecVersion::Draft202012,
        &json!({"a": 1}),
    );
    assert_eq!(vec!["properties"], actual);
}

#[test]
fn false_schema_of_a_property_named_like_a_keyword_is_properties() {
    let actual: Vec<&str> = false_schema_names(
        r#"{"properties":{"items":false}}"#,
        SpecVersion::Draft202012,
        &json!({"items": 1}),
    );
    assert_eq!(vec!["properties"], actual);
}

#[test]
fn false_pattern_properties_schema_is_pattern_properties() {
    let actual: Vec<&str> = false_schema_names(
        r#"{"patternProperties":{"^a":false}}"#,
        SpecVersion::Draft202012,
        &json!({"ab": 1}),
    );
    assert_eq!(vec!["pattern-properties"], actual);
}

#[test]
fn false_dependent_schemas_schema_is_dependent_schemas() {
    let actual: Vec<&str> = false_schema_names(
        r#"{"dependentSchemas":{"a":false}}"#,
        SpecVersion::Draft202012,
        &json!({"a": 1}),
    );
    assert_eq!(vec!["dependent-schemas"], actual);
}

#[test]
fn false_dependencies_schema_is_dependent_schemas() {
    let actual: Vec<&str> = false_schema_names(
        r#"{"dependencies":{"a":false}}"#,
        SpecVersion::Draft07,
        &json!({"a": 1}),
    );
    assert_eq!(vec!["dependent-schemas"], actual);
}
