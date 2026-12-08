//! Integration test: `json_schema_to_rust!` with `enum` and `const` integers beyond `i32`. Each
//! value round-trips exactly, and the value an `i32` literal would wrap it to is rejected.

use json_schema_rs_macro::json_schema_to_rust;

json_schema_to_rust!(
    r#"{"type":"object","properties":{"big":{"const":-3000000000},"tag":{"enum":[1,3000000000,-9223372036854775808,18446744073709551615]}},"required":["big","tag"]}"#
);

use schema_0::{Big, Root, Tag};

/// The root read from `{"big": big, "tag": tag}`, serialized back, or `None` when rejected.
fn round_trip(big: &str, tag: &str) -> Option<serde_json::Value> {
    let text: String = format!(r#"{{"big":{big},"tag":{tag}}}"#);
    serde_json::from_str::<Root>(&text)
        .ok()
        .map(|root: Root| serde_json::to_value(root).unwrap())
}

#[test]
fn wide_enum_values_round_trip_exactly() {
    let expected: Vec<Option<serde_json::Value>> = vec![
        Some(serde_json::json!({"big": -3_000_000_000_i64, "tag": 1})),
        Some(serde_json::json!({"big": -3_000_000_000_i64, "tag": 3_000_000_000_i64})),
        Some(serde_json::json!({"big": -3_000_000_000_i64, "tag": i64::MIN})),
        Some(serde_json::json!({"big": -3_000_000_000_i64, "tag": u64::MAX})),
    ];
    let actual: Vec<Option<serde_json::Value>> = [
        "1",
        "3000000000",
        "-9223372036854775808",
        "18446744073709551615",
    ]
    .iter()
    .map(|tag: &&str| round_trip("-3000000000", tag))
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn values_wrapped_to_i32_are_rejected() {
    let expected: Vec<Option<serde_json::Value>> = vec![None, None, None, None];
    let actual: Vec<Option<serde_json::Value>> = vec![
        round_trip("1294967296", "1"),
        round_trip("-3000000000", "-1294967296"),
        round_trip("-3000000000", "0"),
        round_trip("-3000000000", "-1"),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn wide_enum_variants_convert_from_values() {
    let expected: (Option<Tag>, Option<Tag>, Option<Big>) = (
        Some(Tag::N3000000000),
        Some(Tag::N18446744073709551615),
        Some(Big::NMinus3000000000),
    );
    let actual: (Option<Tag>, Option<Tag>, Option<Big>) = (
        Tag::try_from(serde_json::json!(3_000_000_000_i64)).ok(),
        Tag::try_from(serde_json::json!(u64::MAX)).ok(),
        Big::try_from(serde_json::json!(-3_000_000_000_i64)).ok(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn wide_enum_schema_keeps_the_exact_values() {
    let expected: Option<Vec<serde_json::Value>> = Some(vec![
        serde_json::json!(i64::MIN),
        serde_json::json!(1),
        serde_json::json!(u64::MAX),
        serde_json::json!(3_000_000_000_i64),
    ]);
    let actual: Option<Vec<serde_json::Value>> =
        <Tag as json_schema_rs::ToJsonSchema>::json_schema()
            .unwrap()
            .enum_values;
    assert_eq!(expected, actual);
}
