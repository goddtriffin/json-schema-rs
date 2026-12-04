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

// --- #524: an externally tagged #[serde(other)] variant reads any unknown name ---

#[derive(Deserialize, ToJsonSchema)]
enum ExternalOther {
    A,
    #[serde(other)]
    O,
}

#[test]
fn an_externally_tagged_other_variant_accepts_an_unknown_name() {
    known_failure(524, || {
        let instance: Value = json!("zz");
        let schema: Schema = Schema::from(ExternalOther::json_schema().expect("schema"));
        let expected: bool = ExternalOther::deserialize(&instance).is_ok();
        let actual: bool = json_schema_rs::validate(&schema, &instance).is_ok();
        assert_eq!(expected, actual);
    });
}

// --- #529: a flattened newtype over an Option reads None when its inner type does not match ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Inner {
    a: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeOption(Option<Inner>);

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensNewtypeOption {
    x: i64,
    #[serde(flatten)]
    inner: NewtypeOption,
}

#[test]
fn a_flattened_newtype_over_an_option_accepts_an_object_without_its_keys() {
    known_failure(529, || {
        let instance: Value = json!({"x": 1});
        let schema: Schema = Schema::from(FlattensNewtypeOption::json_schema().expect("schema"));
        let expected: bool = FlattensNewtypeOption::deserialize(&instance).is_ok();
        let actual: bool = json_schema_rs::validate(&schema, &instance).is_ok();
        assert_eq!(expected, actual);
    });
}
