//! Errors that can occur during code generation.

use crate::error_list::ErrorList;
use crate::json_schema::{JsonSchemaParseErrors, RegistryErrors};
use crate::shown::{escaped, shown_key};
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
    /// I/O error while writing output.
    Io(std::io::Error),
    /// With self-validating types, a schema document could not be serialized (or read back)
    /// to embed in the generated code.
    EmbedSerialization {
        /// The document's URI.
        uri: String,
        /// serde's error.
        reason: String,
    },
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
    /// an `x-rust-type` `parameters` entry) does not parse as a schema; `reason` names the keyword.
    InvalidSubschema { reason: String },
    /// The schema's `$ref` registry could not be built: every problem found (a `$ref` that does
    /// not resolve, a duplicate `$id` or anchor, an unsupported vocabulary, ...), one per line
    /// when displayed.
    Registry(RegistryErrors),
    /// With self-validating types, the schema the generated code embeds cannot be compiled by
    /// the validator (an invalid `pattern`, a raw keyword with a value of the wrong shape, ...).
    SelfValidation(Arc<EmbeddedSchemaError>),
    /// The settings (extra derives and attributes, type patches, replacements, conversions,
    /// paths) or an `x-rust-type` extension cannot be applied: every problem found.
    Customization(ErrorList<CustomizationError>),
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
            CodeGenError::EmbedSerialization { uri, reason } => write!(
                f,
                "the schema document {uri} could not be serialized for embedding: {reason}"
            ),
            CodeGenError::Batch { index, source } => {
                write!(f, "schema at index {index}: {source}")
            }
            CodeGenError::RefResolution { ref_str, reason } => {
                write!(f, "could not resolve $ref \"{ref_str}\": {reason}")
            }
            CodeGenError::InvalidSubschema { reason } => {
                write!(f, "invalid subschema: {reason}")
            }
            CodeGenError::Registry(e) => write!(f, "{e}"),
            CodeGenError::InvalidSchema(e) => write!(f, "invalid schema: {e}"),
            CodeGenError::Customization(problems) => {
                f.write_str("the settings cannot be applied: ")?;
                for (index, problem) in problems.iter().enumerate() {
                    if index > 0 {
                        f.write_str("; ")?;
                    }
                    write!(f, "{problem}")?;
                }
                Ok(())
            }
            CodeGenError::InexactNumber { number, location } => {
                write!(f, "the enum / const value {number}")?;
                if let Some(location) = location {
                    write!(f, " at {}", escaped(location))?;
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
            | CodeGenError::EmbedSerialization { .. }
            | CodeGenError::InvalidSubschema { .. }
            | CodeGenError::InexactNumber { .. } => None,
            CodeGenError::Customization(e) => Some(e),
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
            CodeGenError::EmbedSerialization { .. } => crate::diagnostics::EMBED_SERIALIZE_FAILED,
            CodeGenError::Batch { source, .. } => source.diagnostic(),
            CodeGenError::InvalidSchema(errors) => errors.diagnostic(),
            CodeGenError::RefResolution { .. } => crate::diagnostics::UNRESOLVABLE_REF,
            CodeGenError::InvalidSubschema { .. } => crate::diagnostics::UNSUPPORTED_SUBSCHEMA,
            CodeGenError::Registry(errors) => errors.diagnostic(),
            CodeGenError::SelfValidation(error) => error.diagnostic(),
            CodeGenError::Customization(errors) => errors.diagnostic(),
            CodeGenError::InexactNumber { .. } => crate::diagnostics::INEXACT_NUMBER,
        }
    }

    /// Each problem of a list (a registry's, an invalid schema's, the settings', an embedded
    /// schema's, a batch entry's) with its own diagnostic, in this error's words.
    fn problems(&self) -> Vec<(&'static crate::diagnostics::Diagnostic, String)> {
        use crate::diagnostics::prefixed;
        match self {
            CodeGenError::Batch { index, source } => {
                prefixed(&format!("schema at index {index}: "), source.problems())
            }
            CodeGenError::InvalidSchema(errors) => prefixed("invalid schema: ", errors.problems()),
            CodeGenError::Registry(errors) => errors.problems(),
            CodeGenError::SelfValidation(error) => prefixed(
                "the schema cannot be embedded for self-validating types: ",
                error.problems(),
            ),
            CodeGenError::Customization(errors) => {
                prefixed("the settings cannot be applied: ", errors.problems())
            }
            CodeGenError::Io(_)
            | CodeGenError::EmbedSerialization { .. }
            | CodeGenError::RefResolution { .. }
            | CodeGenError::InvalidSubschema { .. }
            | CodeGenError::InexactNumber { .. } => vec![(self.diagnostic(), self.to_string())],
        }
    }
}

