//! Sanitization of names and paths for Rust codegen and CLI output: struct, enum, variant, field
//! and module names, and file and directory path components, each with non-ASCII characters
//! replaced by `_`. [`RenameRule`] applies serde's `rename_all` case rules.

use heck::{ToPascalCase, ToSnakeCase};
use std::collections::BTreeSet;
use std::path::Path;

/// Replaces every non-ASCII character with `_`, so the rest of a sanitizer sees only ASCII.
#[must_use]
fn replace_non_ascii(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii() { c } else { '_' })
        .collect()
}

/// Rust strict and reserved keywords (lowercase), which no field or variable can be named.
/// Source: <https://doc.rust-lang.org/reference/keywords.html>
const RUST_KEYWORDS_FIELD: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use",
    "where", "while", "abstract", "become", "box", "do", "final", "gen", "macro", "override",
    "priv", "try", "typeof", "unsized", "virtual", "yield",
];

/// The only `PascalCase` keyword in Rust is `Self`. Used for type/struct names.
pub(crate) const RUST_KEYWORD_TYPE_SELF: &str = "Self";

fn is_rust_keyword_field(s: &str) -> bool {
    RUST_KEYWORDS_FIELD.contains(&s)
}

/// Whether `s` is a Rust keyword, `Self` included: no type can be named it.
pub(crate) fn is_rust_keyword(s: &str) -> bool {
    is_rust_keyword_field(s) || s == RUST_KEYWORD_TYPE_SELF
}

