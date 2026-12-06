//! The reverse codegen page's data: Rust examples and the schemas `#[derive(ToJsonSchema)]`
//! writes for them, in every target dialect.
//!
//! Each example is a Rust file in `reverse/`, its schemas are in the JSON file of the same name,
//! and a valid instance of it is in `<name>.instance.json`, all read when the server is compiled.
//! `tests/reverse_examples.rs` compiles every example with the real derive and fails when a
//! schema file no longer matches what it generates, or when the instance does not deserialize
//! into the example's type or validate against each dialect's schema;
//! `make update_reverse_examples` rewrites the schema files.

use std::collections::BTreeMap;

use json_schema_rs::TargetDialect;
use json_schema_rs_playground::html;
use serde::{Deserialize, Serialize};

/// One example: a Rust file and its generated schemas.
#[derive(Debug, Clone, Copy)]
pub struct Example {
    /// The picker's value and the page's `#fragment` for it.
    pub slug: &'static str,
    /// The picker's label.
    pub title: &'static str,
    /// What the example shows, under the picker.
    pub blurb: &'static str,
    /// The Rust source.
    pub source: &'static str,
    /// The schema file: [`SchemaFile`] as JSON.
    pub schemas: &'static str,
    /// A JSON instance of the example's root type, valid against every dialect's schema: what
    /// "Open in the validator" checks.
    pub instance: &'static str,
}

/// The examples, in picker order; the first is shown first.
pub const EXAMPLES: [Example; 6] = [
    Example {
        slug: "basic",
        title: "A struct with docs",
        blurb: "Doc comments become descriptions, serde's renames become property names, and an \
                Option is an optional property.",
        source: include_str!("../reverse/basic.rs"),
        schemas: include_str!("../reverse/basic.json"),
        instance: include_str!("../reverse/basic.instance.json"),
    },
    Example {
        slug: "enums",
        title: "Enums",
        blurb: "A unit-only enum reads its names as strings or as keys to null, as serde does; \
                serde's external (default), internal and adjacent tagging become one schema per \
                variant.",
        source: include_str!("../reverse/enums.rs"),
        schemas: include_str!("../reverse/enums.json"),
        instance: include_str!("../reverse/enums.instance.json"),
    },
    Example {
        slug: "optional",
        title: "Option, Nullable and defaults",
        blurb: "Option is a key that may be absent, Nullable one that may also be null; serde's \
                default makes a key optional, and json_schema(default) writes its value.",
        source: include_str!("../reverse/optional.rs"),
        schemas: include_str!("../reverse/optional.json"),
        instance: include_str!("../reverse/optional.instance.json"),
    },
    Example {
        slug: "nested",
        title: "Nested and recursive types",
        blurb: "Each named type becomes a definition that the others reference, and a type that \
                holds itself refers to its own definition.",
        source: include_str!("../reverse/nested.rs"),
        schemas: include_str!("../reverse/nested.json"),
        instance: include_str!("../reverse/nested.instance.json"),
    },
    Example {
        slug: "validation",
        title: "Validation attributes",
        blurb: "#[json_schema(...)] adds lengths, patterns, bounds and item rules; types such as \
                Ipv4Addr bring their format.",
        source: include_str!("../reverse/validation.rs"),
        schemas: include_str!("../reverse/validation.json"),
        instance: include_str!("../reverse/validation.instance.json"),
    },
    Example {
        slug: "collections",
        title: "Maps, sets, dates and UUIDs",
        blurb: "Maps, sets and serde_json::Value, and the chrono and uuid types with their \
                formats.",
        source: include_str!("../reverse/collections.rs"),
        schemas: include_str!("../reverse/collections.json"),
        instance: include_str!("../reverse/collections.instance.json"),
    },
];

/// The target dialects, in selector order; the first is the library's default.
pub const DIALECTS: [TargetDialect; 7] = [
    TargetDialect::Draft202012,
    TargetDialect::Draft201909,
    TargetDialect::Draft07,
    TargetDialect::Draft06,
    TargetDialect::Draft04,
    TargetDialect::OpenApi31,
    TargetDialect::OpenApi30,
];

