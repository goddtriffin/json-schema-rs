use super::compiled::CompileErrors;
use super::eval::UnitLocations;
use super::packed::{Details, KindTest, Packed, Paths};
use crate::diagnostics::Diagnostic;
use crate::json_pointer::JsonPointer;
use crate::json_schema::{RegistryErrors, TypeSet};
use crate::shown::shown_key;
use serde_json::{Number, Value};
use std::borrow::Cow;
use std::fmt;
use std::sync::{Arc, OnceLock};

/// The result of validating an instance: `Ok`, or the errors found.
pub type ValidationResult = Result<(), Vec<ValidationError>>;

/// Why [`validate`](crate::validate) did not accept an instance: the schema cannot be used, or
/// the instance does not conform to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidateError {
    /// The schema cannot be used, whatever the instance: its registry could not be built or it
    /// did not compile.
    Schema(SchemaError),
    /// The instance does not conform to the schema: every failure, one error each.
    Instance(Vec<ValidationError>),
}

/// Prints the schema's problems, or the instance's errors, one per line.
impl fmt::Display for ValidateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ValidateError::Schema(error) => write!(f, "{error}"),
            ValidateError::Instance(errors) => {
                for (index, error) in errors.iter().enumerate() {
                    if index > 0 {
                        writeln!(f)?;
                    }
                    write!(f, "{error}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ValidateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ValidateError::Schema(error) => Some(error),
            ValidateError::Instance(_) => None,
        }
    }
}

impl From<SchemaError> for ValidateError {
    fn from(error: SchemaError) -> Self {
        ValidateError::Schema(error)
    }
}

/// Why a schema cannot be used for validation: every problem found at the step that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaError {
    /// The schema's `$ref` registry could not be built (a `$ref` that does not resolve, a
    /// duplicate `$id` or anchor, a metaschema requiring an unsupported vocabulary, ...).
    Registry(RegistryErrors),
    /// The schema did not compile (a `pattern` that is not a valid regular expression, a raw
    /// keyword whose value has the wrong shape, ...).
    Compile(CompileErrors),
}

/// Prints every problem, one per line.
impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SchemaError::Registry(errors) => write!(f, "{errors}"),
            SchemaError::Compile(errors) => write!(f, "{errors}"),
        }
    }
}

impl std::error::Error for SchemaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SchemaError::Registry(errors) => Some(errors),
            SchemaError::Compile(errors) => Some(errors),
        }
    }
}

impl From<RegistryErrors> for SchemaError {
    fn from(errors: RegistryErrors) -> Self {
        SchemaError::Registry(errors)
    }
}

impl From<CompileErrors> for SchemaError {
    fn from(errors: CompileErrors) -> Self {
        SchemaError::Compile(errors)
    }
}

/// A single validation failure: what is wrong ([`ValidationErrorKind`]), where in the instance,
/// and which schema keyword found it.
///
/// The locations follow the JSON Schema output format (2020-12 core §12.3): `keyword_location`
/// is the path through the schema as evaluated, `$ref` and the dynamic references included
/// (`/properties/width/$ref/minimum`); `absolute_keyword_location` is the same keyword as a full
/// URI with a JSON Pointer fragment, after the last reference followed
/// (`https://example.com/schemas/common#/$defs/count/minimum`).
///
/// Errors nobody reads cost little: the locations are built when one of them is first read, all
/// three together, and then kept. So is the kind, with the locations, unless it was made with the
/// error (one that holds only numbers, causes, a custom message or a long text), in which case
/// reading it builds nothing. Printing an error or asking for its
/// [diagnostic](crate::HasDiagnostic) keeps nothing. [`into_parts`](Self::into_parts) takes the
/// details out of the error without copying.
#[derive(Clone)]
pub struct ValidationError {
    /// Where the evaluator was. The root when the error was made from its locations.
    packed: Packed,
    details: Details,
}

/// The parts of a [`ValidationError`], owned (see [`ValidationError::into_parts`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationErrorParts {
    /// See [`ValidationError::instance_location`].
    pub instance_location: JsonPointer,
    /// See [`ValidationError::keyword_location`].
    pub keyword_location: JsonPointer,
    /// See [`ValidationError::absolute_keyword_location`].
    pub absolute_keyword_location: Option<String>,
    /// See [`ValidationError::kind`].
    pub kind: ValidationErrorKind,
}

impl ValidationError {
    /// An error of `kind` at `instance_location`, found by the keyword at `keyword_location`,
    /// with no absolute location.
    #[must_use]
    pub fn new(
        kind: ValidationErrorKind,
        instance_location: JsonPointer,
        keyword_location: JsonPointer,
    ) -> ValidationError {
        ValidationError::from_locations(
            UnitLocations {
                instance_location,
                keyword_location,
                absolute_keyword_location: None,
            },
            kind,
        )
    }

    fn from_locations(locations: UnitLocations, kind: ValidationErrorKind) -> ValidationError {
        ValidationError {
            packed: Packed::default(),
            details: Details::Kind(Box::new(kind), OnceLock::from(Box::new(locations))),
        }
    }

    pub(super) fn from_packed(packed: Packed, details: Details) -> ValidationError {
        ValidationError { packed, details }
    }

    /// The same error with `absolute_keyword_location` set.
    #[must_use]
    pub fn with_absolute_keyword_location(self, uri: impl Into<String>) -> ValidationError {
        self.with_locations(|locations| locations.absolute_keyword_location = Some(uri.into()))
    }

    /// The same error with `instance_location` set.
    #[must_use]
    pub fn with_instance_location(self, location: JsonPointer) -> ValidationError {
        self.with_locations(|locations| locations.instance_location = location)
    }

