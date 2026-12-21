//! In-process criterion timing of reverse codegen through `#[derive(ToJsonSchema)]`: the reverse
//! codegen page's six examples and four stress models (`models.rs`), each in three dialects.
//!
//! Ids follow the cross-tool harness (group `reverse_codegen`, function `jsonschemars`, parameter
//! `<model>/<dialect>`), so the `compare` bin reports a base/head pair (`scripts/reverse_ab.sh`,
//! `make benchmark_reverse`). The timed work is `SchemaGenerator::into_root_schema_for`; the
//! settings are built outside it.

use criterion::{BatchSize, BenchmarkGroup, BenchmarkId, Criterion, measurement::WallTime};
use json_schema_rs::{
    GeneratedSchemaResult, ReverseCodeGenSettings, SchemaGenerator, TargetDialect, ToJsonSchema,
};
use std::hint::black_box;
use std::time::Duration;

#[expect(dead_code, reason = "the models' types are only described, never read")]
mod models;

#[expect(
    dead_code,
    reason = "the example's types are only described, never read"
)]
mod basic {
    include!("../../../json_schema_rs_website/reverse/basic.rs");
}
#[expect(
    dead_code,
    reason = "the example's types are only described, never read"
)]
mod collections {
    include!("../../../json_schema_rs_website/reverse/collections.rs");
}
#[expect(
    dead_code,
    reason = "the example's types are only described, never read"
)]
mod enums {
    include!("../../../json_schema_rs_website/reverse/enums.rs");
}
#[expect(
    dead_code,
    reason = "the example's types are only described, never read"
)]
mod nested {
    include!("../../../json_schema_rs_website/reverse/nested.rs");
}
#[expect(
    dead_code,
    reason = "the example's types are only described, never read"
)]
mod optional {
    include!("../../../json_schema_rs_website/reverse/optional.rs");
}
#[expect(
    dead_code,
    reason = "the example's types are only described, never read"
)]
mod validation {
    include!("../../../json_schema_rs_website/reverse/validation.rs");
}

/// The dialects each model is generated in, by id.
const DIALECTS: [(&str, TargetDialect); 3] = [
    ("2020-12", TargetDialect::Draft202012),
    ("draft-04", TargetDialect::Draft04),
    ("openapi-3.0", TargetDialect::OpenApi30),
];

/// Register one model's cells, one per dialect. Each dialect's schema must generate.
fn bench_model<T: ToJsonSchema>(group: &mut BenchmarkGroup<'_, WallTime>, model: &str) {
    for (dialect_id, dialect) in DIALECTS {
        let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
            dialect: Some(dialect),
            ..ReverseCodeGenSettings::default()
        };
        let generated: GeneratedSchemaResult =
            SchemaGenerator::new(settings.clone()).into_root_schema_for::<T>();
        assert!(
            generated.is_ok(),
            "{model}/{dialect_id}: the schema does not generate: {generated:?}"
        );
        group.bench_function(
            BenchmarkId::new("jsonschemars", format!("{model}/{dialect_id}")),
            |b| {
                b.iter_batched(
                    || settings.clone(),
                    |settings: ReverseCodeGenSettings| {
                        SchemaGenerator::new(black_box(settings)).into_root_schema_for::<T>()
                    },
                    BatchSize::SmallInput,
                );
            },
        );
    }
}

fn main() {
    let mut criterion: Criterion = Criterion::default()
        .sample_size(20)
        .warm_up_time(Duration::from_millis(500))
        .measurement_time(Duration::from_secs(2))
        .configure_from_args();
    let mut group: BenchmarkGroup<'_, WallTime> = criterion.benchmark_group("reverse_codegen");
    bench_model::<basic::ServerConfig>(&mut group, "reverse/basic");
    bench_model::<collections::Order>(&mut group, "reverse/collections");
    bench_model::<enums::Drawing>(&mut group, "reverse/enums");
    bench_model::<nested::Folder>(&mut group, "reverse/nested");
    bench_model::<optional::UserPatch>(&mut group, "reverse/optional");
    bench_model::<validation::SignUp>(&mut group, "reverse/validation");
    bench_model::<models::Wide>(&mut group, "stress/wide");
    bench_model::<models::FlattenChain>(&mut group, "stress/flatten_chain");
    bench_model::<models::TaggedEnums>(&mut group, "stress/tagged_enums");
    bench_model::<models::Catalog>(&mut group, "stress/generics");
    group.finish();
    criterion.final_summary();
}
