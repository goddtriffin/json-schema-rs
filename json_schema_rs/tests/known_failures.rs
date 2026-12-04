//! Known-failing regression tests: one or more tests per open bug issue, grouped under a
//! `// --- #N: ... ---` comment. Test names describe the behaviour checked, never the issue
//! number; the issue is the wrapper's first argument.
//!
//! Each test body asserts the **correct** behaviour. The wrapper inverts it: the test passes
//! while the body still fails, and fails as soon as the body passes ("unexpected pass"), so a
//! fix cannot land without the maintainer noticing. When an issue is fixed, unwrap its tests
//! into plain `#[test]`s (and tighten them to full golden values where the issue asks for it).
//!
//! - [`known_failure`] runs the body in-process and treats a panic as "still failing".
//! - [`known_failure_in_child_process`] is for bugs that abort the process (stack overflow) or
//!   never terminate (hang): it re-runs this one test in a child process with a timeout.
//!
//! Official-suite failures are tracked separately in `suite_xfail.json`.

use json_schema_rs::{
    CodeGenSettings, GenerateRustOutput, GeneratedSchema, JsonPointer, JsonSchema,
    JsonSchemaSettings, ReverseCodeGenResult, ReverseCodeGenSettings, Schema, SchemaGenerator,
    TargetDialect, ToJsonSchema, ValidateError, ValidationError, ValidationErrorKind,
    generate_rust, validate,
};
use serde_json::json;
use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// Environment variable naming the test a child process runs for real.
const CHILD_ENV: &str = "JSON_SCHEMA_RS_KNOWN_FAILURE_CHILD";
/// Printed by a child process when the test body completed.
const CHILD_PASSED_MARKER: &str = "json-schema-rs known-failure child passed";
/// How long a child process may run before it counts as hung.
const CHILD_TIMEOUT: Duration = Duration::from_secs(10);

/// What happened when a known-failing test body ran.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// The body completed: the bug is fixed.
    Passed,
    /// The body panicked, crashed, or timed out: the bug is still present.
    Failed,
    /// The child process exited cleanly without running the body (wrong test name).
    NotRun,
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

/// Like [`known_failure`], but runs `body` in a child process (this test binary filtered to
/// `test_name`), so a stack overflow or a hang fails only the child.
fn known_failure_in_child_process(issue: u32, test_name: &str, body: impl FnOnce()) {
    if std::env::var(CHILD_ENV).is_ok_and(|name| name == test_name) {
        body();
        println!("{CHILD_PASSED_MARKER}");
        return;
    }
    let expected: Outcome = Outcome::Failed;
    let actual: Outcome = run_child(test_name);
    assert_eq!(expected, actual, "{}", unexpected_pass_message(issue));
}

fn run_child(test_name: &str) -> Outcome {
    let exe = std::env::current_exe().expect("path of the running test binary");
    let mut child: Child = Command::new(exe)
        .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, test_name)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn child test process");
    let deadline: Instant = Instant::now() + CHILD_TIMEOUT;
    let status: Option<ExitStatus> = loop {
        if let Some(status) = child.try_wait().expect("poll child test process") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            child.kill().expect("kill hung child test process");
            child.wait().expect("reap killed child test process");
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut stdout: String = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        pipe.read_to_string(&mut stdout)
            .expect("read child test process output");
    }
    match status {
        Some(status) if status.success() && stdout.contains(CHILD_PASSED_MARKER) => Outcome::Passed,
        Some(status) if status.success() => Outcome::NotRun,
        Some(_) | None => Outcome::Failed,
    }
}

// --- The harness itself ---

/// A child whose body completes is reported as a pass, so a fixed bug is noticed.
#[test]
fn known_failure_harness_reports_child_pass() {
    const NAME: &str = "known_failure_harness_reports_child_pass";
    if std::env::var(CHILD_ENV).is_ok_and(|name| name == NAME) {
        println!("{CHILD_PASSED_MARKER}");
        return;
    }
    let expected: Outcome = Outcome::Passed;
    let actual: Outcome = run_child(NAME);
    assert_eq!(expected, actual);
}

/// A child that matches no test is reported as not run, never as "still failing".
#[test]
fn known_failure_harness_reports_child_not_run() {
    let expected: Outcome = Outcome::NotRun;
    let actual: Outcome = run_child("known_failure_harness_no_such_test");
    assert_eq!(expected, actual);
}

