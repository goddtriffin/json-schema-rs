//! JSON Schema for Rust: a validator, a code generator (Rust types from a schema) and a schema
//! generator (a schema from Rust types). The validator passes 100% of the required tests of the
//! official [JSON Schema Test Suite](https://github.com/json-schema-org/JSON-Schema-Test-Suite) on
//! every draft: 4, 6, 7, 2019-09 and 2020-12
//! ([results](https://github.com/goddtriffin/json-schema-rs/blob/main/json_schema_rs_differential/results.md)).
//!
//! Try it in the browser: [jsonschemars.com](https://www.jsonschemars.com).
//!
//! | Task | Start here |
//! |---|---|
//! | Validate JSON | [`CompiledSchema`], or [`validate`] in one call |
//! | Generate Rust types | [`generate_rust`], or the `json_schema_to_rust!` macro in [json-schema-rs-macro](https://docs.rs/json-schema-rs-macro) |
//! | Generate a schema | [`ToJsonSchema`] with `#[derive(ToJsonSchema)]` from json-schema-rs-macro, or [`SchemaGenerator`] |
//! | Command line | [jsonschemars](https://crates.io/crates/jsonschemars) |
//!
//! # Validate
//!
//! ```
//! use json_schema_rs::{CompiledSchema, Registry, Schema};
//! use serde_json::json;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let schema: Schema = Schema::try_from(&json!({
//!     "type": "object",
//!     "properties": { "name": { "type": "string", "minLength": 1 } },
//!     "required": ["name"]
//! }))?;
//! let registry: Registry<'_> = Registry::builder().build(&schema)?;
//! let compiled: CompiledSchema = CompiledSchema::new(&registry)?;
//!
//! assert!(compiled.is_valid(&json!({ "name": "Ada" })));
//! assert!(compiled.validate(&json!({ "name": "" })).is_err());
//! # Ok(())
//! # }
//! ```
//!
//! # Generate Rust types
//!
//! ```
//! use json_schema_rs::{CodeGenSettings, Schema, generate_rust};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let schema: Schema =
//!     Schema::try_from(r#"{"type": "object", "properties": {"id": {"type": "integer"}}}"#)?;
//! let output = generate_rust(&[schema], &CodeGenSettings::builder().build())?;
//! let code: String = String::from_utf8(output.per_schema[0].clone())?;
//! assert!(code.contains("pub struct Root"));
//! # Ok(())
//! # }
//! ```
//!
//! The generated types are self-validating: `TryFrom<serde_json::Value>` checks the whole schema,
//! and so does deserializing a [`Validated<T>`](Validated).
//! The [README](https://github.com/goddtriffin/json-schema-rs#readme) has install steps, Cargo
//! features, compliance and performance numbers.

mod builder;
pub mod code_gen;
pub mod error_list;
#[doc(hidden)]
pub mod generated_impls;
#[doc(hidden)]
pub mod generated_serde;
pub mod integer;
pub mod json_pointer;
pub mod json_schema;
pub mod meta;
mod nullable;
mod number;
pub mod reverse_code_gen;
pub mod sanitizers;
mod validated;
pub mod validator;

pub use builder::{BuilderError, BuilderField, BuilderFieldError, BuilderProblem};
pub use code_gen::{
    CodeGenBackend, CodeGenError, CodeGenInput, CodeGenResult, CodeGenSettings,
    CodeGenSettingsBuilder, CrateSpec, CrateVersion, DedupeMode, FormatTypes, GenerateRustOutput,
    MapType, ModelNameSource, RustBackend, TypeConversion, TypePatch, UniqueItemsType,
    UnknownCrates, UnknownProperties, Visibility, generate_rust,
};
pub use error_list::ErrorList;
pub use generated_impls::ParseEnumError;
pub use json_pointer::{JsonPointer, JsonPointerError};
#[cfg(feature = "http")]
pub use json_schema::HttpRetriever;
#[cfg(feature = "async")]
pub use json_schema::{AsyncRetrieve, RetrieveFuture};
pub use json_schema::{
    ContentMode, DereferenceError, Dialect, DialectSettings, DialectWarning, ExclusiveBounds,
    FileRetriever, FormatMode, IntegerSemantics, JsonSchema, JsonSchemaParseError,
    JsonSchemaParseErrors, JsonSchemaParseResult, JsonSchemaSettings, JsonSchemaSettingsBuilder,
    JsonType, Keyword, MetaschemaCheck, OfflineRetriever, RefSiblings, Registry, RegistryBuilder,
    RegistryError, RegistryErrors, Resolved, ResolvedDialect, Retrieve, RetrieveError, Schema,
    SchemaRef, Scope, SpecVersion, SubschemaPosition, TypeSet, UnknownFormats, UnknownJsonType,
    UnknownRef, UnknownSchemaUri, Vocabulary, VocabularyKind, VocabularySet, file_path, file_uri,
    resolve_dialect,
};
pub use nullable::Nullable;
pub use number::json_equal;
pub use reverse_code_gen::{
    GeneratedSchema, GeneratedSchemaResult, MetaSchema, NumberFormats, ReverseCodeGenError,
    ReverseCodeGenResult, ReverseCodeGenSettings, SchemaGenerator, TargetDialect, ToJsonSchema,
};
pub use validated::Validated;
#[cfg(feature = "linear-regex")]
pub use validator::RegexEngine;
pub use validator::{
    Annotation, BasicOutput, CompileError, CompileErrors, CompiledSchema, CompiledSchemaBuilder,
    CustomKeyword, EmbeddedDocument, EmbeddedDocumentError, EmbeddedDocumentKind,
    EmbeddedSchemaError, ErrorIter, FlagOutput, Instance, InstanceObject, InstanceRef,
    MaskedValidationError, MaskedValidationErrorKind, NewtypeValue, Output, OutputFormat,
    OutputUnit, SchemaError, TypeValidationError, TypeValidators, UnionMatch, UnionVariants,
    ValidateError, ValidationError, ValidationErrorKind, ValidationResult, validate,
};
