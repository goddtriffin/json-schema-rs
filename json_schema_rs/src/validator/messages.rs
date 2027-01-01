//! Custom and localised error messages ([`ErrorMessages`]).

use super::{ValidationError, ValidationErrorKind};
use crate::error_list::ErrorList;
use crate::shown::shown_key;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

/// Message templates that replace the default message of chosen kinds of [`ValidationError`],
/// for wording of your own or another language. Kinds without a template keep the default.
///
/// A template is keyed by the name of its [`ValidationErrorKind`] variant (`"AboveMaximum"`), and
/// its placeholders are that variant's fields (`{maximum}`, `{actual}`), written as the default
/// message writes them; `{{` and `}}` are literal braces. `NoSubschemaMatched`'s `causes` is not a
/// placeholder. A template that names an unknown kind or placeholder, or has an unmatched brace,
/// is refused when it is set, so rendering cannot fail.
///
/// The keys and placeholders are the Rust names of the variants and fields, so a release that
/// renames a variant or field renames its key or placeholder too, and a template file using the
/// old name is then refused rather than silently ignored.
///
/// Templates change only how an error is displayed, through
/// [`ValidationError::with_messages`] (with its instance location, like the error's own
/// [`Display`](fmt::Display)) or [`ValidationErrorKind::with_messages`] (the message alone).
/// Validation, the errors and their default display are untouched, so templates cost nothing
/// until an error is displayed with them. For wording that needs logic (plurals, a value's
/// type), match on [`ValidationError::kind`] instead.
///
/// ```
/// use json_schema_rs::{CompiledSchema, ErrorMessages, Registry, Schema, ValidationError};
/// use serde_json::json;
///
/// let german: ErrorMessages = ErrorMessages::try_from(&json!({
///     "AboveMaximum": "Wert {actual} ist größer als das Maximum {maximum}",
///     "MissingRequired": "Pflichtfeld \"{property}\" fehlt",
/// }))
/// .unwrap();
/// let schema: Schema = Schema::try_from(&json!({
///     "properties": {"age": {"maximum": 10}},
///     "required": ["name"],
/// }))
/// .unwrap();
/// let registry: Registry = Registry::new(&schema).unwrap();
/// let compiled: CompiledSchema = CompiledSchema::new(&registry).unwrap();
/// let errors: Vec<ValidationError> = compiled.validate(&json!({"age": 15})).unwrap_err();
/// let lines: Vec<String> = errors
///     .iter()
///     .map(|error| error.with_messages(&german).to_string())
///     .collect();
/// assert_eq!(
///     vec![
///         "root: Pflichtfeld \"name\" fehlt".to_string(),
///         "/age: Wert 15 ist größer als das Maximum 10".to_string(),
///     ],
///     lines
/// );
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ErrorMessages {
    /// The parsed template of each kind that has one, by kind name.
    templates: BTreeMap<&'static str, Template>,
}

impl ErrorMessages {
    /// No templates: every error keeps its default message.
    #[must_use]
    pub fn new() -> ErrorMessages {
        ErrorMessages::default()
    }

    /// Sets the template of the error kind `kind` (a [`ValidationErrorKind`] variant name),
    /// replacing any template it had.
    ///
    /// # Errors
    ///
    /// Every problem with `kind` or `template`: an unknown kind, an unknown placeholder, an
    /// unmatched brace. The templates are unchanged then.
    pub fn set(&mut self, kind: &str, template: &str) -> Result<(), ErrorMessagesErrors> {
        let (kind, fields): (&'static str, &'static [&'static str]) = kind_fields(kind)
            .ok_or_else(|| {
                ErrorList::new(ErrorMessagesError::UnknownKind {
                    kind: kind.to_string(),
                    suggestion: closest_kind(kind),
                })
            })?;
        let template: Template = Template::parse(kind, fields, template)?;
        self.templates.insert(kind, template);
        Ok(())
    }
}

/// Templates from a JSON object of template strings keyed by kind name
/// (`{"AboveMaximum": "{actual} is too big"}`), as [`ErrorMessages::set`] takes them.
impl TryFrom<&Value> for ErrorMessages {
    type Error = ErrorMessagesErrors;

    fn try_from(value: &Value) -> Result<ErrorMessages, ErrorMessagesErrors> {
        let Value::Object(object) = value else {
            return Err(ErrorList::new(ErrorMessagesError::NotAnObject));
        };
        let mut messages: ErrorMessages = ErrorMessages::new();
        let mut problems: Vec<ErrorMessagesError> = Vec::new();
        for (kind, template) in object {
            let Value::String(template) = template else {
                problems.push(ErrorMessagesError::NotAString { kind: kind.clone() });
                continue;
            };
            if let Err(errors) = messages.set(kind, template) {
                problems.extend(errors);
            }
        }
        match ErrorList::from_vec(problems) {
            Some(problems) => Err(problems),
            None => Ok(messages),
        }
    }
}

/// Every problem [`ErrorMessages`] found with the templates it was given.
pub type ErrorMessagesErrors = ErrorList<ErrorMessagesError>;

/// Why [`ErrorMessages`] refused a template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorMessagesError {
    /// The templates were not a JSON object.
    NotAnObject,
    /// A kind's template was not a string.
    NotAString {
        /// The kind.
        kind: String,
    },
    /// No [`ValidationErrorKind`] variant has this name.
    UnknownKind {
        /// The name.
        kind: String,
        /// The kind the name most likely meant (`"maximum"` or `"above_maximum"` for
        /// `AboveMaximum`), if one is close; without one, the message lists every kind.
        suggestion: Option<&'static str>,
    },
    /// The template names a placeholder its kind does not have.
    UnknownPlaceholder {
        /// The kind.
        kind: String,
        /// The placeholder, without its braces.
        placeholder: String,
        /// The kind's placeholders.
        known: &'static [&'static str],
    },
    /// A `{` without its `}`, or a `}` without its `{`.
    UnmatchedBrace {
        /// The kind.
        kind: String,
        /// The brace's byte offset in the template.
        offset: usize,
    },
}

