//! Reading an instance's JSON text: what a [`Value`] can no longer show is checked here.

use crate::diagnostics::{self, Diagnostic, HasDiagnostic};
use crate::json_schema::{
    is_repeated_key, schema_value_from_slice, schema_value_from_str, skip_bom, skip_bom_bytes,
};
use serde_json::Value;
use std::fmt;

/// How [`instance_value_from_str`] and [`instance_value_from_slice`] read an instance's text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstanceSettings {
    /// Whether a key repeated in one object is an error ([`InstanceParseError::DuplicateKey`]),
    /// at any depth and also when only its escapes differ (`"a"` and `"\u0061"`). Off by default:
    /// the last value is kept and the others are never validated, as `serde_json` reads JSON.
    ///
    /// JSON leaves a repeated key's meaning open ([RFC 8259 §4]), so a reader that keeps the first
    /// value sees another document than the one validated here. Turn it on for data from someone
    /// you do not trust, or that another program reads too.
    ///
    /// [RFC 8259 §4]: https://www.rfc-editor.org/rfc/rfc8259#section-4
    pub reject_duplicate_keys: bool,
}

impl InstanceSettings {
    /// Start a builder with all options unset (each option's default applies on
    /// [`build`](InstanceSettingsBuilder::build)).
    #[must_use]
    pub fn builder() -> InstanceSettingsBuilder {
        InstanceSettingsBuilder::default()
    }
}

/// Builder for [`InstanceSettings`].
#[derive(Debug, Clone, Default)]
pub struct InstanceSettingsBuilder {
    reject_duplicate_keys: Option<bool>,
}

impl InstanceSettingsBuilder {
    /// Sets [`InstanceSettings::reject_duplicate_keys`] (default `false`).
    #[must_use]
    pub fn reject_duplicate_keys(mut self, value: bool) -> Self {
        self.reject_duplicate_keys = Some(value);
        self
    }

    /// Build the settings, using the default for each option not set.
    #[must_use]
    pub fn build(self) -> InstanceSettings {
        InstanceSettings {
            reject_duplicate_keys: self.reject_duplicate_keys.unwrap_or(false),
        }
    }
}

/// Why an instance's text cannot be read.
///
/// New reasons may be added, so a `match` needs a wildcard arm.
#[derive(Debug)]
#[non_exhaustive]
pub enum InstanceParseError {
    /// The text is not JSON.
    InvalidJson(serde_json::Error),
    /// An object repeats a key and
    /// [`reject_duplicate_keys`](InstanceSettings::reject_duplicate_keys) is on. The message names
    /// the key; [`line`](serde_json::Error::line) and [`column`](serde_json::Error::column) are the
    /// end of its second occurrence. Reading stops there, so what follows may not even be JSON.
    DuplicateKey(serde_json::Error),
}

impl fmt::Display for InstanceParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InstanceParseError::InvalidJson(error) => write!(f, "invalid JSON: {error}"),
            InstanceParseError::DuplicateKey(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for InstanceParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            InstanceParseError::InvalidJson(error) | InstanceParseError::DuplicateKey(error) => {
                Some(error)
            }
        }
    }
}

impl HasDiagnostic for InstanceParseError {
    fn diagnostic(&self) -> &'static Diagnostic {
        match self {
            InstanceParseError::InvalidJson(_) => diagnostics::INVALID_JSON,
            InstanceParseError::DuplicateKey(_) => diagnostics::DUPLICATE_KEY,
        }
    }
}

