//! Integration test: `json_schema_to_rust!`'s `extra_derives`, `extra_attrs` and `patch`
//! settings add derives and attributes to the generated types and rename them, as typify's
//! `derives` and `patch` do.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

mod basket {
    json_schema_rs_macro::json_schema_to_rust!(
        r##"{"title":"Basket","type":"object","properties":{"veg":{"$ref":"#/$defs/Veg"},"code":{"type":"string","minLength":2}},"required":["veg"],"$defs":{"Veg":{"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}}}"##,
        extra_derives = [::core::default::Default],
        extra_attrs = [must_use],
        patch = { Veg = { rename = "Vegetable", derives = [Hash], attrs = [non_exhaustive] } }
    );
}

/// The hash of `value`.
fn hash_of<T: Hash>(value: &T) -> u64 {
    let mut hasher: DefaultHasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[test]
fn patch_renames_the_type() {
    let root: basket::schema_0::Basket =
        serde_json::from_value(serde_json::json!({"veg": {"name": "leek"}})).expect("deserialize");
    let expected: &str = "macro_customization::basket::schema_0::Vegetable";
    let actual: &str = std::any::type_name_of_val(&root.veg);
    assert_eq!(expected, actual);
}

#[test]
fn patch_derives_reach_the_patched_type() {
    let a: basket::schema_0::Vegetable =
        serde_json::from_value(serde_json::json!({"name": "leek"})).expect("deserialize");
    let expected: u64 = hash_of(&a.clone());
    let actual: u64 = hash_of(&a);
    assert_eq!(expected, actual);
}

/// The extra derive, given as a full path, reaches the root, the newtype and the patched
/// definition. A derived `Default` is the user's choice and bypasses the schema, so the newtype's
/// default is the empty string despite `minLength: 2`.
#[test]
fn extra_derives_reach_every_type() {
    let expected: Vec<serde_json::Value> = vec![
        serde_json::json!({"veg": {"name": ""}}),
        serde_json::json!(""),
        serde_json::json!({"name": ""}),
    ];
    let actual: Vec<serde_json::Value> = vec![
        serde_json::to_value(basket::schema_0::Basket::default()).expect("serialize"),
        serde_json::to_value(basket::schema_0::Code::default()).expect("serialize"),
        serde_json::to_value(basket::schema_0::Vegetable::default()).expect("serialize"),
    ];
    assert_eq!(expected, actual);
}
