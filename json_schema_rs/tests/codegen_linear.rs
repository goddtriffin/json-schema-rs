//! Generating Rust takes time close to linear in the size of a schema whose one keyword lists
//! many values or subschemas (`enum`, `oneOf`, `allOf`), whose many types all want one name, or
//! whose definitions form a long `$ref` chain, which in drafts 0 to 2 decides of each member
//! whether the object must have it and what else it must have then. So does writing a schema of drafts 0 to 2, whose `requires`
//! each get a definition, for a later draft.
//!
//! These tests time themselves, so they are ignored by default: in a debug build, or next to other
//! tests, noise decides the ratio. `make test_codegen_linear` runs them in release, one at a time.

use json_schema_rs::reverse_code_gen::{ReverseCodeGenSettings, SchemaGenerator};
use json_schema_rs::{
    CodeGenSettings, CompiledSchema, JsonSchema, Registry, Schema, generate_rust,
};
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

/// How many times larger the large input is than the small one.
const GROWTH: usize = 16;

/// How many times longer the large input may take: 16 when linear, 256 when quadratic. In
/// release, `main` before the fixes took 76x to 355x at these sizes; the fixes 18x to 28x.
const MAX_RATIO: f64 = 50.0;

/// The small input of each test: large enough that `main`'s quadratic part dominates at
/// `GROWTH` times the size, small enough that `main` takes seconds, not minutes.
const ENUM_N: usize = 4_000;
const ONE_OF_N: usize = 2_000;
const ALL_OF_N: usize = 8_000;
const SAME_N: usize = 4_000;
const REF_CHAIN_N: usize = 500;
const MEMBERS_N: usize = 250;
const REQUIRES_N: usize = 250;

/// Generates Rust from `schema`.
fn generation(schema: &Schema) {
    generate_rust(&[schema.clone()][..], &CodeGenSettings::default()).expect("generate");
}

/// Compiles the validator of `schema`.
fn compilation(schema: &Schema) {
    let registry: Registry<'_> = Registry::new(schema).expect("registry");
    CompiledSchema::new(&registry).expect("compile");
}

/// Writes `schema`, as the schema of a type, in the default draft.
fn reverse_generation(schema: &Schema) {
    let schema: &JsonSchema = schema.as_object().expect("a schema object");
    SchemaGenerator::new(ReverseCodeGenSettings::default())
        .into_root_schema(schema.clone())
        .expect("write");
}

/// The fastest of three runs of `work` on `document`.
fn fastest(document: &Value, work: fn(&Schema)) -> Duration {
    let schema: Schema = Schema::try_from(document).expect("parse schema");
    (0..3)
        .map(|_| {
            let start: Instant = Instant::now();
            work(&schema);
            start.elapsed()
        })
        .min()
        .expect("three runs")
}

/// How many times longer `build(GROWTH * n)` takes to generate than `build(n)`.
fn growth(n: usize, build: impl Fn(usize) -> Value) -> f64 {
    growth_of(generation, n, build)
}

/// How many times longer `work` takes on `build(GROWTH * n)` than on `build(n)`.
fn growth_of(work: fn(&Schema), n: usize, build: impl Fn(usize) -> Value) -> f64 {
    let small: Duration = fastest(&build(n), work);
    let large: Duration = fastest(&build(GROWTH * n), work);
    let ratio: f64 = large.as_secs_f64() / small.as_secs_f64();
    eprintln!("n = {n}: {small:?} -> {large:?}, {ratio:.1}x");
    ratio
}

/// An object whose one property is a string `enum` of `n` values.
fn enum_of(n: usize) -> Value {
    let values: Vec<Value> = (0..n).map(|i| json!(format!("v{i}"))).collect();
    json!({"title": "Root", "type": "object", "properties": {"e": {"enum": values}}})
}

/// A `oneOf` of `n` closed objects, each requiring its own key.
fn one_of(n: usize) -> Value {
    let branches: Vec<Value> = (0..n)
        .map(|i| {
            json!({
                "type": "object",
                "properties": {format!("k{i}"): {"type": "string"}},
                "required": [format!("k{i}")],
                "additionalProperties": false
            })
        })
        .collect();
    json!({"title": "Root", "oneOf": branches})
}

