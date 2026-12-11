//! serde's `#[serde(rename_all = "...")]` (and `rename_all_fields`): reading the rule and applying it.
//!
//! [`RenameRule`] is a copy of the library's `json_schema_rs::sanitizers::RenameRule`, which codegen uses to
//! decide when one `rename_all` replaces per-member `rename`s. The derives need it at expansion time, and depending
//! on the library for it would make every derive wait for the whole library to compile (DESIGN.md, *Crates*). A
//! test checks that the two agree on every rule.

use syn::{Attribute, Error, LitStr, Result as SynResult, Token};

/// A case rule of serde's container `#[serde(rename_all = "...")]`: how serde names the members that have no
/// `rename` of their own. Fields are converted from their `snake_case` Rust names (without `r#`), variants from
/// their `PascalCase` names, character for character as serde's derive does (ASCII case mapping only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameRule {
    /// `lowercase`
    Lower,
    /// `UPPERCASE`
    Upper,
    /// `PascalCase`
    Pascal,
    /// `camelCase`
    Camel,
    /// `snake_case`
    Snake,
    /// `SCREAMING_SNAKE_CASE`
    ScreamingSnake,
    /// `kebab-case`
    Kebab,
    /// `SCREAMING-KEBAB-CASE`
    ScreamingKebab,
}

impl RenameRule {
    /// Every rule, in serde's order.
    pub const ALL: [Self; 8] = [
        Self::Lower,
        Self::Upper,
        Self::Pascal,
        Self::Camel,
        Self::Snake,
        Self::ScreamingSnake,
        Self::Kebab,
        Self::ScreamingKebab,
    ];

    /// The rule's spelling in `#[serde(rename_all = "...")]`.
    pub const fn serde_name(self) -> &'static str {
        match self {
            Self::Lower => "lowercase",
            Self::Upper => "UPPERCASE",
            Self::Pascal => "PascalCase",
            Self::Camel => "camelCase",
            Self::Snake => "snake_case",
            Self::ScreamingSnake => "SCREAMING_SNAKE_CASE",
            Self::Kebab => "kebab-case",
            Self::ScreamingKebab => "SCREAMING-KEBAB-CASE",
        }
    }

    /// The rule spelled `name` in `#[serde(rename_all = "...")]`, if serde has one.
    pub fn from_serde_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|rule: &Self| rule.serde_name() == name)
    }

    /// The serde name of a field named `field` (`snake_case`, without `r#`).
    pub fn apply_to_field(self, field: &str) -> String {
        let mut out: String = String::with_capacity(field.len());
        match self {
            Self::Lower | Self::Snake => out.push_str(field),
            Self::Upper | Self::ScreamingSnake => {
                out.extend(field.chars().map(|ch: char| ch.to_ascii_uppercase()));
            }
            Self::Pascal | Self::Camel => {
                let mut capitalize: bool = true;
                for ch in field.chars() {
                    if ch == '_' {
                        capitalize = true;
                    } else if capitalize {
                        out.push(ch.to_ascii_uppercase());
                        capitalize = false;
                    } else {
                        out.push(ch);
                    }
                }
                if self == Self::Camel {
                    lower_first(&mut out);
                }
            }
            Self::Kebab => out.extend(
                field
                    .chars()
                    .map(|ch: char| if ch == '_' { '-' } else { ch }),
            ),
            Self::ScreamingKebab => out.extend(field.chars().map(|ch: char| {
                if ch == '_' {
                    '-'
                } else {
                    ch.to_ascii_uppercase()
                }
            })),
        }
        out
    }

    /// The serde name of a variant named `variant` (`PascalCase`).
    pub fn apply_to_variant(self, variant: &str) -> String {
        let mut out: String = String::with_capacity(variant.len() + 4);
        match self {
            Self::Pascal => out.push_str(variant),
            Self::Lower => out.extend(variant.chars().map(|ch: char| ch.to_ascii_lowercase())),
            Self::Upper => out.extend(variant.chars().map(|ch: char| ch.to_ascii_uppercase())),
            Self::Camel => {
                out.push_str(variant);
                lower_first(&mut out);
            }
            Self::Snake | Self::ScreamingSnake | Self::Kebab | Self::ScreamingKebab => {
                let separator: char = if matches!(self, Self::Snake | Self::ScreamingSnake) {
                    '_'
                } else {
                    '-'
                };
                let screaming: bool = matches!(self, Self::ScreamingSnake | Self::ScreamingKebab);
                // serde writes the kebab rules as the snake name with every `_` replaced by `-`, the variant's own
                // underscores included.
                for (i, ch) in variant.char_indices() {
                    if i > 0 && ch.is_uppercase() {
                        out.push(separator);
                    }
                    out.push(if ch == '_' {
                        separator
                    } else if screaming {
                        ch.to_ascii_uppercase()
                    } else {
                        ch.to_ascii_lowercase()
                    });
                }
            }
        }
        out
    }
}

