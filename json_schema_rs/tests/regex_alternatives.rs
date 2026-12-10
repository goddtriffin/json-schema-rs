//! Regular expressions with long alternations (`a|b|c|…`), in a `format: "regex"` instance and in
//! a schema's `pattern`: they compile on a 2 MiB thread, the default for a spawned thread, and
//! checking one takes time linear in its length.

#[cfg(feature = "linear-regex")]
use json_schema_rs::RegexEngine;
use json_schema_rs::{CompileErrors, CompiledSchema, JsonSchema, Registry};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// Runs `f` on a thread with a `stack_bytes` stack and returns its result.
fn on_stack<T: Send + 'static>(stack_bytes: usize, f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(stack_bytes)
        .spawn(f)
        .expect("spawn")
        .join()
        .expect("no panic")
}

/// Runs `f` on a thread with a 2 MiB stack and returns its result.
fn on_small_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    on_stack(2 * 1024 * 1024, f)
}

/// `schema` compiled with the default settings.
fn compile(schema: &Value) -> Result<CompiledSchema, CompileErrors> {
    let schema: JsonSchema = serde_json::from_value(schema.clone()).expect("parse schema");
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    CompiledSchema::new(&registry)
}

/// Whether `instance` is a valid `format: "regex"` under draft 7, which asserts formats.
fn is_valid_regex_format(instance: &str) -> bool {
    let schema: Value =
        json!({"$schema": "http://json-schema.org/draft-07/schema#", "format": "regex"});
    compile(&schema)
        .expect("compile schema")
        .is_valid(&json!(instance))
}

/// `alternatives` alternatives `a` in one top-level alternation.
fn alternation(alternatives: usize) -> String {
    let mut pattern: String = "a|".repeat(alternatives - 1);
    pattern.push('a');
    pattern
}

