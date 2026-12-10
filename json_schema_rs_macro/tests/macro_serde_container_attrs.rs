//! Integration test: a serde container `rename` given through `extra_attrs` (the CLI's
//! `--cgs-attr`) or a patch leaves every generated type compiling and reading each key into its
//! own field; only the name serde's messages give the type changes. Covered for a closed object,
//! an open one (its map, and under `UnknownProperties::Drop` none), a string enum, a value enum
//! (which has no serde derive and gets no `serde(...)`), a union and a constrained newtype; in
//! both of serde's forms (`rename = "..."` and `rename(serialize = ..., deserialize = ...)`),
//! beside `deny_unknown_fields` and inside a `cfg_attr`. The container arguments generating
//! refuses (`rename_all`, `default`, ...) are the library's tests.

use serde_json::{Value, json};

/// Every kind of generated type, each with `rename` through `extra_attrs`.
mod every {
    json_schema_rs_macro::json_schema_to_rust!(
        r#"{"title":"Order","type":"object","properties":{
            "first_name":{"type":"string"},
            "closed":{"type":"object","properties":{"last_name":{"type":"string"}},"additionalProperties":false},
            "kind":{"enum":["a","b"]},
            "mixed":{"enum":["a",1]},
            "choice":{"oneOf":[{"type":"string"},{"type":"integer"}]},
            "code":{"type":"string","minLength":2}
        },"required":["first_name"]}"#,
        extra_attrs = [serde(rename = "Renamed")]
    );
}

/// The list form beside `deny_unknown_fields`, inside a `cfg_attr`, under
/// `UnknownProperties::Drop` (the open object has no map, so it keeps `deny_unknown_fields`).
mod listed {
    json_schema_rs_macro::json_schema_to_rust!(
        r#"{"title":"Loose","type":"object","properties":{
            "first_name":{"type":"string"},
            "kind":{"enum":["a","b"]}
        }}"#,
        unknown_properties = Drop,
        extra_attrs = [cfg_attr(
            all(),
            serde(
                deny_unknown_fields,
                rename(serialize = "Out", deserialize = "In")
            )
        )]
    );
}

/// `rename` through a patch on one struct only.
mod patched {
    json_schema_rs_macro::json_schema_to_rust!(
        r#"{"title":"Pack","type":"object","properties":{
            "inner_box":{"type":"object","properties":{"item_count":{"type":"integer"}},"required":["item_count"]}
        },"required":["inner_box"]}"#,
        patch = { InnerBox = { attrs = [serde(rename = "Box")] } }
    );
}

/// Each result of reading `json` into `T`, as the value written back or the error's text.
fn read<T: serde::de::DeserializeOwned + serde::Serialize>(json: &Value) -> Result<Value, String> {
    serde_json::from_value::<T>(json.clone())
        .map(|value: T| serde_json::to_value(value).expect("serialize"))
        .map_err(|e: serde_json::Error| e.to_string())
}

/// `snake_case` keys read into their fields, not the open object's map.
#[test]
fn renamed_struct_reads_snake_case_keys_into_their_fields() {
    let expected: (String, Option<String>, usize) = ("n".to_string(), Some("l".to_string()), 0);
    let order: every::schema_0::Order = serde_json::from_value(json!({
        "first_name": "n",
        "closed": {"last_name": "l"}
    }))
    .expect("reads");
    let actual: (String, Option<String>, usize) = (
        order.first_name,
        order.closed.and_then(|closed| closed.last_name),
        order.additional.len(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn every_renamed_type_reads_what_its_schema_allows() {
    let instance: Value = json!({
        "first_name": "n",
        "closed": {"last_name": "l"},
        "kind": "a",
        "mixed": 1,
        "choice": 7,
        "code": "ab",
        "extra": true
    });
    let expected: Vec<Result<Value, String>> = vec![
        Ok(instance.clone()),
        Err("unknown field `other`, expected `last_name`".to_string()),
        Err("unknown variant `c`, expected `a` or `b`".to_string()),
    ];
    let actual: Vec<Result<Value, String>> = vec![
        read::<every::schema_0::Order>(&instance),
        read::<every::schema_0::Closed>(&json!({"other": 1})),
        read::<every::schema_0::Kind>(&json!("c")),
    ];
    assert_eq!(expected, actual);
}

/// serde's messages name the type by its `rename`, as serde's own derive does.
#[test]
fn renamed_types_are_named_by_their_rename_in_messages() {
    let expected: Vec<Result<Value, String>> = vec![
        Err("invalid type: boolean `true`, expected struct Renamed".to_string()),
        Err("invalid type: boolean `true`, expected enum Renamed".to_string()),
        Err("invalid type: boolean `true`, expected struct In".to_string()),
        Err("invalid type: boolean `true`, expected enum In".to_string()),
        Err("invalid type: boolean `true`, expected struct Box".to_string()),
    ];
    let actual: Vec<Result<Value, String>> = vec![
        read::<every::schema_0::Closed>(&json!(true)),
        read::<every::schema_0::Kind>(&json!(true)),
        read::<listed::schema_0::Loose>(&json!(true)),
        read::<listed::schema_0::Kind>(&json!(true)),
        read::<patched::schema_0::InnerBox>(&json!(true)),
    ];
    assert_eq!(expected, actual);
}

/// The list form keeps `deny_unknown_fields` on the open object under `Drop`.
#[test]
fn listed_rename_beside_deny_unknown_fields_rejects_an_unknown_key() {
    let expected: Vec<Result<Value, String>> = vec![
        Ok(json!({"first_name": "n", "kind": "b"})),
        Err("unknown field `extra`, expected `first_name` or `kind`".to_string()),
    ];
    let actual: Vec<Result<Value, String>> = vec![
        read::<listed::schema_0::Loose>(&json!({"first_name": "n", "kind": "b"})),
        read::<listed::schema_0::Loose>(&json!({"first_name": "n", "extra": 1})),
    ];
    assert_eq!(expected, actual);
}

#[test]
fn patched_rename_reads_its_struct() {
    let expected: Result<Value, String> = Ok(json!({"inner_box": {"item_count": 3}}));
    let actual: Result<Value, String> =
        read::<patched::schema_0::Pack>(&json!({"inner_box": {"item_count": 3}}));
    assert_eq!(expected, actual);
}