// --- #523: a $dynamicRef to a $dynamicAnchor under components/schemas ---

#[test]
fn a_dynamic_ref_to_a_dynamic_anchor_in_components_schemas_resolves() {
    known_failure(523, || {
        let mut generator: SchemaGenerator = SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(TargetDialect::OpenApi31),
            ..ReverseCodeGenSettings::default()
        });
        let schema = |value: serde_json::Value| -> JsonSchema {
            serde_json::from_value(value).expect("a schema")
        };
        // Only the definition is wanted: a ref to the inlined schema would enter the definitions.
        generator.inline_subschema(schema(
            json!({"$defs": {"X": {"$dynamicAnchor": "x", "type": "integer"}}}),
        ));
        let root: JsonSchema = schema(json!({"properties": {"a": {"$dynamicRef": "#x"}}}));
        let document: String = generator
            .into_root_schema(root)
            .expect("generated")
            .to_value()
            .to_string();
        let expected: Vec<bool> = vec![true, false];
        let actual: Vec<bool> = vec![
            is_valid(&document, r#"{"a": 1}"#),
            is_valid(&document, r#"{"a": "s"}"#),
        ];
        assert_eq!(expected, actual);
    });
}

fn parse(schema_json: &str) -> Schema {
    Schema::new_from_str(schema_json, &JsonSchemaSettings::default()).expect("schema parses")
}

/// Validator verdict for `instance_json` against `schema_json` (default settings, 2020-12).
fn is_valid(schema_json: &str, instance_json: &str) -> bool {
    let instance: serde_json::Value = serde_json::from_str(instance_json).expect("instance parses");
    validate(&parse(schema_json), &instance).is_ok()
}

/// The generated Rust for `schema_json` alone (default settings, self-validation off: these show
/// the shape of the types).
fn generated(schema_json: &str) -> String {
    let output: GenerateRustOutput = generate_rust(
        &[parse(schema_json)],
        &CodeGenSettings::builder().self_validating(false).build(),
    )
    .expect("codegen succeeds");
    String::from_utf8(output.per_schema[0].clone()).expect("generated Rust is UTF-8")
}

#[test]
fn type_array_accepts_second_entry_string() {
    let expected: bool = true;
    let actual: bool = is_valid(r#"{"type":["integer","string"]}"#, r#""x""#);
    assert_eq!(expected, actual);
}

#[test]
fn type_array_accepts_second_entry_object() {
    let expected: bool = true;
    let actual: bool = is_valid(r#"{"type":["string","object"]}"#, "{}");
    assert_eq!(expected, actual);
}

#[test]
fn type_null_rejects_string() {
    let expected: bool = false;
    let actual: bool = is_valid(r#"{"type":"null"}"#, r#""x""#);
    assert_eq!(expected, actual);
}

#[test]
fn type_null_rejects_integer() {
    let expected: bool = false;
    let actual: bool = is_valid(r#"{"type":"null"}"#, "1");
    assert_eq!(expected, actual);
}

#[test]
fn unknown_type_name_fails_to_parse() {
    let expected: String = "invalid JSON Schema: unknown type \"strng\", expected one of \
                            \"array\", \"boolean\", \"integer\", \"null\", \"number\", \
                            \"object\", \"string\" at line 1 column 15"
        .to_string();
    let actual: String =
        Schema::new_from_str(r#"{"type":"strng"}"#, &JsonSchemaSettings::default())
            .expect_err("unknown type name is a parse error")
            .to_string();
    assert_eq!(expected, actual);
}

/// `allOf` of a `$ref` merges the referenced object; the root is that object, so it takes the
/// definition's name.
#[test]
fn codegen_accepts_all_of_ref() {
    let expected: String = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, json_schema_rs_macro::Deserialize, json_schema_rs_macro::ToJsonSchema)]
pub struct Base {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
    .to_string();
    let actual: String = generated(
        r##"{
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "allOf": [{"$ref": "#/definitions/base"}],
            "definitions": {"base": {"type": "object", "properties": {"a": {"type": "string"}}}}
        }"##,
    );
    assert_eq!(expected, actual);
}

/// Two different types that want the same name both get a numeric suffix.
#[test]
fn codegen_struct_name_collision_keeps_both_types() {
    let expected: String = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, json_schema_rs_macro::Deserialize, json_schema_rs_macro::ToJsonSchema)]
#[json_schema(title = "Item")]
pub struct Item0 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<String>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, json_schema_rs_macro::Deserialize, json_schema_rs_macro::ToJsonSchema)]
#[json_schema(title = "Item")]
pub struct Item1 {
    #[serde(default, deserialize_with = "json_schema_rs::integer::deserialize", skip_serializing_if = "Option::is_none")]
    pub y: Option<i64>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, json_schema_rs_macro::Deserialize, json_schema_rs_macro::ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a: Option<Item0>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b: Option<Item1>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
    .to_string();
    let actual: String = generated(
        r#"{
            "type": "object",
            "properties": {
                "a": {"title": "Item", "type": "object", "properties": {"x": {"type": "string"}}},
                "b": {"title": "Item", "type": "object", "properties": {"y": {"type": "integer"}}}
            }
        }"#,
    );
    assert_eq!(expected, actual);
}

