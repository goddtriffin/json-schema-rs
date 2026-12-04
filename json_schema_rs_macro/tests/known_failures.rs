//! Known-failing regression tests for `#[derive(ToJsonSchema)]`: one or more tests per open
//! bug issue, grouped under a `// --- #N: ... ---` comment. Test names describe the behaviour
//! checked, never the issue number; the issue is the wrapper's first argument.
//!
//! How the wrapper works: DESIGN.md, *Known failures*; when to remove it: the contribution guide,
//! *Official suite gate and known failures*. The helpers
//! mirror those in `json_schema_rs/tests/known_failures.rs` (a separate crate, so they
//! cannot be shared).

use json_schema_rs::{Schema, ToJsonSchema};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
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

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensBoxedOption {
    x: i64,
    #[serde(flatten)]
    inner: Box<Option<Inner>>,
}

#[test]
fn a_flattened_boxed_option_accepts_an_object_without_its_keys() {
    known_failure(529, || {
        let instance: Value = json!({"x": 1});
        let schema: Schema = Schema::from(FlattensBoxedOption::json_schema().expect("schema"));
        let expected: bool = FlattensBoxedOption::deserialize(&instance).is_ok();
        let actual: bool = json_schema_rs::validate(&schema, &instance).is_ok();
        assert_eq!(expected, actual);
    });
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

// --- #539: a type read from a Vec of itself has a recursive schema ---

#[derive(Deserialize, ToJsonSchema)]
#[serde(from = "Vec<Tree>")]
#[expect(dead_code)]
struct Tree {
    children: Vec<Tree>,
}

impl From<Vec<Tree>> for Tree {
    fn from(children: Vec<Tree>) -> Self {
        Tree { children }
    }
}

#[test]
fn a_type_read_from_a_vec_of_itself_has_a_schema() {
    known_failure_in_child_process(539, "a_type_read_from_a_vec_of_itself_has_a_schema", || {
        let instance: Value = json!([[], [[]]]);
        let schema: Schema = Schema::from(Tree::json_schema().expect("schema"));
        let expected: bool = Tree::deserialize(&instance).is_ok();
        let actual: bool = json_schema_rs::validate(&schema, &instance).is_ok();
        assert_eq!(expected, actual);
    });
}
