//! Tests of [`CompiledSchema::validate_mut`]: type coercion, removing additional properties,
//! defaults, how they combine, and that every combinator leaves the instance alone.

use super::{CoerceTypes, CompiledSchema, CompiledSchemaBuilder, RemoveAdditional};
use crate::json_schema::{JsonSchemaSettings, Registry, Schema, SpecVersion};
use serde_json::{Value, json};

/// Parses `json`, as `version` when it has no `$schema`.
fn parse(json: &str, version: SpecVersion) -> Schema {
    let settings: JsonSchemaSettings = JsonSchemaSettings::builder()
        .default_spec_version(version)
        .build();
    Schema::new_from_str(json, &settings).expect("parse schema")
}

/// Validates `instance` against `json` (Draft 2020-12 unless it names one) with `builder`'s
/// settings through `validate_mut`: the verdict and the instance as it was left. The root type
/// generated for `json` with the same settings must give both too.
fn run_in(
    builder: &CompiledSchemaBuilder,
    json: &str,
    version: SpecVersion,
    mut instance: Value,
) -> (bool, Value) {
    let schema: Schema = parse(json, version);
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let compiled: CompiledSchema = builder.build(&registry).expect("compile schema");
    #[cfg(feature = "codegen")]
    let generated: Option<(bool, Value)> = crate::code_gen::mutation_check_tests::root_type_outcome(
        &schema,
        &JsonSchemaSettings::builder()
            .default_spec_version(version)
            .build(),
        compiled.mutations,
        &instance,
    );
    let verdict: bool = compiled.validate_mut(&mut instance).is_ok();
    #[cfg(feature = "codegen")]
    assert_eq!(
        Some((verdict, instance.clone())),
        generated,
        "the generated type of {json}"
    );
    (verdict, instance)
}

fn run(builder: &CompiledSchemaBuilder, json: &str, instance: Value) -> (bool, Value) {
    run_in(builder, json, SpecVersion::Draft202012, instance)
}

fn coerce() -> CompiledSchemaBuilder {
    CompiledSchema::builder().coerce_types(Some(CoerceTypes::Scalars))
}

fn coerce_arrays() -> CompiledSchemaBuilder {
    CompiledSchema::builder().coerce_types(Some(CoerceTypes::Arrays))
}

fn remove() -> CompiledSchemaBuilder {
    CompiledSchema::builder().remove_additional(Some(RemoveAdditional::Disallowed))
}

fn remove_undeclared() -> CompiledSchemaBuilder {
    CompiledSchema::builder().remove_additional(Some(RemoveAdditional::Undeclared))
}

const DRAFTS: [SpecVersion; 5] = [
    SpecVersion::Draft04,
    SpecVersion::Draft06,
    SpecVersion::Draft07,
    SpecVersion::Draft201909,
    SpecVersion::Draft202012,
];

// --- default: nothing changes ---