#[test]
fn format_regex_accepts_60k_alternatives_on_two_mib_thread() {
    let actual: bool = on_small_stack(|| is_valid_regex_format(&alternation(60_000)));
    let expected: bool = true;
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_rejects_60k_alternatives_in_unclosed_group_on_two_mib_thread() {
    let actual: bool =
        on_small_stack(|| is_valid_regex_format(&format!("({}", alternation(60_000))));
    let expected: bool = false;
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_rejects_60k_alternatives_before_unmatched_close_on_two_mib_thread() {
    let actual: bool = on_small_stack(|| {
        is_valid_regex_format(&format!("{}){}", alternation(60_000), alternation(60_000)))
    });
    let expected: bool = false;
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_rejects_60k_alternatives_before_too_deep_nesting_on_two_mib_thread() {
    let actual: bool = on_small_stack(|| {
        is_valid_regex_format(&format!("(?:{}){}", alternation(60_000), "(".repeat(300)))
    });
    let expected: bool = false;
    assert_eq!(expected, actual);
}

#[test]
fn format_regex_accepts_groups_of_many_alternatives_nested_to_regress_limit_on_two_mib_thread() {
    // `regress` nests at most 256 disjunctions, the pattern's own included; each level holds
    // eight alternatives, the most one keeps without regrouping.
    let levels: usize = 255;
    let actual: bool = on_small_stack(move || {
        let mut pattern: String = String::new();
        for _ in 0..levels {
            pattern.push_str("a|a|a|a|a|a|a|(");
        }
        pattern.push('a');
        pattern.push_str(&")*".repeat(levels));
        is_valid_regex_format(&pattern)
    });
    let expected: bool = true;
    assert_eq!(expected, actual);
}

#[test]
fn pattern_of_100k_alternatives_compiles_and_matches_on_two_mib_thread() {
    let actual: (bool, bool) = on_small_stack(|| {
        let pattern: String = format!("^(?:{}|b)$", alternation(99_999));
        let compiled: CompiledSchema = compile(&json!({ "pattern": pattern })).expect("compile");
        (
            compiled.is_valid(&json!("b")),
            compiled.is_valid(&json!("c")),
        )
    });
    let expected: (bool, bool) = (true, false);
    assert_eq!(expected, actual);
}

#[cfg(feature = "linear-regex")]
#[test]
fn linear_engine_pattern_of_100k_alternatives_compiles_and_matches_on_two_mib_thread() {
    let actual: (bool, bool) = on_small_stack(|| {
        let pattern: String = format!("^(?:{}|b)$", alternation(99_999));
        let schema: JsonSchema =
            serde_json::from_value(json!({ "pattern": pattern })).expect("parse schema");
        let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
        let compiled: CompiledSchema = CompiledSchema::builder()
            .regex_engine(RegexEngine::Linear)
            .build(&registry)
            .expect("compile");
        (
            compiled.is_valid(&json!("b")),
            compiled.is_valid(&json!("c")),
        )
    });
    let expected: (bool, bool) = (true, false);
    assert_eq!(expected, actual);
}

/// The fastest of three checks of `instance` as a `format: "regex"`, the schema compiled once,
/// each giving the verdict `valid`.
fn fastest_regex_format_check(instance: &Value, valid: bool) -> Duration {
    let schema: Value =
        json!({"$schema": "http://json-schema.org/draft-07/schema#", "format": "regex"});
    let compiled: CompiledSchema = compile(&schema).expect("compile schema");
    (0..3)
        .map(|_| {
            let start: Instant = Instant::now();
            assert_eq!(valid, compiled.is_valid(instance), "verdict");
            start.elapsed()
        })
        .min()
        .expect("three runs")
}

#[test]
fn format_regex_check_time_grows_linearly_with_alternatives() {
    // 8 times the alternatives take about 8 times as long when linear, 64 times when quadratic.
    // A large stack keeps a recursive check from overflowing, so only its time is measured.
    let ratio: f64 = on_stack(1 << 30, || {
        let small: Duration = fastest_regex_format_check(&json!(alternation(4_000)), true);
        let large: Duration = fastest_regex_format_check(&json!(alternation(32_000)), true);
        large.as_secs_f64() / small.as_secs_f64()
    });
    assert!(ratio < 24.0, "8x the alternatives took {ratio:.1}x as long");
}

/// `depth` groups nested in one another, each holding nine alternatives: a run of 16 `a`, seven
/// `a` and the next group. Each closes when `closed`.
fn nested_long_alternations(depth: usize, closed: bool) -> String {
    let mut pattern: String = "(aaaaaaaaaaaaaaaa|a|a|a|a|a|a|a|".repeat(depth);
    if closed {
        pattern.push_str(&")".repeat(depth));
    }
    pattern
}

#[test]
fn format_regex_check_time_grows_linearly_with_nested_long_alternations() {
    // Nested 7,000 deep, past `regress`'s 256 levels, so invalid. The scan stops at level 256, so
    // time stays near flat past the cutoff; it grew 256 times when each level copied the levels
    // inside it.
    let ratios: Vec<f64> = on_stack(1 << 30, || {
        [true, false]
            .into_iter()
            .map(|closed| {
                let small: Duration = fastest_regex_format_check(
                    &json!(nested_long_alternations(437, closed)),
                    false,
                );
                let large: Duration = fastest_regex_format_check(
                    &json!(nested_long_alternations(7_000, closed)),
                    false,
                );
                large.as_secs_f64() / small.as_secs_f64()
            })
            .collect()
    });
    assert!(
        ratios.iter().all(|&ratio| ratio < 32.0),
        "16x the depth took {ratios:.1?}x as long (closed, unclosed)"
    );
}

/// `^(?:(?<n>a)|(?<n>a)|…)\k<n>$` with `groups` groups named `n`.
fn shared_name_backreference(groups: usize) -> String {
    format!("^(?:{})\\k<n>$", vec!["(?<n>a)"; groups].join("|"))
}

/// The groups of one name that overflow a 256 KiB stack when `regress` lowers the backreference.
const SHARED_NAME_GROUPS: usize = 2_500;

#[test]
fn format_regex_accepts_backreference_to_2500_groups_of_one_name_on_256_kib_thread() {
    let actual: bool = on_stack(256 * 1024, || {
        is_valid_regex_format(&shared_name_backreference(SHARED_NAME_GROUPS))
    });
    let expected: bool = true;
    assert_eq!(expected, actual);
}

#[test]
fn pattern_with_backreference_to_2500_groups_of_one_name_compiles_and_matches_on_256_kib_thread() {
    let actual: (bool, bool, bool) = on_stack(256 * 1024, || {
        let compiled: CompiledSchema =
            compile(&json!({"pattern": shared_name_backreference(SHARED_NAME_GROUPS)}))
                .expect("compile");
        (
            compiled.is_valid(&json!("aa")),
            compiled.is_valid(&json!("a")),
            compiled.is_valid(&json!("b")),
        )
    });
    let expected: (bool, bool, bool) = (true, false, false);
    assert_eq!(expected, actual);
}
