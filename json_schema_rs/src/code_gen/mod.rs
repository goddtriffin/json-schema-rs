//! Code generation: schema → source in a target language.
//!
//! A [`CodeGenBackend`] takes parsed [`Schema`](crate::Schema) documents (a schema object or a
//! boolean schema) and returns generated source as bytes. [`RustBackend`] (called through
//! [`generate_rust`]) is the backend.

mod doc_text;
mod embedded_prune;
#[cfg(test)]
mod embedding_check_tests;
mod error;
mod input;
#[cfg(test)]
mod merge_check_tests;
#[cfg(test)]
pub(crate) mod mutation_check_tests;
mod rust_backend;
mod rust_validators;
mod schema_defaults;
mod settings;
mod type_graph;
mod variant_names;

pub use error::{CodeGenError, CodeGenResult, CustomizationError};
pub use input::CodeGenInput;
pub use rust_backend::{RustBackend, generate_rust};
pub use settings::{
    CodeGenSettings, CodeGenSettingsBuilder, CrateSpec, CrateVersion, DedupeMode, Discriminators,
    FormatTypes, MapType, ModelNameSource, ReadWriteOnly, TypeConversion, TypePatch,
    UniqueItemsType, UnknownCrates, UnknownProperties, Visibility,
};

/// Output of Rust code generation: optional shared buffer plus one buffer per input schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerateRustOutput {
    /// The shared buffer: `Some` when deduplication (any [`DedupeMode`] but `Disabled`) places
    /// at least one named item there, an item two or more schemas use, with everything it
    /// reaches. Otherwise `None`.
    pub shared: Option<Vec<u8>>,
    /// One UTF-8 Rust source buffer per input schema; length equals number of schemas.
    pub per_schema: Vec<Vec<u8>>,
    /// The name of each input schema's root type (a struct, an enum, or a type alias), in input
    /// order. It is in scope in the schema's buffer, also when the type itself lives in the
    /// shared buffer.
    pub root_types: Vec<String>,
}

/// Contract for a codegen backend: schemas in, [`GenerateRustOutput`] with an optional shared
/// buffer and one buffer per schema out.
pub trait CodeGenBackend {
    /// Generate model source for each input schema. Returns shared buffer (if any) and one
    /// buffer per input schema.
    ///
    /// # Errors
    ///
    /// The errors of [`generate_rust`].
    fn generate(
        &self,
        input: &CodeGenInput<'_>,
        settings: &CodeGenSettings,
    ) -> CodeGenResult<GenerateRustOutput>;
}