impl fmt::Display for ErrorMessagesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ErrorMessagesError::NotAnObject => {
                f.write_str("error messages must be a JSON object of templates keyed by error kind")
            }
            ErrorMessagesError::NotAString { kind } => {
                write!(f, "the template for {} is not a string", shown_key(kind))
            }
            ErrorMessagesError::UnknownKind { kind, suggestion } => {
                write!(f, "unknown error kind \"{}\"", shown_key(kind))?;
                if let Some(suggestion) = suggestion {
                    return write!(f, " (did you mean {suggestion}?)");
                }
                f.write_str(" (the kinds are ")?;
                for (i, (name, _)) in KINDS.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    f.write_str(name)?;
                }
                f.write_str(")")
            }
            ErrorMessagesError::UnknownPlaceholder {
                kind,
                placeholder,
                known,
            } => {
                write!(
                    f,
                    "the template for {} has an unknown placeholder {{{}}}",
                    shown_key(kind),
                    shown_key(placeholder)
                )?;
                if known.is_empty() {
                    f.write_str(" (it has none)")
                } else {
                    write!(f, " (it has {{{}}})", known.join("}, {"))
                }
            }
            ErrorMessagesError::UnmatchedBrace { kind, offset } => {
                let kind: Cow<'_, str> = shown_key(kind);
                write!(
                    f,
                    "the template for {kind} has an unmatched brace at byte {offset} (write {{{{ or }}}} for a literal brace)"
                )
            }
        }
    }
}

impl std::error::Error for ErrorMessagesError {}

/// An error or its kind displayed with [`ErrorMessages`] (see
/// [`ValidationError::with_messages`] and [`ValidationErrorKind::with_messages`]).
#[derive(Debug, Clone, Copy)]
pub struct WithMessages<'a, T> {
    item: &'a T,
    messages: &'a ErrorMessages,
}

impl ValidationError {
    /// The error displayed with `messages`' template for its kind, or its default message when
    /// there is none: `/age: Wert 15 ist größer als das Maximum 10` for
    /// `/age: value 15 is above maximum 10`. The instance location is written as
    /// [`Display`](fmt::Display) writes it.
    #[must_use]
    pub fn with_messages<'a>(
        &'a self,
        messages: &'a ErrorMessages,
    ) -> WithMessages<'a, ValidationError> {
        WithMessages {
            item: self,
            messages,
        }
    }
}

impl ValidationErrorKind {
    /// The message alone, from `messages`' template for this kind, or the default message when
    /// there is none (see [`ErrorMessages`]).
    #[must_use]
    pub fn with_messages<'a>(
        &'a self,
        messages: &'a ErrorMessages,
    ) -> WithMessages<'a, ValidationErrorKind> {
        WithMessages {
            item: self,
            messages,
        }
    }
}

impl fmt::Display for WithMessages<'_, ValidationError> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (location, kind) = self.item.peek();
        write!(
            f,
            "{}: {}",
            location.display_root_or_path(),
            kind.with_messages(self.messages)
        )
    }
}

impl fmt::Display for WithMessages<'_, ValidationErrorKind> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.messages.templates.get(kind_name(self.item)) {
            Some(template) => template.write(self.item, f),
            None => fmt::Display::fmt(self.item, f),
        }
    }
}

/// A parsed template: literal text and placeholders, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Template {
    pieces: Vec<Piece>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    Text(String),
    Field(&'static str),
}

impl Template {
    /// Parses `template` for the kind `kind`, whose placeholders are `fields`.
    fn parse(
        kind: &str,
        fields: &'static [&'static str],
        template: &str,
    ) -> Result<Template, ErrorMessagesErrors> {
        let mut pieces: Vec<Piece> = Vec::new();
        let mut problems: Vec<ErrorMessagesError> = Vec::new();
        let mut text: String = String::new();
        let mut rest = template.char_indices().peekable();
        while let Some((offset, c)) = rest.next() {
            match c {
                '{' | '}' if rest.peek().map(|&(_, next)| next) == Some(c) => {
                    rest.next();
                    text.push(c);
                }
                '{' => {
                    let start: usize = offset + 1;
                    let Some(len) = template[start..].find('}') else {
                        problems.push(ErrorMessagesError::UnmatchedBrace {
                            kind: kind.to_string(),
                            offset,
                        });
                        break;
                    };
                    let name: &str = &template[start..start + len];
                    while rest.next_if(|&(at, _)| at <= start + len).is_some() {}
                    match fields.iter().find(|field| **field == name) {
                        Some(field) => {
                            if !text.is_empty() {
                                pieces.push(Piece::Text(std::mem::take(&mut text)));
                            }
                            pieces.push(Piece::Field(field));
                        }
                        None => problems.push(ErrorMessagesError::UnknownPlaceholder {
                            kind: kind.to_string(),
                            placeholder: name.to_string(),
                            known: fields,
                        }),
                    }
                }
                '}' => problems.push(ErrorMessagesError::UnmatchedBrace {
                    kind: kind.to_string(),
                    offset,
                }),
                _ => text.push(c),
            }
        }
        if !text.is_empty() {
            pieces.push(Piece::Text(text));
        }
        match ErrorList::from_vec(problems) {
            Some(problems) => Err(problems),
            None => Ok(Template { pieces }),
        }
    }

    /// Writes the template for `kind`, which is of the kind it was parsed for.
    fn write(&self, kind: &ValidationErrorKind, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for piece in &self.pieces {
            match piece {
                Piece::Text(text) => f.write_str(text)?,
                Piece::Field(name) => write_field(kind, name, f)
                    .unwrap_or_else(|| unreachable!("a template's fields are its kind's"))?,
            }
        }
        Ok(())
    }
}