/// An example's schema file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SchemaFile {
    /// The command that writes the file.
    pub generated_by: String,
    /// Each dialect's output, by its label (`TargetDialect`'s `Display`).
    pub dialects: BTreeMap<String, Generated>,
}

/// What the derive generated for one dialect: a schema, or why the dialect cannot express the
/// types.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Generated {
    Schema(serde_json::Value),
    Errors(Vec<String>),
}

/// The command that rewrites the schema files.
pub const GENERATED_BY: &str = "make update_reverse_examples";

/// The page's data: every example in every dialect, already highlighted, so the selectors only
/// show and hide.
#[derive(Debug, Clone, Serialize)]
pub struct ReversePage {
    examples: Vec<ExampleView>,
    dialects: Vec<DialectView>,
}

#[derive(Debug, Clone, Serialize)]
struct ExampleView {
    slug: &'static str,
    title: &'static str,
    blurb: &'static str,
    selected: bool,
    file: String,
    /// The highlighted Rust.
    source: String,
    /// The instance the validator link opens with.
    instance: &'static str,
    outputs: Vec<OutputView>,
}

#[derive(Debug, Clone, Serialize)]
struct DialectView {
    value: String,
    selected: bool,
    /// Whether the validator reads this dialect's schemas (`OpenAPI` ones are not documents it
    /// takes).
    validates: bool,
}

#[derive(Debug, Clone, Serialize)]
struct OutputView {
    dialect: String,
    selected: bool,
    /// The highlighted schema, or empty when there are errors.
    schema: String,
    errors: Vec<String>,
}

impl ReversePage {
    /// The page's data from the committed examples.
    ///
    /// # Panics
    ///
    /// When a schema file is not a [`SchemaFile`] or lacks a dialect; `tests/reverse_examples.rs`
    /// keeps them whole.
    #[must_use]
    pub fn new() -> Self {
        let examples: Vec<ExampleView> = EXAMPLES
            .iter()
            .enumerate()
            .map(|(index, example): (usize, &Example)| {
                let file: SchemaFile = serde_json::from_str(example.schemas)
                    .unwrap_or_else(|error| panic!("reverse/{}.json: {error}", example.slug));
                let outputs: Vec<OutputView> = DIALECTS
                    .iter()
                    .enumerate()
                    .map(|(position, dialect): (usize, &TargetDialect)| {
                        let label: String = dialect.to_string();
                        let generated: &Generated =
                            file.dialects.get(&label).unwrap_or_else(|| {
                                panic!("reverse/{}.json has no {label}", example.slug)
                            });
                        let (schema, errors): (String, Vec<String>) = match generated {
                            Generated::Schema(value) => (
                                html::json(
                                    &serde_json::to_string_pretty(value).unwrap_or_default(),
                                ),
                                Vec::new(),
                            ),
                            Generated::Errors(errors) => (String::new(), errors.clone()),
                        };
                        OutputView {
                            dialect: label,
                            selected: position == 0,
                            schema,
                            errors,
                        }
                    })
                    .collect();
                ExampleView {
                    slug: example.slug,
                    title: example.title,
                    blurb: example.blurb,
                    selected: index == 0,
                    file: format!("{}.rs", example.slug),
                    source: html::rust(example.source.trim_end()),
                    instance: example.instance,
                    outputs,
                }
            })
            .collect();
        let dialects: Vec<DialectView> = DIALECTS
            .iter()
            .enumerate()
            .map(|(position, dialect): (usize, &TargetDialect)| DialectView {
                value: dialect.to_string(),
                selected: position == 0,
                validates: !matches!(dialect, TargetDialect::OpenApi30 | TargetDialect::OpenApi31),
            })
            .collect();
        Self { examples, dialects }
    }
}

impl Default for ReversePage {
    fn default() -> Self {
        Self::new()
    }
}