/// An `allOf` of `n` objects, each adding its own property.
fn all_of(n: usize) -> Value {
    let branches: Vec<Value> = (0..n)
        .map(|i| json!({"type": "object", "properties": {format!("a{i}"): {"type": "string"}}}))
        .collect();
    json!({"title": "Root", "allOf": branches})
}

/// An object of `n` properties, each a different object titled `Same`.
fn same_titles(n: usize) -> Value {
    let properties: Map<String, Value> = (0..n)
        .map(|i| {
            let property: Value = json!({
                "title": "Same",
                "type": "object",
                "properties": {format!("a{i}"): {"type": "string"}}
            });
            (format!("p{i}"), property)
        })
        .collect();
    json!({"title": "Root", "type": "object", "properties": properties})
}

/// A property referencing the first of `n` definitions, each a `$ref` to the next, the last an
/// object.
fn ref_chain(n: usize) -> Value {
    let mut definitions: Map<String, Value> = (0..n)
        .map(|i| {
            (
                format!("D{i}"),
                json!({"$ref": format!("#/$defs/D{}", i + 1)}),
            )
        })
        .collect();
    definitions.insert(
        format!("D{n}"),
        json!({"type": "object", "properties": {"a": {"type": "string"}}}),
    );
    json!({
        "title": "Root",
        "type": "object",
        "properties": {"x": {"$ref": "#/$defs/D0"}},
        "$defs": definitions
    })
}

#[test]
#[ignore = "timing"]
fn enum_generation_time_grows_linearly_with_values() {
    let ratio: f64 = growth(ENUM_N, enum_of);
    let expected: bool = true;
    let actual: bool = ratio < MAX_RATIO;
    assert_eq!(
        expected, actual,
        "{GROWTH}x the values took {ratio:.1}x as long"
    );
}

#[test]
#[ignore = "timing"]
fn one_of_generation_time_grows_linearly_with_object_branches() {
    let ratio: f64 = growth(ONE_OF_N, one_of);
    let expected: bool = true;
    let actual: bool = ratio < MAX_RATIO;
    assert_eq!(
        expected, actual,
        "{GROWTH}x the branches took {ratio:.1}x as long"
    );
}

#[test]
#[ignore = "timing"]
fn all_of_generation_time_grows_linearly_with_branches() {
    let ratio: f64 = growth(ALL_OF_N, all_of);
    let expected: bool = true;
    let actual: bool = ratio < MAX_RATIO;
    assert_eq!(
        expected, actual,
        "{GROWTH}x the branches took {ratio:.1}x as long"
    );
}

#[test]
#[ignore = "timing"]
fn naming_time_grows_linearly_with_types_wanting_one_name() {
    let ratio: f64 = growth(SAME_N, same_titles);
    let expected: bool = true;
    let actual: bool = ratio < MAX_RATIO;
    assert_eq!(
        expected, actual,
        "{GROWTH}x the types took {ratio:.1}x as long"
    );
}

#[test]
#[ignore = "timing"]
fn ref_chain_generation_time_grows_linearly_with_definitions() {
    let ratio: f64 = growth(REF_CHAIN_N, ref_chain);
    let expected: bool = true;
    let actual: bool = ratio < MAX_RATIO;
    assert_eq!(
        expected, actual,
        "{GROWTH}x the definitions took {ratio:.1}x as long"
    );
}

/// A draft-2 object of `n` members, each a `$ref` to the first of `n` definitions, which are each
/// a `$ref` to the next, the last optional.
fn members_of_one_chain(n: usize) -> Value {
    members_that_share_a_chain(
        n,
        |next: Value| next,
        &json!({"type": "string", "optional": true}),
    )
}

/// As [`members_of_one_chain`], with a `requires` at the end of the chain.
fn members_of_one_chain_to_a_requires(n: usize) -> Value {
    members_that_share_a_chain(
        n,
        |next: Value| next,
        &json!({"type": "string", "optional": true, "requires": "m1"}),
    )
}