/// Every [`ValidationErrorKind`] variant's name and placeholders.
const KINDS: &[(&str, &[&str])] = &[
    ("ExpectedObject", &["got"]),
    ("ExpectedString", &["got"]),
    ("ExpectedInteger", &["got"]),
    ("ExpectedNumber", &["got"]),
    ("ExpectedArray", &["got"]),
    ("ExpectedBoolean", &["got"]),
    ("ExpectedNull", &["got"]),
    ("ExpectedType", &["expected", "got"]),
    ("FalseSchema", &[]),
    ("DuplicateArrayItems", &["duplicate_value"]),
    ("TooFewItems", &["min_items", "actual_count"]),
    ("TooManyItems", &["max_items", "actual_count"]),
    ("MissingRequired", &["property"]),
    ("DisallowedAdditionalProperty", &["property"]),
    ("NotInEnum", &["invalid_value", "allowed"]),
    ("NotConst", &["expected", "actual"]),
    ("BelowMinimum", &["minimum", "actual"]),
    ("AboveMaximum", &["maximum", "actual"]),
    ("NotAboveExclusiveMinimum", &["exclusive_minimum", "actual"]),
    ("NotBelowExclusiveMaximum", &["exclusive_maximum", "actual"]),
    ("NotMultipleOf", &["multiple_of", "actual"]),
    ("TooShort", &["min_length", "actual_length"]),
    ("TooLong", &["max_length", "actual_length"]),
    ("PatternMismatch", &["pattern", "value"]),
    ("InvalidFormat", &["format", "value"]),
    ("Custom", &["keyword", "message"]),
    ("InvalidContentEncoding", &["encoding", "value"]),
    ("InvalidContentMediaType", &["media_type", "value"]),
    ("NotSchemaMatched", &[]),
    ("TooFewProperties", &["min_properties", "actual_count"]),
    ("TooManyProperties", &["max_properties", "actual_count"]),
    ("MissingDependentProperty", &["property", "required_by"]),
    ("UnmetRequires", &["property"]),
    ("InvalidPropertyName", &["property"]),
    ("TooFewContains", &["min_contains", "match_count"]),
    ("TooManyContains", &["max_contains", "match_count"]),
    ("DisallowedUnevaluatedProperty", &["property"]),
    ("RefCycle", &["ref_str"]),
    ("UndecidableRequires", &["property"]),
    ("DepthLimitExceeded", &["limit"]),
    (
        "PatternMemoryLimitExceeded",
        &["pattern", "length", "limit"],
    ),
    ("ErrorLimitReached", &["limit"]),
    ("NoSubschemaMatched", &["subschema_count"]),
    (
        "MultipleSubschemasMatched",
        &["subschema_count", "match_count"],
    ),
];

/// The kind `name` most likely meant: the kind it names ignoring case, `_` and `-`
/// (`"above_maximum"`); else the shortest kind whose name contains it (`"maximum"` for
/// `AboveMaximum`); else the kind at most two edits away (`"AboveMaximun"`). Ties go to the first
/// in [`KINDS`].
fn closest_kind(name: &str) -> Option<&'static str> {
    let wanted: String = name
        .chars()
        .filter(|c| !matches!(c, '_' | '-'))
        .flat_map(char::to_lowercase)
        .collect();
    let lower = |kind: &str| kind.to_lowercase();
    let names = || KINDS.iter().map(|(kind, _)| *kind);
    if let Some(kind) = names().find(|kind| lower(kind) == wanted) {
        return Some(kind);
    }
    if wanted.chars().count() >= 3
        && let Some(kind) = names()
            .filter(|kind| lower(kind).contains(&wanted))
            .min_by_key(|kind| kind.len())
    {
        return Some(kind);
    }
    names()
        .map(|kind| (edit_distance(&lower(kind), &wanted), kind))
        .filter(|(distance, _)| *distance <= 2)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, kind)| kind)
}

/// The Levenshtein distance between `a` and `b`, in chars.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal: usize = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let above: usize = row[j + 1];
            row[j + 1] = (above + 1)
                .min(row[j] + 1)
                .min(diagonal + usize::from(ca != *cb));
            diagonal = above;
        }
    }
    row[b.len()]
}

