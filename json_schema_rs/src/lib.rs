//! JSON Schema for Rust: a validator, a code generator (Rust types from a schema) and a schema
//! generator (a schema from Rust types). The validator passes 100% of the required tests of the
//! official [JSON Schema Test Suite](https://github.com/json-schema-org/JSON-Schema-Test-Suite) on
//! drafts 4, 6, 7, 2019-09 and 2020-12
//! ([results](https://github.com/goddtriffin/json-schema-rs/blob/main/json_schema_rs_differential/results.md)).
//!
//! Try it in the browser: [jsonschemars.com](https://www.jsonschemars.com).
//!
//! | Task | Start here |
//! |---|---|
//! | Validate JSON | [`CompiledSchema`], or [`validate`] in one call |
//! | Generate Rust types | [`generate_rust`], or the `json_schema_to_rust!` macro in [json-schema-rs-macro](https://docs.rs/json-schema-rs-macro) |
//! | Generate a schema | [`ToJsonSchema`] with `#[derive(ToJsonSchema)]` from json-schema-rs-macro, or [`SchemaGenerator`] |
//! | Generate a schema from Rust source text | `rust_to_json_schema` (the `from-rust` feature), or `jsonschemars generate json-schema` |
//! | Command line | [jsonschemars](https://crates.io/crates/jsonschemars) |
//!
//! ```
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use json_schema_rs::{CodeGenSettings, Schema, generate_rust, validate};
//! use serde_json::json;
//!
//! let schema: Schema = Schema::try_from(&json!({"type": "object", "required": ["id"]}))?;
//! assert!(validate(&schema, &json!({"id": 1})).is_ok());
//! assert!(validate(&schema, &json!({})).is_err());
//!
//! let output = generate_rust(&[schema], &CodeGenSettings::builder().build())?;
//! assert!(std::str::from_utf8(&output.per_schema[0])?.contains("pub struct Root"));
//! # Ok(())
//! # }
//! ```
//!
//! Codegen ([`generate_rust`], [`sanitizers`]) is the `codegen` feature, on by default. Generated
//! code needs only the validator, so a crate that just compiles it can turn default features off.
//!
//! The README's [Usage](https://github.com/goddtriffin/json-schema-rs#usage) section walks
//! through validation, self-validating types, schema generation and the CLI.

mod builder;
#[cfg(feature = "codegen")]
pub mod code_gen;
pub mod diagnostics;
pub mod error_list;
#[doc(hidden)]
pub mod generated_impls;
#[doc(hidden)]
pub mod generated_mutate;
#[doc(hidden)]
pub mod generated_serde;
pub mod integer;
pub mod json_pointer;
pub mod json_schema;
pub mod lint;
pub mod meta;
mod nullable;
mod number;
pub mod reverse_code_gen;
#[cfg(feature = "codegen")]
pub mod sanitizers;
mod shown;
mod validated;
pub mod validator;

