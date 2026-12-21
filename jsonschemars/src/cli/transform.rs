//! `jsonschemars bundle`, `dereference` and `canonicalize`: one schema document made from the
//! schema by `Registry::bundle`, `Registry::dereference` or `Registry::canonicalize` (DESIGN.md,
//! *Bundling*, *Dereferencing* and *Canonicalisation*). Documents are read and retrieved as
//! `validate` reads them (DESIGN.md, *CLI `validate`*).
//!
//! Exit codes: `0` the result was written; `1` it could not be written; `2` there is no result
//! (a document unreadable or unparseable, an unusable retrieval option, an unusable schema, or a
//! failed transform).

use super::CliFailure;
use super::documents::{Document, no_verdict, read_documents, registry_builder, schema_problems};
use super::retrieval::{CliRetriever, RefRetrieval};
use super::stderr::Problem;
use super::stdout::write_stdout;
use json_schema_rs::diagnostics;
use json_schema_rs::{JsonSchemaSettings, Registry};
use std::path::{Path, PathBuf};

/// What to make of the schema.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Transform {
    /// [`Registry::bundle`].
    Bundle,
    /// [`Registry::dereference`].
    Dereference,
    /// [`Registry::canonicalize`].
    Canonicalize,
}

impl Transform {
    fn noun(self) -> &'static str {
        match self {
            Transform::Bundle => "bundle",
            Transform::Dereference => "dereferenced schema",
            Transform::Canonicalize => "canonical schema",
        }
    }
}

pub(crate) fn run_transform(
    transform: Transform,
    schema_path: &Path,
    resource_paths: &[PathBuf],
    output: Option<&Path>,
    schema_settings: &JsonSchemaSettings,
    retrieval: &RefRetrieval,
) -> Result<(), CliFailure> {
    let (schema, resources): (Option<Document>, Vec<Document>) =
        read_documents(Some(schema_path), resource_paths, schema_settings)?;
    let schema: Document = schema.expect("a schema path reads a schema or fails");
    let retriever: CliRetriever = CliRetriever::new(retrieval).map_err(no_verdict)?;
    let registry: Registry<'_> = registry_builder(
        schema.uri.as_deref(),
        &resources,
        retriever,
        schema_settings,
    )
    .build(&schema.schema)
    .map_err(|errors| schema_problems(errors.iter()))?;
    let noun: &str = transform.noun();
    let result: serde_json::Value = match transform {
        Transform::Bundle => registry.bundle().map_err(serialize_failed),
        Transform::Dereference => registry.dereference().map_err(|e| Problem::of(&e)),
        Transform::Canonicalize => registry.canonicalize().map_err(serialize_failed),
    }
    .map_err(|problem: Problem| {
        no_verdict(Problem::new(
            problem.diagnostic,
            format!("failed to build the {noun}: {}", problem.message),
        ))
    })?;
    let mut json: String = serde_json::to_string_pretty(&result).map_err(|e| {
        no_verdict(Problem::new(
            diagnostics::SCHEMA_SERIALIZE_FAILED,
            format!("failed to serialize the {noun}: {e}"),
        ))
    })?;
    json.push('\n');
    if let Some(path) = output {
        std::fs::write(path, json).map_err(|e| {
            CliFailure::new(
                diagnostics::WRITE_FAILED,
                format!("failed to write {}: {e}", path.display()),
            )
        })
    } else {
        write_stdout(&json).map_err(|e| {
            CliFailure::new(
                diagnostics::WRITE_FAILED,
                format!("failed to write the {noun} to stdout: {e}"),
            )
        })
    }
}

/// A schema `serde_json` could not turn into JSON.
#[expect(
    clippy::needless_pass_by_value,
    reason = "a `map_err` function takes the error by value"
)]
fn serialize_failed(error: serde_json::Error) -> Problem {
    Problem::new(diagnostics::SCHEMA_SERIALIZE_FAILED, error.to_string())
}
