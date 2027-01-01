//! Keys and locations as messages show them: a schema or an instance may come from anyone, and its
//! keys must not control the terminal, reorder the line or fill the log they are printed to.

use crate::validator::DISPLAY_LIMIT;
use std::borrow::Cow;
use std::fmt::Write as _;

/// `key` as a message shows it: characters [`is_hidden`] names as JSON escapes (`\u001b`), cut
/// after [`DISPLAY_LIMIT`] characters of the key and marked with `...` when cut. Public for the
/// CLI's own messages.
#[must_use]
pub fn shown_key(key: &str) -> Cow<'_, str> {
    // At most one character per byte: a key this short needs no counting.
    let end: Option<usize> = if key.len() <= DISPLAY_LIMIT {
        None
    } else {
        key.char_indices().nth(DISPLAY_LIMIT).map(|(at, _)| at)
    };
    match end {
        None => escaped(key),
        Some(end) => {
            let mut shown: String = escaped(&key[..end]).into_owned();
            shown.push_str("...");
            Cow::Owned(shown)
        }
    }
}

/// `text` with every character [`is_hidden`] names as a JSON escape. For a location, which is
/// shown whole however long: a cut one leads nowhere.
pub(crate) fn escaped(text: &str) -> Cow<'_, str> {
    let Some(first) = text.find(is_hidden) else {
        return Cow::Borrowed(text);
    };
    let mut shown: String = String::with_capacity(text.len() + 16);
    shown.push_str(&text[..first]);
    for c in text[first..].chars() {
        match c {
            '\n' => shown.push_str("\\n"),
            '\r' => shown.push_str("\\r"),
            '\t' => shown.push_str("\\t"),
            // Every hidden character is in the basic plane, so one escape spells it.
            c if is_hidden(c) => {
                let _ = write!(shown, "\\u{:04x}", u32::from(c));
            }
            c => shown.push(c),
        }
    }
    Cow::Owned(shown)
}

/// Whether printing `c` does something other than show a character: control characters (an escape
/// sequence, a line break), line and paragraph separators, and the marks that change the text's
/// direction.
fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
        )
}

#[cfg(test)]
mod tests {
    use super::{escaped, shown_key};
    #[cfg(feature = "codegen")]
    use crate::CustomizationError;
    use crate::lint::lint;
    use crate::{
        DereferenceError, ErrorMessages, JsonSchemaSettings, Schema, ValidateError, validate,
    };
    use serde_json::{Value, json};
    use std::borrow::Cow;

    /// The message of the first error of validating `instance` against `schema`.
    fn first_error(schema: &Value, instance: &Value) -> crate::ValidationError {
        let schema: Schema = Schema::try_from(schema).expect("a schema");
        match validate(&schema, instance) {
            Err(ValidateError::Instance(errors)) => errors[0].clone(),
            other => panic!("expected validation errors, got {other:?}"),
        }
    }

    #[test]
    fn plain_key_is_shown_as_it_is() {
        let expected: Vec<Cow<'_, str>> = ["", "age", "größe", "a b", "a\"b", "a\\b", "年齢"]
            .map(Cow::Borrowed)
            .to_vec();
        let actual: Vec<Cow<'_, str>> = ["", "age", "größe", "a b", "a\"b", "a\\b", "年齢"]
            .map(shown_key)
            .to_vec();
        assert_eq!(expected, actual);
    }

