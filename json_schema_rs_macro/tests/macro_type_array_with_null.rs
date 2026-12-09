//! Integration test: `json_schema_to_rust!` with an optional property whose `type` is
//! `["string", "null"]`: absent, `null` and a string are three states; and nullable struct roots,
//! whose root type is an `Option` of the struct.

use json_schema_rs::Nullable;
use json_schema_rs_macro::json_schema_to_rust;

json_schema_to_rust!(r#"{"type":"object","properties":{"name":{"type":["string","null"]}}}"#);

#[test]
fn type_array_with_null_property_deserializes_string() {
    let json = r#"{"name":"x"}"#;
    let root: schema_0::Root = serde_json::from_str(json).unwrap();
    let expected: Nullable<String> = Nullable::Value("x".to_string());
    let actual: Nullable<String> = root.name;
    assert_eq!(expected, actual);
}

#[test]
fn type_array_with_null_property_deserializes_null_as_null() {
    let json = r#"{"name":null}"#;
    let root: schema_0::Root = serde_json::from_str(json).unwrap();
    let expected: Nullable<String> = Nullable::Null;
    let actual: Nullable<String> = root.name;
    assert_eq!(expected, actual);
}

#[test]
fn type_array_with_null_property_absent_deserializes_as_absent() {
    let json = "{}";
    let root: schema_0::Root = serde_json::from_str(json).unwrap();
    let expected: Nullable<String> = Nullable::Absent;
    let actual: Nullable<String> = root.name;
    assert_eq!(expected, actual);
}

#[test]
fn type_array_with_null_property_round_trips_absent_and_null_apart() {
    let round_trip = |json: &str| -> serde_json::Value {
        let root: schema_0::Root = serde_json::from_str(json).unwrap();
        serde_json::to_value(&root).unwrap()
    };
    let expected: (serde_json::Value, serde_json::Value) =
        (serde_json::json!({}), serde_json::json!({"name": null}));
    let actual: (serde_json::Value, serde_json::Value) =
        (round_trip("{}"), round_trip(r#"{"name":null}"#));
    assert_eq!(expected, actual);
}

mod nullable_root {
    json_schema_rs_macro::json_schema_to_rust!(
        r#"{"title":"Veg","type":["object","null"],"properties":{"name":{"type":"string"}},"required":["name"]}"#,
        r#"{"anyOf":[{"type":"object","properties":{"name":{"type":"string"}},"required":["name"]},{"type":"null"}]}"#
    );
}

#[test]
fn nullable_struct_roots_read_null_and_objects() {
    let veg = |json: &str| -> Option<Option<String>> {
        serde_json::from_str::<nullable_root::schema_0::Veg>(json)
            .ok()
            .map(|root| root.map(|veg| veg.name))
    };
    let any_of = |json: &str| -> Option<Option<String>> {
        serde_json::from_str::<nullable_root::schema_1::Root>(json)
            .ok()
            .map(|root| root.map(|inner| inner.name))
    };
    let expected: [Option<Option<String>>; 6] = [
        Some(None),
        Some(Some("pea".to_string())),
        None,
        Some(None),
        Some(Some("pea".to_string())),
        None,
    ];
    let actual: [Option<Option<String>>; 6] = [
        veg("null"),
        veg(r#"{"name":"pea"}"#),
        veg("1"),
        any_of("null"),
        any_of(r#"{"name":"pea"}"#),
        any_of("1"),
    ];
    assert_eq!(expected, actual);
}
