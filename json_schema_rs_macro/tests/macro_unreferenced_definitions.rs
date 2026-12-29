//! Integration test: `json_schema_to_rust!` names a definition nothing refers to after its key.

use json_schema_rs_macro::json_schema_to_rust;
use schema_0::{B, Tag};

json_schema_to_rust!(
    r##"{"$defs":{"A":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]},"B":{"allOf":[{"$ref":"#/$defs/A"},{"properties":{"b":{"type":"integer"}},"required":["b"]}]},"Tags":{"type":"array","items":{"type":"object","properties":{"t":{"type":"integer"}},"required":["t"]}}}}"##
);

#[test]
fn all_of_and_array_items_take_the_definition_key() {
    let b: B = serde_json::from_str(r#"{"id":"x","b":1}"#).expect("a B");
    let tags: Vec<Tag> = serde_json::from_str(r#"[{"t":2}]"#).expect("tags");
    let expected: (i64, Vec<i64>) = (1, vec![2]);
    let actual: (i64, Vec<i64>) = (b.b, tags.iter().map(|tag: &Tag| tag.t).collect());
    assert_eq!(expected, actual);
}