    fn with_locations(self, change: impl FnOnce(&mut UnitLocations)) -> ValidationError {
        let (mut locations, kind): (UnitLocations, ValidationErrorKind) = self.into_details();
        change(&mut locations);
        ValidationError::from_locations(locations, kind)
    }

    fn into_details(self) -> (UnitLocations, ValidationErrorKind) {
        let packed: Packed = self.packed;
        match self.details {
            Details::Kind(kind, locations) => (
                locations
                    .into_inner()
                    .map_or_else(|| packed.locations(), |locations| *locations),
                *kind,
            ),
            Details::Packed(kind, details) => details
                .into_inner()
                .map_or_else(|| packed.details(&kind), |details| *details),
        }
    }

    pub(super) fn locations(&self) -> &UnitLocations {
        match &self.details {
            Details::Kind(_, locations) => {
                locations.get_or_init(|| Box::new(self.packed.locations()))
            }
            Details::Packed(kind, details) => {
                &details
                    .get_or_init(|| Box::new(self.packed.details(kind)))
                    .0
            }
        }
    }

    /// The instance location and the kind, for printing: built without keeping them when they
    /// were not read yet.
    pub(super) fn peek(&self) -> (Cow<'_, JsonPointer>, Cow<'_, ValidationErrorKind>) {
        let location: Cow<'_, JsonPointer> = match self.kept_locations() {
            Some(locations) => Cow::Borrowed(&locations.instance_location),
            None => Cow::Owned(self.packed.instance_location()),
        };
        (location, self.peek_kind())
    }

    /// [`peek`](Self::peek)'s kind.
    fn peek_kind(&self) -> Cow<'_, ValidationErrorKind> {
        match &self.details {
            Details::Kind(kind, _) => Cow::Borrowed(kind),
            Details::Packed(kind, details) => match details.get() {
                Some(details) => Cow::Borrowed(&details.1),
                None => Cow::Owned(kind.build(self.packed.text())),
            },
        }
    }

    /// The keyword location, built without keeping it when it was not read yet.
    pub(super) fn peek_keyword_location(&self) -> Cow<'_, JsonPointer> {
        match self.kept_locations() {
            Some(locations) => Cow::Borrowed(&locations.keyword_location),
            None => Cow::Owned(self.packed.locations().keyword_location),
        }
    }

    /// The locations as segments, borrowed from the error: nothing is built or kept.
    pub(super) fn paths(&self) -> Paths<'_> {
        self.kept_locations()
            .map_or_else(|| self.packed.paths(), Paths::from)
    }

    /// Whether the error says that its list is incomplete.
    pub(super) fn is_error_limit(&self) -> bool {
        matches!(
            &self.details,
            Details::Kind(kind, _) if matches!(**kind, ValidationErrorKind::ErrorLimitReached { .. })
        )
    }

    /// Whether the error is an `anyOf`'s or `oneOf`'s: its kind is always built with it.
    pub(super) fn is_combinator(&self) -> bool {
        matches!(
            &self.details,
            Details::Kind(kind, _) if matches!(
                **kind,
                ValidationErrorKind::NoSubschemaMatched { .. }
                    | ValidationErrorKind::MultipleSubschemasMatched { .. }
            )
        )
    }

    /// The errors of the branches, when the error is an `anyOf`'s or `oneOf`'s no branch matched.
    pub(super) fn causes(&self) -> Option<&[ValidationError]> {
        match &self.details {
            Details::Kind(kind, _) => match &**kind {
                ValidationErrorKind::NoSubschemaMatched { causes, .. } => Some(causes),
                _ => None,
            },
            Details::Packed(..) => None,
        }
    }

    pub(super) fn kind_test(&self) -> KindTest {
        match &self.details {
            Details::Kind(kind, _) => KindTest::from(&**kind),
            Details::Packed(kind, _) => KindTest::from(kind),
        }
    }

    /// The locations, when they were read.
    fn kept_locations(&self) -> Option<&UnitLocations> {
        match &self.details {
            Details::Kind(_, locations) => locations.get().map(AsRef::as_ref),
            Details::Packed(_, details) => details.get().map(|details| &details.0),
        }
    }

    /// The error's locations and kind, moved out of it.
    #[must_use]
    pub fn into_parts(self) -> ValidationErrorParts {
        let (locations, kind): (UnitLocations, ValidationErrorKind) = self.into_details();
        ValidationErrorParts {
            instance_location: locations.instance_location,
            keyword_location: locations.keyword_location,
            absolute_keyword_location: locations.absolute_keyword_location,
            kind,
        }
    }

    /// JSON Pointer to the instance value that failed.
    #[must_use]
    pub fn instance_location(&self) -> &JsonPointer {
        &self.locations().instance_location
    }

    /// JSON Pointer to the failing keyword through the schema as evaluated, including every
    /// `$ref`, `$dynamicRef` and `$recursiveRef` crossed (2020-12 core §12.3.1,
    /// `keywordLocation`). For a boolean schema `false` it is the location of that subschema.
    #[must_use]
    pub fn keyword_location(&self) -> &JsonPointer {
        &self.locations().keyword_location
    }

    /// The failing keyword as an absolute URI with a JSON Pointer fragment: the canonical URI of
    /// the last reference target crossed, followed by the path from it (2020-12 core §12.3.2,
    /// `absoluteKeywordLocation`). `None` when evaluation crossed no reference, or when that
    /// target's resource has no absolute URI of its own (no `$id` and no base URI set on the
    /// registry), the two cases the specification allows to omit it.
    #[must_use]
    pub fn absolute_keyword_location(&self) -> Option<&str> {
        self.locations().absolute_keyword_location.as_deref()
    }

    /// What was wrong.
    #[must_use]
    pub fn kind(&self) -> &ValidationErrorKind {
        match &self.details {
            Details::Kind(kind, _) => kind,
            Details::Packed(kind, details) => {
                &details
                    .get_or_init(|| Box::new(self.packed.details(kind)))
                    .1
            }
        }
    }

    /// Whether the locations were built and kept.
    #[cfg(test)]
    pub(super) fn is_read(&self) -> bool {
        self.kept_locations().is_some()
    }

    /// Whether the kind is built from the text in the error's buffer.
    #[cfg(test)]
    pub(super) fn quotes_from_buffer(&self) -> bool {
        matches!(self.details, Details::Packed(..))
    }

    /// Whether the error is a crash guard's.
    pub(crate) fn is_guard(&self) -> bool {
        matches!(&self.details, Details::Kind(kind, _) if kind.is_guard())
    }
}