pub use builder::{BuilderError, BuilderField, BuilderFieldError, BuilderProblem};
#[cfg(feature = "codegen")]
pub use code_gen::{
    CodeGenBackend, CodeGenError, CodeGenInput, CodeGenResult, CodeGenSettings,
    CodeGenSettingsBuilder, CrateSpec, CrateVersion, CustomizationError, DedupeMode,
    Discriminators, FormatTypes, GenerateRustOutput, MapType, ModelNameSource, ReadWriteOnly,
    RustBackend, TypeConversion, TypePatch, UniqueItemsType, UnknownCrates, UnknownProperties,
    Visibility, generate_rust,
};
pub use diagnostics::{Diagnostic, HasDiagnostic};
pub use error_list::ErrorList;
pub use generated_impls::ParseEnumError;
pub use json_pointer::{JsonPointer, JsonPointerError};
#[cfg(feature = "http")]
pub use json_schema::HttpRetriever;
#[cfg(feature = "async")]
pub use json_schema::{AsyncRetrieve, RetrieveFuture};
pub use json_schema::{
    ContentMode, DereferenceError, Dialect, DialectSettings, DialectWarning, ExclusiveBounds,
    FileRetriever, FileText, FormatMode, InputFormat, IntegerSemantics, JsonSchema,
    JsonSchemaParseError, JsonSchemaParseErrors, JsonSchemaParseResult, JsonSchemaSettings,
    JsonSchemaSettingsBuilder, JsonType, Keyword, MetaschemaCheck, NullableRef, OfflineRetriever,
    OpenApiError, OpenApiSource, OperationSchemas, RefSiblings, Registry, RegistryBuilder,
    RegistryError, RegistryErrors, Resolved, ResolvedDialect, Retrieve, RetrieveError,
    SCHEMA_NESTING_LIMIT, Schema, SchemaRef, Scope, SpecVersion, SubschemaPosition, TypeSet,
    UnknownFormats, UnknownJsonType, UnknownRef, UnknownSchemaUri, Vocabulary, VocabularyKind,
    VocabularySet, file_path, file_uri, resolve_dialect, schema_value_from_slice,
    schema_value_from_str, skip_bom, skip_bom_bytes,
};
pub use nullable::Nullable;
pub use number::json_equal;
#[cfg(feature = "from-rust")]
pub use reverse_code_gen::from_rust::{
    DiagnosticKind, FromRust, FromRustError, FromRustOptions, LineColumn, RootCandidate,
    RustSource, SourceDiagnostic, SourceSpan, rust_to_json_schema,
};
pub use reverse_code_gen::{
    AdditionalProperties, Contract, GeneratedSchema, GeneratedSchemaResult, KeyNames, MetaSchema,
    NumberFormats, ReverseCodeGenError, ReverseCodeGenResult, ReverseCodeGenSettings,
    SchemaGenerator, TargetDialect, ToJsonSchema, ToJsonSchemaKey, ValidationAttributes, transform,
};
#[doc(hidden)]
pub use shown::shown_key;
pub use validated::Validated;
#[cfg(feature = "linear-regex")]
pub use validator::RegexEngine;
pub use validator::{
    Annotation, BasicOutput, CoerceTypes, CompileError, CompileErrors, CompiledSchema,
    CompiledSchemaBuilder, CustomKeyword, EmbeddedDocument, EmbeddedDocumentError,
    EmbeddedDocumentKind, EmbeddedSchemaError, ErrorIter, ErrorMessages, ErrorMessagesError,
    ErrorMessagesErrors, FlagOutput, Instance, InstanceObject, InstanceParseError, InstanceRef,
    InstanceSettings, InstanceSettingsBuilder, MaskedValidationError, MaskedValidationErrorKind,
    NewtypeValue, Output, OutputFormat, OutputUnit, RemoveAdditional, SchemaError,
    TypeValidationError, TypeValidators, UnionMatch, UnionVariants, ValidateError, ValidationError,
    ValidationErrorKind, ValidationResult, WithMessages, best_match, instance_value_from_slice,
    instance_value_from_str, validate,
};

/// Checks, at compile time, that the json-schema-rs-macro whose derive called it is this release: each
/// `#[derive(ToJsonSchema)]` and `#[derive(Deserialize)]` expands to `const _: () =
/// json_schema_rs::__check_macro_version("x.y.z", "<message>");` with its own version and the error message to
/// give, which the macro builds because only it knows its own version. The expansions name this crate's
/// `#[doc(hidden)]` items, which change between patch releases. With the macro crate's `codegen` feature
/// Cargo already requires the two at the same version (it depends on this crate at `=x.y.z`); without it
/// the macro does not depend on this crate, and this check turns a mismatch into one clear error.
///
/// # Panics
///
/// When `macro_version` is not this crate's version, with `mismatch` as the message: a compile error where the
/// derive is.
#[doc(hidden)]
pub const fn __check_macro_version(macro_version: &str, mismatch: &str) {
    let own: &[u8] = env!("CARGO_PKG_VERSION").as_bytes();
    let given: &[u8] = macro_version.as_bytes();
    let mut same: bool = own.len() == given.len();
    let mut i: usize = 0;
    while same && i < own.len() {
        same = own[i] == given[i];
        i += 1;
    }
    assert!(same, "{}", mismatch);
}

#[cfg(test)]
mod tests {
    use super::__check_macro_version;

    #[test]
    fn macro_version_check_accepts_this_version() {
        const { __check_macro_version(env!("CARGO_PKG_VERSION"), "unreachable") };
    }

    #[test]
    #[should_panic(expected = "the message the macro built")]
    fn macro_version_check_rejects_another_version() {
        __check_macro_version("0.0.0", "the message the macro built");
    }

    #[test]
    #[should_panic(expected = "the message the macro built")]
    fn macro_version_check_rejects_a_version_prefix() {
        let own: &str = env!("CARGO_PKG_VERSION");
        __check_macro_version(&own[..own.len() - 1], "the message the macro built");
    }
}
