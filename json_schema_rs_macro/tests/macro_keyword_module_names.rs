//! Integration test: `json_schema_to_rust!` with schema files named after Rust keywords
//! (`type.json`, `enum.json`): each module gets a `_mod` suffix, as `pub mod type` would not
//! compile.

use json_schema_rs_macro::json_schema_to_rust;
use std::collections::BTreeMap;

json_schema_to_rust!("tests/fixtures/type.json", "tests/fixtures/enum.json");

#[test]
fn keyword_file_names_get_suffixed_modules() {
    let kind = type_mod::Root {
        kind: Some(String::from("a")),
        additional: BTreeMap::new(),
    };
    let count = enum_mod::Root {
        count: Some(2),
        additional: BTreeMap::new(),
    };
    let expected: (Option<&str>, Option<i64>) = (Some("a"), Some(2));
    let actual: (Option<&str>, Option<i64>) = (kind.kind.as_deref(), count.count);
    assert_eq!(expected, actual);
}
