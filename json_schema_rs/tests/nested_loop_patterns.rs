//! Patterns that repeat a group inside a repeated group (`(?:(?:a?b?)?c)*`): whatever the string,
//! a match ends with the ECMA-262 verdict, never by exhausting memory or time. A pattern in the
//! regular subset is matched by the automaton; one with a lookahead or backreference reaches
//! `regress`.
//!
//! A match that would need more memory than the engine's limit (64 MiB) is not run: validation
//! fails with `PatternMemoryLimitExceeded` alone.
//!
//! The tests that once aborted the process run in a child process (this test binary filtered to
//! one test) under an address-space limit and a timeout, so a regression fails the child instead
//! of exhausting the machine. Those are Linux only: they rely on `ulimit -v` and `timeout`.

use json_schema_rs::{CompiledSchema, JsonSchema, Registry};
use serde_json::{Value, json};

/// `schema` compiled with the default settings.
fn compile(schema: &Value) -> CompiledSchema {
    let schema: JsonSchema = serde_json::from_value(schema.clone()).expect("parse schema");
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    CompiledSchema::new(&registry).expect("compile schema")
}

/// Whether `instance` is valid against `{"pattern": pattern}`.
fn matches_pattern(pattern: &str, instance: &str) -> bool {
    compile(&json!({ "pattern": pattern })).is_valid(&json!(instance))
}

#[cfg(target_os = "linux")]
mod bounded {
    use super::{compile, matches_pattern};
    use json_schema_rs::{CompiledSchema, ValidationErrorKind};
    use serde_json::{Value, json};
    use std::process::{Command, Output};

    /// Environment variable naming the test a child process runs for real.
    const CHILD_ENV: &str = "JSON_SCHEMA_RS_NESTED_LOOP_PATTERNS_CHILD";
    /// Printed by a child process when the test body completed.
    const CHILD_PASSED_MARKER: &str = "json-schema-rs nested-loop patterns child passed";
    /// The child's address-space limit, in KiB (`ulimit -v`): 2 GiB.
    const ADDRESS_SPACE_KIB: u32 = 2 * 1024 * 1024;
    /// How long a child may run, in seconds, before `timeout` kills it.
    const TIMEOUT_SECONDS: u32 = 60;