impl PartialEq for ValidationError {
    fn eq(&self, other: &ValidationError) -> bool {
        self.locations() == other.locations() && self.kind() == other.kind()
    }
}

impl Eq for ValidationError {}

impl fmt::Debug for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let locations: &UnitLocations = self.locations();
        f.debug_struct("ValidationError")
            .field("instance_location", &locations.instance_location)
            .field("keyword_location", &locations.keyword_location)
            .field(
                "absolute_keyword_location",
                &locations.absolute_keyword_location,
            )
            .field("kind", self.kind())
            .finish()
    }
}

impl std::error::Error for ValidationError {}

/// One line: the instance location and the message (`/age: value 15 is above maximum 10`).
impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (location, kind) = self.peek();
        write!(f, "{}: {kind}", location.display_root_or_path())
    }
}

impl ValidationError {
    /// The error displayed without the instance's values, for logs of sensitive data:
    /// `/age: value is above maximum 10` for `/age: value 15 is above maximum 10`. The instance
    /// location and the property names it reports stay (they are the instance's shape, as the
    /// keyword's constraint is the schema's); see [`ValidationErrorKind::masked`].
    #[must_use]
    pub fn masked(&self) -> MaskedValidationError<'_> {
        MaskedValidationError(self)
    }
}

/// A [`ValidationError`] displayed without the instance's values (see
/// [`ValidationError::masked`]).
#[derive(Debug, Clone, Copy)]
pub struct MaskedValidationError<'a>(&'a ValidationError);

impl fmt::Display for MaskedValidationError<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (location, kind) = self.0.peek();
        write!(f, "{}: {}", location.display_root_or_path(), kind.masked())
    }
}

impl ValidationErrorKind {
    /// Whether the error is a crash guard's ([`ValidationErrorKind::DepthLimitExceeded`] or
    /// [`ValidationErrorKind::PatternMemoryLimitExceeded`]) or
    /// [`ValidationErrorKind::UndecidableRequires`], which ends evaluation and is its whole
    /// result.
    pub(crate) fn is_guard(&self) -> bool {
        matches!(
            self,
            ValidationErrorKind::DepthLimitExceeded { .. }
                | ValidationErrorKind::PatternMemoryLimitExceeded { .. }
                | ValidationErrorKind::UndecidableRequires { .. }
        )
    }

    /// The message displayed without the instance's values: the value that failed a numeric
    /// bound (`minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`), `multipleOf`,
    /// `enum`, `const`, `pattern`, `format`, `uniqueItems` or a content keyword is left out, and
    /// a custom keyword's message (which may quote it) is replaced by the keyword's name. Every
    /// other message is the same as [`Display`](fmt::Display)'s.
    #[must_use]
    pub fn masked(&self) -> MaskedValidationErrorKind<'_> {
        MaskedValidationErrorKind(self)
    }
}

/// A [`ValidationErrorKind`] displayed without the instance's values (see
/// [`ValidationErrorKind::masked`]).
#[derive(Debug, Clone, Copy)]
pub struct MaskedValidationErrorKind<'a>(&'a ValidationErrorKind);

impl fmt::Display for MaskedValidationErrorKind<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            ValidationErrorKind::DuplicateArrayItems { .. } => {
                f.write_str("array has duplicate items")
            }
            ValidationErrorKind::NotInEnum { allowed, .. } => {
                write!(f, "value not in enum (allowed: {})", allowed.join(", "))
            }
            ValidationErrorKind::NotConst { expected, .. } => {
                write!(f, "value does not match const (expected: {expected})")
            }
            ValidationErrorKind::BelowMinimum { minimum, .. } => {
                write!(f, "value is below minimum {minimum}")
            }
            ValidationErrorKind::AboveMaximum { maximum, .. } => {
                write!(f, "value is above maximum {maximum}")
            }
            ValidationErrorKind::NotAboveExclusiveMinimum {
                exclusive_minimum, ..
            } => write!(f, "value is not above exclusiveMinimum {exclusive_minimum}"),
            ValidationErrorKind::NotBelowExclusiveMaximum {
                exclusive_maximum, ..
            } => write!(f, "value is not below exclusiveMaximum {exclusive_maximum}"),
            ValidationErrorKind::NotMultipleOf { multiple_of, .. } => {
                write!(f, "value is not a multiple of {multiple_of}")
            }
            ValidationErrorKind::PatternMismatch { pattern, .. } => {
                write!(f, "string does not match pattern \"{pattern}\"")
            }
            ValidationErrorKind::InvalidFormat { format, value, .. } => match value {
                Value::String(_) => write!(f, "string is not a valid {format}"),
                _ => write!(f, "value is not a valid {format}"),
            },
            ValidationErrorKind::Custom { keyword, .. } => {
                write!(f, "value fails keyword \"{keyword}\"")
            }
            ValidationErrorKind::InvalidContentEncoding { encoding, .. } => {
                write!(f, "string is not valid {encoding}")
            }
            ValidationErrorKind::InvalidContentMediaType { media_type, .. } => {
                write!(f, "content of string is not a valid {media_type} document")
            }
            kind => fmt::Display::fmt(kind, f),
        }
    }
}