/// The kind named `name` and its placeholders.
fn kind_fields(name: &str) -> Option<(&'static str, &'static [&'static str])> {
    KINDS.iter().copied().find(|(kind, _)| *kind == name)
}

/// The name of `kind`'s variant, its key in [`ErrorMessages`].
fn kind_name(kind: &ValidationErrorKind) -> &'static str {
    match kind {
        ValidationErrorKind::ExpectedObject { .. } => "ExpectedObject",
        ValidationErrorKind::ExpectedString { .. } => "ExpectedString",
        ValidationErrorKind::ExpectedInteger { .. } => "ExpectedInteger",
        ValidationErrorKind::ExpectedNumber { .. } => "ExpectedNumber",
        ValidationErrorKind::ExpectedArray { .. } => "ExpectedArray",
        ValidationErrorKind::ExpectedBoolean { .. } => "ExpectedBoolean",
        ValidationErrorKind::ExpectedNull { .. } => "ExpectedNull",
        ValidationErrorKind::ExpectedType { .. } => "ExpectedType",
        ValidationErrorKind::FalseSchema => "FalseSchema",
        ValidationErrorKind::DuplicateArrayItems { .. } => "DuplicateArrayItems",
        ValidationErrorKind::TooFewItems { .. } => "TooFewItems",
        ValidationErrorKind::TooManyItems { .. } => "TooManyItems",
        ValidationErrorKind::MissingRequired { .. } => "MissingRequired",
        ValidationErrorKind::DisallowedAdditionalProperty { .. } => "DisallowedAdditionalProperty",
        ValidationErrorKind::NotInEnum { .. } => "NotInEnum",
        ValidationErrorKind::NotConst { .. } => "NotConst",
        ValidationErrorKind::BelowMinimum { .. } => "BelowMinimum",
        ValidationErrorKind::AboveMaximum { .. } => "AboveMaximum",
        ValidationErrorKind::NotAboveExclusiveMinimum { .. } => "NotAboveExclusiveMinimum",
        ValidationErrorKind::NotBelowExclusiveMaximum { .. } => "NotBelowExclusiveMaximum",
        ValidationErrorKind::NotMultipleOf { .. } => "NotMultipleOf",
        ValidationErrorKind::TooShort { .. } => "TooShort",
        ValidationErrorKind::TooLong { .. } => "TooLong",
        ValidationErrorKind::PatternMismatch { .. } => "PatternMismatch",
        ValidationErrorKind::InvalidFormat { .. } => "InvalidFormat",
        ValidationErrorKind::Custom { .. } => "Custom",
        ValidationErrorKind::InvalidContentEncoding { .. } => "InvalidContentEncoding",
        ValidationErrorKind::InvalidContentMediaType { .. } => "InvalidContentMediaType",
        ValidationErrorKind::NotSchemaMatched => "NotSchemaMatched",
        ValidationErrorKind::TooFewProperties { .. } => "TooFewProperties",
        ValidationErrorKind::TooManyProperties { .. } => "TooManyProperties",
        ValidationErrorKind::MissingDependentProperty { .. } => "MissingDependentProperty",
        ValidationErrorKind::UnmetRequires { .. } => "UnmetRequires",
        ValidationErrorKind::InvalidPropertyName { .. } => "InvalidPropertyName",
        ValidationErrorKind::TooFewContains { .. } => "TooFewContains",
        ValidationErrorKind::TooManyContains { .. } => "TooManyContains",
        ValidationErrorKind::DisallowedUnevaluatedProperty { .. } => {
            "DisallowedUnevaluatedProperty"
        }
        ValidationErrorKind::RefCycle { .. } => "RefCycle",
        ValidationErrorKind::UndecidableRequires { .. } => "UndecidableRequires",
        ValidationErrorKind::DepthLimitExceeded { .. } => "DepthLimitExceeded",
        ValidationErrorKind::PatternMemoryLimitExceeded { .. } => "PatternMemoryLimitExceeded",
        ValidationErrorKind::ErrorLimitReached { .. } => "ErrorLimitReached",
        ValidationErrorKind::NoSubschemaMatched { .. } => "NoSubschemaMatched",
        ValidationErrorKind::MultipleSubschemasMatched { .. } => "MultipleSubschemasMatched",
    }
}

/// Writes `kind`'s field `name` as its default message writes it; `None` when the kind has no
/// such field.
#[expect(clippy::too_many_lines)]
fn write_field(
    kind: &ValidationErrorKind,
    name: &str,
    f: &mut fmt::Formatter<'_>,
) -> Option<fmt::Result> {
    use ValidationErrorKind as K;
    let shown: &dyn fmt::Display = match (kind, name) {
        (
            K::ExpectedObject { got }
            | K::ExpectedString { got }
            | K::ExpectedInteger { got }
            | K::ExpectedNumber { got }
            | K::ExpectedArray { got }
            | K::ExpectedBoolean { got }
            | K::ExpectedNull { got }
            | K::ExpectedType { got, .. },
            "got",
        ) => got,
        (K::ExpectedType { expected, .. }, "expected") => expected,
        (K::DuplicateArrayItems { duplicate_value }, "duplicate_value") => duplicate_value,
        (K::TooFewItems { min_items, .. }, "min_items") => min_items,
        (K::TooManyItems { max_items, .. }, "max_items") => max_items,
        (
            K::TooFewItems { actual_count, .. }
            | K::TooManyItems { actual_count, .. }
            | K::TooFewProperties { actual_count, .. }
            | K::TooManyProperties { actual_count, .. },
            "actual_count",
        ) => actual_count,
        (
            K::MissingRequired { property }
            | K::DisallowedAdditionalProperty { property }
            | K::MissingDependentProperty { property, .. }
            | K::UnmetRequires { property }
            | K::InvalidPropertyName { property }
            | K::DisallowedUnevaluatedProperty { property }
            | K::UndecidableRequires { property },
            "property",
        ) => return Some(f.write_str(&shown_key(property))),
        (K::NotInEnum { invalid_value, .. }, "invalid_value") => invalid_value,
        (K::NotInEnum { allowed, .. }, "allowed") => {
            return Some(write_list(allowed, f));
        }
        (K::NotConst { expected, .. }, "expected") => expected,
        (K::NotConst { actual, .. }, "actual") => actual,
        (K::BelowMinimum { minimum, .. }, "minimum") => minimum,
        (K::AboveMaximum { maximum, .. }, "maximum") => maximum,
        (
            K::NotAboveExclusiveMinimum {
                exclusive_minimum, ..
            },
            "exclusive_minimum",
        ) => exclusive_minimum,
        (
            K::NotBelowExclusiveMaximum {
                exclusive_maximum, ..
            },
            "exclusive_maximum",
        ) => exclusive_maximum,
        (K::NotMultipleOf { multiple_of, .. }, "multiple_of") => multiple_of,
        (
            K::BelowMinimum { actual, .. }
            | K::AboveMaximum { actual, .. }
            | K::NotAboveExclusiveMinimum { actual, .. }
            | K::NotBelowExclusiveMaximum { actual, .. }
            | K::NotMultipleOf { actual, .. },
            "actual",
        ) => actual,
        (K::TooShort { min_length, .. }, "min_length") => min_length,
        (K::TooLong { max_length, .. }, "max_length") => max_length,
        (K::TooShort { actual_length, .. } | K::TooLong { actual_length, .. }, "actual_length") => {
            actual_length
        }
        (
            K::PatternMismatch { pattern, .. } | K::PatternMemoryLimitExceeded { pattern, .. },
            "pattern",
        ) => pattern,
        (
            K::PatternMismatch { value, .. }
            | K::InvalidContentEncoding { value, .. }
            | K::InvalidContentMediaType { value, .. },
            "value",
        ) => value,
        (K::InvalidFormat { format, .. }, "format") => format,
        // A string is written without its quotes, as the default message quotes it itself.
        (K::InvalidFormat { value, .. }, "value") => match value {
            Value::String(value) => value as &dyn fmt::Display,
            value => value as &dyn fmt::Display,
        },
        (K::Custom { keyword, .. }, "keyword") => keyword,
        (K::Custom { message, .. }, "message") => message,
        (K::InvalidContentEncoding { encoding, .. }, "encoding") => encoding,
        (K::InvalidContentMediaType { media_type, .. }, "media_type") => media_type,
        (K::TooFewProperties { min_properties, .. }, "min_properties") => min_properties,
        (K::TooManyProperties { max_properties, .. }, "max_properties") => max_properties,
        (K::MissingDependentProperty { required_by, .. }, "required_by") => {
            return Some(f.write_str(&shown_key(required_by)));
        }
        (K::TooFewContains { min_contains, .. }, "min_contains") => min_contains,
        (K::TooManyContains { max_contains, .. }, "max_contains") => max_contains,
        (
            K::TooFewContains { match_count, .. } | K::TooManyContains { match_count, .. },
            "match_count",
        ) => match_count,
        (K::MultipleSubschemasMatched { match_count, .. }, "match_count") => match_count,
        (K::RefCycle { ref_str }, "ref_str") => ref_str,
        (
            K::DepthLimitExceeded { limit }
            | K::PatternMemoryLimitExceeded { limit, .. }
            | K::ErrorLimitReached { limit },
            "limit",
        ) => limit,
        (K::PatternMemoryLimitExceeded { length, .. }, "length") => length,
        (
            K::NoSubschemaMatched {
                subschema_count, ..
            }
            | K::MultipleSubschemasMatched {
                subschema_count, ..
            },
            "subschema_count",
        ) => subschema_count,
        _ => return None,
    };
    Some(fmt::Display::fmt(shown, f))
}