/// One reason the settings, or an `x-rust-type` extension, cannot be applied. Why each is
/// refused: DESIGN.md, *Customization*.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CustomizationError {
    /// A conversion's Rust type is not a Rust type.
    InvalidConversionType { rust_type: String },
    /// A conversion's schema is `true` or `false`, which matches no subschema by its keywords.
    BooleanConversionSchema { schema: String },
    /// A conversion's schema does not parse.
    InvalidConversionSchema { schema: String, reason: String },
    /// A replacement's Rust type is not a Rust type.
    InvalidReplacementType { key: String, rust_type: String },
    /// A replacement's key names no generated type.
    UnknownReplacementTarget { key: String },
    /// A replacement's key names a schema's root type, which cannot be replaced.
    RootTypeReplacement { key: String },
    /// An extra derive (of the settings or a patch) is not a Rust path.
    InvalidDerive { derive: String },
    /// An extra attribute (of the settings or a patch) is not the text inside `#[...]`.
    InvalidExtraAttribute { attr: String },
    /// An extra attribute gives a serde container argument generated types refuse.
    RefusedSerdeArgument {
        attr: String,
        arg: String,
        reason: &'static str,
    },
    /// The root name is not a Rust identifier.
    InvalidRootName { name: String },
    /// The root name is a type the generated code uses.
    ReservedRootName { name: String },
    /// The shared module path is not a Rust path.
    InvalidSharedPath { path: String },
    /// The crate path or macro crate path (`setting`) is not a Rust path.
    InvalidCratePath { setting: &'static str, path: String },
    /// The crate path or macro crate path (`setting`) starts with `self` or `super`, so it names
    /// no crate.
    CratePathNotACrate { setting: &'static str, path: String },
    /// A patch's key names no generated type.
    UnknownPatchTarget { key: String },
    /// A patch's new name is not a Rust identifier.
    InvalidPatchRename { key: String, rename: String },
    /// A patch renames a type to a name another type in its module has.
    PatchRenameClash { name: String },
    /// An `x-rust-type` extension (at `location`) does not have the extension's shape.
    MalformedRustTypeExtension { location: String, reason: String },
    /// An `x-rust-type` extension's `version` is not a semver requirement.
    InvalidRustTypeVersion {
        location: String,
        version: String,
        reason: String,
    },
    /// An `x-rust-type` extension's `path` is not a Rust path in its crate.
    InvalidRustTypePath {
        location: String,
        path: String,
        crate_name: String,
    },
    /// An `x-rust-type` extension names a crate the settings do not list, and unknown crates are
    /// denied.
    UnknownRustTypeCrate {
        location: String,
        crate_name: String,
        version: String,
    },
    /// An `x-rust-type` extension's `parameters` is not an array.
    InvalidRustTypeParameters { location: String },
    /// An `x-rust-type` extension's parameter is neither a schema object nor `true`.
    InvalidRustTypeParameter { location: String, index: usize },
    /// `coerce_types`, `remove_additional` or `apply_defaults` (`setting`) is on without
    /// [`CodeGenSettings::self_validating`](crate::CodeGenSettings::self_validating): no
    /// generated type would validate a value, so none would change it.
    ChangeWithoutValidation { setting: &'static str },
}

impl fmt::Display for CustomizationError {
    #[expect(clippy::too_many_lines, reason = "one arm per error")]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CustomizationError::InvalidConversionType { rust_type } => {
                write!(f, "conversion type `{rust_type}` is not a Rust type")
            }
            CustomizationError::BooleanConversionSchema { schema } => write!(
                f,
                "conversion schema {schema} is a boolean schema, not an object"
            ),
            CustomizationError::InvalidConversionSchema { schema, reason } => {
                write!(f, "conversion schema {schema} does not parse: {reason}")
            }
            CustomizationError::InvalidReplacementType { key, rust_type } => write!(
                f,
                "replacement for `{}`: `{rust_type}` is not a Rust type",
                shown_key(key)
            ),
            CustomizationError::UnknownReplacementTarget { key } => write!(
                f,
                "replacement for `{}`: no generated type has that name",
                shown_key(key)
            ),
            CustomizationError::RootTypeReplacement { key } => write!(
                f,
                "replacement for `{}`: a schema's root type cannot be replaced",
                shown_key(key)
            ),
            CustomizationError::InvalidDerive { derive } => {
                write!(f, "derive `{derive}` is not a Rust path")
            }
            CustomizationError::InvalidExtraAttribute { attr } => {
                write!(f, "attribute `{attr}` is not the text inside `#[...]`")
            }
            CustomizationError::RefusedSerdeArgument { attr, arg, reason } => write!(
                f,
                "attribute `{attr}`: serde `{arg}` is not supported: {reason}"
            ),
            CustomizationError::InvalidRootName { name } => {
                write!(f, "root name `{name}` is not a Rust identifier")
            }
            CustomizationError::ReservedRootName { name } => {
                write!(f, "root name `{name}` is a type the generated code uses")
            }
            CustomizationError::InvalidSharedPath { path } => {
                write!(f, "shared path `{path}` is not a Rust path")
            }
            CustomizationError::InvalidCratePath { setting, path } => {
                write!(f, "{setting} `{path}` is not a Rust path")
            }
            CustomizationError::CratePathNotACrate { setting, path } => write!(
                f,
                "{setting} `{path}` must name a crate: an extern crate path (`my_sdk::jsr`, `::my_sdk`) or a `crate::` path"
            ),
            CustomizationError::UnknownPatchTarget { key } => {
                write!(
                    f,
                    "patch for `{}`: no generated type has that name",
                    shown_key(key)
                )
            }
            CustomizationError::InvalidPatchRename { key, rename } => {
                write!(
                    f,
                    "patch for `{}`: `{rename}` is not a Rust identifier",
                    shown_key(key)
                )
            }
            CustomizationError::PatchRenameClash { name } => write!(
                f,
                "a patch renames a type to `{name}`, which another generated type in its module has"
            ),
            CustomizationError::MalformedRustTypeExtension { location, reason } => {
                write!(f, "{} is malformed: {reason}", escaped(location))
            }
            CustomizationError::InvalidRustTypeVersion {
                location,
                version,
                reason,
            } => write!(
                f,
                "{}: `{version}` is not a version requirement: {reason}",
                escaped(location)
            ),
            CustomizationError::InvalidRustTypePath {
                location,
                path,
                crate_name,
            } => write!(
                f,
                "{}: path `{path}` is not a Rust path in crate `{crate_name}`",
                escaped(location)
            ),
            CustomizationError::UnknownRustTypeCrate {
                location,
                crate_name,
                version,
            } => write!(
                f,
                "{} names crate `{crate_name}` (version `{version}`), which is not among \
                 the crates the output may use",
                escaped(location)
            ),
            CustomizationError::InvalidRustTypeParameters { location } => {
                write!(f, "{}: `parameters` is not an array", escaped(location))
            }
            CustomizationError::InvalidRustTypeParameter { location, index } => write!(
                f,
                "{}: parameter {index} is not a schema object or `true`",
                escaped(location)
            ),
            CustomizationError::ChangeWithoutValidation { setting } => write!(
                f,
                "`{setting}` changes a value before validating it, so it needs `self_validating`"
            ),
        }
    }
}

