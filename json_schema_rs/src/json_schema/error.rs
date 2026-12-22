//! Errors when parsing JSON Schema.

use crate::error_list::ErrorList;
use crate::json_pointer::JsonPointer;
use crate::shown::shown_key;
use crate::validator::ValidationError;
use std::fmt;

/// Result type for JSON Schema parsing operations: on failure, every problem found.
pub type JsonSchemaParseResult<T> = Result<T, JsonSchemaParseErrors>;

/// Every problem parsing one schema document found, one [`JsonSchemaParseError`] each.
pub type JsonSchemaParseErrors = ErrorList<JsonSchemaParseError>;

/// Error when parsing a JSON Schema with the given settings.
#[derive(Debug)]
pub enum JsonSchemaParseError {
    /// JSON or serde error (invalid JSON, wrong types, etc.).
    Serde(serde_json::Error),
    /// Strict ingestion is enabled
    /// ([`disallow_unknown_fields`](crate::JsonSchemaSettings::disallow_unknown_fields)) and a
    /// schema object has a key that the document's draft does not define as a keyword.
    UnknownField {
        /// The unknown key.
        key: String,
        /// JSON Pointer to the schema object that has the key (the root is the empty pointer).
        path: JsonPointer,
    },
    /// A keyword's value is not one the document's dialect allows, e.g. `"minLength": 2.0` under
    /// [`IntegerSemantics::Lexical`](super::IntegerSemantics::Lexical) (draft 4), or, under strict
    /// parsing, a draft-4 boolean `exclusiveMinimum` without `minimum` (likewise for maximum).
    InvalidKeywordValue {
        /// The keyword.
        keyword: String,
        /// JSON Pointer to the schema object that has the keyword (the root is the empty pointer).
        path: JsonPointer,
        /// The value as written.
        value: serde_json::Value,
        /// What the dialect allows.
        expected: &'static str,
    },
    /// A keyword of a draft without boolean schemas (draft 4 and earlier) holds a boolean
    /// subschema, e.g. `"properties": {"a": true}`, and
    /// [`lenient_booleans`](crate::JsonSchemaSettings::lenient_booleans) is off. Its message
    /// names that setting.
    BooleanSubschema {
        /// The keyword.
        keyword: String,
        /// JSON Pointer to the schema object that has the keyword (the root is the empty pointer).
        path: JsonPointer,
        /// The value as written.
        value: serde_json::Value,
        /// What the dialect allows.
        expected: &'static str,
    },
    /// I/O error when reading from a reader or file.
    Io(std::io::Error),
    /// `$schema` is not a recognised metaschema URI and
    /// [`UnknownSchemaUri::Reject`](super::settings::UnknownSchemaUri::Reject) is set.
    UnknownSchemaUri {
        /// The unrecognised `$schema` value.
        uri: String,
    },
    /// [`MetaschemaCheck::Validate`](super::settings::MetaschemaCheck::Validate) is set and the
    /// document, or an embedded resource of another draft, does not conform to its draft's
    /// metaschema: one error per failure, its instance location pointing into the document.
    Metaschema(Box<ValidationError>),
    /// A document given as a [`serde_json::Value`] nests arrays and objects deeper than
    /// [`SCHEMA_NESTING_LIMIT`](super::SCHEMA_NESTING_LIMIT), the guard that keeps parsing from
    /// overflowing the stack. Text reaches `serde_json`'s own limit first (a
    /// [`Serde`](Self::Serde) error).
    DepthLimitExceeded {
        /// The limit in force.
        limit: usize,
        /// JSON Pointer to the first array or object past the limit.
        path: JsonPointer,
    },
    /// [`InputFormat::OpenApi`](super::settings::InputFormat::OpenApi) input that is not an
    /// `OpenAPI` 3.x document this library reads, or an
    /// [`openapi_schema`](crate::JsonSchemaSettings::openapi_schema) it cannot apply.
    OpenApi(OpenApiError),
}

