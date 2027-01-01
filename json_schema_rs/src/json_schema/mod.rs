//! JSON Schema parsing, model, and settings.

mod depth;
pub mod dialect;
pub(crate) mod draft3;
pub mod error;
#[expect(clippy::module_inception)]
pub mod json_schema;
mod keyword_value;
mod model_traits;
mod openapi;
#[cfg(feature = "codegen")]
pub(crate) use model_traits::to_value_as_modelled;
pub(crate) use model_traits::to_value_unchecked;
pub mod registry;
pub mod retrievers;
pub mod settings;
pub mod spec_version;
pub mod type_set;

pub use depth::SCHEMA_NESTING_LIMIT;
pub(crate) use depth::is_repeated_key;
#[cfg(feature = "from-rust")]
pub(crate) use depth::{content_size, schema_count};
pub use dialect::{
    ContentMode, Dialect, DialectWarning, ExclusiveBounds, FormatMode, IntegerSemantics, Keyword,
    RefSiblings, ResolvedDialect, SubschemaPosition, UnknownFormats, Vocabulary, VocabularyKind,
    VocabularySet,
};
pub use error::{JsonSchemaParseError, JsonSchemaParseErrors, JsonSchemaParseResult, OpenApiError};
#[cfg(feature = "codegen")]
pub(crate) use json_schema::read_unparsed_model;
pub use json_schema::{
    JsonSchema, Schema, SchemaRef, schema_value_from_slice, schema_value_from_str, skip_bom,
    skip_bom_bytes,
};
pub(crate) use json_schema::{boolean_bounds, opens_embedded_resource};
pub(crate) use json_schema::{embedded_spec_version, normalize_raw_bounds};
#[cfg(feature = "codegen")]
pub(crate) use keyword_value::evaluated;
pub(crate) use keyword_value::{ValueShape, checked_shape, takes_boolean_schemas, vocabulary_read};
pub use openapi::OpenApiSource;
pub(crate) use openapi::{OpenApiKeywords, SchemaObjects, enum_allows_null, schema_objects};
#[cfg(feature = "async")]
pub use registry::{AsyncRetrieve, RetrieveFuture};
pub use registry::{
    DEFAULT_BASE_URI, DereferenceError, OfflineRetriever, Registry, RegistryBuilder, RegistryError,
    RegistryErrors, Resolved, Retrieve, RetrieveError, Scope, UnknownRef,
};
#[cfg(feature = "codegen")]
pub(crate) use registry::{ReferenceTargets, RegistryDocumentKind};
#[cfg(feature = "http")]
pub use retrievers::HttpRetriever;
pub use retrievers::{FileRetriever, FileText, file_path, file_uri};
pub use settings::{
    DialectSettings, InputFormat, JsonSchemaSettings, JsonSchemaSettingsBuilder, MetaschemaCheck,
    NullableRef, OperationSchemas, UnknownSchemaUri, resolve_dialect,
};
pub use spec_version::SpecVersion;
pub use type_set::{JsonType, TypeSet, UnknownJsonType};