/// As [`members_of_one_chain_to_a_requires`], but each definition `extends` the next.
fn members_of_one_extends_chain_to_a_requires(n: usize) -> Value {
    members_that_share_a_chain(
        n,
        |next: Value| json!({"extends": next}),
        &json!({"type": "string", "optional": true, "requires": "m1"}),
    )
}

/// A draft-2 object of `n` members, each a `$ref` to the first of `n` definitions, which are each
/// the `link` of a `$ref` to the next, and lead to `last`.
fn members_that_share_a_chain(n: usize, link: fn(Value) -> Value, last: &Value) -> Value {
    let to = |i: usize| json!({"$ref": format!("#definitions/D{i}")});
    let members: Map<String, Value> = (0..n).map(|i| (format!("m{i}"), to(0))).collect();
    let mut definitions: Map<String, Value> =
        (0..n).map(|i| (format!("D{i}"), link(to(i + 1)))).collect();
    definitions.insert(format!("D{n}"), last.clone());
    json!({
        "$schema": "http://json-schema.org/draft-02/schema#",
        "type": "object",
        "properties": members,
        "definitions": definitions
    })
}

#[test]
#[ignore = "timing"]
fn compile_time_grows_linearly_with_members_of_one_ref_chain() {
    let ratio: f64 = growth_of(compilation, MEMBERS_N, members_of_one_chain);
    let expected: bool = true;
    let actual: bool = ratio < MAX_RATIO;
    assert_eq!(expected, actual, "{ratio:.1}x");
}

#[test]
#[ignore = "timing"]
fn generation_time_grows_linearly_with_members_of_one_ref_chain() {
    let ratio: f64 = growth(MEMBERS_N, members_of_one_chain);
    let expected: bool = true;
    let actual: bool = ratio < MAX_RATIO;
    assert_eq!(expected, actual, "{ratio:.1}x");
}

#[test]
#[ignore = "timing"]
fn compile_time_grows_linearly_with_members_that_inherit_one_requires() {
    let ratio: f64 = growth_of(compilation, MEMBERS_N, members_of_one_chain_to_a_requires);
    let expected: bool = true;
    let actual: bool = ratio < MAX_RATIO;
    assert_eq!(expected, actual, "{ratio:.1}x");
}

#[test]
#[ignore = "timing"]
fn compile_time_grows_linearly_with_members_that_extend_to_one_requires() {
    let ratio: f64 = growth_of(
        compilation,
        MEMBERS_N,
        members_of_one_extends_chain_to_a_requires,
    );
    let expected: bool = true;
    let actual: bool = ratio < MAX_RATIO;
    assert_eq!(expected, actual, "{ratio:.1}x");
}

#[test]
#[ignore = "timing"]
fn generation_time_grows_linearly_with_members_that_inherit_one_requires() {
    let ratio: f64 = growth(MEMBERS_N, members_of_one_chain_to_a_requires);
    let expected: bool = true;
    let actual: bool = ratio < MAX_RATIO;
    assert_eq!(expected, actual, "{ratio:.1}x");
}

/// A draft-2 object of `n` members, each a `$ref` to a definition with a `requires` of its own.
fn members_that_require_schemas(n: usize) -> Value {
    let members: Map<String, Value> = (0..n)
        .map(|i| {
            let definition: Value = json!({"$ref": format!("#definitions/D{i}")});
            (format!("m{i}"), definition)
        })
        .collect();
    let definitions: Map<String, Value> = (0..n)
        .map(|i| {
            let required: Value = json!({"properties": {(format!("r{i}")): {"type": "string"}}});
            (
                format!("D{i}"),
                json!({"optional": true, "requires": required}),
            )
        })
        .collect();
    json!({
        "$schema": "http://json-schema.org/draft-02/schema#",
        "type": "object",
        "properties": members,
        "definitions": definitions
    })
}

#[test]
#[ignore = "timing"]
fn reverse_generation_time_grows_linearly_with_requires_that_are_schemas() {
    let ratio: f64 = growth_of(reverse_generation, REQUIRES_N, members_that_require_schemas);
    let expected: bool = true;
    let actual: bool = ratio < MAX_RATIO;
    assert_eq!(expected, actual, "{ratio:.1}x");
}