/// Reads the JSON text of an instance as a [`Value`] to validate. One leading byte order mark is
/// skipped ([`skip_bom`]).
///
/// With the default settings this is `serde_json::from_str`. With
/// [`reject_duplicate_keys`](InstanceSettings::reject_duplicate_keys) a key repeated in one object
/// is an error, found in the same single read. Only text can be checked: in a `Value` a repeated
/// key can no longer be seen. JSON held in a string of the instance (`contentMediaType`) is a
/// string here, not an object, and is not checked.
///
/// ```
/// use json_schema_rs::{InstanceSettings, instance_value_from_str};
///
/// let text: &str = r#"{"age": "x", "age": 5}"#;
/// let kept = instance_value_from_str(text, &InstanceSettings::default());
/// assert_eq!(kept.expect("JSON"), serde_json::json!({"age": 5}));
///
/// let settings: InstanceSettings = InstanceSettings::builder()
///     .reject_duplicate_keys(true)
///     .build();
/// let actual: String = instance_value_from_str(text, &settings)
///     .expect_err("age is there twice")
///     .to_string();
/// assert_eq!(actual, "duplicate field `age` at line 1 column 18");
/// ```
///
/// # Errors
///
/// When the text is not JSON, nests deeper than `serde_json` reads (127 levels), or repeats a key
/// that `settings` reject.
// Inlined so that the default stays a direct `serde_json` call, compiled in the caller's crate:
// compiled here, it parses with a few percent more instructions.
#[inline]
pub fn instance_value_from_str(
    text: &str,
    settings: &InstanceSettings,
) -> Result<Value, InstanceParseError> {
    if settings.reject_duplicate_keys {
        schema_value_from_str(text).map_err(strict_error)
    } else {
        serde_json::from_str(skip_bom(text)).map_err(InstanceParseError::InvalidJson)
    }
}

/// [`instance_value_from_str`] for bytes not yet decoded.
///
/// # Errors
///
/// As [`instance_value_from_str`], and when a string is not UTF-8.
#[inline] // As `instance_value_from_str`.
pub fn instance_value_from_slice(
    bytes: &[u8],
    settings: &InstanceSettings,
) -> Result<Value, InstanceParseError> {
    if settings.reject_duplicate_keys {
        schema_value_from_slice(bytes).map_err(strict_error)
    } else {
        serde_json::from_slice(skip_bom_bytes(bytes)).map_err(InstanceParseError::InvalidJson)
    }
}

