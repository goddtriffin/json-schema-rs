//! Integration test: a generated string enum reads exactly its schema's strings. serde's derive
//! would also read an externally tagged unit variant from `{"a": null}`, which the schema
//! rejects; the generated `Deserialize` reads a JSON string only. Covered for a root enum, an
//! enum property, a `const`, a nullable enum, an empty enum, strings that need escaping, from
//! text, from a `serde_json::Value`, through `FromStr` and with `extra_attrs` adding
//! `#[serde(deny_unknown_fields)]` to every type.

use json_schema_rs_macro::json_schema_to_rust;

json_schema_to_rust!(
    r#"{"type":"string","enum":["a","b"]}"#,
    r#"{"type":"object","properties":{"status":{"enum":["open","closed"]},"key":{"const":"only"},"maybe":{"type":["string","null"],"enum":["x","y",null]}},"required":["status","key","maybe"]}"#,
    r#"{"type":"object","additionalProperties":false,"properties":{"never":{"type":"string","enum":[]}}}"#
);

/// Strings that need escaping in JSON or Rust, checked against the schema validator.
mod escaped {
    json_schema_rs_macro::json_schema_to_rust!(r#"{"enum":["a\"b","é","\u0000",""]}"#);

    /// The schema the enum above is generated from.
    pub const SCHEMA: &str = r#"{"enum":["a\"b","é","\u0000",""]}"#;
}

/// `extra_attrs` (and the CLI's `--cgs-attr`) puts `#[serde(deny_unknown_fields)]` on every
/// type: serde's derive accepts it on an enum of unit variants, so the generated one must too.
mod deny_unknown {
    json_schema_rs_macro::json_schema_to_rust!(
        r#"{"type":"string","enum":["a","b"]}"#,
        extra_attrs = [serde(deny_unknown_fields)]
    );
}

use schema_0::Root as Letter;
use schema_1::{Key, Maybe, Root, Status};

/// The error of reading `json` into `T`, as text.
fn error<T: serde::de::DeserializeOwned + std::fmt::Debug>(json: &str) -> String {
    serde_json::from_str::<T>(json).unwrap_err().to_string()
}

/// Whether `json` reads into `T`.
fn reads<T: serde::de::DeserializeOwned>(json: &str) -> bool {
    serde_json::from_str::<T>(json).is_ok()
}

#[test]
fn root_string_enum_reads_its_strings() {
    let expected: Vec<Letter> = vec![Letter::A, Letter::B];
    let actual: Vec<Letter> = serde_json::from_str(r#"["a", "b"]"#).unwrap();
    assert_eq!(expected, actual);
}

#[test]
fn root_string_enum_rejects_unit_variant_map() {
    let expected: Vec<String> = vec![
        "invalid type: map, expected enum Root at line 1 column 0".to_string(),
        "invalid type: map, expected enum Root at line 1 column 0".to_string(),
        "invalid type: map, expected enum Root at line 1 column 0".to_string(),
    ];
    let actual: Vec<String> = [r#"{"a": null}"#, r#"{"a": {}}"#, r#"{"b": null}"#]
        .iter()
        .map(|json: &&str| error::<Letter>(json))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn root_string_enum_rejects_other_strings_and_types() {
    let expected: Vec<String> = vec![
        "unknown variant `c`, expected `a` or `b` at line 1 column 3".to_string(),
        "unknown variant `A`, expected `a` or `b` at line 1 column 3".to_string(),
        "invalid type: integer `1`, expected enum Root at line 1 column 1".to_string(),
        "invalid type: null, expected enum Root at line 1 column 4".to_string(),
        "invalid type: sequence, expected enum Root at line 1 column 0".to_string(),
    ];
    let actual: Vec<String> = [r#""c""#, r#""A""#, "1", "null", r#"["a"]"#]
        .iter()
        .map(|json: &&str| error::<Letter>(json))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn root_string_enum_from_value_reads_string_and_rejects_map() {
    let read: Letter = serde_json::from_value(serde_json::json!("b")).unwrap();
    let map: String = serde_json::from_value::<Letter>(serde_json::json!({"a": null}))
        .unwrap_err()
        .to_string();
    let expected: (Letter, &str) = (Letter::B, "invalid type: map, expected enum Root");
    let actual: (Letter, &str) = (read, map.as_str());
    assert_eq!(expected, actual);
}

#[test]
fn root_string_enum_from_str_reads_names_only() {
    let expected: (Result<Letter, String>, Result<Letter, String>) = (
        Ok(Letter::A),
        Err("unknown variant `c`, expected `a` or `b`".to_string()),
    );
    let actual: (Result<Letter, String>, Result<Letter, String>) = (
        "a".parse::<Letter>().map_err(|e| e.to_string()),
        "c".parse::<Letter>().map_err(|e| e.to_string()),
    );
    assert_eq!(expected, actual);
}

#[test]
fn enum_properties_read_their_strings() {
    let root: Root =
        serde_json::from_str(r#"{"status": "closed", "key": "only", "maybe": "y"}"#).unwrap();
    let expected: (Status, Key, Option<Maybe>) = (Status::Closed, Key::Only, Some(Maybe::Y));
    let actual: (Status, Key, Option<Maybe>) = (root.status, root.key, root.maybe);
    assert_eq!(expected, actual);
}

#[test]
fn nullable_enum_property_reads_null() {
    let root: Root =
        serde_json::from_str(r#"{"status": "open", "key": "only", "maybe": null}"#).unwrap();
    let expected: Option<Maybe> = None;
    let actual: Option<Maybe> = root.maybe;
    assert_eq!(expected, actual);
}

#[test]
fn enum_properties_reject_unit_variant_maps() {
    let expected: Vec<bool> = vec![false, false, false, false];
    let actual: Vec<bool> = [
        r#"{"status": {"open": null}, "key": "only", "maybe": "x"}"#,
        r#"{"status": "open", "key": {"only": null}, "maybe": "x"}"#,
        r#"{"status": "open", "key": "only", "maybe": {"x": null}}"#,
        r#"{"status": "open", "key": "only", "maybe": {"y": {}}}"#,
    ]
    .iter()
    .map(|json: &&str| reads::<Root>(json))
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn const_property_rejects_unit_variant_map_with_message() {
    let expected: &str = "invalid type: map, expected enum Key at line 1 column 26";
    let actual: String =
        error::<Root>(r#"{"status": "open", "key": {"only": null}, "maybe": "x"}"#);
    assert_eq!(expected, actual);
}

#[test]
fn empty_string_enum_rejects_every_string_and_map() {
    let expected: Vec<String> = vec![
        "unknown variant `a`, there are no variants at line 1 column 13".to_string(),
        "invalid type: map, expected enum Never at line 1 column 10".to_string(),
    ];
    let actual: Vec<String> = [r#"{"never": "a"}"#, r#"{"never": {"a": null}}"#]
        .iter()
        .map(|json: &&str| error::<schema_2::Root>(json))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn escaped_strings_read_exactly_as_the_validator_accepts() {
    let schema_value: serde_json::Value =
        serde_json::from_str(escaped::SCHEMA).expect("schema parses");
    let schema: json_schema_rs::Schema =
        json_schema_rs::Schema::try_from(&schema_value).expect("schema compiles");
    let instances: [&str; 14] = [
        r#""a\"b""#,
        r#""é""#,
        r#""\u0000""#,
        r#""""#,
        r#""\u00e9""#,
        r#""a\u0022b""#,
        r#""a\\\"b""#,
        r#""ab""#,
        r#""e""#,
        r#""\u00c9""#,
        r#"" ""#,
        r#"{"é":null}"#,
        r#"{"":null}"#,
        "null",
    ];
    let expected: Vec<(&str, bool)> = instances
        .iter()
        .map(|text: &&str| {
            let instance: serde_json::Value = serde_json::from_str(text).expect("instance parses");
            (*text, json_schema_rs::validate(&schema, &instance).is_ok())
        })
        .collect();
    let actual: Vec<(&str, bool)> = instances
        .iter()
        .map(|text: &&str| (*text, reads::<escaped::schema_0::Root>(text)))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn escaped_strings_cover_both_verdicts() {
    let expected: Vec<bool> = vec![true, true, true, true, true, true, false, false];
    let actual: Vec<bool> = [
        r#""a\"b""#,
        r#""é""#,
        r#""\u0000""#,
        r#""""#,
        r#""\u00e9""#,
        r#""a\u0022b""#,
        r#""a\\\"b""#,
        r#"{"é":null}"#,
    ]
    .iter()
    .map(|text: &&str| reads::<escaped::schema_0::Root>(text))
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn deny_unknown_fields_extra_attr_reads_string_enums() {
    let expected: (Vec<deny_unknown::schema_0::Root>, String, String) = (
        vec![
            deny_unknown::schema_0::Root::A,
            deny_unknown::schema_0::Root::B,
        ],
        "invalid type: map, expected enum Root at line 1 column 0".to_string(),
        "unknown variant `c`, expected `a` or `b` at line 1 column 3".to_string(),
    );
    let actual: (Vec<deny_unknown::schema_0::Root>, String, String) = (
        serde_json::from_str(r#"["a", "b"]"#).expect("letters"),
        error::<deny_unknown::schema_0::Root>(r#"{"a": null}"#),
        error::<deny_unknown::schema_0::Root>(r#""c""#),
    );
    assert_eq!(expected, actual);
}