    #[test]
    fn characters_that_control_the_output_are_escaped() {
        let expected: Vec<&str> = vec![
            r"\u001b[2J",
            r"a\nb\r\tc",
            r"\u0000\u007f\u0085",
            r"\u202eabc\u2066\u200f\u061c",
            r"\u2028é\u2029",
        ];
        let actual: Vec<Cow<'_, str>> = [
            "\u{1b}[2J",
            "a\nb\r\tc",
            "\0\u{7f}\u{85}",
            "\u{202e}abc\u{2066}\u{200f}\u{61c}",
            "\u{2028}é\u{2029}",
        ]
        .map(shown_key)
        .to_vec();
        assert_eq!(expected, actual);
    }

    #[test]
    fn key_is_cut_after_128_of_its_characters() {
        let expected: Vec<String> = vec![
            "a".repeat(128),
            format!("{}...", "a".repeat(128)),
            "é".repeat(128),
            format!("{}...", "é".repeat(128)),
            format!("{}...", r"\u0001".repeat(128)),
        ];
        let actual: Vec<String> = [
            "a".repeat(128),
            "a".repeat(129),
            "é".repeat(128),
            "é".repeat(100_000),
            "\u{1}".repeat(129),
        ]
        .iter()
        .map(|key: &String| shown_key(key).into_owned())
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn location_is_escaped_and_never_cut() {
        let long: String = format!("/{}", "a".repeat(1000));
        let expected: Vec<String> = vec![long.clone(), r"/a\u001b/b".to_owned()];
        let actual: Vec<String> = [long.as_str(), "/a\u{1b}/b"]
            .map(|location: &str| escaped(location).into_owned())
            .to_vec();
        assert_eq!(expected, actual);
    }

    #[test]
    fn validation_errors_show_keys_cut_and_escaped() {
        let key: String = format!("\u{1b}{}", "k".repeat(1000));
        let shown: String = format!("\\u001b{}...", "k".repeat(127));
        let instance: Value = json!({ &key: 1 });
        let expected: Vec<String> = vec![
            format!("additional property \"{shown}\" not allowed"),
            format!("unevaluated property \"{shown}\" not allowed"),
            format!("property name \"{shown}\" does not match propertyNames"),
            format!("missing required property \"{shown}\""),
            format!("missing property \"b\", required when \"{shown}\" is present"),
        ];
        let actual: Vec<String> = [
            (json!({"additionalProperties": false}), &instance),
            (json!({"unevaluatedProperties": false}), &instance),
            (json!({"propertyNames": {"maxLength": 1}}), &instance),
            (json!({"required": [&key]}), &json!({})),
            (json!({"dependentRequired": {&key: ["b"]}}), &instance),
        ]
        .iter()
        .map(|(schema, instance): &(Value, &Value)| {
            first_error(schema, instance).kind().to_string()
        })
        .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn custom_message_shows_the_property_escaped() {
        let mut messages: ErrorMessages = ErrorMessages::new();
        messages
            .set("DisallowedAdditionalProperty", "no {property}")
            .expect("a template");
        let error = first_error(
            &json!({"additionalProperties": false}),
            &json!({"\u{1b}": 1}),
        );
        let expected: String = r"no \u001b".to_owned();
        let actual: String = error.kind().with_messages(&messages).to_string();
        assert_eq!(expected, actual);
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn replacement_errors_show_the_key_escaped() {
        let key: String = "\u{1b}K".to_owned();
        let expected: [bool; 3] = [true; 3];
        let actual: [bool; 3] = [
            CustomizationError::InvalidReplacementType {
                key: key.clone(),
                rust_type: "9".to_owned(),
            },
            CustomizationError::UnknownReplacementTarget { key: key.clone() },
            CustomizationError::RootTypeReplacement { key },
        ]
        .map(|error: CustomizationError| {
            error
                .to_string()
                .starts_with(r"replacement for `\u001bK`: ")
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn dereference_errors_show_the_location_escaped() {
        let location: String = "s.json#/properties/\u{1b}K".to_owned();
        let expected: [bool; 3] = [true; 3];
        let actual: [bool; 3] = [
            DereferenceError::MixedDialects {
                location: location.clone(),
            },
            DereferenceError::UnknownRef {
                location: location.clone(),
                reference: "r".to_owned(),
            },
            DereferenceError::InvalidKeywordValue {
                location,
                keyword: "type".to_owned(),
                expected: "a name",
            },
        ]
        .map(|error: DereferenceError| {
            error
                .to_string()
                .starts_with(r"s.json#/properties/\u001bK: ")
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_keyword_is_shown_escaped_by_the_parser_and_the_linter() {
        let schema: Value = json!({"typ\u{202e}": 1});
        let strict: JsonSchemaSettings = JsonSchemaSettings::builder()
            .disallow_unknown_fields(true)
            .build();
        let parsed: String = Schema::new_from_serde_value(&schema, &strict)
            .expect_err("an unknown keyword")
            .to_string();
        let linted: String = lint(&schema, &JsonSchemaSettings::default(), &[])
            .expect("not an OpenAPI document")
            .iter()
            .map(ToString::to_string)
            .collect();
        let expected: [(bool, bool); 2] = [(true, false); 2];
        let actual: [(bool, bool); 2] = [parsed, linted]
            .map(|message: String| (message.contains(r"typ\u202e"), message.contains('\u{202e}')));
        assert_eq!(expected, actual);
    }
}
