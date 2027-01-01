//! The reverse codegen playground's core: Rust source in, the JSON Schema
//! `#[derive(ToJsonSchema)]` writes for its root type out, through the library's own
//! [`rust_to_json_schema`].
//!
//! The source is read as text, never compiled: what the library cannot read without compiling (a
//! macro, a type from another crate, a hand-written impl) is a [`ReverseProblem`] that says what
//! and why, with the exact span it covers, so the page can mark it in the editor.

use json_schema_rs::{
    FromRust, FromRustError, FromRustOptions, GeneratedSchema, ReverseCodeGenSettings,
    RootCandidate, RustSource, SourceDiagnostic, SourceSpan, TargetDialect, rust_to_json_schema,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Position, clock, locate};
use json_schema_rs::diagnostics::HasDiagnostic;

/// The name the download is saved under.
pub const SCHEMA_FILE: &str = "schema.json";

/// The target dialects the page offers, by the value its selector sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ReverseDialect {
    #[default]
    #[serde(rename = "2020-12")]
    Draft202012,
    #[serde(rename = "2019-09")]
    Draft201909,
    #[serde(rename = "draft-07")]
    Draft07,
    #[serde(rename = "draft-06")]
    Draft06,
    #[serde(rename = "draft-05")]
    Draft05,
    #[serde(rename = "draft-04")]
    Draft04,
    #[serde(rename = "draft-03")]
    Draft03,
    #[serde(rename = "draft-02")]
    Draft02,
    #[serde(rename = "draft-01")]
    Draft01,
    #[serde(rename = "draft-00")]
    Draft00,
    #[serde(rename = "openapi-3.1")]
    OpenApi31,
    #[serde(rename = "openapi-3.0")]
    OpenApi30,
}

impl ReverseDialect {
    /// Every dialect, in selector order; the first is the library's default.
    pub const ALL: [Self; 12] = [
        Self::Draft202012,
        Self::Draft201909,
        Self::Draft07,
        Self::Draft06,
        Self::Draft05,
        Self::Draft04,
        Self::Draft03,
        Self::Draft02,
        Self::Draft01,
        Self::Draft00,
        Self::OpenApi31,
        Self::OpenApi30,
    ];

    /// The library's dialect.
    #[must_use]
    pub const fn target(self) -> TargetDialect {
        match self {
            Self::Draft202012 => TargetDialect::Draft202012,
            Self::Draft201909 => TargetDialect::Draft201909,
            Self::Draft07 => TargetDialect::Draft07,
            Self::Draft06 => TargetDialect::Draft06,
            Self::Draft05 => TargetDialect::Draft05,
            Self::Draft04 => TargetDialect::Draft04,
            Self::Draft03 => TargetDialect::Draft03,
            Self::Draft02 => TargetDialect::Draft02,
            Self::Draft01 => TargetDialect::Draft01,
            Self::Draft00 => TargetDialect::Draft00,
            Self::OpenApi31 => TargetDialect::OpenApi31,
            Self::OpenApi30 => TargetDialect::OpenApi30,
        }
    }

    /// The value the page's selector sends.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Draft202012 => "2020-12",
            Self::Draft201909 => "2019-09",
            Self::Draft07 => "draft-07",
            Self::Draft06 => "draft-06",
            Self::Draft05 => "draft-05",
            Self::Draft04 => "draft-04",
            Self::Draft03 => "draft-03",
            Self::Draft02 => "draft-02",
            Self::Draft01 => "draft-01",
            Self::Draft00 => "draft-00",
            Self::OpenApi31 => "openapi-3.1",
            Self::OpenApi30 => "openapi-3.0",
        }
    }

    /// The selector's label; a draft's is the validator's ([`crate::Dialect::label`]).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Draft202012 => "2020-12",
            Self::Draft201909 => "2019-09",
            Self::Draft07 => "Draft 7",
            Self::Draft06 => "Draft 6",
            Self::Draft05 => "Draft 5",
            Self::Draft04 => "Draft 4",
            Self::Draft03 => "Draft 3",
            Self::Draft02 => "Draft 2",
            Self::Draft01 => "Draft 1",
            Self::Draft00 => "Draft 0",
            Self::OpenApi31 => "OpenAPI 3.1",
            Self::OpenApi30 => "OpenAPI 3.0",
        }
    }

    /// Whether the output is a JSON Schema the validator can check instances against (an
    /// `OpenAPI` Schema Object is not one on its own).
    #[must_use]
    pub const fn validates(self) -> bool {
        !matches!(self, Self::OpenApi31 | Self::OpenApi30)
    }
}

/// The settings the page offers; every other setting keeps the library's default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReverseSettings {
    /// The dialect to write.
    pub dialect: ReverseDialect,
    /// Write each named type where it is used instead of in the definitions.
    pub inline_subschemas: bool,
}

impl ReverseSettings {
    #[must_use]
    pub fn library(self) -> ReverseCodeGenSettings {
        ReverseCodeGenSettings::builder()
            .dialect(self.dialect.target())
            .inline_subschemas(self.inline_subschemas)
            .build()
    }
}

/// Everything one generation reads.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReverseRequest {
    /// The Rust source: one file's text.
    pub source: String,
    /// The root type the visitor chose; `None` takes the file's `type Root = ...;`, else its
    /// first derived type without generic parameters.
    pub root: Option<String>,
    pub settings: ReverseSettings,
}

