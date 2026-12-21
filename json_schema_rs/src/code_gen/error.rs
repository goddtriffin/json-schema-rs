//! Errors that can occur during code generation.

use crate::json_schema::{JsonSchemaParseErrors, RegistryErrors};
use crate::validator::EmbeddedSchemaError;
use std::fmt;
use std::sync::Arc;

/// Result type for code generation operations.
pub type CodeGenResult<T> = Result<T, CodeGenError>;

/// Errors that can occur during code generation.
///
/// Every schema the registry accepts gets a type: an unsatisfiable one (conflicting `allOf`
/// branches, an empty `anyOf`, `"type": []`) becomes a type with no values. The errors are
/// `$ref` registries that cannot be built (an unresolved reference, a duplicate `$id`, ...),
/// subschemas kept raw by the schema model that do not parse, input schemas that were not
/// parsed and hold keyword values their draft does not allow, schemas that cannot be embedded
/// for self-validating types, settings that cannot be applied, `enum` / `const` numbers no Rust
/// literal holds exactly (with `arbitrary-precision`), and I/O failures.
#[derive(Debug)]
pub enum CodeGenError {
    /// I/O error while writing output, or a schema document that cannot be serialized for
    /// embedding.
    Io(std::io::Error),
    /// One schema in a batch failed; `index` is the 0-based schema index, `source` the error.
    Batch {
        index: usize,
        source: Box<CodeGenError>,
    },
    /// An input schema that was not parsed (read with serde's `Deserialize`, or built in code)
    /// has keyword values its draft does not allow: every
    /// [`InvalidKeywordValue`](crate::JsonSchemaParseError::InvalidKeywordValue) found, as
    /// parsing would report them.
    InvalidSchema(JsonSchemaParseErrors),
    /// `$ref` could not be resolved.
    RefResolution { ref_str: String, reason: String },
    /// A subschema kept raw by the schema model (`then` / `else`, a `patternProperties` value or
    /// an `x-rust-type` `parameters` entry) does not parse as a schema.
    InvalidSubschema { reason: String },
    /// The schema's `$ref` registry could not be built: every problem found (a `$ref` that does
    /// not resolve, a duplicate `$id` or anchor, an unsupported vocabulary, ...), one per line
    /// when displayed.
    Registry(RegistryErrors),
    /// With self-validating types, the schema the generated code embeds cannot be compiled by
    /// the validator (an invalid `pattern`, a raw keyword with a value of the wrong shape, ...).
    SelfValidation(Arc<EmbeddedSchemaError>),
    /// The settings' extra derives, extra attributes or type patches cannot be applied (a derive
    /// that is not a Rust path, a patch for a type that is not generated, a new name that is not
    /// a Rust identifier or clashes), one problem per entry.
    Customization(Vec<String>),
    /// An `enum` or `const` value holds a number that no Rust literal of the generated code holds
    /// exactly: an integer beyond `i64` / `u64` that is not an exact `f64`, a decimal with more
    /// precision than an `f64`, or one beyond its range. Only `arbitrary-precision` keeps such a
    /// number as written; without it, it is already the nearest `f64` when the schema is read.
    /// `location` is the URI of the number in its schema (`json-schema:///#/properties/p/enum/1`),
    /// when it has one.
    InexactNumber {
        number: String,
        location: Option<String>,
    },
}

impl fmt::Display for CodeGenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CodeGenError::Io(e) => write!(f, "io error: {e}"),
            CodeGenError::Batch { index, source } => {
                write!(f, "schema at index {index}: {source}")
            }
            CodeGenError::RefResolution { ref_str, reason } => {
                write!(f, "could not resolve $ref \"{ref_str}\": {reason}")
            }
            CodeGenError::InvalidSubschema { reason } => {
                write!(f, "invalid then / else subschema: {reason}")
            }
            CodeGenError::Registry(e) => write!(f, "{e}"),
            CodeGenError::InvalidSchema(e) => write!(f, "invalid schema: {e}"),
            CodeGenError::Customization(problems) => {
                write!(f, "the settings cannot be applied: {}", problems.join("; "))
            }
            CodeGenError::InexactNumber { number, location } => {
                write!(f, "the enum / const value {number}")?;
                if let Some(location) = location {
                    write!(f, " at {location}")?;
                }
                write!(
                    f,
                    " has no exact Rust literal: generated code holds a number as an i64, a u64 or a finite f64"
                )
            }
            CodeGenError::SelfValidation(e) => {
                write!(
                    f,
                    "the schema cannot be embedded for self-validating types: {e}"
                )
            }
        }
    }
}

impl std::error::Error for CodeGenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CodeGenError::Io(e) => Some(e),
            CodeGenError::RefResolution { .. }
            | CodeGenError::InvalidSubschema { .. }
            | CodeGenError::Customization(_)
            | CodeGenError::InexactNumber { .. } => None,
            CodeGenError::Batch { source, .. } => Some(source.as_ref()),
            CodeGenError::Registry(e) => Some(e),
            CodeGenError::InvalidSchema(e) => Some(e),
            CodeGenError::SelfValidation(e) => Some(e.as_ref()),
        }
    }
}

impl From<std::io::Error> for CodeGenError {
    fn from(e: std::io::Error) -> Self {
        CodeGenError::Io(e)
    }
}

impl crate::diagnostics::HasDiagnostic for CodeGenError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        match self {
            CodeGenError::Io(_) => crate::diagnostics::CODEGEN_WRITE_FAILED,
            CodeGenError::Batch { source, .. } => source.diagnostic(),
            CodeGenError::InvalidSchema(errors) => errors.diagnostic(),
            CodeGenError::RefResolution { .. } => crate::diagnostics::UNRESOLVABLE_REF,
            CodeGenError::InvalidSubschema { .. } => crate::diagnostics::UNSUPPORTED_SUBSCHEMA,
            CodeGenError::Registry(errors) => errors.diagnostic(),
            CodeGenError::SelfValidation(error) => error.diagnostic(),
            CodeGenError::Customization(_) => crate::diagnostics::INVALID_CUSTOMIZATION,
            CodeGenError::InexactNumber { .. } => crate::diagnostics::INEXACT_NUMBER,
        }
    }
}