/// Lowercases the first character of `name` in place (ASCII case mapping, as serde does).
fn lower_first(name: &mut str) {
    if let Some(first) = name.get_mut(0..1) {
        first.make_ascii_lowercase();
    }
}

/// The rule of `#[serde(<key> = "...")]` (`rename_all`, `rename_all_fields`) in `attrs`, or of
/// its `deserialize = "..."` in the list form, if present; an unknown rule is an error at its
/// literal, with serde's list of the valid ones.
///
/// The other arguments of the container's serde attributes are skipped whatever their form
/// (serde validates them).
pub fn rename_rule_from_attrs(attrs: &[Attribute], key: &str) -> SynResult<Option<RenameRule>> {
    let mut rule: Option<RenameRule> = None;
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident(key) && meta.input.peek(Token![=]) {
                let lit: LitStr = meta.value()?.parse()?;
                rule = Some(rename_rule_from_lit(&lit)?);
            } else if meta.path.is_ident(key) && meta.input.peek(syn::token::Paren) {
                // `rename_all(serialize = "...", deserialize = "...")`: the deserialize rule
                // names what serde reads.
                meta.parse_nested_meta(|inner| {
                    let lit: LitStr = inner.value()?.parse()?;
                    if inner.path.is_ident("deserialize") {
                        rule = Some(rename_rule_from_lit(&lit)?);
                    }
                    Ok(())
                })?;
            } else if meta.input.peek(Token![=]) {
                let _: syn::Expr = meta.value()?.parse()?;
            } else if meta.input.peek(syn::token::Paren) {
                let content;
                syn::parenthesized!(content in meta.input);
                content.parse::<proc_macro2::TokenStream>()?;
            }
            Ok(())
        })?;
    }
    Ok(rule)
}

