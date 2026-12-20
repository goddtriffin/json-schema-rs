//! The reverse codegen page's schemas are what `#[derive(ToJsonSchema)]` writes: each example in
//! `reverse/` is compiled here with the real derive, and its schema file must match the derive's
//! output in every dialect. `JSON_SCHEMA_RS_WEBSITE_EXAMPLES_UPDATE=1`
//! (`make update_reverse_examples`) rewrites the files instead. The playground's core, which reads
//! the same examples as text on the page, must give the same schemas.
//!
//! The `collections` example needs the `chrono` and `uuid` features; builds without them skip it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenError, ReverseCodeGenSettings, Schema, SchemaGenerator,
    ToJsonSchema, ValidateError, validate,
};
use json_schema_rs_playground::reverse::{
    self, ReverseDialect, ReverseOutcome, ReverseRequest, ReverseSettings,
};
use json_schema_rs_website::reverse::{DIALECTS, EXAMPLES, GENERATED_BY, Generated, SchemaFile};
use serde::de::DeserializeOwned;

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

/// Each tested example's slug and whether its instance deserializes into the example's root
/// type, as serde reads it.
fn instances_deserialize() -> Vec<(&'static str, bool)> {
    let examples: Vec<(&'static str, bool)> = vec![
        ("basic", deserializes::<basic::ServerConfig>("basic")),
        ("enums", deserializes::<enums::Drawing>("enums")),
        ("optional", deserializes::<optional::UserPatch>("optional")),
        ("nested", deserializes::<nested::Folder>("nested")),
        (
            "validation",
            deserializes::<validation::SignUp>("validation"),
        ),
    ];
    #[cfg(all(feature = "chrono", feature = "uuid"))]
    let examples: Vec<(&'static str, bool)> = {
        let mut examples: Vec<(&'static str, bool)> = examples;
        examples.push((
            "collections",
            deserializes::<collections::Order>("collections"),
        ));
        examples
    };
    examples
}

fn instance(slug: &str) -> &'static str {
    EXAMPLES
        .iter()
        .find(|example| example.slug == slug)
        .map(|example| example.instance)
        .expect("the example is on the page")
}

fn deserializes<T: DeserializeOwned>(slug: &str) -> bool {
    serde_json::from_str::<T>(instance(slug)).is_ok()
}

#[test]
fn every_instance_deserializes_into_its_example() {
    let actual: Vec<(&str, bool)> = instances_deserialize();
    let expected: Vec<(&str, bool)> = actual.iter().map(|(slug, _)| (*slug, true)).collect();
    assert_eq!(expected, actual);
}

#[test]
fn every_instance_validates_against_each_dialects_schema() {
    let mut expected: Vec<(String, Result<(), String>)> = Vec::new();
    let mut actual: Vec<(String, Result<(), String>)> = Vec::new();
    for example in &EXAMPLES {
        let file: SchemaFile =
            serde_json::from_str(example.schemas).expect("parses the schema file");
        let value: serde_json::Value =
            serde_json::from_str(example.instance).expect("parses the instance");
        for (dialect, generated) in &file.dialects {
            // The validator reads JSON Schema documents, not OpenAPI ones (the page hides its
            // link for those).
            if dialect.starts_with("OpenAPI") {
                continue;
            }
            let Generated::Schema(schema) = generated else {
                continue;
            };
            let schema: Schema =
                Schema::try_from(schema.to_string().as_str()).expect("parses the schema");
            let label: String = format!("{} {dialect}", example.slug);
            let result: Result<(), String> =
                validate(&schema, &value).map_err(|error: ValidateError| format!("{error:?}"));
            expected.push((label.clone(), Ok(())));
            actual.push((label, result));
        }
    }
    assert_eq!(expected, actual);
}

/// What the playground's core (the page's live reader) generates from one example's source in
/// one dialect: its schema, or its problems' messages.
fn read_by_the_playground(source: &str, dialect: ReverseDialect) -> Generated {
    let request: ReverseRequest = ReverseRequest {
        source: source.to_string(),
        root: None,
        settings: ReverseSettings {
            dialect,
            ..ReverseSettings::default()
        },
    };
    match reverse::generate(&request).outcome {
        ReverseOutcome::Schema { json, .. } => {
            Generated::Schema(serde_json::from_str(&json).expect("the core prints JSON"))
        }
        ReverseOutcome::Problems { problems } => Generated::Errors(
            problems
                .into_iter()
                .map(|problem| problem.message)
                .collect(),
        ),
        ReverseOutcome::Empty => Generated::Errors(vec!["empty".to_string()]),
    }
}

#[test]
fn the_playground_reads_every_example_to_its_committed_schemas() {
    // Every example, the `collections` one too: the reader knows chrono's and uuid's types by
    // name, so it needs neither feature. A dialect the derive cannot write reports problems.
    let mut expected: Vec<(String, Generated)> = Vec::new();
    let mut actual: Vec<(String, Generated)> = Vec::new();
    for example in &EXAMPLES {
        let file: SchemaFile =
            serde_json::from_str(example.schemas).expect("parses the schema file");
        for dialect in ReverseDialect::ALL {
            let label: String = dialect.target().to_string();
            let read: Generated = read_by_the_playground(example.source, dialect);
            let committed: Generated = match file.dialects.get(&label) {
                Some(Generated::Schema(schema)) => Generated::Schema(schema.clone()),
                // The committed errors are the derive's wording; the core's differ, so only
                // their presence is compared.
                Some(Generated::Errors(_)) => match &read {
                    Generated::Errors(messages) => Generated::Errors(messages.clone()),
                    Generated::Schema(_) => Generated::Errors(vec!["errors".to_string()]),
                },
                None => panic!("reverse/{}.json has no {label}", example.slug),
            };
            expected.push((format!("{} {label}", example.slug), committed));
            actual.push((format!("{} {label}", example.slug), read));
        }
    }
    assert_eq!(expected, actual);
}