/// Sanitizes a JSON property key to a Rust field identifier (`snake_case`).
///
/// Non-ASCII characters and `-` become `_`. Empty input becomes `empty`, and a key starting with
/// a digit becomes `field_{key}` with no further change. Otherwise every character other than an
/// ASCII letter, digit or `_` becomes `_`, a lone `_` becomes `empty`, the result is converted to
/// `snake_case` (heck), and a Rust keyword gets a trailing `_`.
#[must_use]
pub fn sanitize_field_name(key: &str) -> String {
    let key = replace_non_ascii(key);
    let s: String = key
        .chars()
        .map(|c| if c == '-' { '_' } else { c })
        .collect();
    if s.is_empty() {
        return "empty".to_string();
    }
    if s.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return format!("field_{s}");
    }
    let s: String = if s.chars().all(|c| c == '_' || c.is_ascii_alphanumeric()) {
        s
    } else {
        s.chars()
            .map(|c| {
                if c == '_' || c.is_ascii_alphanumeric() {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    if s == "_" {
        return "empty".to_string();
    }
    let s: String = s.to_snake_case();
    if is_rust_keyword_field(&s) {
        return format!("{s}_");
    }
    s
}

/// Converts a name to `PascalCase` for a struct or enum name (`address` → `Address`), with heck.
/// Non-ASCII characters become `_` first. An empty result becomes `Unnamed`, and a result
/// starting with a digit gets an `N` prefix.
#[must_use]
pub fn to_pascal_case(name: &str) -> String {
    let name = replace_non_ascii(name);
    if name.is_empty() {
        return "Unnamed".to_string();
    }
    let pascal: String = name.to_pascal_case();
    if pascal.is_empty() {
        return "Unnamed".to_string();
    }
    if pascal.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("N{pascal}")
    } else {
        pascal
    }
}

/// Normalizes an enum value for [`to_pascal_case`]: every run of characters other than an ASCII
/// letter, digit, `-` or space becomes one `_`, and leading and trailing `_` are trimmed. `_`,
/// `-` and space are the word separators `to_pascal_case` reads.
#[must_use]
fn normalize_enum_value_for_variant(s: &str) -> String {
    let s = replace_non_ascii(s);
    let mut out = String::new();
    let mut prev_was_underscore = false;
    for c in s.chars() {
        let keep_as_is = c.is_ascii_alphanumeric() || c == '-' || c == ' ';
        let as_underscore = c == '_' || !keep_as_is;
        if as_underscore {
            if !prev_was_underscore {
                out.push('_');
                prev_was_underscore = true;
            }
        } else {
            out.push(c);
            prev_was_underscore = false;
        }
    }
    out.trim_matches('_').to_string()
}

/// Maps one enum value to a Rust enum variant name (`PascalCase`). Characters invalid in an
/// identifier (`/`, `.`) become word boundaries first. A value with nothing left after that
/// becomes `EUnnamed`; a name starting with a digit, and `Self`, get an `E` prefix.
///
/// # Panics
///
/// Never: [`to_pascal_case`] never returns an empty string.
#[must_use]
pub fn enum_variant_name_from_value(s: &str) -> String {
    let normalized = normalize_enum_value_for_variant(s);
    if normalized.is_empty() {
        return "EUnnamed".to_string();
    }
    let pascal = to_pascal_case(&normalized);
    // Normalized starts with digit: to_pascal_case produces N-prefixed form; use E + rest.
    if normalized
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit())
    {
        let suffix: &str = pascal.strip_prefix('N').unwrap_or(&pascal);
        return format!("E{suffix}");
    }
    let first = pascal.chars().next().unwrap();
    if first.is_ascii_digit() {
        return format!("E{pascal}");
    }
    if pascal == RUST_KEYWORD_TYPE_SELF {
        return "ESelf".to_string();
    }
    if pascal
        .chars()
        .any(|c| !(c.is_ascii_alphanumeric() || c == '_'))
    {
        return format!("E{pascal}");
    }
    pascal
}

/// Pairs each of `values` (no duplicates) with its variant name
/// ([`enum_variant_name_from_value`]). Values whose names collide (`a` and `A` both → `A`) get
/// their index within the colliding group, in input order, appended (`A0`, `A1`).
///
/// # Panics
///
/// Never: `by_base` and `group` are built from the same `bases`, so every lookup succeeds.
#[must_use]
pub fn enum_variant_names_with_collision_resolution(values: &[String]) -> Vec<(String, String)> {
    let bases: Vec<(String, String)> = values
        .iter()
        .map(|v| (v.clone(), enum_variant_name_from_value(v)))
        .collect();
    let mut by_base: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for (value, base) in &bases {
        by_base.entry(base.clone()).or_default().push(value.clone());
    }
    bases
        .into_iter()
        .map(|(value, base)| {
            let group = by_base.get(&base).expect("group");
            if group.len() == 1 {
                (value, base)
            } else {
                let idx = group.iter().position(|v| v == &value).expect("index");
                (value, format!("{base}{idx}"))
            }
        })
        .collect()
}

/// Sanitizes a struct (or enum) name to a Rust type identifier: [`to_pascal_case`], then `Self`
/// (the only `PascalCase` keyword) becomes `Self_`.
#[must_use]
pub fn sanitize_struct_name(s: &str) -> String {
    let pascal = to_pascal_case(s);
    let pascal = if pascal.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("N{pascal}")
    } else {
        pascal
    };
    if pascal == RUST_KEYWORD_TYPE_SELF {
        format!("{pascal}_")
    } else {
        pascal
    }
}

/// Sanitizes a string to a Rust module name: non-ASCII characters, `-`, `.` and space become `_`,
/// and every other character that is not an ASCII letter, digit or `_` is dropped. Empty becomes
/// `schema`, a leading digit gets a `schema_` prefix, and a Rust strict or reserved keyword (`Self`
/// included) or a lone `_` gets a `_mod` suffix (`type` becomes `type_mod`). A suffix rather than
/// `r#`, because `crate`, `self`, `super` and `Self` cannot be raw identifiers.
#[must_use]
pub fn sanitize_module_name(s: &str) -> String {
    let s = replace_non_ascii(s);
    let s: String = s
        .chars()
        .map(|c| {
            if c == '-' || c == '.' || c == ' ' {
                '_'
            } else {
                c
            }
        })
        .filter(|c| *c == '_' || c.is_ascii_alphanumeric())
        .collect();
    if s.is_empty() {
        return "schema".to_string();
    }
    if s.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return format!("schema_{s}");
    }
    if s == "_" || is_rust_keyword(&s) {
        return format!("{s}_mod");
    }
    s
}