#[test]
fn validate_mut_without_settings_changes_nothing() {
    let expected: (bool, Value) = (false, json!({"n": "5", "x": 1}));
    let actual: (bool, Value) = run(
        &CompiledSchema::builder(),
        r#"{"properties":{"n":{"type":"integer","default":1},"m":{"default":2}},"additionalProperties":false}"#,
        json!({"n": "5", "x": 1}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn validate_mut_without_settings_reports_validate_errors() {
    let schema: Schema = parse(
        r#"{"properties":{"n":{"type":"integer"}},"additionalProperties":false}"#,
        SpecVersion::Draft202012,
    );
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compile schema");
    let mut instance: Value = json!({"n": "5", "x": 1});
    let expected: Vec<String> = compiled
        .validate(&instance.clone())
        .expect_err("invalid")
        .iter()
        .map(ToString::to_string)
        .collect();
    let actual: Vec<String> = compiled
        .validate_mut(&mut instance)
        .expect_err("invalid")
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(expected, actual);
}

/// The settings change only `validate_mut`: `validate` and `is_valid` stay spec-exact.
#[test]
fn settings_leave_validate_and_is_valid_spec_exact() {
    let schema: Schema = parse(
        r#"{"properties":{"n":{"type":"integer"}},"additionalProperties":false}"#,
        SpecVersion::Draft202012,
    );
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let compiled: CompiledSchema = CompiledSchema::builder()
        .coerce_types(Some(CoerceTypes::Arrays))
        .remove_additional(Some(RemoveAdditional::Undeclared))
        .apply_defaults(true)
        .build(&registry)
        .expect("compile schema");
    let instance: Value = json!({"n": "5", "x": 1});
    let expected: (bool, bool) = (false, false);
    let actual: (bool, bool) = (
        compiled.is_valid(&instance),
        compiled.validate(&instance).is_ok(),
    );
    assert_eq!(expected, actual);
}

// --- coerceTypes: scalars ---

#[test]
fn coerce_string_to_integer() {
    let expected: (bool, Value) = (true, json!(5));
    let actual: (bool, Value) = run(&coerce(), r#"{"type":"integer"}"#, json!("5"));
    assert_eq!(expected, actual);
}

#[test]
fn coerce_string_to_number() {
    let expected: (bool, Value) = (true, json!(-1.5));
    let actual: (bool, Value) = run(&coerce(), r#"{"type":"number"}"#, json!("-1.5"));
    assert_eq!(expected, actual);
}

#[test]
fn coerce_string_with_exponent_to_number() {
    let expected: (bool, Option<f64>) = (true, Some(1000.0));
    let (verdict, value): (bool, Value) = run(&coerce(), r#"{"type":"number"}"#, json!("1e3"));
    let actual: (bool, Option<f64>) = (verdict, value.as_f64());
    assert_eq!(expected, actual);
}

/// Only a JSON number literal is a number: no whitespace, sign `+`, hex, `NaN` or empty string.
#[test]
fn coerce_leaves_strings_that_are_not_json_numbers() {
    for text in [" 5", "5 ", "+5", "0x10", "NaN", "Infinity", "", "05", "1."] {
        let expected: (bool, Value, &str) = (false, json!(text), text);
        let (verdict, value): (bool, Value) = run(&coerce(), r#"{"type":"number"}"#, json!(text));
        let actual: (bool, Value, &str) = (verdict, value, text);
        assert_eq!(expected, actual);
    }
}

#[test]
fn coerce_leaves_fraction_string_for_integer() {
    let expected: (bool, Value) = (false, json!("1.5"));
    let actual: (bool, Value) = run(&coerce(), r#"{"type":"integer"}"#, json!("1.5"));
    assert_eq!(expected, actual);
}

/// `1.0` is an integer from draft 6 on, so `"1.0"` becomes one; draft 4 counts only numbers
/// written without a fraction as integers, so it stays a string there.
#[test]
fn coerce_integer_follows_each_drafts_integer_semantics() {
    for version in DRAFTS {
        let coerced: bool = version != SpecVersion::Draft04;
        let expected: (bool, Value) = if coerced {
            (true, json!(1.0))
        } else {
            (false, json!("1.0"))
        };
        let actual: (bool, Value) =
            run_in(&coerce(), r#"{"type":"integer"}"#, version, json!("1.0"));
        assert_eq!(expected, actual, "{version:?}");
    }
}

#[test]
fn coerce_number_to_string() {
    let expected: (bool, Value) = (true, json!({"a": "5", "b": "1.5"}));
    let actual: (bool, Value) = run(
        &coerce(),
        r#"{"properties":{"a":{"type":"string"},"b":{"type":"string"}}}"#,
        json!({"a": 5, "b": 1.5}),
    );
    assert_eq!(expected, actual);
}

/// An integral number becomes its integer text, as JavaScript's `String` (and ajv) writes it.
#[test]
fn coerce_integral_float_to_string_without_fraction() {
    let instance: Value = serde_json::from_str("[2.0, -0.0, 1.5, 100.0, 7]").expect("parse");
    let expected: (bool, Value) = (true, json!(["2", "0", "1.5", "100", "7"]));
    let actual: (bool, Value) = run(&coerce(), r#"{"items":{"type":"string"}}"#, instance);
    assert_eq!(expected, actual);
}

/// A string holding an integer literal becomes that integer: `"-0"` is `0`, not `-0.0`.
#[test]
fn coerce_negative_zero_string_to_integer_zero() {
    let (verdict, value): (bool, Value) = run(
        &coerce(),
        r#"{"prefixItems":[{"type":"integer"},{"type":"number"}]}"#,
        json!(["-0", "-0"]),
    );
    let expected: (bool, Vec<Option<i64>>, Vec<bool>) =
        (true, vec![Some(0), Some(0)], vec![false, false]);
    let actual: (bool, Vec<Option<i64>>, Vec<bool>) = (
        verdict,
        value
            .as_array()
            .expect("array")
            .iter()
            .map(Value::as_i64)
            .collect(),
        value
            .as_array()
            .expect("array")
            .iter()
            .map(Value::is_f64)
            .collect(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn coerce_boolean_and_null_to_string() {
    let expected: (bool, Value) = (true, json!(["true", "false", ""]));
    let actual: (bool, Value) = run(
        &coerce(),
        r#"{"items":{"type":"string"}}"#,
        json!([true, false, null]),
    );
    assert_eq!(expected, actual);
}

#[test]
fn coerce_boolean_and_null_to_number() {
    let expected: (bool, Value) = (true, json!([1, 0, 0]));
    let actual: (bool, Value) = run(
        &coerce(),
        r#"{"items":{"type":"integer"}}"#,
        json!([true, false, null]),
    );
    assert_eq!(expected, actual);
}

#[test]
fn coerce_strings_numbers_and_null_to_boolean() {
    let expected: (bool, Value) = (true, json!([true, false, true, false, false]));
    let actual: (bool, Value) = run(
        &coerce(),
        r#"{"items":{"type":"boolean"}}"#,
        json!(["true", "false", 1, 0, null]),
    );
    assert_eq!(expected, actual);
}

#[test]
fn coerce_leaves_other_values_for_boolean() {
    let expected: (bool, Value) = (false, json!(["TRUE", "1", 2, ""]));
    let actual: (bool, Value) = run(
        &coerce(),
        r#"{"items":{"type":"boolean"}}"#,
        json!(["TRUE", "1", 2, ""]),
    );
    assert_eq!(expected, actual);
}

#[test]
fn coerce_empty_string_zero_and_false_to_null() {
    let expected: (bool, Value) = (true, json!([null, null, null]));
    let actual: (bool, Value) = run(
        &coerce(),
        r#"{"items":{"type":"null"}}"#,
        json!(["", 0, false]),
    );
    assert_eq!(expected, actual);
}

#[test]
fn coerce_leaves_value_of_an_allowed_type() {
    let expected: (bool, Value) = (true, json!("5"));
    let actual: (bool, Value) = run(&coerce(), r#"{"type":["string","integer"]}"#, json!("5"));
    assert_eq!(expected, actual);
}

/// With several allowed types the first that the value converts to wins, in the order string,
/// number, integer, boolean, null.
#[test]
fn coerce_picks_first_type_the_value_converts_to() {
    let expected: (bool, Value) = (true, json!([5, true, null]));
    let actual: (bool, Value) = run(
        &coerce(),
        r#"{"items":{"type":["null","boolean","integer"]}}"#,
        json!(["5", "true", ""]),
    );
    assert_eq!(expected, actual);
}

/// The order is fixed, not the schema's: `"1"` becomes `1` under `["integer","boolean"]`, and
/// `true` becomes `"true"` (string first) under `["integer","string"]`, as the docs say.
#[test]
fn coerce_order_ignores_the_schema_order() {
    let expected: (bool, Value) = (true, json!(1));
    let actual: (bool, Value) = run(&coerce(), r#"{"type":["integer","boolean"]}"#, json!("1"));
    assert_eq!(expected, actual);

    let expected: (bool, Value) = (true, json!("true"));
    let actual: (bool, Value) = run(&coerce(), r#"{"type":["integer","string"]}"#, json!(true));
    assert_eq!(expected, actual);
}

#[test]
fn coerce_never_turns_objects_or_arrays_into_scalars() {
    let expected: (bool, Value) = (false, json!([{}, [1]]));
    let actual: (bool, Value) = run(
        &coerce(),
        r#"{"items":{"type":"string"}}"#,
        json!([{}, [1]]),
    );
    assert_eq!(expected, actual);
}

/// The coerced value is validated as usual, so the other keywords still apply.
#[test]
fn coerce_then_validates_the_other_keywords() {
    let expected: (bool, Value) = (false, json!(5));
    let actual: (bool, Value) = run(&coerce(), r#"{"type":"integer","minimum":10}"#, json!("5"));
    assert_eq!(expected, actual);
}

/// Every `type` that applies to the value unconditionally must accept the result.
#[test]
fn coerce_satisfies_every_type_through_all_of() {
    let expected: (bool, Value) = (true, json!(5));
    let actual: (bool, Value) = run(
        &coerce(),
        r#"{"type":["integer","boolean"],"allOf":[{"type":["number","null"]}]}"#,
        json!("5"),
    );
    assert_eq!(expected, actual);
}

#[test]
fn coerce_leaves_value_no_type_combination_accepts() {
    let expected: (bool, Value) = (false, json!("5"));
    let actual: (bool, Value) = run(
        &coerce(),
        r#"{"allOf":[{"type":"integer"},{"type":"boolean"}]}"#,
        json!("5"),
    );
    assert_eq!(expected, actual);
}

#[test]
fn coerce_through_ref_in_every_draft_and_both_ref_forms() {
    for version in DRAFTS {
        for json in [
            r##"{"properties":{"n":{"$ref":"#/definitions/n"}},"definitions":{"n":{"type":"integer"}}}"##,
            r##"{"properties":{"n":{"$ref":"#/$defs/n"}},"$defs":{"n":{"type":"integer"}}}"##,
        ] {
            let expected: (bool, Value) = (true, json!({"n": 5}));
            let actual: (bool, Value) = run_in(&coerce(), json, version, json!({"n": "5"}));
            assert_eq!(expected, actual, "{version:?} {json}");
        }
    }
}

#[test]
fn coerce_through_ref_into_nested_id_resource() {
    let expected: (bool, Value) = (true, json!({"n": 5}));
    let actual: (bool, Value) = run(
        &coerce(),
        r#"{"$id":"https://example.com/root","properties":{"n":{"$ref":"inner#/$defs/n"}},
            "$defs":{"inner":{"$id":"inner","$defs":{"n":{"type":"integer"}}}}}"#,
        json!({"n": "5"}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn coerce_through_every_member_and_item_applicator() {
    let expected: (bool, Value) = (true, json!({"p": 1, "x1": 2, "other": 3, "t": [4, "5", 6]}));
    let actual: (bool, Value) = run(
        &coerce(),
        r#"{"properties":{"p":{"type":"integer"},"t":{"prefixItems":[{"type":"integer"},{"type":"string"}],"items":{"type":"integer"}}},
            "patternProperties":{"^x":{"type":"integer"}},
            "additionalProperties":{"type":"integer"}}"#,
        json!({"p": "1", "x1": "2", "other": "3", "t": ["4", 5, "6"]}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn coerce_draft7_array_items_and_additional_items() {
    let expected: (bool, Value) = (true, json!([1, "2", true]));
    let actual: (bool, Value) = run_in(
        &coerce(),
        r#"{"items":[{"type":"integer"},{"type":"string"}],"additionalItems":{"type":"boolean"}}"#,
        SpecVersion::Draft07,
        json!(["1", 2, "true"]),
    );
    assert_eq!(expected, actual);
}

/// A property and a pattern that both apply to one member must both accept the result.
#[test]
fn coerce_member_meets_every_schema_that_applies_to_it() {
    let expected: (bool, Value) = (true, json!({"a": 1}));
    let actual: (bool, Value) = run(
        &coerce(),
        r#"{"properties":{"a":{"type":["integer","string"]}},"patternProperties":{"^a":{"type":["number","null"]}}}"#,
        json!({"a": true}),
    );
    assert_eq!(expected, actual);
}

// --- coerceTypes: arrays ---

#[test]
fn coerce_arrays_wraps_scalar_in_array() {
    let expected: (bool, Value) = (true, json!([5]));
    let actual: (bool, Value) = run(
        &coerce_arrays(),
        r#"{"type":"array","items":{"type":"integer"}}"#,
        json!("5"),
    );
    assert_eq!(expected, actual);
}

/// Each nested array the schema asks for is added, and the scalar converted inside the last.
#[test]
fn coerce_arrays_wraps_once_per_nested_array() {
    let expected: (bool, Value) = (true, json!([[[5]]]));
    let actual: (bool, Value) = run(
        &coerce_arrays(),
        r#"{"type":"array","items":{"type":"array","items":{"type":"array","items":{"type":"integer"}}}}"#,
        json!("5"),
    );
    assert_eq!(expected, actual);
}

/// One schema applying at two levels in a row is not recursion.
#[test]
fn coerce_arrays_wraps_through_a_schema_shared_by_two_levels() {
    let expected: (bool, Value) = (true, json!([[5]]));
    let actual: (bool, Value) = run(
        &coerce_arrays(),
        r##"{"$ref":"#/$defs/list","items":{"$ref":"#/$defs/list","items":{"type":"integer"}},
            "$defs":{"list":{"type":"array"}}}"##,
        json!("5"),
    );
    assert_eq!(expected, actual);
}

/// A level that takes neither the scalar nor an array ends the wrapping there.
#[test]
fn coerce_arrays_wraps_down_to_a_level_that_refuses_the_scalar() {
    let expected: (bool, Value) = (false, json!([["a"]]));
    let actual: (bool, Value) = run(
        &coerce_arrays(),
        r#"{"type":"array","items":{"type":"array","items":{"type":"object"}}}"#,
        json!("a"),
    );
    assert_eq!(expected, actual);
}

#[test]
fn coerce_arrays_unwraps_single_item_array() {
    let expected: (bool, Value) = (true, json!({"a": 5, "b": "x"}));
    let actual: (bool, Value) = run(
        &coerce_arrays(),
        r#"{"properties":{"a":{"type":"integer"},"b":{"type":"string"}}}"#,
        json!({"a": ["5"], "b": ["x"]}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn coerce_arrays_leaves_longer_arrays() {
    let expected: (bool, Value) = (false, json!([1, 2]));
    let actual: (bool, Value) = run(&coerce_arrays(), r#"{"type":"integer"}"#, json!([1, 2]));
    assert_eq!(expected, actual);
}

#[test]
fn coerce_arrays_does_not_wrap_objects() {
    let expected: (bool, Value) = (false, json!({}));
    let actual: (bool, Value) = run(&coerce_arrays(), r#"{"type":"array"}"#, json!({}));
    assert_eq!(expected, actual);
}

/// The scalar mode neither wraps nor unwraps.
#[test]
fn coerce_scalars_leaves_arrays_alone() {
    let expected: (bool, Value) = (false, json!(["5", "x"]));
    let actual: (bool, Value) = run(
        &coerce(),
        r#"{"prefixItems":[{"type":"array"},{"type":"string"}]}"#,
        json!(["5", "x"]),
    );
    let expected_unwrap: (bool, Value) = (false, json!(["5"]));
    let actual_unwrap: (bool, Value) = run(&coerce(), r#"{"type":"integer"}"#, json!(["5"]));
    assert_eq!((expected, expected_unwrap), (actual, actual_unwrap));
}

// --- coerceTypes: combinators ---

/// Whether an `anyOf` branch applies depends on the value, so nothing is coerced inside one.
#[test]
fn coerce_skips_any_of_and_one_of_branches() {
    for json in [
        r#"{"anyOf":[{"type":"integer"},{"type":"boolean"}]}"#,
        r#"{"oneOf":[{"type":"integer"},{"type":"boolean"}]}"#,
    ] {
        let expected: (bool, Value) = (false, json!("5"));
        let actual: (bool, Value) = run(&coerce(), json, json!("5"));
        assert_eq!(expected, actual, "{json}");
    }
}

#[test]
fn coerce_skips_conditional_not_and_dependent_branches() {
    for json in [
        r#"{"if":true,"then":{"type":"integer"}}"#,
        r#"{"if":false,"else":{"type":"integer"}}"#,
        r#"{"not":{"type":"string"}}"#,
        r#"{"dependentSchemas":{"n":{"properties":{"n":{"type":"integer"}}}}}"#,
    ] {
        let instance: Value = json!({"n": "5"});
        let (_, actual): (bool, Value) = run(&coerce(), json, instance.clone());
        assert_eq!(instance, actual, "{json}");
    }
}

#[test]
fn coerce_skips_contains_and_unevaluated_schemas() {
    for json in [
        r#"{"contains":{"type":"integer"}}"#,
        r#"{"unevaluatedItems":{"type":"integer"}}"#,
    ] {
        let expected: Value = json!(["5"]);
        let (_, actual): (bool, Value) = run(&coerce(), json, json!(["5"]));
        assert_eq!(expected, actual, "{json}");
    }
    let expected: Value = json!({"n": "5"});
    let (_, actual): (bool, Value) = run(
        &coerce(),
        r#"{"unevaluatedProperties":{"type":"integer"}}"#,
        json!({"n": "5"}),
    );
    assert_eq!(expected, actual);
}

/// A type outside the branch still applies: the value is coerced for it, then the branches see
/// the result.
#[test]
fn coerce_applies_unconditional_type_beside_any_of() {
    let expected: (bool, Value) = (true, json!(5));
    let actual: (bool, Value) = run(
        &coerce(),
        r#"{"type":"integer","anyOf":[{"minimum":1},{"maximum":-1}]}"#,
        json!("5"),
    );
    assert_eq!(expected, actual);
}

/// The root reaches `type: integer` only through a `$dynamicRef` whose target depends on the
/// dynamic scope, so the value is not coerced for it.
#[test]
fn coerce_skips_dynamic_ref_target() {
    let expected: (bool, Value) = (false, json!("5"));
    let actual: (bool, Value) = run(&coerce(), DYNAMIC_EXTRA, json!("5"));
    assert_eq!(expected, actual);
}

/// A root that applies `base`, whose `$dynamicRef` reaches the root's own `extra` anchor
/// (`type: integer`, `properties: {z}`) through the dynamic scope.
const DYNAMIC_EXTRA: &str = r##"{"$id":"https://example.com/root","$ref":"base","properties":{"a":{}},
    "$defs":{"ext":{"$dynamicAnchor":"extra","type":["integer","object"],"properties":{"z":{}}},
             "base":{"$id":"base","allOf":[{"$dynamicRef":"#extra"}],"$defs":{"d":{"$dynamicAnchor":"extra"}}}}}"##;

// --- removeAdditional: disallowed ---

#[test]
fn remove_drops_members_additional_properties_false_rejects() {
    for version in DRAFTS {
        let expected: (bool, Value) = (true, json!({"a": 1}));
        let actual: (bool, Value) = run_in(
            &remove(),
            r#"{"properties":{"a":{}},"additionalProperties":false}"#,
            version,
            json!({"a": 1, "b": 2, "c": 3}),
        );
        assert_eq!(expected, actual, "{version:?}");
    }
}

#[test]
fn remove_keeps_members_pattern_properties_cover() {
    let expected: (bool, Value) = (true, json!({"a": 1, "x1": 2}));
    let actual: (bool, Value) = run(
        &remove(),
        r#"{"properties":{"a":{}},"patternProperties":{"^x":{}},"additionalProperties":false}"#,
        json!({"a": 1, "x1": 2, "y": 3}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn remove_with_only_pattern_properties_and_false() {
    let expected: (bool, Value) = (true, json!({"x1": 2}));
    let actual: (bool, Value) = run(
        &remove(),
        r#"{"patternProperties":{"^x":{}},"additionalProperties":false}"#,
        json!({"x1": 2, "y": 3}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn remove_keeps_members_of_open_objects() {
    let expected: (bool, Value) = (true, json!({"a": 1, "b": 2}));
    let actual: (bool, Value) = run(
        &remove(),
        r#"{"properties":{"a":{}}}"#,
        json!({"a": 1, "b": 2}),
    );
    assert_eq!(expected, actual);
}

/// `additionalProperties` with a schema is not `false`: its members are validated, not removed.
#[test]
fn remove_keeps_members_additional_properties_schema_rejects() {
    let expected: (bool, Value) = (false, json!({"a": 1, "b": 2}));
    let actual: (bool, Value) = run(
        &remove(),
        r#"{"properties":{"a":{}},"additionalProperties":{"type":"string"}}"#,
        json!({"a": 1, "b": 2}),
    );
    assert_eq!(expected, actual);
}

/// Each `allOf` branch with `additionalProperties: false` rejects the members it does not list,
/// whatever the other branches list, so they go (ajv does the same).
#[test]
fn remove_through_all_of_and_ref() {
    let expected: (bool, Value) = (false, json!({"a": 1}));
    let actual: (bool, Value) = run(
        &remove(),
        r##"{"allOf":[{"$ref":"#/$defs/a"},{"properties":{"b":{}},"required":["b"]}],
            "$defs":{"a":{"properties":{"a":{}},"additionalProperties":false}}}"##,
        json!({"a": 1, "b": 2}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn remove_in_nested_objects_and_array_items() {
    let expected: (bool, Value) = (true, json!({"o": {"a": 1}, "list": [{"a": 2}, {}]}));
    let actual: (bool, Value) = run(
        &remove(),
        r##"{"properties":{"o":{"$ref":"#/$defs/a"},"list":{"items":{"$ref":"#/$defs/a"}}},
            "$defs":{"a":{"properties":{"a":{}},"additionalProperties":false}}}"##,
        json!({"o": {"a": 1, "z": 0}, "list": [{"a": 2, "z": 0}, {"z": 0}]}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn remove_skips_any_of_one_of_and_conditional_branches() {
    for json in [
        r#"{"anyOf":[{"properties":{"a":{}},"additionalProperties":false},{"properties":{"b":{}},"additionalProperties":false}]}"#,
        r#"{"oneOf":[{"properties":{"a":{}},"additionalProperties":false},{"properties":{"b":{}},"additionalProperties":false}]}"#,
        r#"{"if":true,"then":{"properties":{"a":{}},"additionalProperties":false}}"#,
        r#"{"dependentSchemas":{"a":{"properties":{"a":{}},"additionalProperties":false}}}"#,
        r#"{"not":{"properties":{"a":{}},"additionalProperties":false}}"#,
    ] {
        let instance: Value = json!({"a": 1, "b": 2});
        let (_, actual): (bool, Value) = run(&remove(), json, instance.clone());
        assert_eq!(instance, actual, "{json}");
    }
}

/// Removing inside a failing `anyOf` branch would drop what the passing branch needs, the ajv
/// pitfall: the instance keeps its members and passes.
#[test]
fn remove_keeps_any_of_instance_valid() {
    let expected: (bool, Value) = (true, json!({"b": 2}));
    let actual: (bool, Value) = run(
        &remove(),
        r#"{"anyOf":[{"properties":{"a":{}},"required":["a"],"additionalProperties":false},
                     {"properties":{"b":{}},"required":["b"],"additionalProperties":false}]}"#,
        json!({"b": 2}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn remove_drops_members_unevaluated_properties_false_rejects() {
    for version in [SpecVersion::Draft201909, SpecVersion::Draft202012] {
        let expected: (bool, Value) = (true, json!({"a": 1, "b": 2}));
        let actual: (bool, Value) = run_in(
            &remove(),
            r##"{"allOf":[{"properties":{"a":{}}}],"$ref":"#/$defs/b","unevaluatedProperties":false,
                "$defs":{"b":{"properties":{"b":{}}}}}"##,
            version,
            json!({"a": 1, "b": 2, "c": 3}),
        );
        assert_eq!(expected, actual, "{version:?}");
    }
}

/// A member a conditional branch could evaluate stays: whether it is evaluated depends on the
/// branch passing. One no branch names goes.
#[test]
fn remove_unevaluated_keeps_members_any_branch_names() {
    let expected: (bool, Value) = (true, json!({"kind": "a", "a": 1}));
    let actual: (bool, Value) = run(
        &remove(),
        r#"{"properties":{"kind":{}},
            "anyOf":[{"properties":{"a":{}}},{"properties":{"b":{}}}],
            "if":{"properties":{"kind":{"const":"c"}}},"then":{"properties":{"c":{}}},
            "unevaluatedProperties":false}"#,
        json!({"kind": "a", "a": 1, "z": 0}),
    );
    assert_eq!(expected, actual);
}

/// A member only a failing branch names stays, and validation reports it.
#[test]
fn remove_unevaluated_keeps_member_of_failing_branch() {
    let expected: (bool, Value) = (false, json!({"a": 1, "b": "x"}));
    let actual: (bool, Value) = run(
        &remove(),
        r#"{"properties":{"a":{}},"anyOf":[{"properties":{"b":{"type":"integer"}}},true],
            "unevaluatedProperties":false}"#,
        json!({"a": 1, "b": "x"}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn remove_unevaluated_keeps_members_under_pattern_or_additional_properties() {
    let expected: Vec<(bool, Value)> =
        vec![(true, json!({"x1": 1})), (true, json!({"a": 1, "z": 0}))];
    let actual: Vec<(bool, Value)> = vec![
        run(
            &remove(),
            r#"{"anyOf":[{"patternProperties":{"^x":{}}}],"unevaluatedProperties":false}"#,
            json!({"x1": 1, "y": 0}),
        ),
        run(
            &remove(),
            r#"{"allOf":[{"properties":{"a":{}},"additionalProperties":true}],"unevaluatedProperties":false}"#,
            json!({"a": 1, "z": 0}),
        ),
    ];
    assert_eq!(expected, actual);
}

/// `unevaluatedProperties` with a schema validates the members, it does not remove them.
#[test]
fn remove_keeps_members_unevaluated_properties_schema_rejects() {
    let expected: (bool, Value) = (false, json!({"z": 0}));
    let actual: (bool, Value) = run(
        &remove(),
        r#"{"unevaluatedProperties":{"type":"string"}}"#,
        json!({"z": 0}),
    );
    assert_eq!(expected, actual);
}

/// `z` is evaluated only through the dynamic reference: past one, every member stays.
#[test]
fn remove_unevaluated_keeps_every_member_past_a_dynamic_ref() {
    let schema: String = DYNAMIC_EXTRA.replacen('{', r#"{"unevaluatedProperties":false,"#, 1);
    let expected: (bool, Value) = (false, json!({"a": 1, "z": 0, "q": 0}));
    let actual: (bool, Value) = run(&remove(), &schema, json!({"a": 1, "z": 0, "q": 0}));
    assert_eq!(expected, actual);
}

// --- removeAdditional: undeclared ---

#[test]
fn remove_undeclared_drops_members_no_schema_declares() {
    let expected: (bool, Value) = (true, json!({"a": 1, "x1": 2}));
    let actual: (bool, Value) = run(
        &remove_undeclared(),
        r#"{"properties":{"a":{}},"patternProperties":{"^x":{}}}"#,
        json!({"a": 1, "x1": 2, "y": 3}),
    );
    assert_eq!(expected, actual);
}

/// A name `required` lists is declared: removing it would make the object invalid.
#[test]
fn remove_undeclared_keeps_required_members() {
    let expected: (bool, Value) = (true, json!({"a": 1, "b": 2}));
    let actual: (bool, Value) = run(
        &remove_undeclared(),
        r#"{"properties":{"a":{}},"required":["b"]}"#,
        json!({"a": 1, "b": 2, "c": 3}),
    );
    assert_eq!(expected, actual);
}

/// The names `dependentRequired` (and draft 4 to 7 array `dependencies`) mention are declared.
#[test]
fn remove_undeclared_keeps_dependent_required_members() {
    let expected: Vec<(bool, Value)> = vec![(true, json!({"a": 1, "b": 2, "d": 4})); 2];
    let actual: Vec<(bool, Value)> = vec![
        run_in(
            &remove_undeclared(),
            r#"{"properties":{"a":{}},"dependentRequired":{"d":["b"]}}"#,
            SpecVersion::Draft202012,
            json!({"a": 1, "b": 2, "c": 3, "d": 4}),
        ),
        run_in(
            &remove_undeclared(),
            r#"{"properties":{"a":{}},"dependencies":{"d":["b"]}}"#,
            SpecVersion::Draft07,
            json!({"a": 1, "b": 2, "c": 3, "d": 4}),
        ),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn remove_undeclared_keeps_members_any_branch_declares() {
    let expected: (bool, Value) = (true, json!({"a": 1, "b": 2, "c": 3}));
    let actual: (bool, Value) = run(
        &remove_undeclared(),
        r#"{"properties":{"a":{}},"anyOf":[{"properties":{"b":{}}},true],
            "if":true,"then":{"properties":{"c":{}}}}"#,
        json!({"a": 1, "b": 2, "c": 3, "d": 4}),
    );
    let expected_dropped: (bool, Value) = (true, json!({"a": 1}));
    let actual_dropped: (bool, Value) = run(
        &remove_undeclared(),
        r#"{"properties":{"a":{}},"anyOf":[{"properties":{"b":{}}},true]}"#,
        json!({"a": 1, "d": 4}),
    );
    assert_eq!((expected, expected_dropped), (actual, actual_dropped));
}

/// An object whose schemas declare no member (`{"type": "object"}`, a map) keeps its members.
#[test]
fn remove_undeclared_keeps_members_of_objects_without_declared_members() {
    let expected: (bool, Value) = (true, json!({"o": {"z": 0}}));
    let actual: (bool, Value) = run(
        &remove_undeclared(),
        r#"{"properties":{"o":{"type":"object"}}}"#,
        json!({"o": {"z": 0}}),
    );
    assert_eq!(expected, actual);
}

/// An `additionalProperties` schema (even `true`) declares every other member.
#[test]
fn remove_undeclared_keeps_members_additional_properties_declares() {
    for json in [
        r#"{"properties":{"a":{}},"additionalProperties":true}"#,
        r#"{"properties":{"a":{}},"additionalProperties":{"type":"integer"}}"#,
        r#"{"properties":{"a":{}},"unevaluatedProperties":{"type":"integer"}}"#,
    ] {
        let expected: (bool, Value) = (true, json!({"a": 1, "z": 0}));
        let actual: (bool, Value) = run(&remove_undeclared(), json, json!({"a": 1, "z": 0}));
        assert_eq!(expected, actual, "{json}");
    }
}

#[test]
fn remove_undeclared_also_drops_what_disallowed_drops() {
    let expected: (bool, Value) = (false, json!({"a": 1}));
    let actual: (bool, Value) = run(
        &remove_undeclared(),
        r#"{"allOf":[{"properties":{"a":{}},"additionalProperties":false},{"properties":{"b":{}},"required":["b"]}]}"#,
        json!({"a": 1, "b": 2}),
    );
    assert_eq!(expected, actual);
}

#[test]
fn remove_undeclared_in_every_draft() {
    for version in DRAFTS {
        let expected: (bool, Value) = (true, json!({"a": {"b": 1}}));
        let actual: (bool, Value) = run_in(
            &remove_undeclared(),
            r##"{"properties":{"a":{"$ref":"#/definitions/a"}},"definitions":{"a":{"properties":{"b":{}}}}}"##,
            version,
            json!({"a": {"b": 1, "c": 2}, "z": 0}),
        );
        assert_eq!(expected, actual, "{version:?}");
    }
}

// --- together ---

/// Removal, then defaults, then the members: a removed member is not coerced, and a default is
/// inserted as written.
#[test]
fn coerce_remove_and_defaults_together() {
    let builder: CompiledSchemaBuilder = CompiledSchema::builder()
        .coerce_types(Some(CoerceTypes::Scalars))
        .remove_additional(Some(RemoveAdditional::Disallowed))
        .apply_defaults(true);
    let expected: (bool, Value) = (false, json!({"n": 5, "flag": true, "d": "7"}));
    let actual: (bool, Value) = run(
        &builder,
        r#"{"properties":{"n":{"type":"integer"},"flag":{"type":"boolean"},"d":{"type":"integer","default":"7"}},
            "additionalProperties":false}"#,
        json!({"n": "5", "flag": "true", "x": "1"}),
    );
    // The default is inserted whole, not coerced: `"7"` stays a string and fails `type`.
    assert_eq!(expected, actual);
}

#[test]
fn coerce_and_remove_make_query_string_valid() {
    let builder: CompiledSchemaBuilder = CompiledSchema::builder()
        .coerce_types(Some(CoerceTypes::Arrays))
        .remove_additional(Some(RemoveAdditional::Disallowed));
    let expected: (bool, Value) = (true, json!({"page": 2, "tags": ["a"], "debug": false}));
    let actual: (bool, Value) = run(
        &builder,
        r#"{"type":"object","properties":{"page":{"type":"integer","minimum":1},
            "tags":{"type":"array","items":{"type":"string"}},"debug":{"type":"boolean"}},
            "additionalProperties":false}"#,
        json!({"page": "2", "tags": "a", "debug": "false", "utm_source": "x"}),
    );
    assert_eq!(expected, actual);
}

/// The errors are those of the changed instance.
#[test]
fn validate_mut_reports_errors_of_changed_instance() {
    let schema: Schema = parse(
        r#"{"properties":{"n":{"type":"integer","minimum":10}},"additionalProperties":false}"#,
        SpecVersion::Draft202012,
    );
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let compiled: CompiledSchema = CompiledSchema::builder()
        .coerce_types(Some(CoerceTypes::Scalars))
        .remove_additional(Some(RemoveAdditional::Disallowed))
        .build(&registry)
        .expect("compile schema");
    let mut instance: Value = json!({"n": "5", "x": 1});
    let expected: Vec<String> = vec!["/n: value 5 is below minimum 10".to_string()];
    let actual: Vec<String> = compiled
        .validate_mut(&mut instance)
        .expect_err("invalid")
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(expected, actual);
}

/// A deep instance is walked with an explicit stack, not recursion: every level loses its
/// extra member and the innermost string becomes a number.
#[test]
fn validate_mut_walks_deep_instance_without_recursion() {
    const LEVELS: usize = 1_000;
    let mut instance: Value = json!("5");
    for _ in 0..LEVELS {
        instance = json!({"a": instance, "x": 1});
    }
    let schema: Schema = parse(
        r##"{"type":["object","integer"],"properties":{"a":{"$ref":"#"}},"additionalProperties":false}"##,
        SpecVersion::Draft202012,
    );
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let compiled: CompiledSchema = CompiledSchema::builder()
        .coerce_types(Some(CoerceTypes::Scalars))
        .remove_additional(Some(RemoveAdditional::Disallowed))
        .build(&registry)
        .expect("compile schema");
    // The verdict is the depth guard's; the walk itself has no depth limit.
    let _ = compiled.validate_mut(&mut instance);
    let mut value: &Value = &instance;
    let mut levels: usize = 0;
    while let Some(object) = value.as_object() {
        assert_eq!(vec!["a"], object.keys().collect::<Vec<&String>>());
        value = &object["a"];
        levels += 1;
    }
    let expected: (usize, Value) = (LEVELS, json!(5));
    let actual: (usize, Value) = (levels, value.clone());
    assert_eq!(expected, actual);
}