#[test]
fn ref_siblings_apply_in_2020_12() {
    let expected: bool = false;
    let actual: bool = is_valid(
        r##"{"type":"array","$defs":{"a":{"type":"array"}},"$ref":"#/$defs/a","maxItems":1}"##,
        "[1, 2]",
    );
    assert_eq!(expected, actual);
}

/// A struct that refers to itself through the root boxes the by-value back-edge.
#[test]
fn codegen_terminates_on_self_reference_via_root() {
    let expected: String = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, json_schema_rs_macro::Deserialize, json_schema_rs_macro::ToJsonSchema)]
#[json_schema(title = "Node")]
pub struct Node {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<Box<Node>>,
    #[serde(deserialize_with = "json_schema_rs::integer::deserialize")]
    pub value: i64,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
    .to_string();
    let actual: String = generated(
        r##"{"title":"Node","type":"object","properties":{"value":{"type":"integer"},"next":{"$ref":"#"}},"required":["value"]}"##,
    );
    assert_eq!(expected, actual);
}

/// The issue's first repro: two back-edges to the root; the one inside `Vec` needs no `Box`.
#[test]
fn codegen_terminates_on_self_reference_via_root_with_children_array() {
    let expected: String = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, json_schema_rs_macro::Deserialize, json_schema_rs_macro::ToJsonSchema)]
#[json_schema(title = "Node")]
pub struct Node {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<Node>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<Box<Node>>,
    #[serde(deserialize_with = "json_schema_rs::integer::deserialize")]
    pub value: i64,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
    .to_string();
    let actual: String = generated(
        r##"{"title":"Node","type":"object","properties":{"value":{"type":"integer"},"next":{"$ref":"#"},"children":{"type":"array","items":{"$ref":"#"}}},"required":["value"]}"##,
    );
    assert_eq!(expected, actual);
}

#[test]
fn codegen_terminates_on_self_reference_via_defs() {
    let expected: String = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, json_schema_rs_macro::Deserialize, json_schema_rs_macro::ToJsonSchema)]
pub struct Node {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<Box<Node>>,
    #[serde(default, deserialize_with = "json_schema_rs::integer::deserialize", skip_serializing_if = "Option::is_none")]
    pub value: Option<i64>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, json_schema_rs_macro::Deserialize, json_schema_rs_macro::ToJsonSchema)]
pub struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<Node>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
    .to_string();
    let actual: String = generated(
        r##"{"type":"object","properties":{"head":{"$ref":"#/$defs/Node"}},"$defs":{"Node":{"type":"object","properties":{"value":{"type":"integer"},"next":{"$ref":"#/$defs/Node"}}}}}"##,
    );
    assert_eq!(expected, actual);
}

/// Mutual recursion boxes one edge of the cycle (the walk reaches `A` first). The root has the
/// same shape as `B`, so the two are one type.
#[test]
fn codegen_terminates_on_mutual_recursion_via_defs() {
    let expected: String = r#"//! Generated by json-schema-rs. Do not edit manually.

use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, json_schema_rs_macro::Deserialize, json_schema_rs_macro::ToJsonSchema)]
pub struct A {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b: Option<Box<B>>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, json_schema_rs_macro::Deserialize, json_schema_rs_macro::ToJsonSchema)]
pub struct B {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a: Option<A>,
    #[serde(flatten)]
    pub additional: BTreeMap<String, serde_json::Value>,
}