/// What a [`ValidationError`] found: one variant per kind of problem, with the instance
/// context (actual value, count, length, or "got" type) and the schema constraint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidationErrorKind {
    /// Schema had `type: "object"` but the instance was not an object.
    ExpectedObject {
        /// JSON type of the instance (for user-facing context).
        got: String,
    },
    /// Schema had `type: "string"` but the instance was not a string.
    ExpectedString {
        /// JSON type of the instance (for user-facing context).
        got: String,
    },
    /// Schema had `type: "integer"` but the instance was not an integer under the draft's
    /// [`IntegerSemantics`](crate::IntegerSemantics): a number with a fractional part (in
    /// draft 4, also one written with a fraction or exponent, such as `1.0`), or not a number.
    ExpectedInteger {
        /// JSON type of the instance (for user-facing context).
        got: String,
    },
    /// Schema had `type: "number"` but the instance was not a number.
    ExpectedNumber {
        /// JSON type of the instance (for user-facing context).
        got: String,
    },
    /// Schema had `type: "array"` but the instance was not an array.
    ExpectedArray {
        /// JSON type of the instance (for user-facing context).
        got: String,
    },
    /// Schema had `type: "boolean"` but the instance was not a boolean.
    ExpectedBoolean {
        /// JSON type of the instance (for user-facing context).
        got: String,
    },
    /// Schema had `type: "null"` but the instance was not null.
    ExpectedNull {
        /// JSON type of the instance (for user-facing context).
        got: String,
    },
    /// Schema had a `type` array (or an empty one) and the instance matched none of its types.
    ExpectedType {
        /// The schema's allowed types.
        expected: TypeSet,
        /// JSON type of the instance (for user-facing context).
        got: String,
    },
    /// The schema at this location was the boolean schema `false`, which no value satisfies.
    FalseSchema,
    /// Schema had `uniqueItems: true` but the array contained duplicate elements.
    DuplicateArrayItems {
        /// Serialized duplicate value (for user-facing context).
        /// Cut after 128 characters, ending in `...`.
        duplicate_value: String,
    },
    /// Schema had `minItems` but the array had fewer elements.
    TooFewItems {
        /// The schema's minItems value.
        min_items: u64,
        /// Actual number of items in the array (for user-facing context).
        actual_count: u64,
    },
    /// Schema had `maxItems` but the array had more elements.
    TooManyItems {
        /// The schema's maxItems value.
        max_items: u64,
        /// Actual number of items in the array (for user-facing context).
        actual_count: u64,
    },
    /// A property listed in `required` was absent.
    MissingRequired {
        /// The required property name that was missing.
        property: String,
    },
    /// Schema had `additionalProperties: false` but the instance contained a property that
    /// neither `properties` nor `patternProperties` covers.
    DisallowedAdditionalProperty {
        /// The property name that is not allowed.
        property: String,
    },
    /// Schema had `enum` but the instance value was not one of the allowed values.
    NotInEnum {
        /// Serialized invalid value (for user-facing context).
        /// Cut after 128 characters, ending in `...`.
        invalid_value: String,
        /// Serialized allowed enum values (for user-facing context). Every error against the
        /// same `enum` shares this one list.
        allowed: Arc<[String]>,
    },
    /// Schema had `const` but the instance value was not equal to the const value.
    NotConst {
        /// Serialized expected (const) value (for user-facing context). Every error against the
        /// same `const` shares this one string.
        expected: Arc<str>,
        /// Serialized actual instance value (for user-facing context).
        /// Cut after 128 characters, ending in `...`.
        actual: String,
    },
    /// Instance was below the schema's `minimum` (inclusive lower bound).
    BelowMinimum {
        /// The schema's minimum value, exactly as written.
        minimum: Number,
        /// Actual instance value (for user-facing context).
        actual: Number,
    },
    /// Instance was above the schema's `maximum` (inclusive upper bound).
    AboveMaximum {
        /// The schema's maximum value, exactly as written.
        maximum: Number,
        /// Actual instance value (for user-facing context).
        actual: Number,
    },
    /// Instance was not above the schema's `exclusiveMinimum` (exclusive lower bound).
    NotAboveExclusiveMinimum {
        /// The schema's exclusive minimum, exactly as written.
        exclusive_minimum: Number,
        /// Actual instance value (for user-facing context).
        actual: Number,
    },
    /// Instance was not below the schema's `exclusiveMaximum` (exclusive upper bound).
    NotBelowExclusiveMaximum {
        /// The schema's exclusive maximum, exactly as written.
        exclusive_maximum: Number,
        /// Actual instance value (for user-facing context).
        actual: Number,
    },
    /// Instance was not an integer multiple of the schema's `multipleOf`.
    NotMultipleOf {
        /// The schema's `multipleOf`, exactly as written.
        multiple_of: Number,
        /// Actual instance value (for user-facing context).
        actual: Number,
    },
    /// Schema had `minLength` but the string had fewer Unicode code points.
    TooShort {
        /// The schema's minLength value.
        min_length: u64,
        /// Actual Unicode code point count (for user-facing context).
        actual_length: u64,
    },
    /// Schema had `maxLength` but the string had more Unicode code points.
    TooLong {
        /// The schema's maxLength value.
        max_length: u64,
        /// Actual Unicode code point count (for user-facing context).
        actual_length: u64,
    },
    /// Schema had `pattern` but the string did not match the ECMA 262 regex.
    PatternMismatch {
        /// The schema's pattern value (ECMA 262 regex string). Every error against the same
        /// pattern shares this one string.
        pattern: Arc<str>,
        /// The instance string value (for user-facing context).
        value: String,
    },
    /// The instance is not in the `format` the schema asserts (only when formats are asserted:
    /// see `FormatMode`). Built-in formats and those registered with
    /// `CompiledSchemaBuilder::format` check strings only; one registered with
    /// `CompiledSchemaBuilder::value_format` may reject any instance.
    InvalidFormat {
        /// The format name (`"date-time"`, `"uuid"`, ...).
        format: String,
        /// The invalid instance (for user-facing context).
        value: Value,
    },
    /// The instance does not satisfy a custom keyword (see `CompiledSchemaBuilder::keyword`).
    Custom {
        /// The keyword.
        keyword: String,
        /// The message the keyword's `CustomKeyword::validate` returned.
        message: String,
    },
    /// The string instance is not in the encoding `contentEncoding` names (only where the
    /// content keywords are asserted: see `ContentMode`).
    InvalidContentEncoding {
        /// The encoding name (`"base64"`).
        encoding: String,
        /// The invalid string value (for user-facing context).
        value: String,
    },
    /// The string instance (decoded by `contentEncoding`, when present) is not a document of
    /// the media type `contentMediaType` names (only where the content keywords are asserted:
    /// see `ContentMode`).
    InvalidContentMediaType {
        /// The media type (`"application/json"`).
        media_type: String,
        /// The invalid string value (for user-facing context).
        value: String,
    },
    /// The instance matched the schema of `not`.
    NotSchemaMatched,
    /// The object had fewer members than `minProperties`.
    TooFewProperties {
        /// The schema's `minProperties`.
        min_properties: u64,
        /// Number of members in the instance.
        actual_count: u64,
    },
    /// The object had more members than `maxProperties`.
    TooManyProperties {
        /// The schema's `maxProperties`.
        max_properties: u64,
        /// Number of members in the instance.
        actual_count: u64,
    },
    /// A property that `dependentRequired` (or the array form of `dependencies`) requires,
    /// because another property is present, was absent.
    MissingDependentProperty {
        /// The missing property.
        property: String,
        /// The present property that requires it.
        required_by: String,
    },
    /// The object does not match the schema that the `requires` (drafts 0 to 2) of a member asks
    /// for, whose errors are reported at another location: each schema is reported in full once
    /// for an object, the first time a `requires` asks for it.
    UnmetRequires {
        /// The member.
        property: String,
    },
    /// A member name failed the `propertyNames` schema.
    InvalidPropertyName {
        /// The member name.
        property: String,
    },
    /// Fewer items matched `contains` than `minContains` (1 when absent) requires.
    TooFewContains {
        /// The required minimum.
        min_contains: u64,
        /// Number of items that matched.
        match_count: u64,
    },
    /// More items matched `contains` than `maxContains` allows.
    TooManyContains {
        /// The schema's `maxContains`.
        max_contains: u64,
        /// Number of items that matched.
        match_count: u64,
    },
    /// Schema had `unevaluatedProperties: false` and no other keyword evaluated this member.
    DisallowedUnevaluatedProperty {
        /// The member name.
        property: String,
    },
    /// Evaluation re-entered the same `$ref` target at the same instance location without
    /// consuming any of the instance (an in-place loop such as
    /// `{"anyOf": [{"type": "string"}, {"$ref": "#"}]}`), so that branch fails.
    RefCycle {
        /// The `$ref` (or `$dynamicRef` / `$recursiveRef`) that closed the loop.
        ref_str: String,
    },
    /// The `requires` (drafts 0 to 2) in the schema of a member led back to itself on the same
    /// object, through a keyword that fails when something holds: `not`, `if` or
    /// `oneOf`, of a later draft. Neither answer is then right, so evaluation ends and this error
    /// is its whole result.
    UndecidableRequires {
        /// The member.
        property: String,
    },
    /// Evaluation nested deeper than the validator's depth guard (deeply nested instances under
    /// a recursive schema), which stops before the native stack can overflow.
    DepthLimitExceeded {
        /// The depth limit.
        limit: usize,
    },
    /// A `pattern` or `patternProperties` pattern with a loop inside a loop was not matched
    /// against a string because the match was estimated to need more memory than the ECMA-262
    /// engine's limit (64 MiB). Like [`ValidationErrorKind::DepthLimitExceeded`], a crash guard:
    /// it is the whole result, never one failed branch. `RegexEngine::Linear` (the
    /// `linear-regex` feature) matches such strings in bounded memory.
    PatternMemoryLimitExceeded {
        /// The pattern, as written in the schema.
        pattern: Arc<str>,
        /// The string's length in bytes (the string itself is left out: it is large).
        length: usize,
        /// The memory limit, in bytes.
        limit: usize,
    },
    /// The instance has more errors than the validator records
    /// ([`CompiledSchemaBuilder::error_limit`](super::CompiledSchemaBuilder::error_limit)), so
    /// the list this error ends is incomplete. Its locations are the root's.
    ErrorLimitReached {
        /// The error limit.
        limit: usize,
    },
    /// Schema had `anyOf` or `oneOf` (the keyword location says which) but the instance did not
    /// validate against any of the subschemas.
    NoSubschemaMatched {
        /// Number of subschemas in the anyOf / oneOf (for user-facing context).
        subschema_count: usize,
        /// Why each subschema failed: every error of every branch, in branch order (each with
        /// its own keyword location, under `/anyOf/<i>` or `/oneOf/<i>`).
        causes: Vec<ValidationError>,
    },
    /// Schema had `oneOf` but the instance validated against more than one subschema.
    MultipleSubschemasMatched {
        /// Number of subschemas in the oneOf (for user-facing context).
        subschema_count: usize,
        /// Number of subschemas that passed validation (must be >= 2 for this error).
        match_count: usize,
    },
}

