//! The diagnostic codes of the derives' compile errors, and how a [`syn::Error`] carries one.
//!
//! The registry of every code is `json_schema_rs::diagnostics`, which neither this crate nor the derives can
//! depend on (DESIGN.md, *Crates*), so each code used here is written again below. The tests in
//! `json_schema_rs/tests/compile_error_codes.rs` check that each one is in the registry under the same name, and
//! read both crates' sources and fail on an error made without a label.
//!
//! A compile error reads `[JSRS05031] unknown-attribute-key: <message>`, after the `error: ` rustc prints.
//! Every error this crate or the macros make has its message from [`Code::label`], and each entry point passes
//! what syn itself raised through [`coded`].

use proc_macro2::{TokenStream, TokenTree};
use std::fmt::Display;
use syn::Error;

/// A diagnostic's permanent code and name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Code {
    /// `JSRS` and five digits.
    pub code: &'static str,
    /// The kebab-case name.
    pub name: &'static str,
}

/// Declares the codes and [`ALL`], which lists them.
macro_rules! codes {
    ($($(#[$doc:meta])* $ident:ident: $code:literal, $name:literal;)*) => {
        $($(#[$doc])* pub const $ident: Code = Code { code: $code, name: $name };)*

        /// Every code of this module.
        pub const ALL: &[Code] = &[$($ident),*];
    };
}

codes! {
    /// The Deserialize derive does not read a serde attribute.
    UNSUPPORTED_SERDE_ATTRIBUTE: "JSRS03034", "unsupported-serde-attribute";
    /// `flatten` where the Deserialize derive cannot read it.
    INVALID_FLATTEN: "JSRS03035", "invalid-flatten";
    /// Two fields or variants with one serde name.
    DUPLICATE_SERDE_NAME: "JSRS03036", "duplicate-serde-name";
    /// A type the Deserialize derive cannot read.
    UNDESERIALIZABLE_TYPE: "JSRS03037", "undeserializable-type";
    /// The derive's input is not valid Rust.
    RUST_SYNTAX: "JSRS05017", "rust-syntax";
    /// A string in an attribute nests too deep to read.
    RUST_RECURSION_LIMIT: "JSRS05028", "rust-recursion-limit";
    /// An attribute that does not parse.
    INVALID_ATTRIBUTE: "JSRS05029", "invalid-attribute";
    /// A `json_schema` key that does not exist.
    UNKNOWN_ATTRIBUTE_KEY: "JSRS05031", "unknown-attribute-key";
    /// A `json_schema` key where it does not apply.
    MISPLACED_ATTRIBUTE_KEY: "JSRS05032", "misplaced-attribute-key";
    /// A `json_schema` key given twice.
    DUPLICATE_ATTRIBUTE_KEY: "JSRS05033", "duplicate-attribute-key";
    /// A key's value of the wrong type or out of range.
    INVALID_ATTRIBUTE_VALUE: "JSRS05034", "invalid-attribute-value";
    /// A `rename_all` rule serde does not have.
    UNKNOWN_RENAME_RULE: "JSRS05035", "unknown-rename-rule";
    /// A string that is not the Rust type, path or bound its key takes.
    MALFORMED_ATTRIBUTE_STRING: "JSRS05036", "malformed-attribute-string";
    /// A type `ToJsonSchema` cannot be derived for.
    UNDERIVABLE_TYPE: "JSRS05037", "underivable-type";
    /// `#[serde(transparent)]` on a type that cannot be transparent.
    INVALID_TRANSPARENT: "JSRS05038", "invalid-transparent";
    /// A tuple variant of an internally tagged enum.
    INTERNALLY_TAGGED_TUPLE: "JSRS05039", "internally-tagged-tuple";
    /// The macro crate and the library are different releases.
    MACRO_VERSION_MISMATCH: "JSRS05040", "macro-version-mismatch";
    INVALID_REPR: "JSRS05041", "invalid-repr";
}

impl Code {
    /// `message` after this code and name.
    #[must_use]
    pub fn label(self, message: impl Display) -> String {
        format!("[{}] {}: {message}", self.code, self.name)
    }
}

/// The code (as a number: `5031` is `JSRS05031`) and the message of the text [`Code::label`] made; `None` for any
/// other text.
#[must_use]
pub fn split(text: &str) -> Option<(u16, &str)> {
    let (digits, rest): (&str, &str) = text.strip_prefix("[JSRS")?.split_once("] ")?;
    let (name, message): (&str, &str) = rest.split_once(": ")?;
    let is_label: bool = digits.len() == 5
        && digits.bytes().all(|byte: u8| byte.is_ascii_digit())
        && name
            .bytes()
            .all(|byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if !is_label {
        return None;
    }
    Some((digits.parse().ok()?, message))
}

/// `error` with `fallback` on each of its errors that has no code: those syn itself raised. Each still covers
/// the tokens it did.
///
/// # Panics
///
/// Never: a syn error holds at least one message.
#[must_use]
pub fn coded(error: Error, fallback: Code) -> Error {
    error
        .into_iter()
        .map(|one: Error| {
            let text: String = one.to_string();
            if split(&text).is_some() {
                one
            } else {
                Error::new_spanned(ends(&one), fallback.label(text))
            }
        })
        .reduce(|mut all: Error, one: Error| {
            all.combine(one);
            all
        })
        .expect("a syn error holds at least one message")
}

/// The first and last token of `error`'s `compile_error!`, which carry where it starts and ends:
/// [`Error::span`] is only its start on stable Rust.
fn ends(error: &Error) -> TokenStream {
    let tokens: Vec<TokenTree> = error.to_compile_error().into_iter().collect();
    [tokens.first(), tokens.last()]
        .into_iter()
        .flatten()
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{INVALID_ATTRIBUTE, UNKNOWN_ATTRIBUTE_KEY, coded, split};
    use proc_macro2::{LineColumn, Span, TokenStream, TokenTree};
    use syn::Error;

    /// Each error of `error`: its message, and the first and last column it covers.
    fn parts(error: Error) -> Vec<(String, usize, usize)> {
        error
            .into_iter()
            .map(|one: Error| {
                let tokens: Vec<TokenTree> = one.to_compile_error().into_iter().collect();
                let start: LineColumn = tokens.first().expect("a token").span().start();
                let end: LineColumn = tokens.last().expect("a token").span().end();
                (one.to_string(), start.column, end.column)
            })
            .collect()
    }

    #[test]
    fn a_label_splits_into_its_number_and_message() {
        let expected: Option<(u16, &str)> = Some((5031, "unknown key `a: b`"));
        let label: String = UNKNOWN_ATTRIBUTE_KEY.label("unknown key `a: b`");
        let actual: Option<(u16, &str)> = split(&label);
        assert_eq!(expected, actual);
    }

    #[test]
    fn text_without_a_label_does_not_split() {
        let expected: [Option<(u16, &str)>; 6] = [None; 6];
        let actual: [Option<(u16, &str)>; 6] = [
            "expected `,`",
            "[JSRS0503] unknown-attribute-key: short",
            "[JSRS+5031] unknown-attribute-key: signed",
            "[JSRS05031] Unknown Key: not a name",
            "[JSRS05031] no message",
            "[E0308] mismatched: another tool's",
        ]
        .map(split);
        assert_eq!(expected, actual);
    }

    #[test]
    fn only_the_errors_without_a_code_get_the_fallback_and_all_keep_their_tokens() {
        let tokens: TokenStream = "alpha + beta gamma".parse().expect("tokens");
        let spans: Vec<Span> = tokens
            .clone()
            .into_iter()
            .map(|token: TokenTree| token.span())
            .collect();
        let mut error: Error = Error::new_spanned(tokens, "raised by syn");
        error.combine(Error::new(spans[3], UNKNOWN_ATTRIBUTE_KEY.label("ours")));
        let expected: Vec<(String, usize, usize)> = vec![
            (
                "[JSRS05029] invalid-attribute: raised by syn".to_string(),
                0,
                18,
            ),
            (
                "[JSRS05031] unknown-attribute-key: ours".to_string(),
                13,
                18,
            ),
        ];
        let actual: Vec<(String, usize, usize)> = parts(coded(error, INVALID_ATTRIBUTE));
        assert_eq!(expected, actual);
    }
}
