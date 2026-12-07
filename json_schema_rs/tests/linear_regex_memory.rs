//! The memory `RegexEngine::Linear` uses on hostile patterns with its default settings, measured
//! in a child process (this test binary filtered to one test) under an address-space limit and a
//! timeout, so a pattern that asks for gigabytes fails the child instead of exhausting the
//! machine. Linux only: it reads `/proc/self/status` and relies on `ulimit -v` and `timeout`.
#![cfg(all(feature = "linear-regex", target_os = "linux"))]

use json_schema_rs::{
    CompileError, CompileErrors, CompiledSchema, JsonSchema, RegexEngine, Registry,
};
use serde_json::{Value, json};
use std::process::{Command, Output};

/// Environment variable naming the test a child process runs for real.
const CHILD_ENV: &str = "JSON_SCHEMA_RS_LINEAR_REGEX_MEMORY_CHILD";
/// Printed by a child process when the test body completed.
const CHILD_PASSED_MARKER: &str = "json-schema-rs linear-regex memory child passed";
/// The child's address-space limit, in KiB (`ulimit -v`): 2 GiB.
const ADDRESS_SPACE_KIB: u32 = 2 * 1024 * 1024;
/// How long a child may run, in seconds, before `timeout` kills it.
const TIMEOUT_SECONDS: u32 = 120;

/// Runs `body` in a child process limited to [`ADDRESS_SPACE_KIB`] and [`TIMEOUT_SECONDS`]; the
/// test passes when the body completes there.
fn in_limited_child(test_name: &str, body: impl FnOnce()) {
    if std::env::var(CHILD_ENV).is_ok_and(|name| name == test_name) {
        body();
        println!("{CHILD_PASSED_MARKER}");
        return;
    }
    let exe = std::env::current_exe().expect("path of the running test binary");
    let output: Output = Command::new("timeout")
        .arg(TIMEOUT_SECONDS.to_string())
        .args([
            "sh",
            "-c",
            &format!("ulimit -v {ADDRESS_SPACE_KIB} && exec \"$0\" \"$@\""),
        ])
        .arg(exe)
        .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, test_name)
        .output()
        .expect("run child test process");
    let stdout: String = String::from_utf8_lossy(&output.stdout).into_owned();
    let expected: (bool, bool) = (true, true);
    let actual: (bool, bool) = (
        output.status.success(),
        stdout.contains(CHILD_PASSED_MARKER),
    );
    assert_eq!(
        expected,
        actual,
        "child {test_name} ({}):\n{stdout}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

/// This process's peak resident set size (`VmHWM`), in bytes.
fn peak_rss() -> usize {
    let status: String =
        std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
    let kib: usize = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|rest| rest.trim().trim_end_matches("kB").trim().parse().ok())
        .expect("VmHWM in /proc/self/status");
    kib * 1024
}

/// `schema` compiled under the linear engine with its default settings.
fn compile_linear(schema: &Value) -> Result<CompiledSchema, CompileErrors> {
    let schema: JsonSchema = serde_json::from_value(schema.clone()).expect("parse schema");
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    CompiledSchema::builder()
        .regex_engine(RegexEngine::Linear)
        .build(&registry)
}

/// A 22-byte pattern whose compiled program would take 4 GiB is refused at the default cap,
/// without allocating it.
#[test]
fn linear_engine_refuses_huge_pattern_by_default() {
    in_limited_child("linear_engine_refuses_huge_pattern_by_default", || {
        let pattern: &str = r"^(?:\p{L}{300}){300}$";
        let actual: Result<(), CompileErrors> =
            compile_linear(&json!({ "pattern": pattern })).map(|_| ());
        let expected: Result<(), CompileErrors> =
            Err(CompileErrors::new(CompileError::InvalidPattern {
                location: "/pattern".to_string(),
                pattern: pattern.to_string(),
                reason: "the compiled pattern exceeds the size limit of 10485760 bytes".to_string(),
            }));
        assert_eq!(expected, actual);
    });
}

/// Matching a long string keeps the lazy DFA's cache bounded: the peak resident memory grows by
/// a few MiB, not by about 150 bytes for every byte of the string.
#[test]
fn linear_engine_match_memory_does_not_grow_with_string() {
    in_limited_child(
        "linear_engine_match_memory_does_not_grow_with_string",
        || {
            let compiled: CompiledSchema =
                compile_linear(&json!({ "pattern": "(a|b)*a(a|b){30}c" })).expect("compile");
            let mut state: u64 = 0x2545_f491_4f6c_dd1d;
            // The leading `é` sends the match past the ASCII-only automaton to the `regex` engine.
            let string: String = std::iter::once('é')
                .chain((0..400_000).map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    if state & 1 == 0 { 'a' } else { 'b' }
                }))
                .collect();
            let instance: Value = Value::String(string);
            let before: usize = peak_rss();
            let valid: bool = compiled.is_valid(&instance);
            let growth: usize = peak_rss().saturating_sub(before);
            let expected: (bool, bool) = (false, true);
            let actual: (bool, bool) = (valid, growth < 16 * 1024 * 1024);
            assert_eq!(
                expected, actual,
                "peak resident memory grew by {growth} bytes"
            );
        },
    );
}