/// Module name from a file path: takes the file stem then applies [`sanitize_module_name`].
#[must_use]
pub fn module_name_from_path(path: &str) -> String {
    let stem = Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("schema");
    sanitize_module_name(stem)
}

/// The module that holds the items several schemas share, beside the per-schema modules.
pub const SHARED_MODULE: &str = "shared";

/// Unique module names for the modules declared in one place: the per-schema modules of one
/// expansion or file, or one directory of the CLI's output.
///
/// Each name goes through [`sanitize_module_name`]; one already taken gets the first free `_2`,
/// `_3`, ... suffix (`item`, then `item_2`). [`SHARED_MODULE`] is always taken, whether or not
/// the output has shared items. Names are given first come, first served, so the same names in
/// the same order always get the same modules.
///
/// ```
/// use json_schema_rs::sanitizers::ModuleNames;
///
/// let mut names: ModuleNames = ModuleNames::new();
/// let actual: Vec<String> = ["type", "type_mod", "item", "item", "shared"]
///     .iter()
///     .map(|name: &&str| names.allocate(name))
///     .collect();
/// assert_eq!(vec!["type_mod", "type_mod_2", "item", "item_2", "shared_2"], actual);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleNames {
    taken: BTreeSet<String>,
}

impl ModuleNames {
    /// No names taken but [`SHARED_MODULE`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            taken: BTreeSet::from([SHARED_MODULE.to_string()]),
        }
    }

    /// The module name for `name` (a file stem, directory name or any text): sanitized, then
    /// suffixed until no earlier call has returned it.
    pub fn allocate(&mut self, name: &str) -> String {
        let base: String = sanitize_module_name(name);
        let mut candidate: String = base.clone();
        let mut suffix: usize = 2;
        while self.taken.contains(&candidate) {
            candidate = format!("{base}_{suffix}");
            suffix += 1;
        }
        self.taken.insert(candidate.clone());
        candidate
    }
}

impl Default for ModuleNames {
    fn default() -> Self {
        Self::new()
    }
}

/// A case rule of serde's container `#[serde(rename_all = "...")]`: how serde names the
/// members that have no `rename` of their own.
///
/// Fields are converted from their `snake_case` Rust names (without `r#`), variants from their
/// `PascalCase` names, character for character as serde's derive does (ASCII case mapping
/// only). Codegen writes one `rename_all` on a struct or string enum when it replaces enough
/// per-member `rename`s, and the derives read it.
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
    #[must_use]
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
    #[must_use]
    pub fn from_serde_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|rule: &Self| rule.serde_name() == name)
    }

    /// The serde name of a field named `field` (`snake_case`, without `r#`).
    #[must_use]
    pub fn apply_to_field(self, field: &str) -> String {
        let mut out: String = String::with_capacity(field.len());
        self.write_field(field, &mut out);
        out
    }

    /// [`Self::apply_to_field`] into `out`, replacing its contents (one buffer for many names).
    pub fn write_field(self, field: &str, out: &mut String) {
        out.clear();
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
                    lower_first(out);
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
    }

    /// The serde name of a variant named `variant` (`PascalCase`).
    #[must_use]
    pub fn apply_to_variant(self, variant: &str) -> String {
        let mut out: String = String::with_capacity(variant.len() + 4);
        self.write_variant(variant, &mut out);
        out
    }

    /// [`Self::apply_to_variant`] into `out`, replacing its contents (one buffer for many names).
    pub fn write_variant(self, variant: &str, out: &mut String) {
        out.clear();
        match self {
            Self::Pascal => out.push_str(variant),
            Self::Lower => out.extend(variant.chars().map(|ch: char| ch.to_ascii_lowercase())),
            Self::Upper => out.extend(variant.chars().map(|ch: char| ch.to_ascii_uppercase())),
            Self::Camel => {
                out.push_str(variant);
                lower_first(out);
            }
            Self::Snake | Self::ScreamingSnake | Self::Kebab | Self::ScreamingKebab => {
                let separator: char = if matches!(self, Self::Snake | Self::ScreamingSnake) {
                    '_'
                } else {
                    '-'
                };
                let screaming: bool = matches!(self, Self::ScreamingSnake | Self::ScreamingKebab);
                for (i, ch) in variant.char_indices() {
                    if i > 0 && ch.is_uppercase() {
                        out.push(separator);
                    }
                    out.push(if screaming {
                        ch.to_ascii_uppercase()
                    } else {
                        ch.to_ascii_lowercase()
                    });
                }
            }
        }
    }
}