/// The message alone, without a location.
impl fmt::Display for ValidationErrorKind {
    #[expect(clippy::too_many_lines)]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ValidationErrorKind::ExpectedObject { got, .. } => {
                write!(f, "expected object, got {got}")
            }
            ValidationErrorKind::ExpectedString { got, .. } => {
                write!(f, "expected string, got {got}")
            }
            ValidationErrorKind::ExpectedInteger { got, .. } => {
                write!(f, "expected integer, got {got}")
            }
            ValidationErrorKind::ExpectedNumber { got, .. } => {
                write!(f, "expected number, got {got}")
            }
            ValidationErrorKind::ExpectedArray { got, .. } => {
                write!(f, "expected array, got {got}")
            }
            ValidationErrorKind::ExpectedBoolean { got, .. } => {
                write!(f, "expected boolean, got {got}")
            }
            ValidationErrorKind::ExpectedNull { got, .. } => {
                write!(f, "expected null, got {got}")
            }
            ValidationErrorKind::ExpectedType { expected, got, .. } => {
                write!(f, "expected one of {expected}, got {got}")
            }
            ValidationErrorKind::FalseSchema => {
                write!(f, "no value is allowed here (schema is false)")
            }
            ValidationErrorKind::DuplicateArrayItems {
                duplicate_value, ..
            } => {
                write!(f, "array has duplicate items (value: {duplicate_value})")
            }
            ValidationErrorKind::TooFewItems {
                min_items,
                actual_count,
                ..
            } => {
                write!(
                    f,
                    "array has {actual_count} item(s), minimum is {min_items}"
                )
            }
            ValidationErrorKind::TooManyItems {
                max_items,
                actual_count,
                ..
            } => {
                write!(
                    f,
                    "array has {actual_count} item(s), maximum is {max_items}"
                )
            }
            ValidationErrorKind::MissingRequired { property, .. } => {
                write!(f, "missing required property \"{}\"", shown_key(property))
            }
            ValidationErrorKind::DisallowedAdditionalProperty { property, .. } => {
                write!(
                    f,
                    "additional property \"{}\" not allowed",
                    shown_key(property)
                )
            }
            ValidationErrorKind::NotInEnum {
                invalid_value,
                allowed,
                ..
            } => {
                let allowed_str: String = allowed.join(", ");
                write!(
                    f,
                    "value {invalid_value} not in enum (allowed: {allowed_str})"
                )
            }
            ValidationErrorKind::NotConst {
                expected, actual, ..
            } => {
                write!(
                    f,
                    "value {actual} does not match const (expected: {expected})"
                )
            }
            ValidationErrorKind::BelowMinimum {
                minimum, actual, ..
            } => {
                write!(f, "value {actual} is below minimum {minimum}")
            }
            ValidationErrorKind::AboveMaximum {
                maximum, actual, ..
            } => {
                write!(f, "value {actual} is above maximum {maximum}")
            }
            ValidationErrorKind::NotAboveExclusiveMinimum {
                exclusive_minimum,
                actual,
                ..
            } => {
                write!(
                    f,
                    "value {actual} is not above exclusiveMinimum {exclusive_minimum}"
                )
            }
            ValidationErrorKind::NotBelowExclusiveMaximum {
                exclusive_maximum,
                actual,
                ..
            } => {
                write!(
                    f,
                    "value {actual} is not below exclusiveMaximum {exclusive_maximum}"
                )
            }
            ValidationErrorKind::NotMultipleOf {
                multiple_of,
                actual,
                ..
            } => {
                write!(f, "value {actual} is not a multiple of {multiple_of}")
            }
            ValidationErrorKind::TooShort {
                min_length,
                actual_length,
                ..
            } => {
                write!(
                    f,
                    "string has {actual_length} code points, minLength is {min_length}"
                )
            }
            ValidationErrorKind::TooLong {
                max_length,
                actual_length,
                ..
            } => {
                write!(
                    f,
                    "string has {actual_length} code points, maxLength is {max_length}"
                )
            }
            ValidationErrorKind::PatternMismatch { pattern, value, .. } => {
                write!(f, "string \"{value}\" does not match pattern \"{pattern}\"")
            }
            ValidationErrorKind::InvalidFormat { format, value, .. } => match value {
                Value::String(s) => write!(f, "string \"{s}\" is not a valid {format}"),
                _ => write!(f, "{value} is not a valid {format}"),
            },
            ValidationErrorKind::Custom { message, .. } => f.write_str(message),
            ValidationErrorKind::InvalidContentEncoding {
                encoding, value, ..
            } => {
                write!(f, "string \"{value}\" is not valid {encoding}")
            }
            ValidationErrorKind::InvalidContentMediaType {
                media_type, value, ..
            } => {
                write!(
                    f,
                    "content of string \"{value}\" is not a valid {media_type} document"
                )
            }
            ValidationErrorKind::NotSchemaMatched => {
                write!(f, "instance matches the schema of not")
            }
            ValidationErrorKind::TooFewProperties {
                min_properties,
                actual_count,
                ..
            } => write!(
                f,
                "object has {actual_count} propert(ies), minimum is {min_properties}"
            ),
            ValidationErrorKind::TooManyProperties {
                max_properties,
                actual_count,
                ..
            } => write!(
                f,
                "object has {actual_count} propert(ies), maximum is {max_properties}"
            ),
            ValidationErrorKind::MissingDependentProperty {
                property,
                required_by,
                ..
            } => write!(
                f,
                "missing property \"{}\", required when \"{}\" is present",
                shown_key(property),
                shown_key(required_by)
            ),
            ValidationErrorKind::UnmetRequires { property } => write!(
                f,
                "object does not match what property \"{}\" requires; the errors are given where it was first checked",
                shown_key(property)
            ),
            ValidationErrorKind::InvalidPropertyName { property, .. } => {
                write!(
                    f,
                    "property name \"{}\" does not match propertyNames",
                    shown_key(property)
                )
            }
            ValidationErrorKind::TooFewContains {
                min_contains,
                match_count,
                ..
            } => write!(
                f,
                "{match_count} item(s) match contains, minimum is {min_contains}"
            ),
            ValidationErrorKind::TooManyContains {
                max_contains,
                match_count,
                ..
            } => write!(
                f,
                "{match_count} item(s) match contains, maximum is {max_contains}"
            ),
            ValidationErrorKind::DisallowedUnevaluatedProperty { property, .. } => {
                write!(
                    f,
                    "unevaluated property \"{}\" not allowed",
                    shown_key(property)
                )
            }
            ValidationErrorKind::RefCycle { ref_str, .. } => write!(
                f,
                "$ref \"{ref_str}\" loops back to itself without consuming the instance"
            ),
            ValidationErrorKind::UndecidableRequires { property } => write!(
                f,
                "requires of property \"{}\" loops back to itself through a keyword that fails when it holds",
                shown_key(property)
            ),
            ValidationErrorKind::DepthLimitExceeded { limit, .. } => {
                write!(f, "evaluation nested deeper than {limit} levels")
            }
            ValidationErrorKind::PatternMemoryLimitExceeded {
                pattern,
                length,
                limit,
            } => write!(
                f,
                "a {length}-byte string is too long to match against pattern \"{pattern}\" within {limit} bytes of memory"
            ),
            ValidationErrorKind::ErrorLimitReached { limit } => write!(
                f,
                "the error list is incomplete: more than {limit} error(s) found"
            ),
            ValidationErrorKind::NoSubschemaMatched {
                subschema_count, ..
            } => {
                write!(
                    f,
                    "instance does not match any of the {subschema_count} subschema(s)"
                )
            }
            ValidationErrorKind::MultipleSubschemasMatched {
                subschema_count,
                match_count,
                ..
            } => {
                write!(
                    f,
                    "instance matches {match_count} of the {subschema_count} oneOf subschema(s), exactly one required"
                )
            }
        }
    }
}

