//! Scanning the reverse codegen page's examples (`json_schema_rs_website/reverse/*.rs`), as the
//! playground does on every keystroke: `cargo bench -p json-schema-rs-reverse-core --features
//! source`.

use criterion::{Criterion, criterion_group, criterion_main};
use json_schema_rs_reverse_core::source::{SourceFile, scan};
use proc_macro2::TokenStream;
use std::hint::black_box;
use std::path::{Path, PathBuf};

/// The examples, by name, read from the website's directory.
fn examples() -> Vec<(String, String)> {
    let directory: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("json_schema_rs_website")
        .join("reverse");
    let mut examples: Vec<(String, String)> = std::fs::read_dir(&directory)
        .expect("the website's reverse examples")
        .map(|entry| entry.expect("an example").path())
        .filter(|path: &PathBuf| path.extension().is_some_and(|extension| extension == "rs"))
        .map(|path: PathBuf| {
            let name: String = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .expect("a UTF-8 name")
                .to_owned();
            let text: String = std::fs::read_to_string(&path).expect("an example's text");
            (name, text)
        })
        .collect();
    examples.sort();
    examples
}

fn scan_examples(c: &mut Criterion) {
    let mut group = c.benchmark_group("scan");
    for (name, text) in examples() {
        group.bench_function(name, |b| {
            b.iter(|| {
                let file: SourceFile = scan(black_box(&text));
                black_box(file.items.len())
            });
        });
    }
    group.finish();
    // The floor: lexing alone, which every scan does first.
    let mut group = c.benchmark_group("lex");
    for (name, text) in examples() {
        group.bench_function(name, |b| {
            b.iter(|| {
                proc_macro2::extra::invalidate_current_thread_spans();
                let stream: TokenStream = black_box(&text).parse().expect("the example lexes");
                black_box(stream.is_empty())
            });
        });
    }
    group.finish();
}

criterion_group!(benches, scan_examples);
criterion_main!(benches);
