//! Integration test: `json_schema_to_rust!` with schema files whose module names collide after
//! sanitizing (`type.json` and `type_mod.json`, two `item.json`s): an already-valid name
//! (`type_mod`, the first `item`) keeps its module, and the others get a `_2` suffix, so the
//! expansion compiles.

use json_schema_rs_macro::json_schema_to_rust;
use std::collections::BTreeMap;

json_schema_to_rust!(
    r#"{"type":"object","properties":{"inline":{"type":"string"}}}"#,
    "tests/fixtures/type.json",
    "tests/fixtures/type_mod.json",
    "tests/fixtures/collisions/a/item.json",
    "tests/fixtures/collisions/b/item.json",
    "tests/fixtures/_.json"
);

#[test]
fn colliding_module_names_keep_valid_names_and_suffix_the_rest() {
    let inline = schema_0::Root {
        inline: Some(String::from("i")),
        additional: BTreeMap::new(),
    };
    let kind = type_mod_2::Root {
        kind: Some(String::from("k")),
        additional: BTreeMap::new(),
    };
    let label = type_mod::Root {
        label: Some(String::from("l")),
        additional: BTreeMap::new(),
    };
    let name = item::Root {
        name: Some(String::from("n")),
        additional: BTreeMap::new(),
    };
    let size = item_2::Root {
        size: Some(3),
        additional: BTreeMap::new(),
    };
    let flag = __mod::Root {
        flag: Some(true),
        additional: BTreeMap::new(),
    };
    let expected: (&str, &str, &str, &str, i64, bool) = ("i", "k", "l", "n", 3, true);
    let actual: (&str, &str, &str, &str, i64, bool) = (
        inline.inline.as_deref().unwrap_or_default(),
        kind.kind.as_deref().unwrap_or_default(),
        label.label.as_deref().unwrap_or_default(),
        name.name.as_deref().unwrap_or_default(),
        size.size.unwrap_or_default(),
        flag.flag.unwrap_or_default(),
    );
    assert_eq!(expected, actual);
}
