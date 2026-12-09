//! Known-failing regression tests for `#[derive(ToJsonSchema)]`: one or more tests per open
//! bug issue, grouped under a `// --- #N: ... ---` comment. Test names describe the behaviour
//! checked, never the issue number; the issue is the wrapper's first argument.
//!
//! How the wrapper works: DESIGN.md, *Known failures*; when to remove it: the contribution guide,
//! *Official suite gate and known failures*. [`known_failure`]
//! mirrors the helper in `json_schema_rs/tests/known_failures.rs` (a separate crate, so it
//! cannot be shared); a bug that aborts the process needs that file's
//! `known_failure_in_child_process`.

use json_schema_rs::{
    ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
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

// --- The harness itself ---

/// A body that panics counts as "still failing", so the wrapper passes.
#[test]
fn known_failure_harness_passes_while_the_body_panics() {
    known_failure(0, || panic!("still failing"));
}

/// A body that completes is an unexpected pass, so the wrapper fails.
#[test]
fn known_failure_harness_fails_once_the_body_passes() {
    let expected: bool = true;
    let actual: bool = catch_unwind(|| known_failure(0, || {})).is_err();
    assert_eq!(expected, actual);
}

/// Whether the derived 2020-12 schema of `T` accepts `text`.
fn schema_accepts<T: ToJsonSchema>(text: &str) -> bool {
    let schema: Schema = Schema::from(
        SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(TargetDialect::Draft202012),
            ..ReverseCodeGenSettings::default()
        })
        .into_root_schema_for::<T>()
        .expect("schema")
        .schema()
        .clone(),
    );
    let instance: serde_json::Value = serde_json::from_str(text).expect("instance");
    json_schema_rs::validate(&schema, &instance).is_ok()
}

// --- #665: a closure check misses the adjacently tagged content an `Option` leaves ---

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "z")]
#[expect(dead_code)]
enum Adjacent {
    A(u8),
    B(String),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum Untagged {
    A { a: u8 },
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideOptionalAdjacentAndUntagged {
    #[serde(flatten)]
    a: Option<Adjacent>,
    #[serde(flatten)]
    u: Option<Untagged>,
}

// Read in this order, the enum rejects the tag and leaves the content, which the parent rejects.
#[test]
fn a_deny_unknown_fields_parent_beside_an_optional_untagged_rejects_the_content_left_after_a_rejected_tag()
 {
    known_failure(665, || {
        let text: &str = r#"{"t":"C","z":1}"#;
        let expected: bool =
            serde_json::from_str::<DeniesBesideOptionalAdjacentAndUntagged>(text).is_ok();
        let actual: bool = schema_accepts::<DeniesBesideOptionalAdjacentAndUntagged>(text);
        assert_eq!(expected, actual);
    });
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum External {
    A(u8),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesFlatteningOptionalExternal {
    #[serde(flatten)]
    e: Option<External>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalAdjacentThenClosedReader {
    #[serde(flatten)]
    a: Option<Adjacent>,
    #[serde(flatten)]
    w: DeniesFlatteningOptionalExternal,
}

// Read in this order, the enum leaves the content to the closed reader after it, which rejects it.
#[test]
fn a_closed_reader_after_an_optional_adjacent_rejects_the_content_left_after_a_rejected_tag() {
    known_failure(665, || {
        let text: &str = r#"{"t":"X","z":1}"#;
        let expected: bool = serde_json::from_str::<OptionalAdjacentThenClosedReader>(text).is_ok();
        let actual: bool = schema_accepts::<OptionalAdjacentThenClosedReader>(text);
        assert_eq!(expected, actual);
    });
}

// --- #666: the adjacently tagged tag schema rejects a map-form tag ---

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "z")]
#[expect(dead_code)]
enum AdjacentWithUnit {
    A,
    B(u8),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensAdjacentWithUnit {
    #[serde(flatten)]
    a: AdjacentWithUnit,
}

// serde reads a one-key object holding `null` as the tag naming its key.
#[test]
fn a_flattened_adjacent_enum_accepts_a_map_form_tag_before_the_content() {
    known_failure(666, || {
        let text: &str = r#"{"t":{"B":null},"z":1}"#;
        let expected: bool = serde_json::from_str::<FlattensAdjacentWithUnit>(text).is_ok();
        let actual: bool = schema_accepts::<FlattensAdjacentWithUnit>(text);
        assert_eq!(expected, actual);
    });
}

#[test]
fn a_flattened_adjacent_enum_accepts_a_map_form_tag_of_a_unit_variant() {
    known_failure(666, || {
        let text: &str = r#"{"t":{"A":null}}"#;
        let expected: bool = serde_json::from_str::<FlattensAdjacentWithUnit>(text).is_ok();
        let actual: bool = schema_accepts::<FlattensAdjacentWithUnit>(text);
        assert_eq!(expected, actual);
    });
}
