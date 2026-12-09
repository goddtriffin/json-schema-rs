//! Integration test: `json_schema_to_rust!` reads a schema file that starts with a UTF-8 byte
//! order mark, and so does the sibling file its `$ref` names (RFC 8259 §8.1 lets a parser skip
//! one; Windows tools write one by default).

use json_schema_rs_macro::json_schema_to_rust;

json_schema_to_rust!("tests/fixtures/byte_order_mark/order.json");

#[test]
fn files_with_a_byte_order_mark_generate_their_types() {
    let order: order::Order = serde_json::from_str(r#"{"item":{"sku":"A-1"}}"#).unwrap();
    let item: order::Item = order.item;
    let expected: &str = "A-1";
    let actual: &str = item.sku.as_str();
    assert_eq!(expected, actual);
}
