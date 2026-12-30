//! Integration test: `json_schema_to_rust!` infers a struct from `properties` without `type`, in a
//! union as elsewhere: another JSON type is valid, but the Rust type cannot hold it and says so.

use json_schema_rs_macro::json_schema_to_rust;
use schema_0::Root;

json_schema_to_rust!(
    r#"{"properties":{"p1":{"type":"string"}},"anyOf":[{"required":["p3"]},{"type":"object","properties":{"leaf":{"type":"integer"}},"required":["leaf"]}]}"#
);

#[test]
fn union_of_structs_refuses_a_string_its_schema_accepts() {
    let expected: String = r#"no variant of Root can hold this value, which its schema accepts: invalid type: string "s", expected struct RootP3"#.to_string();
    let actual: String = Root::try_from(serde_json::json!("s"))
        .expect_err("not a struct")
        .to_string();
    assert_eq!(expected, actual);
}
