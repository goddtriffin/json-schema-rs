//! In-process criterion timing of `from_rust` (`rust_to_json_schema`): the reverse codegen
//! page's six examples, read from their Rust source text, each in three dialects.
//!
//! The timed work is one keystroke's worth of the playground's native core, end to end: scan,
//! read, resolve, generate, and serialize the schema to JSON text. Ids follow the reverse
//! derive bench (group `from_rust`, function `jsonschemars`, parameter `<example>/<dialect>`).
//! The budget is 0.3 ms per example. Group `from_rust_scan` times the first step alone (syn's
//! parse and the reverse core's scan), once per example.

use criterion::{BatchSize, BenchmarkGroup, BenchmarkId, Criterion, measurement::WallTime};
use json_schema_rs::reverse_code_gen::from_rust::{
    FromRust, FromRustOptions, RustSource, rust_to_json_schema,
};
use json_schema_rs::{ReverseCodeGenSettings, TargetDialect};
use json_schema_rs_reverse_core::source::scan;
use std::hint::black_box;
use std::time::Duration;

/// The reverse codegen page's examples, by id.
const EXAMPLES: [(&str, &str); 6] = [
    (
        "basic",
        include_str!("../../json_schema_rs_website/reverse/basic.rs"),
    ),
    (
        "collections",
        include_str!("../../json_schema_rs_website/reverse/collections.rs"),
    ),
    (
        "enums",
        include_str!("../../json_schema_rs_website/reverse/enums.rs"),
    ),
    (
        "nested",
        include_str!("../../json_schema_rs_website/reverse/nested.rs"),
    ),
    (
        "optional",
        include_str!("../../json_schema_rs_website/reverse/optional.rs"),
    ),
    (
        "validation",
        include_str!("../../json_schema_rs_website/reverse/validation.rs"),
    ),
];

/// The dialects each example is generated in, by id.
const DIALECTS: [(&str, TargetDialect); 3] = [
    ("2020-12", TargetDialect::Draft202012),
    ("draft-04", TargetDialect::Draft04),
    ("openapi-3.0", TargetDialect::OpenApi30),
];

/// The JSON text of `text`'s schema with the default root, as the playground shows it.
fn schema_text(text: &str, settings: ReverseCodeGenSettings) -> String {
    let options: FromRustOptions<'_> = FromRustOptions {
        root: None,
        settings,
    };
    let from_rust: FromRust = rust_to_json_schema(&RustSource::new(text), &options)
        .unwrap_or_else(|diagnostics| panic!("the example does not read: {diagnostics:?}"));
    let generated = from_rust
        .result
        .unwrap_or_else(|errors| panic!("the example does not generate: {errors:?}"));
    serde_json::to_string_pretty(&generated.to_value()).expect("a schema serializes")
}

fn main() {
    let mut criterion: Criterion = Criterion::default()
        .sample_size(20)
        .warm_up_time(Duration::from_millis(500))
        .measurement_time(Duration::from_secs(2))
        .configure_from_args();
    let mut group: BenchmarkGroup<'_, WallTime> = criterion.benchmark_group("from_rust");
    for (example, text) in EXAMPLES {
        for (dialect_id, dialect) in DIALECTS {
            let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
                dialect: Some(dialect),
                ..ReverseCodeGenSettings::default()
            };
            schema_text(text, settings.clone());
            group.bench_function(
                BenchmarkId::new("jsonschemars", format!("{example}/{dialect_id}")),
                |b| {
                    b.iter_batched(
                        || settings.clone(),
                        |settings: ReverseCodeGenSettings| {
                            schema_text(black_box(text), black_box(settings))
                        },
                        BatchSize::SmallInput,
                    );
                },
            );
        }
    }
    group.finish();
    let mut scans: BenchmarkGroup<'_, WallTime> = criterion.benchmark_group("from_rust_scan");
    for (example, text) in EXAMPLES {
        scans.bench_function(BenchmarkId::new("jsonschemars", example), |b| {
            b.iter(|| scan(black_box(text)));
        });
    }
    scans.finish();
    criterion.final_summary();
}