/// Why an `OpenAPI` document cannot be read as JSON Schema
/// ([`InputFormat::OpenApi`](super::settings::InputFormat::OpenApi)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenApiError {
    /// The document is not an object with a string `openapi` field (a Swagger 2.0 document has
    /// `swagger` instead).
    MissingVersion,
    /// The `openapi` field names a version other than 3.0, 3.1 or 3.2.
    UnsupportedVersion {
        /// The `openapi` value.
        version: String,
    },
    /// `components` or `components/schemas` is not an object.
    InvalidComponents,
    /// [`openapi_schema`](crate::JsonSchemaSettings::openapi_schema) names no
    /// `components/schemas` entry (and, under
    /// [`OperationSchemas::Included`](crate::OperationSchemas::Included), no operation schema).
    UnknownSchema {
        /// The name asked for.
        name: String,
    },
    /// A `$ref` into a part of `components` other than `components/schemas`
    /// (`#/components/parameters/P/schema`): only `components/schemas` is read.
    UnsupportedReference {
        /// The `$ref` value.
        reference: String,
    },
    /// [`openapi_schema`](crate::JsonSchemaSettings::openapi_schema) is set while the input is
    /// read as JSON Schema.
    SchemaWithoutOpenApi {
        /// The name asked for.
        name: String,
    },
    /// [`openapi_document_uri`](crate::JsonSchemaSettings::openapi_document_uri) is not an
    /// absolute URI.
    InvalidDocumentUri {
        /// The URI given.
        uri: String,
        /// Why it is not an absolute URI.
        reason: String,
    },
    /// [`openapi_nullable_ref`](crate::JsonSchemaSettings::openapi_nullable_ref) is
    /// [`NullableRef::AllowsNull`](crate::NullableRef::AllowsNull) while the input is read as
    /// JSON Schema.
    NullableRefWithoutOpenApi,
    /// [`openapi_nullable_ref`](crate::JsonSchemaSettings::openapi_nullable_ref) is
    /// [`NullableRef::AllowsNull`](crate::NullableRef::AllowsNull) for an `OpenAPI` 3.1 or 3.2
    /// document, which has no `nullable` keyword.
    NullableRefOutsideOpenApi30 {
        /// The document's `openapi` version.
        version: String,
    },
    /// [`openapi_operation_schemas`](crate::JsonSchemaSettings::openapi_operation_schemas) is
    /// [`OperationSchemas::Included`](crate::OperationSchemas::Included) while the input is read
    /// as JSON Schema.
    OperationSchemasWithoutOpenApi,
    /// [`OperationSchemas::Included`](crate::OperationSchemas::Included) is set and `paths` is not
    /// an object.
    InvalidPaths,
    /// [`OperationSchemas::Included`](crate::OperationSchemas::Included) is set and an `OpenAPI`
    /// 3.1 or 3.2 document's `webhooks` is not an object.
    InvalidWebhooks,
    /// Under [`OperationSchemas::Included`](crate::OperationSchemas::Included), a Reference
    /// Object's `$ref` into the document (`#/components/parameters/Limit`) names nothing in it.
    UnresolvedReference {
        /// The `$ref` value.
        reference: String,
    },
    /// Under [`OperationSchemas::Included`](crate::OperationSchemas::Included), a chain of
    /// Reference Objects leads back to a `$ref` it already followed, so it names no object.
    ReferenceCycle {
        /// The `$ref` value met again.
        reference: String,
    },
}

