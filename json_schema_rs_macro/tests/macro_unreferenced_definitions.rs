//! Integration test: `json_schema_to_rust!` names a definition nothing refers to after its key,
//! unless the root's title is the same.

use json_schema_rs_macro::json_schema_to_rust;
use schema_0::{B, Doc, Doc0, Tag};

json_schema_to_rust!(
    r##"{"title":"Doc","type":"object","properties":{"d":{"type":"integer"}},"$defs":{"Doc":{"allOf":[{"$ref":"#/$defs/A"},{"properties":{"c":{"type":"integer"}},"required":["c"]}]},"A":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]},"B":{"allOf":[{"$ref":"#/$defs/A"},{"properties":{"b":{"type":"integer"}},"required":["b"]}]},"Tags":{"type":"array","items":{"type":"object","properties":{"t":{"type":"integer"}},"required":["t"]}}}}"##
);

#[test]
fn all_of_and_array_items_take_the_definition_key() {
    let b: B = serde_json::from_str(r#"{"id":"x","b":1}"#).expect("a B");
    let tags: Vec<Tag> = serde_json::from_str(r#"[{"t":2}]"#).expect("tags");
    let expected: (i64, Vec<i64>) = (1, vec![2]);
    let actual: (i64, Vec<i64>) = (b.b, tags.iter().map(|tag: &Tag| tag.t).collect());
    assert_eq!(expected, actual);
}

#[test]
fn root_keeps_its_title_over_an_all_of_definition_keyed_the_same() {
    let root: Doc = serde_json::from_str(r#"{"d":1}"#).expect("the root");
    let definition: Doc0 = serde_json::from_str(r#"{"id":"x","c":2}"#).expect("the definition");
    let expected: (Option<i64>, i64) = (Some(1), 2);
    let actual: (Option<i64>, i64) = (root.d, definition.c);
    assert_eq!(expected, actual);
}
