//! Integration test: `json_schema_to_rust!` with property keys and enum values that are not Rust
//! identifiers (a leading digit, spaces, punctuation, a leading `_`, collisions, digit-led
//! capitals).

use json_schema_rs_macro::json_schema_to_rust;
use std::collections::BTreeMap;

json_schema_to_rust!(
    r#"{"type":"object","properties":{"1 a":{"type":"string"},"1B":{"type":"string"},"2FaB":{"type":"string"},"2.b":{"type":"integer"},"_1a":{"type":"string"},"__":{"type":"string"},"!!":{"type":"string"},"kind":{"enum":["a","A","a0","1 a"]}}}"#
);

#[test]
fn awkward_keys_round_trip_through_renamed_fields() {
    let input: serde_json::Value = serde_json::json!({
        "1 a": "x", "1B": "b", "2FaB": "f", "2.b": 2, "_1a": "y", "__": "z", "!!": "w", "kind": "a0"
    });
    let root: schema_0::Root = serde_json::from_value(input.clone()).expect("deserialize");
    let expected: (serde_json::Value, schema_0::Root) = (
        input,
        schema_0::Root {
            empty0: Some("w".to_string()),
            field_1_a: Some("x".to_string()),
            field_1b: Some("b".to_string()),
            field_2fa_b: Some("f".to_string()),
            field_2_b: Some(2),
            field_1a: Some("y".to_string()),
            empty1: Some("z".to_string()),
            kind: Some(schema_0::Kind::A0),
            additional: BTreeMap::new(),
        },
    );
    let actual: (serde_json::Value, schema_0::Root) =
        (serde_json::to_value(&root).expect("serialize"), root);
    assert_eq!(expected, actual);
}
