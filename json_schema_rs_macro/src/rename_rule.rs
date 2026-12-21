//! serde's `rename_all` rules, read by `json-schema-rs-reverse-core`; a test checks that its copy names
//! members exactly as the library's `json_schema_rs::sanitizers::RenameRule`, which codegen uses.

pub(crate) use json_schema_rs_reverse_core::rename_rule::{RenameRule, rename_rule_from_lit};

#[cfg(all(test, feature = "codegen"))]
mod tests {
    use super::RenameRule;

    /// Every rule names fields and variants exactly as the library's copy, which codegen uses: on the names
    /// codegen writes, names with leading, trailing, doubled and inner underscores, digits, an already-cased
    /// word, a keyword and non-ASCII letters.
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
