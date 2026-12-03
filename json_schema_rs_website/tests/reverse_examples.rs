//! The reverse codegen page's schemas are what `#[derive(ToJsonSchema)]` writes: each example in
//! `reverse/` is compiled here with the real derive, and its schema file must match the derive's
//! output in every dialect. `JSON_SCHEMA_RS_WEBSITE_EXAMPLES_UPDATE=1`
//! (`make update_reverse_examples`) rewrites the files instead.
//!
//! The `collections` example needs the `chrono` and `uuid` features; builds without them skip it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenError, ReverseCodeGenSettings, SchemaGenerator, ToJsonSchema,
};
use json_schema_rs_website::reverse::{DIALECTS, EXAMPLES, GENERATED_BY, Generated, SchemaFile};

#[expect(
    dead_code,
    reason = "the example's types are only described, never read"
)]
mod basic {
    include!("../reverse/basic.rs");
}
#[expect(
    dead_code,
    reason = "the example's types are only described, never read"
)]
mod enums {
    include!("../reverse/enums.rs");
}
#[expect(
    dead_code,
    reason = "the example's types are only described, never read"
)]
mod optional {
    include!("../reverse/optional.rs");
}
#[expect(
    dead_code,
    reason = "the example's types are only described, never read"
)]
mod nested {
    include!("../reverse/nested.rs");
}
#[expect(
    dead_code,
    reason = "the example's types are only described, never read"
)]
mod validation {
    include!("../reverse/validation.rs");
}
#[cfg(all(feature = "chrono", feature = "uuid"))]
#[expect(
    dead_code,
    reason = "the example's types are only described, never read"
)]
mod collections {
    include!("../reverse/collections.rs");
}

/// Each tested example's slug and its root type's schema file, generated in every dialect.
fn generated() -> Vec<(&'static str, SchemaFile)> {
    let examples: Vec<(&'static str, SchemaFile)> = vec![
        ("basic", schema_file::<basic::ServerConfig>()),
        ("enums", schema_file::<enums::Drawing>()),
        ("optional", schema_file::<optional::UserPatch>()),
        ("nested", schema_file::<nested::Folder>()),
        ("validation", schema_file::<validation::SignUp>()),
    ];
    #[cfg(all(feature = "chrono", feature = "uuid"))]
    let examples: Vec<(&'static str, SchemaFile)> = {
        let mut examples: Vec<(&'static str, SchemaFile)> = examples;
        examples.push(("collections", schema_file::<collections::Order>()));
        examples
    };
    examples
}

fn schema_file<T: ToJsonSchema>() -> SchemaFile {
    let dialects: BTreeMap<String, Generated> = DIALECTS
        .iter()
        .map(|dialect| {
            let settings: ReverseCodeGenSettings = ReverseCodeGenSettings {
                dialect: Some(*dialect),
                ..Default::default()
            };
            let generated: Generated =
                match SchemaGenerator::new(settings).into_root_schema_for::<T>() {
                    Ok(schema) => Generated::Schema(GeneratedSchema::to_value(&schema)),
                    Err(errors) => Generated::Errors(
                        errors.iter().map(ReverseCodeGenError::to_string).collect(),
                    ),
                };
            (dialect.to_string(), generated)
        })
        .collect();
    SchemaFile {
        generated_by: GENERATED_BY.to_string(),
        dialects,
    }
}

fn schema_path(slug: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("reverse")
        .join(format!("{slug}.json"))
}

#[test]
fn committed_schemas_are_what_the_derive_generates() {
    let update: bool = std::env::var_os("JSON_SCHEMA_RS_WEBSITE_EXAMPLES_UPDATE").is_some();
    for (slug, file) in generated() {
        let path: PathBuf = schema_path(slug);
        if update {
            let text: String = serde_json::to_string_pretty(&file).expect("serializes") + "\n";
            std::fs::write(&path, text).expect("writes the schema file");
            continue;
        }
        let committed: SchemaFile =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("reads the schema file"))
                .expect("parses the schema file");
        let expected: SchemaFile = file;
        let actual: SchemaFile = committed;
        assert_eq!(
            expected, actual,
            "reverse/{slug}.json no longer matches the derive: run `make update_reverse_examples`"
        );
    }
}

#[test]
fn every_page_example_is_tested_and_has_its_files() {
    let mut tested: Vec<&str> = generated().into_iter().map(|(slug, _)| slug).collect();
    if !cfg!(all(feature = "chrono", feature = "uuid")) {
        tested.push("collections");
    }
    let expected: Vec<&str> = tested;
    let actual: Vec<&str> = EXAMPLES.iter().map(|example| example.slug).collect();
    assert_eq!(expected, actual);
}