impl ReverseRequest {
    /// The request a boot describes, when it is one for the reverse playground.
    ///
    /// # Errors
    ///
    /// When the boot's fields are not a request's (fields it lacks get their defaults).
    pub fn from_boot(boot: &Value) -> Result<Self, serde_json::Error> {
        Self::deserialize(boot)
    }
}

/// One thing that kept the schema from being generated, or a warning beside it: what and why, how to fix it, and the
/// span of the source it covers, when it covers one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReverseProblem {
    /// Its diagnostic's permanent code (`JSRS05022`) and name (`schema-function`).
    pub code: String,
    pub name: String,
    pub message: String,
    pub help: Option<String>,
    /// Where the span starts (1-based line, UTF-16 column, as the editor counts).
    pub at: Option<Position>,
    /// Where it ends (exclusive).
    pub end: Option<Position>,
}

/// What a generation gave.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReverseOutcome {
    /// No source to read.
    Empty,
    Schema {
        /// The schema, pretty-printed as the committed example files are.
        json: String,
        /// The root type, as written.
        root: String,
    },
    /// Why no schema was generated.
    Problems { problems: Vec<ReverseProblem> },
}

/// The result of [`generate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReverseReport {
    pub outcome: ReverseOutcome,
    /// What the schema may lack although it was generated.
    pub warnings: Vec<ReverseProblem>,
    /// The types that can be the root (derived, without generic parameters), in source order;
    /// empty when the source could not be read.
    pub roots: Vec<String>,
    /// Reading the source and generating, in milliseconds.
    pub generate_ms: f64,
}

/// Generates the schema of `request`'s root type.
#[must_use]
pub fn generate(request: &ReverseRequest) -> ReverseReport {
    let started: clock::Instant = clock::Instant::now();
    let mut report: ReverseReport = report(request);
    report.generate_ms = started.elapsed_ms();
    report
}

fn run(request: &ReverseRequest, root: Option<&str>) -> Result<FromRust, FromRustError> {
    let options: FromRustOptions<'_> = FromRustOptions {
        root,
        settings: request.settings.library(),
    };
    rust_to_json_schema(&RustSource::new(&request.source), &options)
}

/// The report of `request`, not timed yet.
fn report(request: &ReverseRequest) -> ReverseReport {
    if request.source.trim().is_empty() {
        return ReverseReport {
            outcome: ReverseOutcome::Empty,
            warnings: Vec::new(),
            roots: Vec::new(),
            generate_ms: 0.0,
        };
    }
    let mut result: Result<FromRust, FromRustError> = run(request, request.root.as_deref());
    // A chosen root the visitor has since renamed or deleted: the file's own root instead, so an
    // edit never strands the page on a type that is gone.
    if let (Err(error), Some(chosen)) = (&result, &request.root)
        && !error
            .roots
            .iter()
            .any(|candidate: &RootCandidate| &candidate.name == chosen)
        && let Ok(fallback) = run(request, None)
    {
        result = Ok(fallback);
    }
    match result {
        Err(error) => {
            let shown: Vec<SourceDiagnostic> = error.shown().cloned().collect();
            ReverseReport {
                outcome: ReverseOutcome::Problems {
                    problems: spanned(&request.source, shown),
                },
                warnings: spanned(&request.source, error.warnings),
                roots: Vec::new(),
                generate_ms: 0.0,
            }
        }
        Ok(from_rust) => {
            let roots: Vec<String> = from_rust
                .roots
                .iter()
                .filter(|candidate: &&RootCandidate| !candidate.generic)
                .map(|candidate: &RootCandidate| candidate.name.clone())
                .collect();
            let warnings: Vec<ReverseProblem> =
                spanned(&request.source, from_rust.warnings.clone());
            let outcome: ReverseOutcome = written(&request.source, from_rust);
            ReverseReport {
                outcome,
                warnings,
                roots,
                generate_ms: 0.0,
            }
        }
    }
}

/// The schema of `from_rust`, or the generator's errors as the library words them.
pub(crate) fn written(source: &str, from_rust: FromRust) -> ReverseOutcome {
    let root: String = from_rust.root.clone();
    match from_rust.into_schema() {
        Ok(schema) => ReverseOutcome::Schema {
            json: serde_json::to_string_pretty(&GeneratedSchema::to_value(&schema))
                .unwrap_or_default(),
            root,
        },
        Err(error) => ReverseOutcome::Problems {
            problems: spanned(source, error.diagnostics),
        },
    }
}

/// The diagnostics as the page shows them: each span in the editor's units (1-based lines, UTF-16
/// columns).
fn spanned(source: &str, diagnostics: Vec<SourceDiagnostic>) -> Vec<ReverseProblem> {
    let offsets: Vec<usize> = diagnostics
        .iter()
        .filter_map(|diagnostic: &SourceDiagnostic| diagnostic.span.as_ref())
        .flat_map(|span: &SourceSpan| [span.bytes.start, span.bytes.end])
        .collect();
    let mut positions: std::vec::IntoIter<Position> =
        locate::positions_of_offsets(source, &offsets).into_iter();
    diagnostics
        .into_iter()
        .map(|diagnostic: SourceDiagnostic| {
            // Two positions per span, in the order the offsets were taken.
            let mut next = || diagnostic.span.as_ref().and_then(|_| positions.next());
            let (at, end): (Option<Position>, Option<Position>) = (next(), next());
            ReverseProblem {
                code: diagnostic.diagnostic().code.to_string(),
                name: diagnostic.diagnostic().name.to_string(),
                message: diagnostic.message,
                help: diagnostic.help,
                at,
                end,
            }
        })
        .collect()
}
