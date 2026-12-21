//! Reading the schema documents a subcommand works on: the schema and its `--resource`s, each
//! with the `file:` URI it was read from, and reporting the problems that leave no result.

use super::CliFailure;
use super::retrieval::CliRetriever;
use super::stderr::Problem;
use super::utils::{display_schema_path, print_dialect_warnings, read_schema_from_path};
use json_schema_rs::diagnostics::{self, HasDiagnostic};
use json_schema_rs::{
    InputFormat, JsonSchemaSettings, NullableRef, OperationSchemas, Registry, RegistryBuilder,
    Schema, file_uri,
};
use std::fmt;
use std::path::{Path, PathBuf};

/// Exit code when there is no result (unreadable input, unusable schema).
const EXIT_NO_VERDICT: i32 = 2;

/// A failure that leaves no result: no verdict about a payload, no bundle.
pub(crate) fn no_verdict(problem: Problem) -> CliFailure {
    CliFailure {
        problem,
        exit_code: EXIT_NO_VERDICT,
    }
}

/// A schema document read from the command line, with the `file:` URI it was read from (`None`
/// for stdin).
pub(crate) struct Document {
    pub(crate) schema: Schema,
    pub(crate) uri: Option<String>,
}

/// Reads one schema document, with the `file:` URI of its canonical path as its base URI (none for stdin).
fn read_document(path: &Path, settings: &JsonSchemaSettings) -> Result<Document, Vec<Problem>> {
    let schema: Schema = read_schema_from_path(path, settings)?;
    let uri: Option<String> = if path.as_os_str() == "-" {
        None
    } else {
        let canonical: PathBuf = path.canonicalize().map_err(|e| {
            vec![Problem::new(
                diagnostics::READ_FAILED,
                format!("failed to resolve the schema file path: {e}"),
            )]
        })?;
        Some(file_uri(&canonical).ok_or_else(|| {
            vec![Problem::new(
                diagnostics::READ_FAILED,
                format!(
                    "{} has no file: URI (its path is not UTF-8)",
                    canonical.display()
                ),
            )]
        })?)
    };
    Ok(Document { schema, uri })
}

/// Reads the schema (when one is given) and every resource, reporting every document that cannot
/// be read or parsed (one `error: <path>: <problem>` line each) before failing.
pub(crate) fn read_documents(
    schema_path: Option<&Path>,
    resource_paths: &[PathBuf],
    settings: &JsonSchemaSettings,
) -> Result<(Option<Document>, Vec<Document>), CliFailure> {
    let mut failed: usize = 0;
    let mut report = |path: &Path, problems: &[Problem]| {
        let prefix: String = format!("{}: ", display_schema_path(path));
        for problem in problems {
            problem.write_error(&prefix);
        }
        failed += 1;
    };
    let schema: Option<Document> = schema_path.and_then(|path| {
        read_document(path, settings)
            .map_err(|e| report(path, &e))
            .ok()
    });
    // Resources are JSON Schema, like the documents a `$ref` loads, whatever the schema is read as.
    let mut resource_settings: JsonSchemaSettings = settings.clone();
    resource_settings.input_format = InputFormat::JsonSchema;
    resource_settings.openapi_schema = None;
    resource_settings.openapi_nullable_ref = NullableRef::Ignored;
    resource_settings.openapi_operation_schemas = OperationSchemas::Ignored;
    let mut resources: Vec<Document> = Vec::with_capacity(resource_paths.len());
    for path in resource_paths {
        let document: Result<Document, Vec<Problem>> = if path.as_os_str() == "-" {
            Err(vec![Problem::new(
                diagnostics::USAGE,
                "a resource must be a file; stdin (\"-\") is not accepted",
            )])
        } else {
            read_document(path, &resource_settings)
        };
        match document {
            Ok(document) => resources.push(document),
            Err(e) => report(path, &e),
        }
    }
    if failed == 0 {
        let documents: Vec<(&Path, &Schema, Option<&str>)> = schema_path
            .zip(schema.as_ref())
            .into_iter()
            .chain(
                resource_paths
                    .iter()
                    .map(PathBuf::as_path)
                    .zip(resources.iter()),
            )
            .map(|(path, document)| (path, &document.schema, document.uri.as_deref()))
            .collect();
        print_dialect_warnings(&documents, settings);
        Ok((schema, resources))
    } else {
        Err(no_verdict(Problem::new(
            diagnostics::INPUT_FAILED,
            format!("schema ingestion failed with {failed} error(s)"),
        )))
    }
}

/// Prints one `error[CODE] name: schema: <problem>` line per problem and fails with no verdict.
pub(crate) fn schema_problems<'p, P: HasDiagnostic + fmt::Display + 'p>(
    problems: impl IntoIterator<Item = &'p P>,
) -> CliFailure {
    let mut count: usize = 0;
    for problem in problems.into_iter().flat_map(Problem::all) {
        problem.write_error("schema: ");
        count += 1;
    }
    no_verdict(Problem::new(
        diagnostics::SCHEMA_UNUSABLE,
        format!("the schema cannot be used: {count} problem(s)"),
    ))
}

/// A registry builder whose root document has `base_uri` (the `file:` URI it was read from, if
/// any) and which knows every resource by its `file:` URI and root `$id`.
pub(crate) fn registry_builder<'a>(
    base_uri: Option<&str>,
    resources: &'a [Document],
    retriever: CliRetriever,
    settings: &JsonSchemaSettings,
) -> RegistryBuilder<'a> {
    let mut builder: RegistryBuilder<'a> = Registry::builder()
        .retriever(retriever)
        .settings(settings.clone());
    if let Some(uri) = base_uri {
        builder = builder.base_uri(uri);
    }
    // Resources are files (stdin is refused), so each has a `file:` URI.
    for resource in resources {
        if let Some(uri) = &resource.uri {
            builder = builder.parsed_document(uri.clone(), &resource.schema);
        }
    }
    builder
}