impl crate::diagnostics::HasDiagnostic for ValidateError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        match self {
            ValidateError::Schema(error) => error.diagnostic(),
            ValidateError::Instance(errors) => errors.first().map_or(
                crate::diagnostics::FALSE_SCHEMA,
                ValidationError::diagnostic,
            ),
        }
    }

    fn problems(&self) -> Vec<(&'static crate::diagnostics::Diagnostic, String)> {
        match self {
            ValidateError::Schema(error) => error.problems(),
            ValidateError::Instance(errors) => errors
                .iter()
                .flat_map(crate::diagnostics::HasDiagnostic::problems)
                .collect(),
        }
    }
}

impl crate::diagnostics::HasDiagnostic for SchemaError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        match self {
            SchemaError::Registry(errors) => errors.diagnostic(),
            SchemaError::Compile(errors) => errors.diagnostic(),
        }
    }

    fn problems(&self) -> Vec<(&'static crate::diagnostics::Diagnostic, String)> {
        match self {
            SchemaError::Registry(errors) => errors.problems(),
            SchemaError::Compile(errors) => errors.problems(),
        }
    }
}

/// The keyword's diagnostic, named for it (`minLength` is `min-length`). `anyOf` and `oneOf`, and
/// `contains` and `minContains`, report one kind each, told apart by the keyword's location.
impl crate::diagnostics::HasDiagnostic for ValidationError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        self.peek_kind().diagnostic(|| self.peek_keyword_location())
    }
}

