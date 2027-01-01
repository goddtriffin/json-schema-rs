//! The reverse codegen playground's data: Rust examples and the schemas `#[derive(ToJsonSchema)]`
//! writes for them, in every target dialect. The page reads the Rust as text with the playground's
//! core (`json_schema_rs_playground::reverse`), on every keystroke; the committed schemas are what
//! the core must give for each unedited example.
//!
//! Each example is a Rust file in `reverse/`, its schemas are in the JSON file of the same name,
//! and a valid instance of it is in `<name>.instance.json`, all read when the server is compiled.
//! `tests/reverse_examples.rs` compiles every example with the real derive and fails when a
//! schema file no longer matches what it generates, when the playground's core reads the example
//! to anything else, or when the instance does not deserialize into the example's type or validate
//! against each dialect's schema;
//! `make update_reverse_examples` rewrites the schema files.

use std::collections::BTreeMap;

use json_schema_rs::TargetDialect;
use json_schema_rs_playground::html;
use json_schema_rs_playground::reverse::{
    self, ReverseDialect, ReverseOutcome, ReverseReport, ReverseRequest,
};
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
        blurb: "A unit-only enum is a string enum; serde's external (default), internal and \
                adjacent tagging become one schema per variant.",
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
pub const DIALECTS: [TargetDialect; 12] = [
    TargetDialect::Draft202012,
    TargetDialect::Draft201909,
    TargetDialect::Draft07,
    TargetDialect::Draft06,
    TargetDialect::Draft05,
    TargetDialect::Draft04,
    TargetDialect::Draft03,
    TargetDialect::Draft02,
    TargetDialect::Draft01,
    TargetDialect::Draft00,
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

/// The page's first paint: the first example, generated by the playground's core natively (the
/// page's worker runs the same core as wasm for every later change). Every example's source and
/// instance ride on the picker's options, so picking one loads it without a request.
#[derive(Debug, Clone, Serialize)]
pub struct ReversePage {
    examples: Vec<ExampleView>,
    dialects: Vec<DialectView>,
    roots: Vec<RootView>,
    /// Whether the Root menu shows: there is more than one type to choose.
    choose_root: bool,
    /// The editor's text and its line numbers (plain text; the template escapes them).
    source: String,
    source_lines: String,
    output: String,
    summary: String,
    status: &'static str,
    timing: String,
    validates: bool,
}

#[derive(Debug, Clone, Serialize)]
struct ExampleView {
    slug: &'static str,
    title: &'static str,
    blurb: &'static str,
    selected: bool,
    source: &'static str,
    /// The instance "Open in the validator" checks while the example is unedited.
    instance: &'static str,
}

#[derive(Debug, Clone, Serialize)]
struct DialectView {
    value: &'static str,
    label: &'static str,
    selected: bool,
}

#[derive(Debug, Clone, Serialize)]
struct RootView {
    name: String,
    selected: bool,
}

impl ReversePage {
    /// The page's data, the first example generated in the default dialect.
    #[must_use]
    pub fn new() -> Self {
        let first: &Example = &EXAMPLES[0];
        let request: ReverseRequest = ReverseRequest {
            source: first.source.to_string(),
            ..ReverseRequest::default()
        };
        let report: ReverseReport = reverse::generate(&request);
        let chosen: Option<&str> = match &report.outcome {
            ReverseOutcome::Schema { root, .. } => Some(root.as_str()),
            _ => None,
        };
        Self {
            examples: EXAMPLES
                .iter()
                .enumerate()
                .map(|(index, example): (usize, &Example)| ExampleView {
                    slug: example.slug,
                    title: example.title,
                    blurb: example.blurb,
                    selected: index == 0,
                    source: example.source,
                    instance: example.instance,
                })
                .collect(),
            dialects: ReverseDialect::ALL
                .iter()
                .map(|dialect: &ReverseDialect| DialectView {
                    value: dialect.value(),
                    label: dialect.label(),
                    selected: *dialect == request.settings.dialect,
                })
                .collect(),
            roots: report
                .roots
                .iter()
                .map(|name: &String| RootView {
                    name: name.clone(),
                    selected: Some(name.as_str()) == chosen,
                })
                .collect(),
            choose_root: report.roots.len() > 1,
            source_lines: crate::line_numbers(&request.source),
            source: request.source.clone(),
            output: html::render_reverse(&report, None),
            summary: html::reverse_summary(&report),
            status: html::reverse_status(&report),
            timing: html::reverse_timing(&report),
            validates: chosen.is_some() && request.settings.dialect.validates(),
        }
    }
}

impl Default for ReversePage {
    fn default() -> Self {
        Self::new()
    }
}