impl fmt::Display for OpenApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenApiError::MissingVersion => write!(
                f,
                "not an OpenAPI 3.x document: no string \"openapi\" field"
            ),
            OpenApiError::UnsupportedVersion { version } => write!(
                f,
                "unsupported OpenAPI version \"{version}\": expected 3.0, 3.1 or 3.2"
            ),
            OpenApiError::InvalidComponents => {
                write!(
                    f,
                    "\"components\" and \"components/schemas\" must be objects"
                )
            }
            OpenApiError::UnknownSchema { name } => {
                write!(f, "no schema \"{name}\" in \"components/schemas\"")
            }
            OpenApiError::UnsupportedReference { reference } => write!(
                f,
                "unsupported \"$ref\" \"{reference}\": only refs into #/components/schemas are supported"
            ),
            OpenApiError::SchemaWithoutOpenApi { name } => write!(
                f,
                "an OpenAPI schema (\"{name}\") is named, but the input is read as JSON Schema"
            ),
            OpenApiError::InvalidDocumentUri { uri, reason } => write!(
                f,
                "the OpenAPI document URI \"{uri}\" is not an absolute URI: {reason}"
            ),
            OpenApiError::NullableRefWithoutOpenApi => write!(
                f,
                "nullable beside $ref is allowed, but the input is read as JSON Schema"
            ),
            OpenApiError::NullableRefOutsideOpenApi30 { version } => write!(
                f,
                "nullable beside $ref is allowed, but OpenAPI {version} has no nullable keyword (only OpenAPI 3.0 does)"
            ),
            OpenApiError::OperationSchemasWithoutOpenApi => write!(
                f,
                "OpenAPI operation schemas are included, but the input is read as JSON Schema"
            ),
            OpenApiError::InvalidPaths => write!(f, "\"paths\" must be an object"),
            OpenApiError::InvalidWebhooks => write!(f, "\"webhooks\" must be an object"),
            OpenApiError::UnresolvedReference { reference } => {
                write!(
                    f,
                    "\"$ref\" \"{reference}\" names nothing in the OpenAPI document"
                )
            }
            OpenApiError::ReferenceCycle { reference } => write!(
                f,
                "\"$ref\" \"{reference}\" leads back to itself through other refs"
            ),
        }
    }
}

impl std::error::Error for OpenApiError {}

impl fmt::Display for JsonSchemaParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JsonSchemaParseError::Serde(e) => write!(f, "invalid JSON Schema: {e}"),
            JsonSchemaParseError::UnknownField { key, path } => {
                write!(
                    f,
                    "unknown keyword \"{}\" at {}",
                    shown_key(key),
                    path.display_root_or_path()
                )
            }
            JsonSchemaParseError::InvalidKeywordValue {
                keyword,
                path,
                value,
                expected,
            } => write!(
                f,
                "invalid \"{keyword}\" value {value} at {}: expected {expected}",
                path.display_root_or_path()
            ),
            JsonSchemaParseError::BooleanSubschema {
                keyword,
                path,
                value,
                expected,
            } => write!(
                f,
                "invalid \"{keyword}\" value {value} at {}: expected {expected}; boolean schemas came in draft 6: {} to read true as {{}} and false as {{\"not\": {{}}}}",
                path.display_root_or_path(),
                crate::diagnostics::LENIENT_BOOLEANS_FIX
            ),
            JsonSchemaParseError::Io(e) => write!(f, "io error: {e}"),
            JsonSchemaParseError::UnknownSchemaUri { uri } => {
                write!(f, "unknown $schema \"{uri}\"")
            }
            JsonSchemaParseError::Metaschema(error) => {
                write!(f, "does not conform to its metaschema: {error}")
            }
            JsonSchemaParseError::DepthLimitExceeded { limit, path } => write!(
                f,
                "nested deeper than {limit} levels at {}",
                path.display_root_or_path()
            ),
            JsonSchemaParseError::OpenApi(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for JsonSchemaParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            JsonSchemaParseError::Serde(e) => Some(e),
            JsonSchemaParseError::UnknownField { .. }
            | JsonSchemaParseError::InvalidKeywordValue { .. }
            | JsonSchemaParseError::BooleanSubschema { .. }
            | JsonSchemaParseError::UnknownSchemaUri { .. }
            | JsonSchemaParseError::DepthLimitExceeded { .. }
            | JsonSchemaParseError::OpenApi(_) => None,
            JsonSchemaParseError::Io(e) => Some(e),
            JsonSchemaParseError::Metaschema(e) => Some(e.as_ref()),
        }
    }
}

impl From<OpenApiError> for JsonSchemaParseError {
    fn from(e: OpenApiError) -> Self {
        JsonSchemaParseError::OpenApi(e)
    }
}