"#
    .to_string();
    let actual: String = generated(
        r##"{"type":"object","properties":{"a":{"$ref":"#/$defs/A"}},"$defs":{"A":{"type":"object","properties":{"b":{"$ref":"#/$defs/B"}}},"B":{"type":"object","properties":{"a":{"$ref":"#/$defs/A"}}}}}"##,
    );
    assert_eq!(expected, actual);
}

const IN_PLACE_LOOP_SCHEMA: &str = r##"{"anyOf":[{"type":"string"},{"$ref":"#"}]}"##;

/// The loop fails its branch with a `RefCycle`, so `anyOf` fails as a whole. Each branch's errors
/// are its causes: the second branch re-enters the root once (the guard cuts the loop at the
/// second re-entry), whose own `anyOf` fails with the `RefCycle` among its causes.
#[test]
fn validator_terminates_on_in_place_ref_loop() {
    let pointer = |p: &str| JsonPointer::try_from(p).expect("pointer");
    let expected_string = |keyword_location: &str| {
        ValidationError::new(
            ValidationErrorKind::ExpectedString {
                got: "object".to_string(),
            },
            JsonPointer::root(),
            pointer(keyword_location),
        )
    };
    let expected: Result<(), ValidateError> =
        Err(ValidateError::Instance(vec![ValidationError::new(
            ValidationErrorKind::NoSubschemaMatched {
                subschema_count: 2,
                causes: vec![
                    expected_string("/anyOf/0/type"),
                    ValidationError::new(
                        ValidationErrorKind::NoSubschemaMatched {
                            subschema_count: 2,
                            causes: vec![
                                expected_string("/anyOf/1/$ref/anyOf/0/type"),
                                ValidationError::new(
                                    ValidationErrorKind::RefCycle {
                                        ref_str: "#".to_string(),
                                    },
                                    JsonPointer::root(),
                                    pointer("/anyOf/1/$ref/anyOf/1/$ref"),
                                ),
                            ],
                        },
                        JsonPointer::root(),
                        pointer("/anyOf/1/$ref/anyOf"),
                    ),
                ],
            },
            JsonPointer::root(),
            pointer("/anyOf"),
        )]));
    let actual: Result<(), ValidateError> =
        validate(&parse(IN_PLACE_LOOP_SCHEMA), &json!({"x": 1}));
    assert_eq!(expected, actual);
}