impl ValidationErrorKind {
    /// The diagnostic of an error of this kind at `keyword_location`, which few kinds need.
    pub(super) fn diagnostic<'l, F>(&self, keyword_location: F) -> &'static Diagnostic
    where
        F: Fn() -> Cow<'l, JsonPointer>,
    {
        let is_last = |keyword: &str| keyword_location().last_segment() == Some(keyword);
        match self {
            ValidationErrorKind::ExpectedObject { .. }
            | ValidationErrorKind::ExpectedString { .. }
            | ValidationErrorKind::ExpectedInteger { .. }
            | ValidationErrorKind::ExpectedNumber { .. }
            | ValidationErrorKind::ExpectedArray { .. }
            | ValidationErrorKind::ExpectedBoolean { .. }
            | ValidationErrorKind::ExpectedNull { .. }
            | ValidationErrorKind::ExpectedType { .. } => crate::diagnostics::TYPE,
            ValidationErrorKind::FalseSchema => false_schema_diagnostic(&keyword_location()),
            ValidationErrorKind::DuplicateArrayItems { .. } => crate::diagnostics::UNIQUE_ITEMS,
            ValidationErrorKind::TooFewItems { .. } => crate::diagnostics::MIN_ITEMS,
            ValidationErrorKind::TooManyItems { .. } => crate::diagnostics::MAX_ITEMS,
            ValidationErrorKind::MissingRequired { .. } => crate::diagnostics::REQUIRED,
            ValidationErrorKind::DisallowedAdditionalProperty { .. } => {
                crate::diagnostics::ADDITIONAL_PROPERTIES
            }
            ValidationErrorKind::NotInEnum { .. } => crate::diagnostics::ENUM,
            ValidationErrorKind::NotConst { .. } => crate::diagnostics::CONST,
            ValidationErrorKind::BelowMinimum { .. } => crate::diagnostics::MINIMUM,
            ValidationErrorKind::AboveMaximum { .. } => crate::diagnostics::MAXIMUM,
            ValidationErrorKind::NotAboveExclusiveMinimum { .. } => {
                crate::diagnostics::EXCLUSIVE_MINIMUM
            }
            ValidationErrorKind::NotBelowExclusiveMaximum { .. } => {
                crate::diagnostics::EXCLUSIVE_MAXIMUM
            }
            ValidationErrorKind::NotMultipleOf { .. } => crate::diagnostics::MULTIPLE_OF,
            ValidationErrorKind::TooShort { .. } => crate::diagnostics::MIN_LENGTH,
            ValidationErrorKind::TooLong { .. } => crate::diagnostics::MAX_LENGTH,
            ValidationErrorKind::PatternMismatch { .. } => crate::diagnostics::PATTERN,
            ValidationErrorKind::InvalidFormat { .. } => crate::diagnostics::FORMAT,
            ValidationErrorKind::Custom { .. } => crate::diagnostics::CUSTOM_KEYWORD,
            ValidationErrorKind::InvalidContentEncoding { .. } => {
                crate::diagnostics::CONTENT_ENCODING
            }
            ValidationErrorKind::InvalidContentMediaType { .. } => {
                crate::diagnostics::CONTENT_MEDIA_TYPE
            }
            ValidationErrorKind::NotSchemaMatched => crate::diagnostics::NOT,
            ValidationErrorKind::TooFewProperties { .. } => crate::diagnostics::MIN_PROPERTIES,
            ValidationErrorKind::TooManyProperties { .. } => crate::diagnostics::MAX_PROPERTIES,
            ValidationErrorKind::MissingDependentProperty { .. } => {
                crate::diagnostics::DEPENDENT_REQUIRED
            }
            ValidationErrorKind::UnmetRequires { .. } => crate::diagnostics::DEPENDENT_SCHEMAS,
            ValidationErrorKind::InvalidPropertyName { .. } => crate::diagnostics::PROPERTY_NAMES,
            ValidationErrorKind::TooFewContains { .. } if is_last("minContains") => {
                crate::diagnostics::MIN_CONTAINS
            }
            ValidationErrorKind::TooFewContains { .. } => crate::diagnostics::CONTAINS,
            ValidationErrorKind::TooManyContains { .. } => crate::diagnostics::MAX_CONTAINS,
            ValidationErrorKind::DisallowedUnevaluatedProperty { .. } => {
                crate::diagnostics::UNEVALUATED_PROPERTIES
            }
            ValidationErrorKind::RefCycle { .. }
            | ValidationErrorKind::UndecidableRequires { .. } => crate::diagnostics::REF_CYCLE,
            ValidationErrorKind::DepthLimitExceeded { .. } => {
                crate::diagnostics::INSTANCE_DEPTH_LIMIT
            }
            ValidationErrorKind::PatternMemoryLimitExceeded { .. } => {
                crate::diagnostics::PATTERN_MEMORY_LIMIT
            }
            ValidationErrorKind::ErrorLimitReached { .. } => crate::diagnostics::ERROR_LIMIT,
            ValidationErrorKind::NoSubschemaMatched { .. } if is_last("oneOf") => {
                crate::diagnostics::ONE_OF
            }
            ValidationErrorKind::NoSubschemaMatched { .. } => crate::diagnostics::ANY_OF,
            ValidationErrorKind::MultipleSubschemasMatched { .. } => crate::diagnostics::ONE_OF,
        }
    }
}

