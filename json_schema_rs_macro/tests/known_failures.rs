//! Known-failing regression tests for `#[derive(ToJsonSchema)]`: one or more tests per open
//! bug issue, grouped under a `// --- #N: ... ---` comment. Test names describe the behaviour
//! checked, never the issue number; the issue is the wrapper's first argument.
//!
//! How the wrapper works: DESIGN.md, *Known failures*; when to remove it: the contribution guide,
//! *Official suite gate and known failures*. [`known_failure`]
//! mirrors the helper in `json_schema_rs/tests/known_failures.rs` (a separate crate, so it
//! cannot be shared); a bug that aborts the process needs that file's
//! `known_failure_in_child_process`.

use json_schema_rs::{Schema, ToJsonSchema};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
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

// --- #585: a `deny_unknown_fields` parent rejects the keys of a flattened `Option` that fails ---

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "z")]
#[expect(dead_code)]
enum TakesTAndZ {
    A(u8),
    B(String),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideOptionalTakesTAndZ {
    #[serde(flatten)]
    a: Option<TakesTAndZ>,
}

#[test]
fn a_deny_unknown_fields_parent_allows_the_keys_a_failing_flattened_option_takes() {
    known_failure(585, || {
        let instance: Value = json!({"t": "A", "z": "s"});
        let schema: Schema =
            Schema::from(DeniesBesideOptionalTakesTAndZ::json_schema().expect("schema"));
        let expected: bool = DeniesBesideOptionalTakesTAndZ::deserialize(&instance).is_ok();
        let actual: bool = json_schema_rs::validate(&schema, &instance).is_ok();
        assert_eq!(expected, actual);
    });
}
