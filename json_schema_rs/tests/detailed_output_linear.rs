//! Building `detailed` output takes time linear in the errors, however many of them share one
//! parent unit.

use json_schema_rs::{CompiledSchema, JsonSchema, Output, OutputFormat, Registry};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// The fastest of three `detailed` evaluations of an array of `items` integers against a schema
/// whose items must be strings: every item fails, and every failure is a child of the root.
fn fastest_detailed(items: usize) -> Duration {
    let schema: JsonSchema =
        serde_json::from_value(json!({"items": {"type": "string"}})).expect("parse schema");
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compile schema");
    let instance: Value = (0..items).map(|item| json!(item)).collect();
    (0..3)
        .map(|_| {
            let start: Instant = Instant::now();
            let output: Output = compiled.evaluate(&instance, OutputFormat::Detailed);
            let elapsed: Duration = start.elapsed();
            let Output::Detailed(root) = output else {
                panic!("detailed output");
            };
            assert_eq!(items, root.errors.len(), "one unit per failing item");
            elapsed
        })
        .min()
        .expect("three runs")
}

#[test]
fn detailed_output_time_grows_linearly_with_sibling_errors() {
    // 8 times the failing items take about 8 times as long when linear, 64 times when quadratic.
    let small: Duration = fastest_detailed(2_000);
    let large: Duration = fastest_detailed(16_000);
    let ratio: f64 = large.as_secs_f64() / small.as_secs_f64();
    assert!(
        ratio < 24.0,
        "8x the failing items took {ratio:.1}x as long ({small:?} vs {large:?})"
    );
}