impl std::error::Error for CustomizationError {}

impl crate::diagnostics::HasDiagnostic for CustomizationError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        use crate::diagnostics as d;
        match self {
            CustomizationError::InvalidConversionType { .. } => d::INVALID_CONVERSION_TYPE,
            CustomizationError::BooleanConversionSchema { .. } => d::BOOLEAN_CONVERSION_SCHEMA,
            CustomizationError::InvalidConversionSchema { .. } => d::INVALID_CONVERSION_SCHEMA,
            CustomizationError::InvalidReplacementType { .. } => d::INVALID_REPLACEMENT_TYPE,
            CustomizationError::UnknownReplacementTarget { .. } => d::UNKNOWN_REPLACEMENT_TARGET,
            CustomizationError::RootTypeReplacement { .. } => d::ROOT_TYPE_REPLACEMENT,
            CustomizationError::InvalidDerive { .. } => d::INVALID_DERIVE,
            CustomizationError::InvalidExtraAttribute { .. } => d::INVALID_EXTRA_ATTRIBUTE,
            CustomizationError::RefusedSerdeArgument { .. } => d::REFUSED_SERDE_ARGUMENT,
            CustomizationError::InvalidRootName { .. } => d::INVALID_ROOT_NAME,
            CustomizationError::ReservedRootName { .. } => d::RESERVED_ROOT_NAME,
            CustomizationError::InvalidSharedPath { .. } => d::INVALID_SHARED_PATH,
            CustomizationError::InvalidCratePath { .. } => d::INVALID_CRATE_PATH,
            CustomizationError::CratePathNotACrate { .. } => d::CRATE_PATH_NOT_A_CRATE,
            CustomizationError::UnknownPatchTarget { .. } => d::UNKNOWN_PATCH_TARGET,
            CustomizationError::InvalidPatchRename { .. } => d::INVALID_PATCH_RENAME,
            CustomizationError::PatchRenameClash { .. } => d::PATCH_RENAME_CLASH,
            CustomizationError::MalformedRustTypeExtension { .. } => {
                d::MALFORMED_RUST_TYPE_EXTENSION
            }
            CustomizationError::InvalidRustTypeVersion { .. } => d::INVALID_RUST_TYPE_VERSION,
            CustomizationError::InvalidRustTypePath { .. } => d::INVALID_RUST_TYPE_PATH,
            CustomizationError::UnknownRustTypeCrate { .. } => d::UNKNOWN_RUST_TYPE_CRATE,
            CustomizationError::InvalidRustTypeParameters { .. } => d::INVALID_RUST_TYPE_PARAMETERS,
            CustomizationError::InvalidRustTypeParameter { .. } => d::INVALID_RUST_TYPE_PARAMETER,
            CustomizationError::ChangeWithoutValidation { .. } => d::CHANGE_WITHOUT_VALIDATION,
        }
    }
}