    /// Runs `body` in a child process limited to [`ADDRESS_SPACE_KIB`] and [`TIMEOUT_SECONDS`];
    /// the test passes when the body completes there.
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
            .args([
                &format!("bounded::{test_name}"),
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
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

    /// The 20-byte pattern and 2-byte string that once allocated until the process aborted.
    #[test]
    fn optional_group_in_loop_before_lookahead_rejects_two_byte_string() {
        in_limited_child(
            "optional_group_in_loop_before_lookahead_rejects_two_byte_string",
            || {
                let actual: (bool, bool, bool) = (
                    matches_pattern("(?:(?:a?b?)?c)*(?=x)", "ac"),
                    matches_pattern("(?:(?:a?b?)?c)*(?=x)", "acx"),
                    matches_pattern("(?:(?:a?b?)?c)*(?=x)", "abcbcx"),
                );
                let expected: (bool, bool, bool) = (false, true, true);
                assert_eq!(expected, actual);
            },
        );
    }

    /// Without a lookahead, a non-ASCII string takes the same path past the ASCII automaton.
    #[test]
    fn optional_group_in_loop_rejects_non_ascii_string() {
        in_limited_child("optional_group_in_loop_rejects_non_ascii_string", || {
            let actual: (bool, bool, bool) = (
                matches_pattern("^(?:(?:a?b*)?c)*$", "acé"),
                matches_pattern("^(?:(?:a?b*)?c)*$", "acbbcé"),
                matches_pattern("^(?:(?:a?b*)?c)*$é", "acbbcé"),
            );
            let expected: (bool, bool, bool) = (false, false, false);
            assert_eq!(expected, actual);
        });
    }

    /// A loop whose body can match empty, inside a loop that can too.
    #[test]
    fn empty_matching_loop_in_loop_before_lookahead_rejects_one_byte_string() {
        in_limited_child(
            "empty_matching_loop_in_loop_before_lookahead_rejects_one_byte_string",
            || {
                let actual: (bool, bool) = (
                    matches_pattern("(?:(?:a?b*)?)*(?=x)", "a"),
                    matches_pattern("(?:(?:a?b*)?)*(?=x)", "abx"),
                );
                let expected: (bool, bool) = (false, true);
                assert_eq!(expected, actual);
            },
        );
    }

    /// `patternProperties` matches its keys the same way: `ab` matches no pattern, so the
    /// `false` schema does not apply to it.
    #[test]
    fn pattern_properties_with_empty_alternative_loop_in_loop_skips_key() {
        in_limited_child(
            "pattern_properties_with_empty_alternative_loop_in_loop_skips_key",
            || {
                let compiled = compile(&json!({
                    "patternProperties": { "(?:(?:a|)*b)*x(?=)": false }
                }));
                let actual: (bool, bool) = (
                    compiled.is_valid(&json!({ "ab": 1 })),
                    compiled.is_valid(&json!({ "abx": 1 })),
                );
                let expected: (bool, bool) = (true, false);
                assert_eq!(expected, actual);
            },
        );
    }

    /// The 147-byte pattern with 64 capturing groups inside a loop inside a loop, whose match
    /// against 5 MB once needed more than 4 GiB: the match is not run, and the result is the
    /// memory limit's error alone, under `pattern`, `not` and `patternProperties` alike.
    #[test]
    fn sixty_four_groups_in_nested_loop_over_five_mb_reports_memory_limit() {
        in_limited_child(
            "sixty_four_groups_in_nested_loop_over_five_mb_reports_memory_limit",
            || {
                let pattern: String =
                    format!("(?:(?:ab)+{}.*{})+(?=y)", "(".repeat(64), ")".repeat(64));
                let text: String = format!("ab{}", "x".repeat(5 << 20));
                let kinds = |compiled: &CompiledSchema, instance: &Value| {
                    compiled.validate(instance).err().map(|errors| {
                        errors
                            .into_iter()
                            .map(|e| e.kind().clone())
                            .collect::<Vec<_>>()
                    })
                };
                let over_limit: ValidationErrorKind =
                    ValidationErrorKind::PatternMemoryLimitExceeded {
                        pattern: pattern.as_str().into(),
                        length: text.len(),
                        limit: 64 << 20,
                    };
                let mut object: serde_json::Map<String, Value> = serde_json::Map::new();
                object.insert(text.clone(), json!(1));
                let actual = (
                    pattern.len(),
                    kinds(&compile(&json!({ "pattern": pattern })), &json!(text)),
                    kinds(
                        &compile(&json!({ "not": { "pattern": pattern } })),
                        &json!(text),
                    ),
                    kinds(
                        &compile(&json!({ "patternProperties": { pattern.as_str(): true } })),
                        &Value::Object(object.clone()),
                    ),
                    kinds(
                        &compile(&json!({
                            "patternProperties": { pattern.as_str(): true },
                            "additionalProperties": false
                        })),
                        &Value::Object(object),
                    ),
                    matches_pattern(&pattern, "abxy"),
                );
                let expected = (
                    147,
                    Some(vec![over_limit.clone()]),
                    Some(vec![over_limit.clone()]),
                    Some(vec![over_limit.clone()]),
                    Some(vec![over_limit]),
                    true,
                );
                assert_eq!(expected, actual);
            },
        );
    }
}

/// A hostname pattern with a loop inside a loop validates hostnames of normal size (at most 253
/// bytes) exactly; the non-ASCII class makes the match reach `regress`.
#[test]
fn hostname_pattern_validates_normal_size_hostnames() {
    let pattern: &str = r"^([a-zé0-9]+(-[a-zé0-9]+)*\.)+[a-z]{2,}$";
    let longest: String = format!("{0}.{1}.{0}.{1}.com", "é".repeat(31), "a".repeat(61));
    let cases: [(&str, bool); 6] = [
        ("é-x.b.com", true),
        ("café.example.org", true),
        ("é-.b.com", false),
        ("é..com", false),
        ("é.example.c", false),
        (&longest, true),
    ];
    let actual: Vec<(&str, bool)> = cases
        .iter()
        .map(|&(instance, _)| (instance, matches_pattern(pattern, instance)))
        .collect();
    let expected: Vec<(&str, bool)> = cases.to_vec();
    assert_eq!((253, expected), (longest.len(), actual));
}

/// A counted loop inside a loop: `regress`'s backtracker lost the inner count when it
/// backtracked into it, and missed the match `aaa` (`a?a` twice, as `a` and `a`, then `a`).
#[test]
fn counted_loop_in_loop_matches_non_ascii_string() {
    let actual: (bool, bool, bool) = (
        matches_pattern("(?:(?:a?a){2})+a", "éaaa"),
        matches_pattern("^(?:(?:a?a){2})+a$", "éaaa"),
        matches_pattern("^(?:(?:a?a){2})+a$", "aaaa"),
    );
    let expected: (bool, bool, bool) = (true, false, true);
    assert_eq!(expected, actual);
}

/// Common nested-loop patterns keep their verdicts on non-ASCII strings: a hostname, counted
/// groups, and backreferences to a group inside a loop.
#[test]
fn nested_loop_patterns_keep_verdicts_on_non_ascii_strings() {
    let cases: [(&str, &str, bool); 7] = [
        (
            r"^([a-zé0-9]+(-[a-zé0-9]+)*\.)+[a-z]{2,}$",
            "é-x.b.com",
            true,
        ),
        (
            r"^([a-zé0-9]+(-[a-zé0-9]+)*\.)+[a-z]{2,}$",
            "é-.b.com",
            false,
        ),
        ("^(?:(?:ab){1,2}c)+$", "ababcabcé", false),
        ("^(?:(?:ab){1,2}c)+é$", "ababcabcé", true),
        ("^(?:(a)|b)+\\1$", "éaba", false),
        ("^é(?:(a+)x)+\\1$", "éaaxaxa", true),
        ("^(?:x(?:ab)??)*é$", "xabxé", true),
    ];
    let actual: Vec<(&str, &str, bool)> = cases
        .iter()
        .map(|&(pattern, instance, _)| (pattern, instance, matches_pattern(pattern, instance)))
        .collect();
    let expected: Vec<(&str, &str, bool)> = cases.to_vec();
    assert_eq!(expected, actual);
}

/// Ambiguous loops (`(a+)+`, `(a|aa)+`) over a long string ending in a non-ASCII character: the
/// old engine tried every way to split the a's and never finished; the automaton answers in one
/// pass, under `pattern` and `patternProperties` alike. Each pattern also gets a long string it
/// matches, so the verdicts are the regex's, not a refusal.
#[test]
fn ambiguous_loops_decide_long_non_ascii_strings() {
    let a_run: String = "a".repeat(1 << 20);
    let miss: String = format!("{a_run}é");
    let hit: String = format!("{a_run}é!");
    // Under `patternProperties` a matching name is denied by `false`; the other is allowed.
    let key_valid = |pattern: &str, name: &str| {
        let mut object: serde_json::Map<String, Value> = serde_json::Map::new();
        object.insert(name.to_owned(), json!(1));
        compile(&json!({ "patternProperties": { pattern: false } }))
            .is_valid(&Value::Object(object))
    };
    let patterns: [&str; 4] = ["^(a+)+é!$", "^(a*)*é!$", "^(a|aa)+é!$", "^(a|a)*é!$"];
    let actual: Vec<(&str, bool, bool, bool, bool)> = patterns
        .iter()
        .map(|&pattern| {
            (
                pattern,
                matches_pattern(pattern, &miss),
                matches_pattern(pattern, &hit),
                key_valid(pattern, &miss),
                key_valid(pattern, &hit),
            )
        })
        .collect();
    let expected: Vec<(&str, bool, bool, bool, bool)> = patterns
        .iter()
        .map(|&pattern| (pattern, false, true, true, false))
        .collect();
    assert_eq!(expected, actual);
}