/// The first `anyOf` branch matches before the loop is reached.
#[test]
fn in_place_ref_loop_schema_accepts_matching_branch() {
    let expected: bool = true;
    let actual: bool = is_valid(IN_PLACE_LOOP_SCHEMA, r#""hi""#);
    assert_eq!(expected, actual);
}

/// RFC 6570 section 2.1 as corrected by Verified Errata 6937: `'` is allowed in a literal.
#[test]
fn uri_template_accepts_apostrophe_in_literal() {
    let expected: bool = true;
    let actual: bool = is_valid(
        r#"{"$schema": "http://json-schema.org/draft-07/schema#", "format": "uri-template"}"#,
        r#""a'b""#,
    );
    assert_eq!(expected, actual);
}

/// Draft 7 asserts `format`, so these see the verdict, not an annotation.
const IDN_HOSTNAME_SCHEMA: &str =
    r#"{"$schema": "http://json-schema.org/draft-07/schema#", "format": "idn-hostname"}"#;

/// UTS 46 maps fullwidth digits to ASCII ones, so the label is `123`.
#[test]
fn idn_hostname_accepts_fullwidth_digits_after_mapping() {
    let expected: bool = true;
    let actual: bool = is_valid(IDN_HOSTNAME_SCHEMA, r#""\uff11\uff12\uff13""#);
    assert_eq!(expected, actual);
}

/// RFC 5893 section 2: a left-to-right label must not contain a right-to-left letter.
#[test]
fn idn_hostname_rejects_left_to_right_label_with_right_to_left_letter() {
    let expected: bool = false;
    let actual: bool = is_valid(IDN_HOSTNAME_SCHEMA, r#""a\u05d0""#);
    assert_eq!(expected, actual);
}

// --- #535: a ref to a definition the registry never enters ---

/// Whether `{"s": {"a": 1}}` and `{"s": {"a": "s"}}` are valid against the document of the root
/// `root` whose property `s` is the inlined `standalone`.
fn inlined_verdicts(
    settings: ReverseCodeGenSettings,
    root: serde_json::Value,
    standalone: serde_json::Value,
) -> Vec<bool> {
    let mut generator: SchemaGenerator = SchemaGenerator::new(settings);
    let inlined: JsonSchema =
        generator.inline_subschema(serde_json::from_value(standalone).expect("a schema"));
    let mut body: JsonSchema = serde_json::from_value(root).expect("a schema");
    body.properties
        .insert("s".to_string(), Schema::from(inlined));
    let document: String = generator
        .into_root_schema(body)
        .expect("generated")
        .to_value()
        .to_string();
    vec![
        is_valid(&document, r#"{"s": {"a": 1}}"#),
        is_valid(&document, r#"{"s": {"a": "s"}}"#),
    ]
}

#[test]
fn a_ref_by_id_inside_a_nested_resource_resolves_under_a_path_that_ends_at_a_schema() {
    known_failure(535, || {
        let expected: Vec<bool> = vec![true, false];
        let actual: Vec<bool> = inlined_verdicts(
            ReverseCodeGenSettings {
                definitions_path: Some("/$defs/models".to_string()),
                ..ReverseCodeGenSettings::default()
            },
            json!({}),
            json!({
                "$defs": {
                    "R": {"$id": "https://e.com/r", "$ref": "https://e.com/x"},
                    "X": {"$id": "https://e.com/x", "type": "integer"}
                },
                "properties": {"a": {"$ref": "https://e.com/r"}}
            }),
        );
        assert_eq!(expected, actual);
    });
}

#[test]
fn a_ref_by_id_to_a_definition_merged_into_a_hand_written_entry_resolves_on_openapi_3_1() {
    known_failure(535, || {
        let x: serde_json::Value = json!({"$id": "https://e.com/x", "type": "integer"});
        let expected: Vec<bool> = vec![true, false];
        let actual: Vec<bool> = inlined_verdicts(
            ReverseCodeGenSettings {
                dialect: Some(TargetDialect::OpenApi31),
                ..ReverseCodeGenSettings::default()
            },
            json!({"components": {"schemas": {"X": x}}}),
            json!({"$defs": {"X": x}, "properties": {"a": {"$ref": "https://e.com/x"}}}),
        );
        assert_eq!(expected, actual);
    });
}

// --- #542: a recursive type inside a hand-written wrapper that only has `json_schema` ---

/// A wrapper with the one method a hand-written impl needs.
struct Wrapper<T>(std::marker::PhantomData<T>);

impl<T: ToJsonSchema> ToJsonSchema for Wrapper<T> {
    fn json_schema() -> ReverseCodeGenResult {
        T::json_schema()
    }
}

/// A named type that holds itself through [`Wrapper`], written as the derive writes it.
struct HoldsItselfWrapped;

impl HoldsItselfWrapped {
    fn body(generator: &mut SchemaGenerator) -> JsonSchema {
        JsonSchema {
            items: Some(Schema::from(
                Wrapper::<HoldsItselfWrapped>::json_schema_with(generator),
            )),
            ..JsonSchema::default()
        }
    }
}

impl ToJsonSchema for HoldsItselfWrapped {
    fn json_schema() -> ReverseCodeGenResult {
        SchemaGenerator::default()
            .into_named_root_schema(Self::schema_id(), "HoldsItselfWrapped", Self::body)
            .map(GeneratedSchema::into_schema)
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        generator.named_subschema(Self::schema_id(), "HoldsItselfWrapped", Self::body)
    }
}

#[test]
fn a_type_that_holds_itself_in_a_hand_written_wrapper_ends_generation() {
    known_failure_in_child_process(
        542,
        "a_type_that_holds_itself_in_a_hand_written_wrapper_ends_generation",
        || {
            let _ = HoldsItselfWrapped::json_schema();
        },
    );
}
