//! Known-failing regression tests for `#[derive(ToJsonSchema)]`: one or more tests per open
//! bug issue, grouped under a `// --- #N: ... ---` comment. Test names describe the behaviour
//! checked, never the issue number; the issue is the wrapper's first argument.
//!
//! How the wrapper works: DESIGN.md, *Known failures*; when to remove it: the contribution guide,
//! *Official suite gate and known failures*. [`known_failure`]
//! mirrors the helper in `json_schema_rs/tests/known_failures.rs` (a separate crate, so it
//! cannot be shared); a bug that aborts the process needs that file's
//! `known_failure_in_child_process`.

use json_schema_rs::{Nullable, Schema, ToJsonSchema};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// What happened when a known-failing test body ran.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// The body completed: the bug is fixed.
    Passed,
    /// The body panicked: the bug is still present.
    Failed,
}

fn unexpected_pass_message(issue: u32) -> String {
    format!(
        "#{issue} now behaves correctly: remove the known-failure wrapper so this runs as a \
         normal test (see DESIGN.md, Known failures)"
    )
}

/// Runs `body`, which asserts the correct behaviour for `issue`; passes while `body` panics.
fn known_failure(issue: u32, body: impl FnOnce()) {
    let expected: Outcome = Outcome::Failed;
    let actual: Outcome = match catch_unwind(AssertUnwindSafe(body)) {
        Ok(()) => Outcome::Passed,
        Err(_) => Outcome::Failed,
    };
    assert_eq!(expected, actual, "{}", unexpected_pass_message(issue));
}

// --- #537: a transparent struct is read as its one field without a default ---

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct TransparentBesideDefault {
    #[serde(default)]
    a: String,
    b: u8,
}

#[test]
fn a_transparent_struct_has_the_schema_of_its_field_without_a_default() {
    known_failure(537, || {
        let instance: Value = json!(1);
        let schema: Schema = Schema::from(TransparentBesideDefault::json_schema().expect("schema"));
        let expected: bool = TransparentBesideDefault::deserialize(&instance).is_ok();
        let actual: bool = json_schema_rs::validate(&schema, &instance).is_ok();
        assert_eq!(expected, actual);
    });
}

// --- #543: a flattened untagged enum whose payload is the type being generated ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsFlattened {
    a: Vec<HoldsFlattened>,
    b: Vec<FlattensHolder>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensHolder {
    x: u8,
    #[serde(flatten)]
    u: HolderOrQ,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum HolderOrQ {
    V(HoldsFlattened),
    W { q: u8 },
}

#[test]
fn a_flattened_untagged_payload_that_is_the_type_being_generated_allows_the_parents_keys() {
    known_failure(543, || {
        let instance: Value = json!({"a": [], "b": [{"x": 1, "a": [], "b": []}]});
        let schema: Schema = Schema::from(HoldsFlattened::json_schema().expect("schema"));
        let expected: bool = HoldsFlattened::deserialize(&instance).is_ok();
        let actual: bool = json_schema_rs::validate(&schema, &instance).is_ok();
        assert_eq!(expected, actual);
    });
}

// --- #544: a defaulted key that an earlier flattened adjacently tagged enum takes ---

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "c")]
#[expect(dead_code)]
enum TakesT {
    A(u8),
    B(String),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct DefaultsT {
    #[serde(default)]
    t: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TakesTThenDefaultsT {
    #[serde(flatten)]
    e: TakesT,
    #[serde(flatten)]
    z: DefaultsT,
}

#[test]
fn a_defaulted_key_that_an_earlier_flattened_enum_takes_has_the_enums_schema() {
    known_failure(544, || {
        let instance: Value = json!({"t": "A", "c": 1});
        let schema: Schema = Schema::from(TakesTThenDefaultsT::json_schema().expect("schema"));
        let expected: bool = TakesTThenDefaultsT::deserialize(&instance).is_ok();
        let actual: bool = json_schema_rs::validate(&schema, &instance).is_ok();
        assert_eq!(expected, actual);
    });
}

// --- #546: a flattened `Nullable` requires keys serde does not ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ZKey {
    z: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensNullable {
    #[serde(flatten)]
    n: Nullable<ZKey>,
}

#[test]
fn a_flattened_nullable_requires_none_of_its_keys() {
    known_failure(546, || {
        let instance: Value = json!({});
        let schema: Schema = Schema::from(FlattensNullable::json_schema().expect("schema"));
        let expected: bool = FlattensNullable::deserialize(&instance).is_ok();
        let actual: bool = json_schema_rs::validate(&schema, &instance).is_ok();
        assert_eq!(expected, actual);
    });
}

// --- #547: a flattened enum whose payload flattens a map of any value ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AnyKeys {
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum AnyKeysOrQ {
    A(AnyKeys),
    B { q: u8 },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensAnyKeys {
    #[serde(flatten)]
    u: AnyKeysOrQ,
}

#[test]
fn a_flattened_payload_with_a_map_of_any_value_reads_any_key() {
    known_failure(547, || {
        let instance: Value = json!({"x": 1});
        let schema: Schema = Schema::from(FlattensAnyKeys::json_schema().expect("schema"));
        let expected: bool = FlattensAnyKeys::deserialize(&instance).is_ok();
        let actual: bool = json_schema_rs::validate(&schema, &instance).is_ok();
        assert_eq!(expected, actual);
    });
}

// --- #548: a flattened struct that is the type being generated ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsEntries {
    entries: Vec<FlattensHoldsEntries>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensHoldsEntries {
    name: String,
    #[serde(flatten)]
    folder: Box<HoldsEntries>,
}

#[test]
fn a_flattened_struct_that_is_the_type_being_generated_allows_the_parents_keys() {
    known_failure(548, || {
        let instance: Value = json!({"entries": [{"name": "a", "entries": []}]});
        let schema: Schema = Schema::from(HoldsEntries::json_schema().expect("schema"));
        let expected: bool = HoldsEntries::deserialize(&instance).is_ok();
        let actual: bool = json_schema_rs::validate(&schema, &instance).is_ok();
        assert_eq!(expected, actual);
    });
}
