//! Integration test: `#[derive(json_schema_rs_macro::Deserialize)]` on a struct whose fields are
//! constrained newtypes, each form of `json_schema_rs::constrained_newtype!` bare and in an
//! `Option`. The derive reads such a field as the newtype's raw value and checks it after, so the
//! reading code is shared by every newtype with that raw type. The result and every error are
//! those of serde's derive on the same struct (which reads each field through the newtype's own
//! `Deserialize`), from text, an owned `Value` and a borrowed one, and a trusted read skips the
//! newtypes' checks.

use json_schema_rs::{EmbeddedDocument, EmbeddedDocumentKind, TypeValidationError, TypeValidators};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Debug;
use std::net::Ipv4Addr;

/// A root that allows any object, so a trusted read is observable, and one type per newtype.
const SCHEMA: &str = r#"{"type":"object","$defs":{"Name":{"type":"string","minLength":2},"Ratio":{"type":"number","maximum":1},"Count":{"type":"integer","minimum":1},"Addr":{"type":"string","pattern":"^10\\."}}}"#;

static VALIDATORS: TypeValidators<'static> = TypeValidators::new(
    None,
    &[EmbeddedDocument {
        uri: "json-schema:///",
        json: SCHEMA,
        kind: EmbeddedDocumentKind::Parsed(None),
    }],
    &[
        &["json-schema:///#"],
        &["json-schema:///#/$defs/Name"],
        &["json-schema:///#/$defs/Ratio"],
        &["json-schema:///#/$defs/Count"],
        &["json-schema:///#/$defs/Addr"],
    ],
);

#[derive(Debug, PartialEq, Serialize)]
#[serde(transparent)]
struct Name(String);

json_schema_rs::constrained_newtype!(string, Name, VALIDATORS, 1);

#[derive(Debug, PartialEq, Serialize)]
#[serde(transparent)]
struct Ratio(f64);

json_schema_rs::constrained_newtype!(scalar, Ratio, f64, VALIDATORS, 2);

#[derive(Debug, PartialEq, Serialize)]
#[serde(transparent)]
struct Count(i64);

json_schema_rs::constrained_newtype!(integer, Count, i64, VALIDATORS, 3);

#[derive(Debug, PartialEq, Serialize)]
#[serde(transparent)]
struct Addr(Ipv4Addr);

json_schema_rs::constrained_newtype!(parsed, Addr, Ipv4Addr, VALIDATORS, 4);

#[derive(Debug, PartialEq, json_schema_rs_macro::Deserialize)]
struct Fields {
    name: Name,
    ratio: Ratio,
    count: Count,
    addr: Addr,
    maybe_name: Option<Name>,
    maybe_ratio: Option<Ratio>,
    maybe_count: Option<Count>,
    maybe_addr: Option<Addr>,
    names: Option<Vec<Name>>,
}

#[derive(Debug, PartialEq, serde::Deserialize)]
struct SerdeFields {
    name: Name,
    ratio: Ratio,
    count: Count,
    addr: Addr,
    maybe_name: Option<Name>,
    maybe_ratio: Option<Ratio>,
    maybe_count: Option<Count>,
    maybe_addr: Option<Addr>,
    names: Option<Vec<Name>>,
}

/// A value whose newtype fields all pass, with `overrides` merged over it.
fn instance(overrides: &Value) -> Value {
    let mut value: Value = json!({"name": "Ada", "ratio": 0.5, "count": 2, "addr": "10.0.0.1"});
    for (key, field) in overrides.as_object().expect("overrides object") {
        value[key] = field.clone();
    }
    value
}

/// `T` read from `value` as text, as an owned `Value` and as a borrowed one: the value's
/// `Debug` (without the struct's name) or the error.
fn reads<T: Debug + serde::de::DeserializeOwned>(text: &str) -> [Result<String, String>; 3] {
    let value: Value = serde_json::from_str(text).expect("JSON");
    let shown = |result: Result<T, serde_json::Error>| -> Result<String, String> {
        result
            .map(|read: T| {
                let shown: String = format!("{read:?}");
                shown[shown.find(' ').expect("struct")..].to_string()
            })
            .map_err(|error: serde_json::Error| error.to_string())
    };
    [
        shown(serde_json::from_str::<T>(text)),
        shown(serde_json::from_value::<T>(value.clone())),
        shown(T::deserialize(&value)),
    ]
}

