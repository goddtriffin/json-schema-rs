//! Integration test: under each of serde's eight `rename_all` rules, the names in the derived
//! schema equal the names serde writes, for fields and for variants, including awkward names
//! (leading, trailing and doubled underscores, digits, mixed case, a raw identifier, non-ASCII;
//! serde's own derive panics on a non-ASCII first letter under `camelCase`, so none starts with one).
//! The expected names come from `serde_json`'s own output, not from a hand-written table.

use json_schema_rs::ToJsonSchema;
use json_schema_rs_macro::ToJsonSchema;
use serde::Serialize;
use std::collections::BTreeSet;

/// The property names of `T`'s derived schema.
fn schema_property_names<T: ToJsonSchema>() -> BTreeSet<String> {
    let schema: serde_json::Value =
        serde_json::to_value(T::json_schema().expect("schema")).expect("serialize");
    schema["properties"]
        .as_object()
        .expect("properties")
        .keys()
        .cloned()
        .collect()
}

/// The keys serde writes for `value`.
fn serde_keys<T: Serialize>(value: &T) -> BTreeSet<String> {
    let written: serde_json::Value = serde_json::to_value(value).expect("serialize");
    written
        .as_object()
        .expect("object")
        .keys()
        .cloned()
        .collect()
}

/// The `enum` values of `T`'s derived schema.
fn schema_enum_values<T: ToJsonSchema>() -> BTreeSet<String> {
    let schema: serde_json::Value =
        serde_json::to_value(T::json_schema().expect("schema")).expect("serialize");
    schema["enum"]
        .as_array()
        .expect("enum")
        .iter()
        .map(|value: &serde_json::Value| value.as_str().expect("string").to_string())
        .collect()
}

/// The strings serde writes for `variants` (a set: two variants may share a name, as `AbC` and
/// `ABC` do under `lowercase`).
fn serde_strings<T: Serialize>(variants: &[T]) -> BTreeSet<String> {
    variants
        .iter()
        .map(|variant: &T| {
            serde_json::to_value(variant)
                .expect("serialize")
                .as_str()
                .expect("string")
                .to_string()
        })
        .collect()
}

/// For each rule: a struct and a unit enum with awkward member names, and a test that the
/// derived schema names them as serde writes them.
macro_rules! rename_all_matches_serde {
    ($($module:ident => $rule:literal;)*) => {$(
        mod $module {
            use super::{BTreeSet, Serialize, ToJsonSchema};

            #[derive(Serialize, ToJsonSchema, Default)]
            #[serde(rename_all = $rule)]
            #[expect(non_snake_case)]
            pub struct Fields {
                pub plain: u8,
                pub two_words: u8,
                pub double__under: u8,
                pub _leading: u8,
                pub trailing_: u8,
                pub with_9_digit: u8,
                pub v2x: u8,
                pub a1b2: u8,
                pub mixedCase: u8,
                pub HTTP_status: u8,
                pub r#type: u8,
                pub a_über: u8,
            }

            #[derive(Serialize, ToJsonSchema)]
            #[serde(rename_all = $rule)]
            #[expect(non_camel_case_types, clippy::upper_case_acronyms)]
            pub enum Variants {
                Plain,
                TwoWords,
                lower_case,
                A_B,
                AbC,
                _Leading,
                Trailing_,
                Double__Under,
                V2,
                Http2Ok,
                ABC,
                X9y,
                Mixed_Case,
                UmlautÄx,
            }

            pub const ALL: [Variants; 14] = [
                Variants::Plain,
                Variants::TwoWords,
                Variants::lower_case,
                Variants::A_B,
                Variants::AbC,
                Variants::_Leading,
                Variants::Trailing_,
                Variants::Double__Under,
                Variants::V2,
                Variants::Http2Ok,
                Variants::ABC,
                Variants::X9y,
                Variants::Mixed_Case,
                Variants::UmlautÄx,
            ];

            #[test]
            fn field_names_match_serde() {
                let expected: BTreeSet<String> = super::serde_keys(&Fields::default());
                let actual: BTreeSet<String> = super::schema_property_names::<Fields>();
                assert_eq!(expected, actual);
            }

            #[test]
            fn variant_names_match_serde() {
                let expected: BTreeSet<String> = super::serde_strings(&ALL);
                let actual: BTreeSet<String> = super::schema_enum_values::<Variants>();
                assert_eq!(expected, actual);
            }
        }
    )*};
}

rename_all_matches_serde! {
    lowercase => "lowercase";
    uppercase => "UPPERCASE";
    pascal_case => "PascalCase";
    camel_case => "camelCase";
    snake_case => "snake_case";
    screaming_snake_case => "SCREAMING_SNAKE_CASE";
    kebab_case => "kebab-case";
    screaming_kebab_case => "SCREAMING-KEBAB-CASE";
}

/// Spelled out: serde writes a variant's own `_` as `-` under the kebab rules, and so does the schema.
#[derive(Serialize, ToJsonSchema)]
#[serde(rename_all = "kebab-case")]
#[expect(non_camel_case_types)]
enum Kebab {
    lower_case,
    A_B,
    AbC,
}

#[test]
fn kebab_case_writes_a_variants_underscores_as_hyphens() {
    let names: BTreeSet<String> = ["a--b", "ab-c", "lower-case"].map(String::from).into();
    let expected: [BTreeSet<String>; 2] = [names.clone(), names];
    let actual: [BTreeSet<String>; 2] = [
        serde_strings(&[Kebab::lower_case, Kebab::A_B, Kebab::AbC]),
        schema_enum_values::<Kebab>(),
    ];
    assert_eq!(expected, actual);
}

#[derive(Serialize, ToJsonSchema)]
#[serde(rename_all = "SCREAMING-KEBAB-CASE")]
#[expect(non_camel_case_types)]
enum ScreamingKebab {
    lower_case,
    A_B,
    AbC,
}

#[test]
fn screaming_kebab_case_writes_a_variants_underscores_as_hyphens() {
    let names: BTreeSet<String> = ["A--B", "AB-C", "LOWER-CASE"].map(String::from).into();
    let expected: [BTreeSet<String>; 2] = [names.clone(), names];
    let actual: [BTreeSet<String>; 2] = [
        serde_strings(&[
            ScreamingKebab::lower_case,
            ScreamingKebab::A_B,
            ScreamingKebab::AbC,
        ]),
        schema_enum_values::<ScreamingKebab>(),
    ];
    assert_eq!(expected, actual);
}