/// The error of the reader that refuses a repeated key, which refuses other text too.
fn strict_error(error: serde_json::Error) -> InstanceParseError {
    if is_repeated_key(&error) {
        InstanceParseError::DuplicateKey(error)
    } else {
        InstanceParseError::InvalidJson(error)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        InstanceParseError, InstanceSettings, instance_value_from_slice, instance_value_from_str,
    };
    use serde_json::{Value, json};

    fn strict() -> InstanceSettings {
        InstanceSettings::builder()
            .reject_duplicate_keys(true)
            .build()
    }

    /// What `text` reads as, from a string and from bytes: the value, or whether a repeated key
    /// was the problem, and the message.
    fn reads(text: &str, settings: &InstanceSettings) -> [Result<Value, (bool, String)>; 2] {
        [
            instance_value_from_str(text, settings),
            instance_value_from_slice(text.as_bytes(), settings),
        ]
        .map(|read| {
            read.map_err(|error: InstanceParseError| {
                (
                    matches!(error, InstanceParseError::DuplicateKey(_)),
                    error.to_string(),
                )
            })
        })
    }

    fn assert_refused(cases: &[(&str, &str)]) {
        for (text, message) in cases {
            let expected: [Result<Value, (bool, String)>; 2] =
                std::array::from_fn(|_| Err((true, (*message).to_owned())));
            let actual: [Result<Value, (bool, String)>; 2] = reads(text, &strict());
            assert_eq!(expected, actual, "{text}");
        }
    }

    #[test]
    fn repeated_key_keeps_its_last_value_by_default() {
        let expected: [Result<Value, (bool, String)>; 2] =
            std::array::from_fn(|_| Ok(json!({"age": 5, "in": [{"a": 2}]})));
        let actual: [Result<Value, (bool, String)>; 2] = reads(
            r#"{"age":"x","age":5,"in":[{"a":1,"\u0061":2}]}"#,
            &InstanceSettings::default(),
        );
        assert_eq!(expected, actual);
    }

    #[test]
    fn repeated_key_is_refused_wherever_the_object_is() {
        assert_refused(&[
            (
                r#"{"age":"x","age":5}"#,
                "duplicate field `age` at line 1 column 16",
            ),
            (
                r#"{"o":{"p":{"k":1,"k":1}}}"#,
                "duplicate field `k` at line 1 column 20",
            ),
            (
                r#"[1,{"k":1},[{"k":1,"b":2,"k":1}]]"#,
                "duplicate field `k` at line 1 column 28",
            ),
            (
                "{\n  \"a\": 1,\n  \"a\": 2\n}",
                "duplicate field `a` at line 3 column 5",
            ),
            (r#"{"":1,"":2}"#, "duplicate field `` at line 1 column 8"),
        ]);
    }

    #[test]
    fn keys_that_differ_only_in_their_escapes_are_the_same_key() {
        assert_refused(&[(
            r#"{"a":1,"\u0061":2}"#,
            "duplicate field `a` at line 1 column 15",
        )]);
    }

    #[test]
    fn whitespace_after_the_repeated_key_does_not_move_its_position() {
        assert_refused(&[
            (
                "{\"a\": 1,\n \"a\"\n: 2}",
                "duplicate field `a` at line 2 column 4",
            ),
            (
                r#"{"a":1,"a"   : 2}"#,
                "duplicate field `a` at line 1 column 10",
            ),
            (
                "\u{FEFF}{\"a\":1,\"a\" \t\r\n:2}",
                "duplicate field `a` at line 1 column 10",
            ),
        ]);
    }

    #[test]
    fn text_after_the_repeated_key_is_not_read() {
        assert_refused(&[
            (
                r#"{"a":1,"a":nope}"#,
                "duplicate field `a` at line 1 column 10",
            ),
            (
                r#"{"a":1,"a" nope"#,
                "duplicate field `a` at line 1 column 10",
            ),
        ]);
    }

    #[test]
    fn builder_without_options_is_the_default() {
        let expected: InstanceSettings = InstanceSettings::default();
        let actual: InstanceSettings = InstanceSettings::builder().build();
        assert_eq!(expected, actual);
    }

    #[test]
    fn byte_order_mark_is_skipped_when_repeated_keys_are_refused() {
        assert_refused(&[(
            "\u{FEFF}{\"a\":1,\"a\":2}",
            "duplicate field `a` at line 1 column 10",
        )]);
    }

    #[test]
    fn one_key_in_several_objects_is_not_repeated() {
        let text: &str = r#"{"a":{"k":1},"b":{"k":1},"k":[{"k":1},{"k":1.50}],"A":-0.0,"n":null}"#;
        let expected: [Result<Value, (bool, String)>; 2] =
            reads(text, &InstanceSettings::default());
        let actual: [Result<Value, (bool, String)>; 2] = reads(text, &strict());
        assert_eq!(expected, actual);
    }

    #[test]
    fn long_or_control_character_key_is_shown_cut_and_escaped() {
        let long: String = "k".repeat(1000);
        assert_refused(&[
            (
                &format!(r#"{{"{long}":1,"{long}":2}}"#),
                &format!(
                    "duplicate field `{}...` at line 1 column 2008",
                    "k".repeat(128)
                ),
            ),
            (
                r#"{"\u001b[2J\n":1,"\u001b[2J\n":2}"#,
                r"duplicate field `\u001b[2J\n` at line 1 column 30",
            ),
        ]);
    }

    #[test]
    fn text_that_is_not_json_is_the_same_error_with_the_setting_on() {
        for text in [
            "",
            "{",
            "[1,]",
            r#"{"a":1} x"#,
            r#"{"a":1,"b"}"#,
            "\"\u{1}\"",
        ] {
            let expected: [Result<Value, (bool, String)>; 2] =
                reads(text, &InstanceSettings::default());
            let actual: [Result<Value, (bool, String)>; 2] = reads(text, &strict());
            assert_eq!(expected, actual, "{text}");
        }
    }

    /// The object `serde_json` hands a number over as can be written by hand, too.
    #[test]
    #[cfg(feature = "arbitrary-precision")]
    fn number_object_that_holds_no_number_is_not_a_repeated_key() {
        let expected: Vec<Option<bool>> = vec![Some(false); 2];
        let actual: Vec<Option<bool>> = reads(
            r#"{"$serde_json::private::Number":"duplicate field `a`"}"#,
            &strict(),
        )
        .into_iter()
        .map(|read| read.err().map(|(repeated, _)| repeated))
        .collect();
        assert_eq!(expected, actual);
    }
}