/// Lowercases the first character of `name` in place (ASCII case mapping, as serde does).
fn lower_first(name: &mut str) {
    if let Some(first) = name.get_mut(0..1) {
        first.make_ascii_lowercase();
    }
}

#[cfg(test)]
mod tests {

    /// The rule spelled `name`, applied to the field `user_id_v2` and the variant `UserIdV2`.
    fn rename_applied(name: &str) -> (String, String) {
        let rule: super::RenameRule = super::RenameRule::from_serde_name(name).expect("known rule");
        (
            rule.apply_to_field("user_id_v2"),
            rule.apply_to_variant("UserIdV2"),
        )
    }

    #[test]
    fn rename_rule_lowercase() {
        let expected: (String, String) = ("user_id_v2".to_string(), "useridv2".to_string());
        let actual: (String, String) = rename_applied("lowercase");
        assert_eq!(expected, actual);
    }

    #[test]
    fn rename_rule_uppercase() {
        let expected: (String, String) = ("USER_ID_V2".to_string(), "USERIDV2".to_string());
        let actual: (String, String) = rename_applied("UPPERCASE");
        assert_eq!(expected, actual);
    }

    #[test]
    fn rename_rule_pascal_case() {
        let expected: (String, String) = ("UserIdV2".to_string(), "UserIdV2".to_string());
        let actual: (String, String) = rename_applied("PascalCase");
        assert_eq!(expected, actual);
    }

    #[test]
    fn rename_rule_camel_case() {
        let expected: (String, String) = ("userIdV2".to_string(), "userIdV2".to_string());
        let actual: (String, String) = rename_applied("camelCase");
        assert_eq!(expected, actual);
    }

    #[test]
    fn rename_rule_snake_case() {
        let expected: (String, String) = ("user_id_v2".to_string(), "user_id_v2".to_string());
        let actual: (String, String) = rename_applied("snake_case");
        assert_eq!(expected, actual);
    }

    #[test]
    fn rename_rule_screaming_snake_case() {
        let expected: (String, String) = ("USER_ID_V2".to_string(), "USER_ID_V2".to_string());
        let actual: (String, String) = rename_applied("SCREAMING_SNAKE_CASE");
        assert_eq!(expected, actual);
    }

    #[test]
    fn rename_rule_kebab_case() {
        let expected: (String, String) = ("user-id-v2".to_string(), "user-id-v2".to_string());
        let actual: (String, String) = rename_applied("kebab-case");
        assert_eq!(expected, actual);
    }

    #[test]
    fn rename_rule_screaming_kebab_case() {
        let expected: (String, String) = ("USER-ID-V2".to_string(), "USER-ID-V2".to_string());
        let actual: (String, String) = rename_applied("SCREAMING-KEBAB-CASE");
        assert_eq!(expected, actual);
    }

    #[test]
    fn rename_rule_unknown_name_has_no_rule() {
        let expected: Option<super::RenameRule> = None;
        let actual: Option<super::RenameRule> = super::RenameRule::from_serde_name("Title Case");
        assert_eq!(expected, actual);
    }

    use super::*;

