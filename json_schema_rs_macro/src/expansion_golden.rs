//! The derive's expansion of every `#[derive(ToJsonSchema)]` item in the repository's tests,
//! the reverse codegen page's examples and the reverse bench's models, pinned byte for byte.
//!
//! `expansion_golden` expands each item (or renders its error) and compares one row per item,
//! `file<TAB>type<TAB>length<TAB>FNV-1a 64 hash` of the expansion's text, with
//! `tests/fixtures/expansion_golden.tsv`; `UPDATE=1` rewrites that file instead. A refactor of
//! the derive that changes no expansion leaves it untouched.
//!
//! `expansion_time` (ignored; run it from a release build, as `scripts/reverse_ab.sh` does)
//! times expanding the same items and prints each round's nanoseconds.

use crate::derive::expand_to_json_schema;
use std::fmt::Write as _;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::Instant;
use syn::punctuated::Punctuated;
use syn::visit::Visit;
use syn::{Attribute, DeriveInput, ItemEnum, ItemStruct, ItemUnion, Path as SynPath, Token};

/// The files and directories (every `.rs` directly inside) the corpus is read from, relative to
/// the repository root.
const SOURCES: [&str; 5] = [
    "json_schema_rs_macro/tests",
    "json_schema_rs/tests",
    "jsonschemars/tests/cli.rs",
    "json_schema_rs_website/reverse",
    "json_schema_rs_benchmark/benches/reverse_derive/models.rs",
];

/// The golden file, relative to this crate.
const GOLDEN: &str = "tests/fixtures/expansion_golden.tsv";

/// How many times `expansion_time` expands the corpus.
const ROUNDS: usize = 15;

/// The repository root (this crate's parent).
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crate sits in the repository")
        .to_path_buf()
}

/// Every corpus file, relative to the repository root, sorted.
fn corpus_files() -> Vec<String> {
    let root: PathBuf = repo_root();
    let mut files: Vec<String> = Vec::new();
    for source in SOURCES {
        let path: PathBuf = root.join(source);
        if path.is_dir() {
            let mut inside: Vec<String> = std::fs::read_dir(&path)
                .expect("corpus directory")
                .map(|entry| entry.expect("corpus entry").file_name())
                .filter_map(|name| name.to_str().map(str::to_owned))
                .filter(|name: &String| {
                    Path::new(name)
                        .extension()
                        .is_some_and(|extension| extension == "rs")
                })
                .map(|name: String| format!("{source}/{name}"))
                .collect();
            inside.sort();
            files.extend(inside);
        } else {
            files.push(source.to_owned());
        }
    }
    files
}

/// Whether `attrs` derive `ToJsonSchema`.
fn derives_to_json_schema(attrs: &[Attribute]) -> bool {
    attrs
        .iter()
        .filter(|attr: &&Attribute| attr.path().is_ident("derive"))
        .filter_map(|attr: &Attribute| {
            attr.parse_args_with(Punctuated::<SynPath, Token![,]>::parse_terminated)
                .ok()
        })
        .any(|paths: Punctuated<SynPath, Token![,]>| {
            paths.iter().any(|path: &SynPath| {
                path.segments
                    .last()
                    .is_some_and(|segment| segment.ident == "ToJsonSchema")
            })
        })
}

/// The derive inputs of one file, in source order (items in modules and function bodies too).
#[derive(Default)]
struct Collector {
    inputs: Vec<DeriveInput>,
}

impl Visit<'_> for Collector {
    fn visit_item_struct(&mut self, item: &ItemStruct) {
        if derives_to_json_schema(&item.attrs) {
            self.inputs.push(DeriveInput::from(item.clone()));
        }
    }

    fn visit_item_enum(&mut self, item: &ItemEnum) {
        if derives_to_json_schema(&item.attrs) {
            self.inputs.push(DeriveInput::from(item.clone()));
        }
    }

    fn visit_item_union(&mut self, item: &ItemUnion) {
        if derives_to_json_schema(&item.attrs) {
            self.inputs.push(DeriveInput::from(item.clone()));
        }
    }
}

/// Every derive input of the corpus, with its file.
fn corpus() -> Vec<(String, DeriveInput)> {
    let root: PathBuf = repo_root();
    let mut items: Vec<(String, DeriveInput)> = Vec::new();
    for file in corpus_files() {
        let text: String = std::fs::read_to_string(root.join(&file)).expect("corpus file");
        let parsed: syn::File = syn::parse_file(&text).expect("corpus file parses");
        let mut collector: Collector = Collector::default();
        collector.visit_file(&parsed);
        items.extend(
            collector
                .inputs
                .into_iter()
                .map(|input: DeriveInput| (file.clone(), input)),
        );
    }
    items
}

/// The derive's output for `input`: its tokens, or its errors as `compile_error!` tokens.
fn expansion(input: &DeriveInput) -> String {
    expand_to_json_schema(input)
        .unwrap_or_else(|error: syn::Error| error.to_compile_error())
        .to_string()
}

/// FNV-1a, 64 bits: a stable hash of the expansion text.
fn fnv1a(text: &str) -> u64 {
    text.bytes()
        .fold(0xcbf2_9ce4_8422_2325, |hash: u64, byte: u8| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        })
}

#[test]
fn expansion_golden() {
    let mut actual: String = String::from("file\ttype\tlength\tfnv1a64\n");
    for (file, input) in corpus() {
        let name: String = input.ident.to_string();
        let text: String = expansion(&input);
        writeln!(
            actual,
            "{file}\t{name}\t{}\t{:016x}",
            text.len(),
            fnv1a(&text)
        )
        .expect("write to a String");
    }
    let golden: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join(GOLDEN);
    if std::env::var_os("UPDATE").is_some_and(|value| value == "1") {
        std::fs::write(&golden, &actual).expect("write the golden file");
        return;
    }
    let expected: String = std::fs::read_to_string(&golden).expect("the golden file");
    assert_eq!(expected, actual);
}

#[test]
#[ignore = "a timing, not a check: run from a release build (scripts/reverse_ab.sh)"]
fn expansion_time() {
    let items: Vec<DeriveInput> = corpus()
        .into_iter()
        .map(|(_, input): (String, DeriveInput)| input)
        .collect();
    let mut rounds: Vec<u128> = Vec::with_capacity(ROUNDS);
    for _ in 0..ROUNDS {
        let inputs: Vec<DeriveInput> = items.clone();
        let start: Instant = Instant::now();
        for input in inputs {
            black_box(expand_to_json_schema(black_box(&input)).is_ok());
        }
        rounds.push(start.elapsed().as_nanos());
    }
    let line: String = rounds
        .iter()
        .map(u128::to_string)
        .collect::<Vec<String>>()
        .join(" ");
    println!("expansion_time_ns {} items {line}", items.len());
}