/// The rule spelled by `lit`, or an error at `lit`.
pub fn rename_rule_from_lit(lit: &LitStr) -> SynResult<RenameRule> {
    let value: String = lit.value();
    RenameRule::from_serde_name(&value).ok_or_else(|| {
        let names: Vec<String> = RenameRule::ALL
            .iter()
            .map(|rule: &RenameRule| format!("\"{}\"", rule.serde_name()))
            .collect();
        Error::new(
            lit.span(),
            format!(
                "unknown rename rule `rename_all = \"{value}\"`, expected one of {}",
                names.join(", ")
            ),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{RenameRule, rename_rule_from_attrs};
    use proc_macro2::TokenStream;
    use std::str::FromStr;
    use syn::DeriveInput;

    /// The rule the container attributes of `source` give.
    fn rule_of(source: &str) -> syn::Result<Option<RenameRule>> {
        let tokens: TokenStream = TokenStream::from_str(source).expect("tokenize");
        let input: DeriveInput = syn::parse2(tokens).expect("parse");
        rename_rule_from_attrs(&input.attrs, "rename_all")
    }

    #[test]
    fn container_rename_all_is_read_among_other_arguments() {
        let expected: Option<RenameRule> = Some(RenameRule::Camel);
        let actual: Option<RenameRule> = rule_of(
            "#[serde(deny_unknown_fields, rename_all = \"camelCase\", bound(serialize = \"\"))] struct S;",
        )
        .expect("parses");
        assert_eq!(expected, actual);
    }

    #[test]
    fn container_rename_all_list_form_reads_the_deserialize_rule() {
        let expected: Option<RenameRule> = Some(RenameRule::Kebab);
        let actual: Option<RenameRule> = rule_of(
            "#[serde(rename_all(serialize = \"camelCase\", deserialize = \"kebab-case\"))] struct S;",
        )
        .expect("parses");
        assert_eq!(expected, actual);
    }

    #[test]
    fn container_rename_all_list_form_without_deserialize_has_no_rule() {
        let expected: Option<RenameRule> = None;
        let actual: Option<RenameRule> =
            rule_of("#[serde(rename_all(serialize = \"camelCase\"))] struct S;").expect("parses");
        assert_eq!(expected, actual);
    }

    #[test]
    fn container_without_rename_all_has_no_rule() {
        let expected: Option<RenameRule> = None;
        let actual: Option<RenameRule> =
            rule_of("#[serde(deny_unknown_fields, rename = \"T\")] struct S;").expect("parses");
        assert_eq!(expected, actual);
    }

    #[test]
    fn unknown_rule_is_an_error_at_its_literal() {
        let expected: Option<(String, usize)> = Some((
            "unknown rename rule `rename_all = \"Title Case\"`, expected one of \"lowercase\", \"UPPERCASE\", \"PascalCase\", \"camelCase\", \"snake_case\", \"SCREAMING_SNAKE_CASE\", \"kebab-case\", \"SCREAMING-KEBAB-CASE\"".to_string(),
            21,
        ));
        let actual: Option<(String, usize)> =
            rule_of("#[serde(rename_all = \"Title Case\")] struct S;")
                .err()
                .map(|error| (error.to_string(), error.span().start().column));
        assert_eq!(expected, actual);
    }

    /// Every rule names fields and variants exactly as the library's copy, which codegen uses: on the names
    /// codegen writes, names with leading, trailing, doubled and inner underscores, digits, an already-cased
    /// word, a keyword and non-ASCII letters.
    #[cfg(feature = "codegen")]
    #[test]
    fn rules_match_the_library() {
        use json_schema_rs::sanitizers::RenameRule as LibraryRule;
        const FIELDS: &[&str] = &[
            "",
            "a",
            "user_id_v2",
            "_leading",
            "trailing_",
            "a__b",
            "x1_2y",
            "already",
            "type",
            "\u{e9}t\u{e9}_\u{e7}a",
            "ab_c_d",
        ];
        const VARIANTS: &[&str] = &[
            "",
            "A",
            "UserIdV2",
            "lower_case",
            "A_B",
            "_Leading",
            "HTTPServer",
            "V2",
            "\u{c9}t\u{e9}",
            "AbCD",
        ];
        let expected: Vec<(&str, Vec<String>, Vec<String>)> = LibraryRule::ALL
            .iter()
            .map(|rule: &LibraryRule| {
                (
                    rule.serde_name(),
                    FIELDS
                        .iter()
                        .map(|field: &&str| rule.apply_to_field(field))
                        .collect(),
                    VARIANTS
                        .iter()
                        .map(|variant: &&str| rule.apply_to_variant(variant))
                        .collect(),
                )
            })
            .collect();
        let actual: Vec<(&str, Vec<String>, Vec<String>)> = RenameRule::ALL
            .iter()
            .map(|rule: &RenameRule| {
                (
                    rule.serde_name(),
                    FIELDS
                        .iter()
                        .map(|field: &&str| rule.apply_to_field(field))
                        .collect(),
                    VARIANTS
                        .iter()
                        .map(|variant: &&str| rule.apply_to_variant(variant))
                        .collect(),
                )
            })
            .collect();
        assert_eq!(expected, actual);
    }
}