    #[test]
    fn sanitize_field_name_replaces_hyphen() {
        let expected = "foo_bar";
        let actual = sanitize_field_name("foo-bar");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_unchanged_valid() {
        let expected = "first_name";
        let actual = sanitize_field_name("first_name");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_camel_case_to_snake_case() {
        let expected = "todd_griffin";
        let actual = sanitize_field_name("toddGriffin");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_http_response_to_snake_case() {
        let expected = "http_response";
        let actual = sanitize_field_name("HTTPResponse");
        assert_eq!(expected, actual);
    }

    #[test]
    fn to_pascal_case_address() {
        let expected = "Address";
        let actual = to_pascal_case("address");
        assert_eq!(expected, actual);
    }

    #[test]
    fn to_pascal_case_street_address() {
        let expected = "StreetAddress";
        let actual = to_pascal_case("street_address");
        assert_eq!(expected, actual);
    }

    #[test]
    fn to_pascal_case_empty() {
        let expected = "Unnamed";
        let actual = to_pascal_case("");
        assert_eq!(expected, actual);
    }

    #[test]
    fn to_pascal_case_leading_digit() {
        let expected = "N123";
        let actual = to_pascal_case("123");
        assert_eq!(expected, actual);
    }

    #[test]
    fn to_pascal_case_consecutive_underscores() {
        let expected = "FooBar";
        let actual = to_pascal_case("foo__bar");
        assert_eq!(expected, actual);
    }

    #[test]
    fn to_pascal_case_consecutive_hyphens() {
        let expected = "FooBar";
        let actual = to_pascal_case("foo--bar");
        assert_eq!(expected, actual);
    }

    #[test]
    fn to_pascal_case_consecutive_spaces() {
        let expected = "FooBar";
        let actual = to_pascal_case("foo  bar");
        assert_eq!(expected, actual);
    }

    #[test]
    fn to_pascal_case_mixed_separators() {
        let expected = "StreetAddress";
        let actual = to_pascal_case("street - address");
        assert_eq!(expected, actual);
    }

    #[test]
    fn to_pascal_case_single_char() {
        let expected = "A";
        let actual = to_pascal_case("a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn to_pascal_case_already_pascal_case() {
        let expected = "Address";
        let actual = to_pascal_case("Address");
        assert_eq!(expected, actual);
    }

    #[test]
    fn to_pascal_case_all_separators_unnamed() {
        let expected = "Unnamed";
        let actual = to_pascal_case("  __ --  ");
        assert_eq!(expected, actual);
    }

    #[test]
    fn to_pascal_case_multiple_words() {
        let expected = "MySchemaType";
        let actual = to_pascal_case("my_schema_type");
        assert_eq!(expected, actual);
    }

    #[test]
    fn to_pascal_case_non_ascii_replaced() {
        let expected = "Caf";
        let actual = to_pascal_case("café");
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_variant_name_from_value_simple() {
        let expected = "Open";
        let actual = enum_variant_name_from_value("open");
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_variant_name_from_value_leading_digit_gets_e_prefix() {
        let expected = "E123";
        let actual = enum_variant_name_from_value("123");
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_variant_name_from_value_self_gets_e_prefix() {
        let expected = "ESelf";
        let actual = enum_variant_name_from_value("self");
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_variant_name_from_value_slash_leading_digit_normalized_to_e_prefix() {
        let expected = "E8633";
        let actual = enum_variant_name_from_value("/8633");
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_variant_name_from_value_dot_becomes_word_boundary() {
        let expected = "ToddGriffin";
        let actual = enum_variant_name_from_value("todd.griffin");
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_variant_name_from_value_hyphen_preserved_for_pascal() {
        let expected = "FooBar";
        let actual = enum_variant_name_from_value("foo-bar");
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_variant_names_with_collision_resolution_single() {
        let values: Vec<String> = vec!["open".to_string()];
        let expected: Vec<(String, String)> = vec![("open".to_string(), "Open".to_string())];
        let actual = enum_variant_names_with_collision_resolution(&values);
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_variant_names_with_collision_resolution_collision() {
        let values: Vec<String> = vec!["a".to_string(), "A".to_string()];
        let expected: Vec<(String, String)> = vec![
            ("a".to_string(), "A0".to_string()),
            ("A".to_string(), "A1".to_string()),
        ];
        let actual = enum_variant_names_with_collision_resolution(&values);
        assert_eq!(expected, actual);
    }

    #[test]
    fn enum_variant_names_with_collision_resolution_no_collision() {
        let values: Vec<String> = vec!["open".to_string(), "closed".to_string()];
        let expected: Vec<(String, String)> = vec![
            ("open".to_string(), "Open".to_string()),
            ("closed".to_string(), "Closed".to_string()),
        ];
        let actual = enum_variant_names_with_collision_resolution(&values);
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_struct_name_self_keyword_escaped() {
        let expected = "Self_";
        let actual = sanitize_struct_name("self");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_struct_name_type_not_keyword_in_pascal() {
        let expected = "Type";
        let actual = sanitize_struct_name("type");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_struct_name_struct_not_keyword_in_pascal() {
        let expected = "Struct";
        let actual = sanitize_struct_name("struct");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_struct_name_leading_digit() {
        let expected = "N123";
        let actual = sanitize_struct_name("123");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_struct_name_empty_unnamed() {
        let expected = "Unnamed";
        let actual = sanitize_struct_name("");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_empty() {
        let expected = "empty";
        let actual = sanitize_field_name("");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_leading_digit() {
        let expected = "field_123";
        let actual = sanitize_field_name("123");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_keyword_type_escaped() {
        let expected = "type_";
        let actual = sanitize_field_name("type");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_keyword_self_escaped() {
        let expected = "self_";
        let actual = sanitize_field_name("self");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_single_underscore_becomes_empty() {
        let expected = "empty";
        let actual = sanitize_field_name("_");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_invalid_chars_replaced() {
        let expected = "foo_bar_baz";
        let actual = sanitize_field_name("foo.bar%baz");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_non_ascii_replaced() {
        let expected = "empty";
        let actual = sanitize_field_name("é");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_keyword_async_escaped() {
        let expected = "async_";
        let actual = sanitize_field_name("async");
        assert_eq!(expected, actual);
    }

    #[test]
    fn stability_golden_type_struct_name() {
        let expected = "Type";
        let actual = sanitize_struct_name("type");
        assert_eq!(expected, actual);
    }

    #[test]
    fn stability_golden_type_field_name() {
        let expected = "type_";
        let actual = sanitize_field_name("type");
        assert_eq!(expected, actual);
    }

    #[test]
    fn stability_golden_self_struct_name() {
        let expected = "Self_";
        let actual = sanitize_struct_name("self");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_module_name_empty() {
        let expected = "schema";
        let actual = sanitize_module_name("");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_module_name_leading_digit() {
        let expected = "schema_123";
        let actual = sanitize_module_name("123");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_module_name_reserved_crate() {
        let expected = "crate_mod";
        let actual = sanitize_module_name("crate");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_module_name_reserved_self() {
        let expected = "self_mod";
        let actual = sanitize_module_name("self");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_module_name_reserved_super() {
        let expected = "super_mod";
        let actual = sanitize_module_name("super");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_module_name_every_keyword_gets_mod_suffix() {
        let keywords: Vec<&str> = RUST_KEYWORDS_FIELD
            .iter()
            .copied()
            .chain([RUST_KEYWORD_TYPE_SELF])
            .collect();
        let expected: Vec<String> = keywords.iter().map(|k| format!("{k}_mod")).collect();
        let actual: Vec<String> = keywords.iter().map(|k| sanitize_module_name(k)).collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_module_name_every_keyword_result_is_an_identifier() {
        for keyword in RUST_KEYWORDS_FIELD
            .iter()
            .chain(&[RUST_KEYWORD_TYPE_SELF, "_"])
        {
            let name: String = sanitize_module_name(keyword);
            let parsed: Result<syn::Ident, syn::Error> = syn::parse_str(&name);
            assert!(parsed.is_ok(), "{keyword} became {name}, not an identifier");
        }
    }

    #[test]
    fn sanitize_module_name_keyword_type() {
        let expected = "type_mod";
        let actual = sanitize_module_name("type");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_module_name_keyword_self_type() {
        let expected = "Self_mod";
        let actual = sanitize_module_name("Self");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_module_name_lone_underscore() {
        let expected = "__mod";
        let actual = sanitize_module_name("_");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_module_name_lone_separator_becomes_underscore_mod() {
        let expected = "__mod";
        let actual = sanitize_module_name("-");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_module_name_keyword_prefix_unchanged() {
        let expected = "types";
        let actual = sanitize_module_name("types");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_module_name_weak_keyword_unchanged() {
        let expected = "union";
        let actual = sanitize_module_name("union");
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_name_from_path_keyword_stem() {
        let expected = "enum_mod";
        let actual = module_name_from_path("dir/enum.json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_module_name_normal_stem_unchanged() {
        let expected = "my_schema";
        let actual = sanitize_module_name("my_schema");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_module_name_hyphen_to_underscore() {
        let expected = "my_schema";
        let actual = sanitize_module_name("my-schema");
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_name_from_path_uses_stem() {
        let expected = "schema_1";
        let actual = module_name_from_path("dir/schema-1.json");
        assert_eq!(expected, actual);
    }

    /// Every name `names` gets, in order, from one fresh [`ModuleNames`].
    fn allocate_all(names: &[&str]) -> Vec<String> {
        let mut module_names: ModuleNames = ModuleNames::new();
        names
            .iter()
            .map(|name: &&str| module_names.allocate(name))
            .collect()
    }

    #[test]
    fn module_names_distinct_names_unchanged() {
        let expected: Vec<String> = vec!["a".to_string(), "b".to_string()];
        let actual: Vec<String> = allocate_all(&["a", "b"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_repeated_name_gets_numbered_suffixes() {
        let expected: Vec<String> = ["item", "item_2", "item_3"].map(String::from).to_vec();
        let actual: Vec<String> = allocate_all(&["item", "item", "item"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_keyword_and_its_suffixed_form_differ() {
        let expected: Vec<String> = ["type_mod", "type_mod_2"].map(String::from).to_vec();
        let actual: Vec<String> = allocate_all(&["type", "type_mod"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_suffixed_form_first_then_keyword() {
        let expected: Vec<String> = ["type_mod", "type_mod_2"].map(String::from).to_vec();
        let actual: Vec<String> = allocate_all(&["type_mod", "type"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_names_equal_after_sanitizing_collide() {
        let expected: Vec<String> = ["my_schema", "my_schema_2", "my_schema_3"]
            .map(String::from)
            .to_vec();
        let actual: Vec<String> = allocate_all(&["my-schema", "my_schema", "my.schema"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_suffix_skips_a_name_already_taken() {
        let expected: Vec<String> = ["item_2", "item", "item_3"].map(String::from).to_vec();
        let actual: Vec<String> = allocate_all(&["item_2", "item", "item"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_taken_suffix_gets_its_own_suffix() {
        let expected: Vec<String> = ["item", "item_2", "item_2_2"].map(String::from).to_vec();
        let actual: Vec<String> = allocate_all(&["item", "item", "item_2"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_shared_is_always_taken() {
        let expected: Vec<String> = ["shared_2", "shared_3"].map(String::from).to_vec();
        let actual: Vec<String> = allocate_all(&["shared", "shared"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_lone_underscore_and_its_suffixed_form_differ() {
        let expected: Vec<String> = ["__mod", "__mod_2"].map(String::from).to_vec();
        let actual: Vec<String> = allocate_all(&["_", "__mod"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_empty_names_collide_on_the_fallback() {
        let expected: Vec<String> = ["schema", "schema_2"].map(String::from).to_vec();
        let actual: Vec<String> = allocate_all(&["", "!!"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_same_input_same_output() {
        let names: [&str; 5] = ["type", "item", "type_mod", "item", "_"];
        let expected: Vec<String> = allocate_all(&names);
        let actual: Vec<String> = allocate_all(&names);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_every_result_is_an_identifier() {
        let names: [&str; 8] = [
            "type", "type_mod", "_", "__mod", "self", "Self", "item", "item",
        ];
        let expected: Vec<bool> = vec![true; names.len()];
        let actual: Vec<bool> = allocate_all(&names)
            .iter()
            .map(|name: &String| syn::parse_str::<syn::Ident>(name).is_ok())
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_default_is_new() {
        let expected: ModuleNames = ModuleNames::new();
        let actual: ModuleNames = ModuleNames::default();
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_name_from_path_no_extension() {
        let expected = "schema";
        let actual = module_name_from_path("path/to/schema");
        assert_eq!(expected, actual);
    }
}
