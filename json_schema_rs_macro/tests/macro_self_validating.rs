//! Integration test: `json_schema_to_rust!` generates self-validating types by default:
//! `validate`, `TryFrom<serde_json::Value>`, `oneOf` / `anyOf` variants chosen by validation, and
//! constrained newtypes.

use json_schema_rs_macro::json_schema_to_rust;
use schema_0::{Name, Root, SizeOneOf, SizeVariant0};

json_schema_to_rust!(
    r#"{"type":"object","properties":{"name":{"type":"string","minLength":2},"size":{"oneOf":[{"type":"integer","maximum":10},{"type":"integer","minimum":5}]}},"required":["name"],"additionalProperties":false,"maxProperties":1}"#
);

#[test]
fn validate_reports_a_constraint_the_rust_type_does_not_hold() {
    let root: Root = Root {
        name: Name::try_from("Ada").expect("valid name"),
        size: Some(SizeOneOf::Integer0(
            SizeVariant0::try_from(3).expect("valid size"),
        )),
    };
    let expected: bool = true;
    let actual: bool = root.validate().is_err();
    assert_eq!(expected, actual);
}

#[test]
fn validate_accepts_a_conforming_value() {
    let root: Root = Root {
        name: Name::try_from("Ada").expect("valid name"),
        size: None,
    };
    let expected: bool = true;
    let actual: bool = root.validate().is_ok();
    assert_eq!(expected, actual);
}

#[test]
fn try_from_rejects_a_value_violating_the_schema() {
    let expected: bool = true;
    let actual: bool = Root::try_from(serde_json::json!({"name": "A"})).is_err();
    assert_eq!(expected, actual);
}

#[test]
fn one_of_picks_the_only_matching_branch_and_rejects_two_matches() {
    let parse = |size: i64| -> Option<&'static str> {
        let root: Root =
            serde_json::from_value(serde_json::json!({"name": "Ada", "size": size})).ok()?;
        root.size.map(|size| match size {
            SizeOneOf::Integer0(_) => "first",
            SizeOneOf::Integer1(_) => "second",
        })
    };
    let expected: [Option<&str>; 3] = [Some("first"), Some("second"), None];
    let actual: [Option<&str>; 3] = [parse(3), parse(12), parse(7)];
    assert_eq!(expected, actual);
}

#[test]
fn newtype_rejects_a_value_violating_its_schema() {
    let expected: bool = true;
    let actual: bool = Name::try_from("A").is_err();
    assert_eq!(expected, actual);
}

mod root_redirecting_a_dynamic_reference {
    json_schema_rs_macro::json_schema_to_rust!(
        r##"{"$id":"https://example.com/strings","$ref":"list","$defs":{"T":{"$dynamicAnchor":"T","type":"string"},"list":{"$id":"list","type":"array","items":{"$dynamicRef":"#T"},"$defs":{"T":{"$dynamicAnchor":"T"}}}}}"##
    );
}

#[test]
fn root_that_only_wraps_a_ref_redirects_the_dynamic_reference_below_it() {
    use root_redirecting_a_dynamic_reference::schema_0::Root as Strings;
    let expected: (bool, bool) = (true, false);
    let actual: (bool, bool) = (
        Strings::try_from(serde_json::json!(["a"])).is_ok(),
        Strings::try_from(serde_json::json!([1])).is_ok(),
    );
    assert_eq!(expected, actual);
}

mod siblings_ignored_beside_a_ref {
    json_schema_rs_macro::json_schema_to_rust!(
        r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://x.test/root","type":"object","allOf":[{"properties":{"p":{"$ref":"old"}}},{"properties":{"p":{"$ref":"B"}}}],"$defs":{"old":{"$id":"old","$schema":"http://json-schema.org/draft-07/schema#","maxProperties":5,"type":"object","allOf":[{"$ref":"A","allOf":[{"$ref":"B"}]}]},"A":{"$id":"A","$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","properties":{"a":{"$dynamicRef":"#T"}},"$defs":{"T":{"$dynamicAnchor":"T","type":"string"}}},"B":{"$id":"B","$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","maxProperties":1,"properties":{"b":{"type":"integer"}}}}}"##
    );
}

#[test]
fn property_type_checks_a_schema_named_beside_a_ref_that_ignores_its_siblings() {
    use siblings_ignored_beside_a_ref::schema_0::{P, Root};
    let instances: [serde_json::Value; 3] = [
        serde_json::json!({"a": "x"}),
        serde_json::json!({"a": "x", "b": 1}),
        serde_json::json!({"a": 1}),
    ];
    let expected: Vec<(bool, bool)> = vec![(true, true), (false, false), (false, false)];
    let actual: Vec<(bool, bool)> = instances
        .into_iter()
        .map(|p| {
            (
                P::try_from(p.clone()).is_ok(),
                Root::try_from(serde_json::json!({"p": p})).is_ok(),
            )
        })
        .collect();
    assert_eq!(expected, actual);
}