/// Inputs that exercise each newtype field: valid, rejected by the schema, of the wrong JSON
/// type, unparsable, null, absent and repeated.
fn inputs() -> Vec<String> {
    let mut inputs: Vec<String> = [
        json!({}),
        json!({"name": "A"}),
        json!({"name": 7}),
        json!({"ratio": 2}),
        json!({"ratio": "x"}),
        json!({"count": 3.0}),
        json!({"count": 0}),
        json!({"count": 1.5}),
        json!({"addr": "11.0.0.1"}),
        json!({"addr": "10.x"}),
        json!({"maybe_name": null, "maybe_ratio": null, "maybe_count": null, "maybe_addr": null}),
        json!({"maybe_name": "Bo", "maybe_ratio": 1, "maybe_count": 4e0, "maybe_addr": "10.1.2.3"}),
        json!({"maybe_name": "B"}),
        json!({"maybe_ratio": 1.5}),
        json!({"maybe_count": -1}),
        json!({"maybe_addr": "12.0.0.1"}),
        json!({"maybe_addr": "nope"}),
        json!({"names": ["Bo", "Cy"]}),
        json!({"names": ["Bo", "C"]}),
    ]
    .iter()
    .map(|overrides: &Value| instance(overrides).to_string())
    .collect();
    inputs.push(r#"{"ratio": 0.5, "count": 2, "addr": "10.0.0.1"}"#.to_string());
    inputs.push(
        r#"{"name": "Ada", "name": "Bob", "ratio": 0.5, "count": 2, "addr": "10.0.0.1"}"#
            .to_string(),
    );
    inputs.push(r#"{"name": "Ada", "ratio": 0.5, "count": 2, "addr": "10.0.0.1", "maybe_count": 2, "maybe_count": 3}"#.to_string());
    inputs
}

#[test]
fn newtype_fields_read_as_serde_derive_reads_them() {
    let expected: Vec<(String, [Result<String, String>; 3])> = inputs()
        .into_iter()
        .map(|text: String| {
            let read: [Result<String, String>; 3] = reads::<SerdeFields>(&text);
            (text, read)
        })
        .collect();
    let actual: Vec<(String, [Result<String, String>; 3])> = inputs()
        .into_iter()
        .map(|text: String| {
            let read: [Result<String, String>; 3] = reads::<Fields>(&text);
            (text, read)
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn newtype_fields_check_their_values() {
    let expected: Vec<bool> = vec![true, false, false, false, false, false, false];
    let actual: Vec<bool> = [
        json!({}),
        json!({"name": "A"}),
        json!({"ratio": 2}),
        json!({"count": 0}),
        json!({"addr": "11.0.0.1"}),
        json!({"maybe_name": "B"}),
        json!({"names": ["B"]}),
    ]
    .iter()
    .map(|overrides: &Value| serde_json::from_value::<Fields>(instance(overrides)).is_ok())
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn trusted_read_skips_the_newtype_checks() {
    let expected: Result<Fields, String> = Ok(Fields {
        name: Name("A".to_string()),
        ratio: Ratio(2.0),
        count: Count(0),
        addr: Addr(Ipv4Addr::new(11, 0, 0, 1)),
        maybe_name: Some(Name("B".to_string())),
        maybe_ratio: Some(Ratio(1.5)),
        maybe_count: Some(Count(-1)),
        maybe_addr: None,
        names: Some(vec![Name("C".to_string())]),
    });
    let actual: Result<Fields, String> = VALIDATORS
        .deserialize::<Fields>(
            0,
            json!({"name": "A", "ratio": 2, "count": 0, "addr": "11.0.0.1", "maybe_name": "B", "maybe_ratio": 1.5, "maybe_count": -1, "names": ["C"]}),
        )
        .map_err(|error: TypeValidationError| error.to_string());
    assert_eq!(expected, actual);
}

#[test]
fn trusted_read_still_parses() {
    let expected: Result<Fields, String> = Err("invalid IPv4 address syntax".to_string());
    let actual: Result<Fields, String> = VALIDATORS
        .deserialize::<Fields>(0, instance(&json!({"maybe_addr": "10.x"})))
        .map_err(|error: TypeValidationError| error.to_string());
    assert_eq!(expected, actual);
}

/// A newtype whose check and own `Deserialize` give different values, so a test can tell which
/// read a field.
#[derive(Debug, PartialEq)]
struct Via(&'static str);

impl json_schema_rs::generated_serde::__private::Newtype for Via {
    type Raw = String;

    fn check(_: String) -> Result<Self, json_schema_rs::generated_serde::__private::NewtypeError> {
        Ok(Self("check"))
    }
}

impl<'de> serde::Deserialize<'de> for Via {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        <String as serde::Deserialize>::deserialize(deserializer).map(|_| Self("Deserialize"))
    }
}

/// Another name for [`Via`]: method lookup sees the type, not the name.
type ViaAlias = Via;

#[derive(Debug, PartialEq, json_schema_rs_macro::Deserialize)]
struct Readers {
    bare: Via,
    optional: Option<Via>,
    alias: ViaAlias,
    list: Vec<Via>,
    map: BTreeMap<String, Via>,
    optional_list: Option<Vec<Via>>,
    boxed: Option<Box<Via>>,
    #[serde(deserialize_with = "serde::Deserialize::deserialize")]
    with: Via,
}

#[test]
fn newtype_optional_newtype_and_aliased_newtype_fields_read_through_the_check() {
    let expected: Result<Readers, String> = Ok(Readers {
        bare: Via("check"),
        optional: Some(Via("check")),
        alias: Via("check"),
        list: vec![Via("Deserialize")],
        map: BTreeMap::from([("k".to_string(), Via("Deserialize"))]),
        optional_list: Some(vec![Via("Deserialize")]),
        boxed: Some(Box::new(Via("Deserialize"))),
        with: Via("Deserialize"),
    });
    let actual: Result<Readers, String> = serde_json::from_str::<Readers>(
        r#"{"bare": "a", "optional": "b", "alias": "c", "list": ["d"], "map": {"k": "e"}, "optional_list": ["f"], "boxed": "g", "with": "h"}"#,
    )
    .map_err(|error: serde_json::Error| error.to_string());
    assert_eq!(expected, actual);
}

#[derive(Debug, json_schema_rs_macro::Deserialize)]
#[expect(dead_code, reason = "only the error is compared")]
struct Inner {
    name: Name,
    count: u8,
}

#[derive(Debug, json_schema_rs_macro::Deserialize)]
#[expect(dead_code, reason = "only the error is compared")]
struct Outer {
    inner: Inner,
}

#[derive(Debug, serde::Deserialize)]
#[expect(dead_code, reason = "only the error is compared")]
struct SerdeInner {
    name: Name,
    count: u8,
}

#[derive(Debug, serde::Deserialize)]
#[expect(dead_code, reason = "only the error is compared")]
struct SerdeOuter {
    inner: SerdeInner,
}

#[test]
fn nested_newtype_field_check_error_has_serde_derive_line_and_column() {
    let text: &str = "{\n  \"inner\": {\n    \"name\": \"A\",\n    \"count\": 1\n  }\n}";
    let expected: Option<String> = serde_json::from_str::<SerdeOuter>(text)
        .err()
        .map(|error: serde_json::Error| format!("{error} ({}:{})", error.line(), error.column()));
    let actual: Option<String> = serde_json::from_str::<Outer>(text)
        .err()
        .map(|error: serde_json::Error| format!("{error} ({}:{})", error.line(), error.column()));
    assert!(expected.is_some());
    assert_eq!(expected, actual);
}