/// The diagnostic of a `false` subschema that rejected an instance, named for the keyword it sits
/// under (`items: false` is `items`, a `false` property schema is `properties`), or `false-schema`
/// for the root and keywords without a code of their own. Walks the keyword location from the
/// root, so a property named like a keyword (`/properties/items`) is read as a property.
fn false_schema_diagnostic(location: &JsonPointer) -> &'static crate::diagnostics::Diagnostic {
    let mut segments = location.segments().peekable();
    let mut keyword: Option<&str> = None;
    let mut member: bool = false;
    while let Some(segment) = segments.next() {
        keyword = Some(segment);
        let tuple_items: bool = segment == "items"
            && segments
                .peek()
                .is_some_and(|next| !next.is_empty() && next.bytes().all(|b| b.is_ascii_digit()));
        let takes_member: bool = tuple_items
            || matches!(
                segment,
                "properties"
                    | "patternProperties"
                    | "dependentSchemas"
                    | "dependencies"
                    | "$defs"
                    | "definitions"
                    | "allOf"
                    | "anyOf"
                    | "oneOf"
                    | "prefixItems"
            );
        member = takes_member && segments.next().is_some();
    }
    match (keyword, member) {
        (Some("items"), _) => crate::diagnostics::ITEMS,
        (Some("prefixItems"), true) => crate::diagnostics::PREFIX_ITEMS,
        (Some("additionalItems"), false) => crate::diagnostics::ADDITIONAL_ITEMS,
        (Some("unevaluatedItems"), false) => crate::diagnostics::UNEVALUATED_ITEMS,
        (Some("properties"), true) => crate::diagnostics::PROPERTIES,
        (Some("patternProperties"), true) => crate::diagnostics::PATTERN_PROPERTIES,
        (Some("dependentSchemas" | "dependencies"), true) => crate::diagnostics::DEPENDENT_SCHEMAS,
        _ => crate::diagnostics::FALSE_SCHEMA,
    }
}

impl crate::diagnostics::HasDiagnostic for MaskedValidationError<'_> {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        self.0.diagnostic()
    }
}

/// Errors cross threads: checked when compiling.
const _: () = {
    const fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<ValidationError>();
};
