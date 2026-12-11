//! Sanitization of names and paths for Rust codegen and CLI output: struct, enum, variant, field
//! and module names, and file and directory path components, each with non-ASCII characters
//! replaced by `_`. [`RenameRule`] applies serde's `rename_all` case rules.

use heck::{ToPascalCase, ToSnakeCase};
use std::collections::{BTreeSet, HashMap};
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
/// Every character other than an ASCII letter, digit or `_` becomes `_` first. Empty input
/// becomes `empty`. A key starting with a digit becomes `field_{key}`, converted to `snake_case`
/// (heck) only when `field_{key}` is not snake case already (`1A` → `field_1a`, `1_a` →
/// `field_1_a`). Otherwise the result is converted to `snake_case`; one that is left empty
/// becomes `empty`, one left starting with a digit (heck drops leading `_`: `_1a`) gets the
/// `field_` prefix, and a Rust keyword gets a trailing `_`. The result is always a valid
/// identifier, and snake case as rustc's `non_snake_case` lint reads it.
#[must_use]
pub fn sanitize_field_name(key: &str) -> String {
    let s: String = key
        .chars()
        .map(|c| {
            if c == '_' || c.is_ascii_alphanumeric() {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() {
        return "empty".to_string();
    }
    if s.starts_with(|c: char| c.is_ascii_digit()) {
        let name: String = format!("field_{s}");
        if is_snake_case(&name) {
            return name;
        }
        // heck keeps the leading digit, so the result still needs the prefix.
        return format!("field_{}", s.to_snake_case());
    }
    let s: String = s.to_snake_case();
    if s.is_empty() {
        return "empty".to_string();
    }
    if s.starts_with(|c: char| c.is_ascii_digit()) {
        return format!("field_{s}");
    }
    if is_rust_keyword_field(&s) {
        return format!("{s}_");
    }
    s
}

/// Whether an ASCII identifier passes rustc's `non_snake_case` lint: after trimming leading
/// and trailing `_`, no uppercase letter and no `__`.
pub(crate) fn is_snake_case(name: &str) -> bool {
    let trimmed: &str = name.trim_matches('_');
    !trimmed.contains("__") && !trimmed.bytes().any(|b| b.is_ascii_uppercase())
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
/// ([`enum_variant_name_from_value`]), made unique as codegen makes its variants: values whose names
/// collide (`a` and `A` both → `A`) get a numeric suffix in input order (`A0`, `A1`), skipping
/// names other values take (`["a", "A", "a0"]` gives `A1`, `A2`, `A0`).
#[must_use]
pub fn enum_variant_names_with_collision_resolution(values: &[String]) -> Vec<(String, String)> {
    let bases: Vec<String> = values
        .iter()
        .map(|v| enum_variant_name_from_value(v))
        .collect();
    values.iter().cloned().zip(unique_idents(&bases)).collect()
}

/// Final names for identifiers that must be unique among themselves (fields of one struct,
/// variants of one enum), in order. A base no other shares is kept as is; every base that
/// several share is suffixed on each of them with the first free counter from 0 (`a`, `a` give
/// `a0`, `a1`), skipping names that are taken, so the result has no duplicates.
#[must_use]
pub(crate) fn unique_idents(bases: &[String]) -> Vec<String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for base in bases {
        *counts.entry(base.as_str()).or_insert(0) += 1;
    }
    let mut taken: BTreeSet<String> = bases
        .iter()
        .filter(|b| counts[b.as_str()] == 1)
        .cloned()
        .collect();
    let mut next: HashMap<&str, usize> = HashMap::new();
    bases
        .iter()
        .map(|base| {
            if counts[base.as_str()] == 1 {
                return base.clone();
            }
            let counter: &mut usize = next.entry(base.as_str()).or_insert(0);
            loop {
                let candidate: String = format!("{base}{counter}");
                *counter += 1;
                if taken.insert(candidate.clone()) {
                    return candidate;
                }
            }
        })
        .collect()
}

/// Sanitizes a struct (or enum) name to a Rust type identifier: [`to_pascal_case`], then `Self`
/// (the only `PascalCase` keyword) becomes `Self_`. An `_` between two ASCII digits is kept
/// (`GetPetResponse200_2`, not `GetPetResponse2002`): rustc's `non_camel_case_types` allows it,
/// and the digits on each side stay apart.
#[must_use]
pub fn sanitize_struct_name(s: &str) -> String {
    let characters: Vec<char> = s.chars().collect();
    let mut pieces: Vec<String> = vec![String::new()];
    for (index, &character) in characters.iter().enumerate() {
        let between_digits: bool = character == '_'
            && index > 0
            && characters[index - 1].is_ascii_digit()
            && characters.get(index + 1).is_some_and(char::is_ascii_digit);
        if between_digits {
            pieces.push(String::new());
        } else if let Some(piece) = pieces.last_mut() {
            piece.push(character);
        }
    }
    let mut pascal: String = to_pascal_case(&pieces[0]);
    for piece in &pieces[1..] {
        pascal.push('_');
        pascal.push_str(&piece.to_pascal_case());
    }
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

/// Module name from a file path: takes the file stem ([`path_stem`]) then applies
/// [`sanitize_module_name`].
#[must_use]
pub fn module_name_from_path(path: &str) -> String {
    sanitize_module_name(path_stem(path))
}

/// The file stem of `path` (`dir/my-schema.json` → `my-schema`), or `schema` when it has none:
/// the name [`unique_module_names`] takes for a file.
#[must_use]
pub fn path_stem(path: &str) -> &str {
    Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("schema")
}

/// The module that holds the items several schemas share, beside the per-schema modules.
pub const SHARED_MODULE: &str = "shared";

/// Unique module names, in order, for `names` (file stems, directory names or any text) declared
/// in one place: the per-schema modules of one expansion or file, or one directory of the CLI's
/// output.
///
/// Two passes keep a name stable when another input is added:
///
/// 1. A name that is already a module name ([`sanitize_module_name`] leaves it unchanged) keeps
///    it exactly, first come in input order.
/// 2. The rest (names that sanitizing changes, and repeats) are sanitized in sorted order, each
///    getting the first free `_2`, `_3`, ... suffix when taken.
///
/// Names are compared ASCII case-insensitively (`Foo` and `foo` collide), so the output files of
/// two modules never collide on a case-insensitive file system, but keep their casing.
/// [`SHARED_MODULE`] is always taken, whether or not the output has shared items.
///
/// ```
/// use json_schema_rs::sanitizers::unique_module_names;
///
/// let actual: Vec<String> =
///     unique_module_names(&["type", "type_mod", "item", "Item", "shared", "a-b", "a_b"]);
/// let expected: Vec<&str> = vec!["type_mod_2", "type_mod", "item", "Item_2", "shared_2", "a_b_2", "a_b"];
/// assert_eq!(expected, actual);
/// ```
#[must_use]
pub fn unique_module_names<S: AsRef<str>>(names: &[S]) -> Vec<String> {
    let mut taken: BTreeSet<String> = BTreeSet::from([SHARED_MODULE.to_string()]);
    let mut out: Vec<Option<String>> = vec![None; names.len()];
    for (slot, name) in out.iter_mut().zip(names) {
        let name: &str = name.as_ref();
        if sanitize_module_name(name) == name && taken.insert(name.to_ascii_lowercase()) {
            *slot = Some(name.to_string());
        }
    }
    let mut rest: Vec<(&str, usize)> = names
        .iter()
        .enumerate()
        .filter(|(index, _)| out.get(*index).is_some_and(Option::is_none))
        .map(|(index, name)| (name.as_ref(), index))
        .collect();
    rest.sort_unstable();
    for (name, index) in rest {
        let base: String = sanitize_module_name(name);
        let mut candidate: String = base.clone();
        let mut suffix: usize = 2;
        while !taken.insert(candidate.to_ascii_lowercase()) {
            candidate = format!("{base}_{suffix}");
            suffix += 1;
        }
        if let Some(slot) = out.get_mut(index) {
            *slot = Some(candidate);
        }
    }
    out.into_iter().map(Option::unwrap_or_default).collect()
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
                // serde writes the kebab rules as the snake name with every `_` replaced by
                // `-`, the variant's own underscores included.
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
    }
}

/// Lowercases the first character of `name` in place (ASCII case mapping, as serde does).
fn lower_first(name: &mut str) {
    if let Some(first) = name.get_mut(0..1) {
        first.make_ascii_lowercase();
    }
}

/// Awkward names for the property-style naming tests here and in codegen.
#[cfg(test)]
pub(crate) mod awkward_names {
    use super::is_rust_keyword;
    use std::collections::BTreeSet;

    /// Awkward property keys and enum values: every fragment, and every pair of fragments
    /// joined directly and with a space, deduplicated (JSON object keys are unique).
    pub(crate) fn awkward_inputs() -> Vec<String> {
        const FRAGMENTS: &[&str] = &[
            "",
            "a",
            "A",
            "a0",
            "a1",
            "a_2",
            "A0",
            "_",
            "__",
            "_a",
            "_1a",
            "0",
            "1",
            "1a",
            "1A",
            "1AB",
            "1aB",
            "2FaB",
            "1A_",
            "1a_",
            "1__a",
            "1 a",
            "2.b",
            "9 9",
            " ",
            "-",
            "--",
            ".",
            "!!",
            "$ref",
            "@type",
            "a b",
            "a-b",
            "a_b",
            "aB",
            "AB",
            "HTTPResponse",
            "é",
            "日本",
            "ü1",
            "type",
            "self",
            "Self",
            "crate",
            "super",
            "gen",
            "async",
            "r#",
            "empty",
            "field_1_a",
            "field_",
            "additional",
            "E1",
            "N1",
            "Unnamed",
            "EUnnamed",
            "ESelf",
            "Value",
        ];
        let mut out: Vec<String> = FRAGMENTS.iter().map(|f| (*f).to_string()).collect();
        for first in FRAGMENTS {
            for second in FRAGMENTS {
                out.push(format!("{first}{second}"));
                out.push(format!("{first} {second}"));
            }
        }
        let mut seen: BTreeSet<String> = BTreeSet::new();
        out.retain(|s| seen.insert(s.clone()));
        out
    }

    /// Whether `name` is usable as a Rust field or variant name without `r#`.
    fn is_valid_ident(name: &str) -> bool {
        syn::parse_str::<syn::Ident>(name).is_ok() && !is_rust_keyword(name)
    }

    /// The names of `names` that are not valid identifiers, or repeat an earlier one.
    fn invalid_or_repeated(names: &[String]) -> Vec<String> {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        names
            .iter()
            .filter(|name| !is_valid_ident(name) || !seen.insert(name.as_str()))
            .cloned()
            .collect()
    }

    /// Runs `name_all` over every awkward input at once, and over windows of a few
    /// neighbouring inputs (many small collision groups), collecting the bad names.
    pub(crate) fn bad_names(name_all: impl Fn(&[String]) -> Vec<String>) -> Vec<String> {
        let inputs: Vec<String> = awkward_inputs();
        let mut bad: Vec<String> = invalid_or_repeated(&name_all(&inputs));
        for window in inputs.windows(7) {
            bad.extend(invalid_or_repeated(&name_all(window)));
        }
        bad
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

    /// A variant's own `_` under each rule that splits words: serde builds the kebab rules
    /// from the snake name with every `_` replaced by `-`.
    #[test]
    fn rename_rule_variant_with_underscores() {
        let expected: Vec<(&str, String)> = vec![
            ("snake_case", "lower_case|a__b|__leading".to_string()),
            (
                "SCREAMING_SNAKE_CASE",
                "LOWER_CASE|A__B|__LEADING".to_string(),
            ),
            ("kebab-case", "lower-case|a--b|--leading".to_string()),
            (
                "SCREAMING-KEBAB-CASE",
                "LOWER-CASE|A--B|--LEADING".to_string(),
            ),
        ];
        let actual: Vec<(&str, String)> = expected
            .iter()
            .map(|(name, _)| {
                let rule: super::RenameRule =
                    super::RenameRule::from_serde_name(name).expect("known rule");
                let names: Vec<String> = ["lower_case", "A_B", "_Leading"]
                    .iter()
                    .map(|variant: &&str| rule.apply_to_variant(variant))
                    .collect();
                (*name, names.join("|"))
            })
            .collect();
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
    fn enum_variant_names_with_collision_resolution_suffix_skips_later_value() {
        let values: Vec<String> = vec!["a".to_string(), "A".to_string(), "a0".to_string()];
        let expected: Vec<(String, String)> = vec![
            ("a".to_string(), "A1".to_string()),
            ("A".to_string(), "A2".to_string()),
            ("a0".to_string(), "A0".to_string()),
        ];
        let actual: Vec<(String, String)> = enum_variant_names_with_collision_resolution(&values);
        assert_eq!(expected, actual);
    }

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    }

    #[test]
    fn unique_idents_distinct_unchanged() {
        let expected: Vec<String> = strings(&["a", "b", "a0"]);
        let actual: Vec<String> = unique_idents(&strings(&["a", "b", "a0"]));
        assert_eq!(expected, actual);
    }

    #[test]
    fn unique_idents_collision_suffixes_every_member() {
        let expected: Vec<String> = strings(&["a0", "b", "a1"]);
        let actual: Vec<String> = unique_idents(&strings(&["a", "b", "a"]));
        assert_eq!(expected, actual);
    }

    #[test]
    fn unique_idents_suffix_skips_taken_name() {
        let expected: Vec<String> = strings(&["a1", "a0", "a2"]);
        let actual: Vec<String> = unique_idents(&strings(&["a", "a0", "a"]));
        assert_eq!(expected, actual);
    }

    #[test]
    fn unique_idents_suffix_skips_other_groups_suffixes() {
        let expected: Vec<String> = strings(&["a0", "a1", "a00", "a01", "a10", "a11"]);
        let actual: Vec<String> = unique_idents(&strings(&["a", "a", "a0", "a0", "a1", "a1"]));
        assert_eq!(expected, actual);
    }

    #[test]
    fn field_names_of_awkward_keys_are_valid_and_unique() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = awkward_names::bad_names(|keys: &[String]| {
            let bases: Vec<String> = keys.iter().map(|k| sanitize_field_name(k)).collect();
            unique_idents(&bases)
        });
        assert_eq!(expected, actual);
    }

    #[test]
    fn field_names_of_awkward_keys_are_snake_case() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = awkward_names::awkward_inputs()
            .iter()
            .map(|k| sanitize_field_name(k))
            .filter(|name| !is_snake_case(name))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn variant_names_of_awkward_values_are_valid_and_unique() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = awkward_names::bad_names(|values: &[String]| {
            enum_variant_names_with_collision_resolution(values)
                .into_iter()
                .map(|(_, name)| name)
                .collect()
        });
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
    fn sanitize_struct_name_keeps_underscore_between_digits() {
        let expected: Vec<&str> = vec!["GetPetResponse200_2", "N1_2", "V12", "Item2Name", "A1B2"];
        let actual: Vec<String> = [
            "GetPetResponse200_2",
            "1_2",
            "v1__2",
            "item_2_name",
            "a1_b2",
        ]
        .into_iter()
        .map(sanitize_struct_name)
        .collect();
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
    fn sanitize_field_name_leading_digit_with_space_replaced() {
        let expected: &str = "field_1_a";
        let actual: String = sanitize_field_name("1 a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_leading_digit_with_dot_replaced() {
        let expected: &str = "field_2_b";
        let actual: String = sanitize_field_name("2.b");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_leading_digit_with_hyphen_replaced() {
        let expected: &str = "field_1_x";
        let actual: String = sanitize_field_name("1-x");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_leading_digit_with_non_ascii_replaced() {
        let expected: &str = "field_1_";
        let actual: String = sanitize_field_name("1é");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_leading_digit_uppercase_snake_cased() {
        let expected: &str = "field_1a";
        let actual: String = sanitize_field_name("1A");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_leading_digit_camel_case_snake_cased() {
        let expected: &str = "field_1a_bc";
        let actual: String = sanitize_field_name("1ABc");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_leading_digit_lower_then_upper_snake_cased() {
        let expected: &str = "field_2fa_b";
        let actual: String = sanitize_field_name("2FaB");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_leading_digit_double_underscore_snake_cased() {
        let expected: &str = "field_1_a";
        let actual: String = sanitize_field_name("1__a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_leading_digit_snake_case_kept() {
        let expected: Vec<&str> = vec!["field_1_a", "field_1a_", "field_123", "field_1_"];
        let actual: Vec<String> = ["1_a", "1a_", "123", "1é"]
            .iter()
            .map(|k| sanitize_field_name(k))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_leading_digit_case_variants_made_unique() {
        let expected: Vec<String> = strings(&["field_1a0", "field_1a1"]);
        let actual: Vec<String> =
            unique_idents(&[sanitize_field_name("1a"), sanitize_field_name("1A")]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn is_snake_case_follows_rustc() {
        let expected: Vec<bool> = vec![true, true, true, true, false, false, false];
        let actual: Vec<bool> = ["a_b", "_a", "a_", "field_1a", "field_1A", "a__b", "Ab"]
            .iter()
            .map(|n| is_snake_case(n))
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_underscore_then_digit_gets_prefix() {
        let expected: &str = "field_1a";
        let actual: String = sanitize_field_name("_1a");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_double_underscore_becomes_empty() {
        let expected: &str = "empty";
        let actual: String = sanitize_field_name("__");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_punctuation_only_becomes_empty() {
        let expected: &str = "empty";
        let actual: String = sanitize_field_name("!!");
        assert_eq!(expected, actual);
    }

    #[test]
    fn sanitize_field_name_leading_underscore_letter_dropped() {
        let expected: &str = "a";
        let actual: String = sanitize_field_name("_a");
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

    /// [`unique_module_names`] of `names`, as owned strings.
    fn allocate_all(names: &[&str]) -> Vec<String> {
        unique_module_names(names)
    }

    /// `names` as owned strings, for expected values.
    fn owned(names: &[&str]) -> Vec<String> {
        names
            .iter()
            .map(|name: &&str| (*name).to_string())
            .collect()
    }

    #[test]
    fn module_names_distinct_names_unchanged() {
        let expected: Vec<String> = owned(&["a", "b"]);
        let actual: Vec<String> = allocate_all(&["a", "b"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_empty_input() {
        let expected: Vec<String> = Vec::new();
        let actual: Vec<String> = allocate_all(&[]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_repeated_name_gets_numbered_suffixes() {
        let expected: Vec<String> = owned(&["item", "item_2", "item_3"]);
        let actual: Vec<String> = allocate_all(&["item", "item", "item"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_valid_name_kept_when_keyword_added_before() {
        let expected: Vec<String> = owned(&["type_mod_2", "type_mod"]);
        let actual: Vec<String> = allocate_all(&["type", "type_mod"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_valid_name_kept_when_keyword_added_after() {
        let expected: Vec<String> = owned(&["type_mod", "type_mod_2"]);
        let actual: Vec<String> = allocate_all(&["type_mod", "type"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_valid_name_kept_when_hyphenated_added_before() {
        let expected: Vec<String> = owned(&["a_b_2", "a_b"]);
        let actual: Vec<String> = allocate_all(&["a-b", "a_b"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_valid_name_kept_when_hyphenated_added_after() {
        let expected: Vec<String> = owned(&["a_b", "a_b_2"]);
        let actual: Vec<String> = allocate_all(&["a_b", "a-b"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_sanitized_names_allocated_in_sorted_order() {
        let expected: Vec<String> = owned(&["my_schema_3", "my_schema", "my_schema_2"]);
        let actual: Vec<String> = allocate_all(&["my.schema", "my_schema", "my-schema"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_sanitized_order_independent_of_input_order() {
        let expected: Vec<String> = owned(&["my_schema_2", "my_schema_3", "my_schema"]);
        let actual: Vec<String> = allocate_all(&["my-schema", "my.schema", "my_schema"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_valid_suffixed_name_kept_before_repeat() {
        let expected: Vec<String> = owned(&["item_2", "item", "item_3"]);
        let actual: Vec<String> = allocate_all(&["item_2", "item", "item"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_valid_suffixed_name_kept_after_repeat() {
        let expected: Vec<String> = owned(&["item", "item_3", "item_2"]);
        let actual: Vec<String> = allocate_all(&["item", "item", "item_2"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_shared_is_always_taken() {
        let expected: Vec<String> = owned(&["shared_2", "shared_3"]);
        let actual: Vec<String> = allocate_all(&["shared", "shared"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_shared_any_case_is_taken() {
        let expected: Vec<String> = owned(&["Shared_2"]);
        let actual: Vec<String> = allocate_all(&["Shared"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_lone_underscore_and_its_suffixed_form_differ() {
        let expected: Vec<String> = owned(&["__mod_2", "__mod"]);
        let actual: Vec<String> = allocate_all(&["_", "__mod"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_empty_names_collide_on_the_fallback() {
        let expected: Vec<String> = owned(&["schema", "schema_2"]);
        let actual: Vec<String> = allocate_all(&["", "!!"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_case_variants_collide_first_keeps_casing() {
        let expected: Vec<String> = owned(&["Foo", "foo_2"]);
        let actual: Vec<String> = allocate_all(&["Foo", "foo"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_case_variants_collide_lowercase_first() {
        let expected: Vec<String> = owned(&["foo", "Foo_2"]);
        let actual: Vec<String> = allocate_all(&["foo", "Foo"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_suffix_skips_case_variant() {
        let expected: Vec<String> = owned(&["Item_2", "item", "item_3"]);
        let actual: Vec<String> = allocate_all(&["Item_2", "item", "item"]);
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_non_ascii_sanitized_after_valid() {
        let expected: Vec<String> = owned(&["caf__2", "caf_"]);
        let actual: Vec<String> = allocate_all(&["café", "caf_"]);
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
        let names: [&str; 10] = [
            "type", "type_mod", "_", "__mod", "self", "Self", "item", "item", "3d", "é",
        ];
        let expected: Vec<bool> = vec![true; names.len()];
        let actual: Vec<bool> = allocate_all(&names)
            .iter()
            .map(|name: &String| syn::parse_str::<syn::Ident>(name).is_ok())
            .collect();
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_names_every_result_unique_ignoring_case() {
        let names: [&str; 8] = [
            "Foo", "foo", "FOO", "foo_2", "Foo-2", "shared", "SHARED", "a",
        ];
        let lowered: BTreeSet<String> = allocate_all(&names)
            .iter()
            .map(|name: &String| name.to_ascii_lowercase())
            .collect();
        let expected: usize = names.len();
        let actual: usize = lowered.len();
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_stem_of_file() {
        let expected = "my-schema";
        let actual = path_stem("dir/my-schema.json");
        assert_eq!(expected, actual);
    }

    #[test]
    fn path_stem_of_empty_is_schema() {
        let expected = "schema";
        let actual = path_stem("");
        assert_eq!(expected, actual);
    }

    #[test]
    fn module_name_from_path_no_extension() {
        let expected = "schema";
        let actual = module_name_from_path("path/to/schema");
        assert_eq!(expected, actual);
    }
}
