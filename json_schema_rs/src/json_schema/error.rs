//! Errors when parsing JSON Schema.

use crate::error_list::ErrorList;
use crate::json_pointer::JsonPointer;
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
}

impl fmt::Display for JsonSchemaParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JsonSchemaParseError::Serde(e) => write!(f, "invalid JSON Schema: {e}"),
            JsonSchemaParseError::UnknownField { key, path } => {
                write!(
                    f,
                    "unknown keyword \"{key}\" at {}",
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
        }
    }
}

impl std::error::Error for JsonSchemaParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            JsonSchemaParseError::Serde(e) => Some(e),
            JsonSchemaParseError::UnknownField { .. }
            | JsonSchemaParseError::InvalidKeywordValue { .. }
            | JsonSchemaParseError::UnknownSchemaUri { .. }
            | JsonSchemaParseError::DepthLimitExceeded { .. } => None,
            JsonSchemaParseError::Io(e) => Some(e),
            JsonSchemaParseError::Metaschema(e) => Some(e.as_ref()),
        }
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