impl From<serde_json::Error> for JsonSchemaParseError {
    fn from(e: serde_json::Error) -> Self {
        JsonSchemaParseError::Serde(e)
    }
}

impl From<std::io::Error> for JsonSchemaParseError {
    fn from(e: std::io::Error) -> Self {
        JsonSchemaParseError::Io(e)
    }
}

impl From<serde_json::Error> for JsonSchemaParseErrors {
    fn from(e: serde_json::Error) -> Self {
        ErrorList::new(JsonSchemaParseError::Serde(e))
    }
}

impl From<std::io::Error> for JsonSchemaParseErrors {
    fn from(e: std::io::Error) -> Self {
        ErrorList::new(JsonSchemaParseError::Io(e))
    }
}

impl crate::diagnostics::HasDiagnostic for JsonSchemaParseError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        match self {
            JsonSchemaParseError::Serde(_) => crate::diagnostics::INVALID_JSON,
            JsonSchemaParseError::UnknownField { .. } => {
                crate::diagnostics::DISALLOWED_UNKNOWN_KEYWORD
            }
            JsonSchemaParseError::InvalidKeywordValue { .. } => {
                crate::diagnostics::INVALID_KEYWORD_VALUE
            }
            JsonSchemaParseError::BooleanSubschema { .. } => crate::diagnostics::BOOLEAN_SUBSCHEMA,
            JsonSchemaParseError::Io(_) => crate::diagnostics::READ_FAILED,
            JsonSchemaParseError::UnknownSchemaUri { .. } => crate::diagnostics::UNKNOWN_SCHEMA_URI,
            JsonSchemaParseError::Metaschema(_) => crate::diagnostics::METASCHEMA_VIOLATION,
            JsonSchemaParseError::DepthLimitExceeded { .. } => {
                crate::diagnostics::SCHEMA_NESTING_LIMIT
            }
            JsonSchemaParseError::OpenApi(error) => error.diagnostic(),
        }
    }
}

impl crate::diagnostics::HasDiagnostic for OpenApiError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        match self {
            OpenApiError::MissingVersion => crate::diagnostics::OPENAPI_MISSING_VERSION,
            OpenApiError::UnsupportedVersion { .. } => {
                crate::diagnostics::OPENAPI_UNSUPPORTED_VERSION
            }
            OpenApiError::InvalidComponents => crate::diagnostics::OPENAPI_INVALID_COMPONENTS,
            OpenApiError::UnknownSchema { .. } => crate::diagnostics::OPENAPI_UNKNOWN_SCHEMA,
            OpenApiError::UnsupportedReference { .. } => {
                crate::diagnostics::OPENAPI_UNSUPPORTED_REFERENCE
            }
            OpenApiError::SchemaWithoutOpenApi { .. } => {
                crate::diagnostics::OPENAPI_SCHEMA_WITHOUT_OPENAPI
            }
            OpenApiError::InvalidDocumentUri { .. } => {
                crate::diagnostics::OPENAPI_INVALID_DOCUMENT_URI
            }
            OpenApiError::NullableRefWithoutOpenApi => {
                crate::diagnostics::OPENAPI_NULLABLE_REF_WITHOUT_OPENAPI
            }
            OpenApiError::NullableRefOutsideOpenApi30 { .. } => {
                crate::diagnostics::OPENAPI_NULLABLE_REF_OUTSIDE_3_0
            }
            OpenApiError::OperationSchemasWithoutOpenApi => {
                crate::diagnostics::OPENAPI_OPERATION_SCHEMAS_WITHOUT_OPENAPI
            }
            OpenApiError::InvalidPaths => crate::diagnostics::OPENAPI_INVALID_PATHS,
            OpenApiError::InvalidWebhooks => crate::diagnostics::OPENAPI_INVALID_WEBHOOKS,
            OpenApiError::UnresolvedReference { .. } => {
                crate::diagnostics::OPENAPI_UNRESOLVED_REFERENCE
            }
            OpenApiError::ReferenceCycle { .. } => crate::diagnostics::OPENAPI_REFERENCE_CYCLE,
        }
    }
}