/// Writes `items` separated by `, `, as the default `enum` message lists them.
fn write_list(items: &[String], f: &mut fmt::Formatter<'_>) -> fmt::Result {
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            f.write_str(", ")?;
        }
        f.write_str(item)?;
    }
    Ok(())
}

impl crate::diagnostics::HasDiagnostic for ErrorMessagesError {
    fn diagnostic(&self) -> &'static crate::diagnostics::Diagnostic {
        crate::diagnostics::INVALID_ERROR_MESSAGES
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ErrorMessages, ErrorMessagesError, ErrorMessagesErrors, KINDS, closest_kind, kind_name,
    };
    use crate::json_pointer::JsonPointer;
    use crate::json_schema::{JsonSchemaSettings, JsonType, Schema, TypeSet};
    use crate::validator::{ValidationError, ValidationErrorKind, best_match, validate_usable};
    use serde_json::{Number, Value, json};
    use std::sync::Arc;

    fn messages(templates: &Value) -> ErrorMessages {
        ErrorMessages::try_from(templates).expect("valid templates")
    }

    /// Each error of validating `instance` against `schema`, displayed with `templates`.
    fn shown(schema: &Value, instance: &Value, templates: &Value) -> Vec<String> {
        let schema: Schema =
            Schema::new_from_serde_value(schema, &JsonSchemaSettings::default()).expect("schema");
        let messages: ErrorMessages = messages(templates);
        validate_usable(&schema, instance)
            .err()
            .unwrap_or_default()
            .iter()
            .map(|error| error.with_messages(&messages).to_string())
            .collect()
    }

    fn problems(templates: &Value) -> Vec<ErrorMessagesError> {
        ErrorMessages::try_from(templates)
            .err()
            .map_or_else(Vec::new, |errors: ErrorMessagesErrors| {
                errors.iter().cloned().collect()
            })
    }

    fn number(n: i64) -> Number {
        Number::from(n)
    }

    /// One error of every kind, with each field distinct.
    #[expect(clippy::too_many_lines, reason = "one sample per variant")]
    fn every_kind() -> Vec<ValidationErrorKind> {
        use ValidationErrorKind as K;
        let got = || "number".to_string();
        vec![
            K::ExpectedObject { got: got() },
            K::ExpectedString { got: got() },
            K::ExpectedInteger { got: got() },
            K::ExpectedNumber {
                got: "string".to_string(),
            },
            K::ExpectedArray { got: got() },
            K::ExpectedBoolean { got: got() },
            K::ExpectedNull { got: got() },
            K::ExpectedType {
                expected: TypeSet::empty()
                    .with(JsonType::Integer)
                    .with(JsonType::String),
                got: "null".to_string(),
            },
            K::FalseSchema,
            K::DuplicateArrayItems {
                duplicate_value: "1".to_string(),
            },
            K::TooFewItems {
                min_items: 2,
                actual_count: 1,
            },
            K::TooManyItems {
                max_items: 1,
                actual_count: 2,
            },
            K::MissingRequired {
                property: "a".to_string(),
            },
            K::DisallowedAdditionalProperty {
                property: "b".to_string(),
            },
            K::NotInEnum {
                invalid_value: "3".to_string(),
                allowed: Arc::from(vec!["1".to_string(), "\"x\"".to_string()]),
            },
            K::NotConst {
                expected: Arc::from("1"),
                actual: "2".to_string(),
            },
            K::BelowMinimum {
                minimum: number(5),
                actual: number(3),
            },
            K::AboveMaximum {
                maximum: number(9),
                actual: number(10),
            },
            K::NotAboveExclusiveMinimum {
                exclusive_minimum: number(5),
                actual: number(5),
            },
            K::NotBelowExclusiveMaximum {
                exclusive_maximum: number(9),
                actual: number(9),
            },
            K::NotMultipleOf {
                multiple_of: number(2),
                actual: number(3),
            },
            K::TooShort {
                min_length: 2,
                actual_length: 1,
            },
            K::TooLong {
                max_length: 1,
                actual_length: 2,
            },
            K::PatternMismatch {
                pattern: Arc::from("^a"),
                value: "b".to_string(),
            },
            K::InvalidFormat {
                format: "email".to_string(),
                value: json!("x"),
            },
            K::Custom {
                keyword: "even".to_string(),
                message: "3 is odd".to_string(),
            },
            K::InvalidContentEncoding {
                encoding: "base64".to_string(),
                value: "!".to_string(),
            },
            K::InvalidContentMediaType {
                media_type: "application/json".to_string(),
                value: "{".to_string(),
            },
            K::NotSchemaMatched,
            K::TooFewProperties {
                min_properties: 2,
                actual_count: 1,
            },
            K::TooManyProperties {
                max_properties: 1,
                actual_count: 2,
            },
            K::MissingDependentProperty {
                property: "c".to_string(),
                required_by: "d".to_string(),
            },
            K::UnmetRequires {
                property: "h".to_string(),
            },
            K::InvalidPropertyName {
                property: "e".to_string(),
            },
            K::TooFewContains {
                min_contains: 2,
                match_count: 1,
            },
            K::TooManyContains {
                max_contains: 1,
                match_count: 2,
            },
            K::DisallowedUnevaluatedProperty {
                property: "f".to_string(),
            },
            K::RefCycle {
                ref_str: "#".to_string(),
            },
            K::UndecidableRequires {
                property: "g".to_string(),
            },
            K::DepthLimitExceeded { limit: 64 },
            K::PatternMemoryLimitExceeded {
                pattern: Arc::from("(a*)*"),
                length: 100,
                limit: 50,
            },
            K::ErrorLimitReached { limit: 10 },
            K::NoSubschemaMatched {
                subschema_count: 2,
                causes: Vec::new(),
            },
            K::MultipleSubschemasMatched {
                subschema_count: 3,
                match_count: 2,
            },
        ]
    }

    // --- Kinds and placeholders ---

    #[test]
    fn kinds_table_names_every_kind_once_in_variant_order() {
        let expected: Vec<&str> = KINDS.iter().map(|(name, _)| *name).collect();
        let actual: Vec<&str> = every_kind().iter().map(kind_name).collect();
        assert_eq!(expected, actual);
    }

    /// Each variant of `ValidationErrorKind` and its fields, read from its source, so a variant or
    /// field added or renamed there fails [`kinds_table_matches_the_enum_source`] until [`KINDS`]
    /// follows.
    fn kinds_in_source() -> Vec<(String, Vec<String>)> {
        let source: &str = include_str!("error.rs");
        let start: usize = source
            .find("pub enum ValidationErrorKind {")
            .expect("the enum");
        let body: &str = &source[start..];
        let body: &str = &body[..body.find("\n}\n").expect("the enum's end")];
        let mut kinds: Vec<(String, Vec<String>)> = Vec::new();
        for line in body.lines().skip(1) {
            if let Some(variant) = line.strip_prefix("    ")
                && variant.starts_with(|c: char| c.is_ascii_uppercase())
            {
                let name: &str = variant.trim_end_matches([' ', '{', ',']);
                kinds.push((name.to_string(), Vec::new()));
            } else if let Some(field) = line.strip_prefix("        ")
                && let Some((field, _)) = field.split_once(':')
                && field.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                && field != "causes"
            {
                kinds
                    .last_mut()
                    .expect("a field follows its variant")
                    .1
                    .push(field.to_string());
            }
        }
        kinds
    }

    #[test]
    fn kinds_table_matches_the_enum_source() {
        let expected: Vec<(String, Vec<String>)> = kinds_in_source();
        let actual: Vec<(String, Vec<String>)> = KINDS
            .iter()
            .map(|(name, fields)| {
                (
                    (*name).to_string(),
                    fields.iter().map(ToString::to_string).collect(),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn every_placeholder_writes_its_field() {
        // Each kind's template is all of its placeholders, joined by `|`.
        let mut templates: ErrorMessages = ErrorMessages::new();
        for (kind, fields) in KINDS {
            let template: String = fields
                .iter()
                .map(|field| format!("{{{field}}}"))
                .collect::<Vec<String>>()
                .join("|");
            templates.set(kind, &template).expect("valid template");
        }
        let expected: Vec<&str> = vec![
            "number",
            "number",
            "number",
            "string",
            "number",
            "number",
            "number",
            "[integer, string]|null",
            "",
            "1",
            "2|1",
            "1|2",
            "a",
            "b",
            "3|1, \"x\"",
            "1|2",
            "5|3",
            "9|10",
            "5|5",
            "9|9",
            "2|3",
            "2|1",
            "1|2",
            "^a|b",
            "email|x",
            "even|3 is odd",
            "base64|!",
            "application/json|{",
            "",
            "2|1",
            "1|2",
            "c|d",
            "h",
            "e",
            "2|1",
            "1|2",
            "f",
            "#",
            "g",
            "64",
            "(a*)*|100|50",
            "10",
            "2",
            "3|2",
        ];
        let actual: Vec<String> = every_kind()
            .iter()
            .map(|kind| kind.with_messages(&templates).to_string())
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn no_templates_display_every_kind_as_its_default() {
        let empty: ErrorMessages = ErrorMessages::new();
        let expected: Vec<String> = every_kind().iter().map(ToString::to_string).collect();
        let actual: Vec<String> = every_kind()
            .iter()
            .map(|kind| kind.with_messages(&empty).to_string())
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn invalid_format_value_is_json_when_not_a_string() {
        let templates: ErrorMessages =
            messages(&json!({"InvalidFormat": "{value} ist kein {format}"}));
        let kind: ValidationErrorKind = ValidationErrorKind::InvalidFormat {
            format: "int32".to_string(),
            value: json!([1, "a"]),
        };
        let expected: String = "[1,\"a\"] ist kein int32".to_string();
        let actual: String = kind.with_messages(&templates).to_string();
        assert_eq!(expected, actual);
    }

    // --- Displaying errors ---

    #[test]
    fn error_without_templates_displays_as_default() {
        let schema: Value = json!({"properties": {"age": {"maximum": 10}}, "required": ["name"]});
        let instance: Value = json!({"age": 15});
        let expected: Vec<String> = vec![
            "root: missing required property \"name\"".to_string(),
            "/age: value 15 is above maximum 10".to_string(),
        ];
        let actual: Vec<String> = shown(&schema, &instance, &json!({}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn error_displays_custom_message() {
        let expected: Vec<String> = vec!["/age: must be at most 10".to_string()];
        let actual: Vec<String> = shown(
            &json!({"properties": {"age": {"maximum": 10}}}),
            &json!({"age": 15}),
            &json!({"AboveMaximum": "must be at most {maximum}"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn error_displays_localised_message() {
        let expected: Vec<String> = vec!["/age: Wert 15 ist größer als das Maximum 10".to_string()];
        let actual: Vec<String> = shown(
            &json!({"properties": {"age": {"maximum": 10}}}),
            &json!({"age": 15}),
            &json!({"AboveMaximum": "Wert {actual} ist größer als das Maximum {maximum}"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn kinds_without_template_keep_default_beside_those_with_one() {
        let expected: Vec<String> = vec![
            "root: missing required property \"name\"".to_string(),
            "/age: zu groß".to_string(),
        ];
        let actual: Vec<String> = shown(
            &json!({"properties": {"age": {"maximum": 10}}, "required": ["name"]}),
            &json!({"age": 15}),
            &json!({"AboveMaximum": "zu groß"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn template_keeps_literal_braces() {
        let expected: Vec<String> = vec!["root: {\"name\"} fehlt}".to_string()];
        let actual: Vec<String> = shown(
            &json!({"required": ["name"]}),
            &json!({}),
            &json!({"MissingRequired": "{{\"{property}\"}} fehlt}}"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn template_repeats_placeholder() {
        let expected: Vec<String> = vec!["root: name, name".to_string()];
        let actual: Vec<String> = shown(
            &json!({"required": ["name"]}),
            &json!({}),
            &json!({"MissingRequired": "{property}, {property}"}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn empty_template_displays_empty_message() {
        let expected: Vec<String> = vec!["root: ".to_string()];
        let actual: Vec<String> = shown(
            &json!({"required": ["name"]}),
            &json!({}),
            &json!({"MissingRequired": ""}),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn best_match_displays_with_templates() {
        let schema: Schema = Schema::new_from_serde_value(
            &json!({"oneOf": [
                {"properties": {"kind": {"const": "cat"}, "lives": {"maximum": 9}}},
                {"properties": {"kind": {"const": "dog"}}}
            ]}),
            &JsonSchemaSettings::default(),
        )
        .expect("schema");
        let errors: Vec<ValidationError> =
            validate_usable(&schema, &json!({"kind": "cat", "lives": 10}))
                .err()
                .unwrap_or_default();
        let templates: ErrorMessages = messages(&json!({"AboveMaximum": "höchstens {maximum}"}));
        let expected: Option<String> = Some("/lives: höchstens 9".to_string());
        let actual: Option<String> =
            best_match(&errors).map(|error| error.with_messages(&templates).to_string());
        assert_eq!(expected, actual);
    }

    #[test]
    fn error_at_nested_location_keeps_its_location() {
        let error: ValidationError = ValidationError::new(
            ValidationErrorKind::MissingRequired {
                property: "id".to_string(),
            },
            JsonPointer::try_from("/items/0").expect("pointer"),
            JsonPointer::try_from("/items/required").expect("pointer"),
        );
        let templates: ErrorMessages = messages(&json!({"MissingRequired": "{property} fehlt"}));
        let expected: String = "/items/0: id fehlt".to_string();
        let actual: String = error.with_messages(&templates).to_string();
        assert_eq!(expected, actual);
    }

    // --- Setting templates ---

    #[test]
    fn set_replaces_earlier_template() {
        let mut templates: ErrorMessages = ErrorMessages::new();
        templates
            .set("MissingRequired", "first {property}")
            .expect("valid");
        templates
            .set("MissingRequired", "second {property}")
            .expect("valid");
        let kind: ValidationErrorKind = ValidationErrorKind::MissingRequired {
            property: "a".to_string(),
        };
        let expected: String = "second a".to_string();
        let actual: String = kind.with_messages(&templates).to_string();
        assert_eq!(expected, actual);
    }

    #[test]
    fn failed_set_keeps_earlier_template() {
        let mut templates: ErrorMessages =
            messages(&json!({"MissingRequired": "{property} fehlt"}));
        let _ = templates.set("MissingRequired", "{nope}");
        let expected: ErrorMessages = messages(&json!({"MissingRequired": "{property} fehlt"}));
        assert_eq!(expected, templates);
    }

    #[test]
    fn set_refuses_unknown_kind() {
        let expected: Vec<ErrorMessagesError> = vec![ErrorMessagesError::UnknownKind {
            kind: "TooBig".to_string(),
            suggestion: None,
        }];
        let actual: Vec<ErrorMessagesError> = ErrorMessages::new()
            .set("TooBig", "x")
            .err()
            .map_or_else(Vec::new, |errors| errors.iter().cloned().collect());
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_kind_suggests_the_closest_kind() {
        let expected: Vec<Option<&str>> = vec![
            Some("AboveMaximum"),
            Some("AboveMaximum"),
            Some("AboveMaximum"),
            Some("BelowMinimum"),
            Some("MissingRequired"),
            Some("NotInEnum"),
            Some("ExpectedType"),
            None,
            None,
        ];
        let actual: Vec<Option<&str>> = [
            "maximum",
            "above_maximum",
            "AboveMaximun",
            "minimum",
            "required",
            "enum",
            "type",
            "Nope",
            "TooBig",
        ]
        .iter()
        .map(|name| closest_kind(name))
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn set_suggests_the_closest_kind() {
        let expected: Vec<ErrorMessagesError> = vec![ErrorMessagesError::UnknownKind {
            kind: "maximum".to_string(),
            suggestion: Some("AboveMaximum"),
        }];
        let actual: Vec<ErrorMessagesError> = ErrorMessages::new()
            .set("maximum", "x")
            .err()
            .map_or_else(Vec::new, |errors| errors.iter().cloned().collect());
        assert_eq!(expected, actual);
    }

    #[test]
    fn refuses_unknown_placeholder() {
        let expected: Vec<ErrorMessagesError> = vec![ErrorMessagesError::UnknownPlaceholder {
            kind: "AboveMaximum".to_string(),
            placeholder: "max".to_string(),
            known: &["maximum", "actual"],
        }];
        let actual: Vec<ErrorMessagesError> = problems(&json!({"AboveMaximum": "{max}"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn refuses_placeholder_on_kind_without_fields() {
        let expected: Vec<ErrorMessagesError> = vec![ErrorMessagesError::UnknownPlaceholder {
            kind: "FalseSchema".to_string(),
            placeholder: "value".to_string(),
            known: &[],
        }];
        let actual: Vec<ErrorMessagesError> = problems(&json!({"FalseSchema": "{value}"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn refuses_causes_placeholder() {
        let expected: Vec<ErrorMessagesError> = vec![ErrorMessagesError::UnknownPlaceholder {
            kind: "NoSubschemaMatched".to_string(),
            placeholder: "causes".to_string(),
            known: &["subschema_count"],
        }];
        let actual: Vec<ErrorMessagesError> = problems(&json!({"NoSubschemaMatched": "{causes}"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn refuses_unclosed_brace() {
        let expected: Vec<ErrorMessagesError> = vec![ErrorMessagesError::UnmatchedBrace {
            kind: "MissingRequired".to_string(),
            offset: 3,
        }];
        // The offset counts bytes: `é` is two.
        let actual: Vec<ErrorMessagesError> = problems(&json!({"MissingRequired": "é {property"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn refuses_unopened_brace() {
        let expected: Vec<ErrorMessagesError> = vec![ErrorMessagesError::UnmatchedBrace {
            kind: "MissingRequired".to_string(),
            offset: 10,
        }];
        let actual: Vec<ErrorMessagesError> =
            problems(&json!({"MissingRequired": "{property}} fehlt"}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn refuses_every_problem_of_every_template() {
        let expected: Vec<ErrorMessagesError> = vec![
            ErrorMessagesError::UnknownPlaceholder {
                kind: "AboveMaximum".to_string(),
                placeholder: "a".to_string(),
                known: &["maximum", "actual"],
            },
            ErrorMessagesError::UnmatchedBrace {
                kind: "AboveMaximum".to_string(),
                offset: 4,
            },
            ErrorMessagesError::NotAString {
                kind: "MissingRequired".to_string(),
            },
            ErrorMessagesError::UnknownKind {
                kind: "Nope".to_string(),
                suggestion: None,
            },
        ];
        let actual: Vec<ErrorMessagesError> = problems(&json!({
            "AboveMaximum": "{a} }",
            "MissingRequired": 1,
            "Nope": "x"
        }));
        assert_eq!(expected, actual);
    }

    #[test]
    fn refuses_templates_that_are_not_an_object() {
        let expected: Vec<ErrorMessagesError> = vec![ErrorMessagesError::NotAnObject];
        let actual: Vec<ErrorMessagesError> = problems(&json!(["AboveMaximum"]));
        assert_eq!(expected, actual);
    }

    #[test]
    fn empty_object_is_no_templates() {
        let expected: ErrorMessages = ErrorMessages::new();
        let actual: ErrorMessages = messages(&json!({}));
        assert_eq!(expected, actual);
    }

    #[test]
    fn problems_display_what_to_fix() {
        let expected: Vec<String> = vec![
            "error messages must be a JSON object of templates keyed by error kind".to_string(),
            "the template for MissingRequired is not a string".to_string(),
            format!(
                "unknown error kind \"Nope\" (the kinds are {})",
                KINDS
                    .iter()
                    .map(|(name, _)| *name)
                    .collect::<Vec<&str>>()
                    .join(", ")
            ),
            "unknown error kind \"maximum\" (did you mean AboveMaximum?)".to_string(),
            "the template for AboveMaximum has an unknown placeholder {max} (it has {maximum}, {actual})"
                .to_string(),
            "the template for FalseSchema has an unknown placeholder {value} (it has none)"
                .to_string(),
            "the template for AboveMaximum has an unmatched brace at byte 4 (write {{ or }} for a literal brace)"
                .to_string(),
        ];
        let actual: Vec<String> = [
            ErrorMessagesError::NotAnObject,
            ErrorMessagesError::NotAString {
                kind: "MissingRequired".to_string(),
            },
            ErrorMessagesError::UnknownKind {
                kind: "Nope".to_string(),
                suggestion: None,
            },
            ErrorMessagesError::UnknownKind {
                kind: "maximum".to_string(),
                suggestion: Some("AboveMaximum"),
            },
            ErrorMessagesError::UnknownPlaceholder {
                kind: "AboveMaximum".to_string(),
                placeholder: "max".to_string(),
                known: &["maximum", "actual"],
            },
            ErrorMessagesError::UnknownPlaceholder {
                kind: "FalseSchema".to_string(),
                placeholder: "value".to_string(),
                known: &[],
            },
            ErrorMessagesError::UnmatchedBrace {
                kind: "AboveMaximum".to_string(),
                offset: 4,
            },
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(expected, actual);
    }
}
