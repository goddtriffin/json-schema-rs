//! Integration test: `json_schema_to_rust!` reads a union below a `$dynamicRef` in the scope of the
//! document: an outer resource that redirects the reference decides which values it takes.

use json_schema_rs_macro::json_schema_to_rust;
use schema_0::{List, Root};

json_schema_to_rust!(
    r##"{"$id":"https://x.test/root","type":"object","properties":{"v":{"$ref":"list"}},"$defs":{"T":{"$dynamicAnchor":"T","type":"integer"},"list":{"$id":"list","anyOf":[{"title":"Dyn","type":"array","items":{"$dynamicRef":"#T"}},{"title":"Any","type":"array","maxItems":1}],"$defs":{"T":{"$dynamicAnchor":"T","type":"string"}}}}}"##
);

#[test]
fn union_takes_the_variant_the_document_chooses() {
    let expected: [Option<&str>; 4] = [Some("dyn"), Some("dyn"), Some("any"), None];
    let actual: [Option<&str>; 4] =
        [r"[1]", r"[1, 2]", r#"["s"]"#, r#"["s", "t"]"#].map(|v: &str| {
            let value: serde_json::Value = serde_json::from_str(&format!(r#"{{"v":{v}}}"#)).ok()?;
            Root::try_from(value).ok()?.v.map(|v: List| match v {
                List::Dyn(_) => "dyn",
                List::Any(_) => "any",
            })
        });
    assert_eq!(expected, actual);
}

/// Checks of their own beside and below the redirected reference of a union.
mod own_checks {
    use super::json_schema_to_rust;

    json_schema_to_rust!(
        r##"{"$id":"https://x.test/root","title":"Root","type":"object","properties":{"v":{"$ref":"list"}},"$defs":{"T":{"$dynamicAnchor":"T","type":"integer"},"list":{"$id":"list","oneOf":[{"title":"Pt","type":"object","properties":{"id":{"type":"integer","minimum":1},"next":{"$dynamicRef":"#T"}},"required":["id"],"additionalProperties":false},{"title":"Nm","type":"string","minLength":2}],"$defs":{"T":{"$dynamicAnchor":"T","type":"string"}}}}}"##
    );
    pub use schema_0::Root;
}

/// A constrained newtype with a check of its own beside the redirected reference.
mod newtype {
    use super::json_schema_to_rust;

    json_schema_to_rust!(
        r##"{"$id":"https://x.test/root","title":"Root","type":"object","properties":{"v":{"$ref":"name"}},"$defs":{"T":{"$dynamicAnchor":"T","maxLength":4},"name":{"$id":"name","type":"string","minLength":2,"$dynamicRef":"#T","$defs":{"T":{"$dynamicAnchor":"T","maxLength":2}}}}}"##
    );
    pub use schema_0::Root;
}

/// A union whose first variant accepts every array and holds none.
mod later_variant {
    use super::json_schema_to_rust;

    json_schema_to_rust!(
        r##"{"$id":"https://x.test/root","title":"Root","type":"object","properties":{"v":{"$ref":"list"}},"$defs":{"T":{"$dynamicAnchor":"T","type":"integer"},"list":{"$id":"list","anyOf":[{"required":["w"]},{"title":"Strings","type":"array","items":{"type":"string"}},{"title":"Nested","type":"array","items":{"anyOf":[{"required":["w"]},{"type":"array","items":{"$dynamicRef":"#T"}},{"$dynamicRef":"#T","type":["integer","string"]}]}}],"$defs":{"T":{"$dynamicAnchor":"T","type":"string"}}}}}"##
    );
    pub use schema_0::Root;
}

/// A union whose variants' fields are typed by the keywords beside a reference that the document
/// redirects to strings: the variant it chooses cannot hold them, a later one can.
mod narrower_variant {
    use super::json_schema_to_rust;

    json_schema_to_rust!(
        r##"{"$id":"https://x.test/root","title":"Root","type":"object","properties":{"v":{"$ref":"r1"}},"$defs":{"T":{"$dynamicAnchor":"T","enum":["a","ab"]},"r1":{"$id":"r1","oneOf":[{"required":["w"]},{"type":"object","properties":{"w":{"$dynamicRef":"#T","minItems":1},"c":{"$dynamicRef":"#T","minItems":1}}},{"required":["w"]}],"$defs":{"T":{"$dynamicAnchor":"T","type":["integer","null"]}}}}}"##
    );
    pub use schema_0::Root;
}

/// A newtype with a check of its own that can be read in more dynamic scopes than are asked.
mod many_scopes {
    use super::json_schema_to_rust;

    json_schema_to_rust!(
        r##"{"$id":"https://x.test/root","title":"Root","type":"object","properties":{"r0":{"$ref":"r0"}},"$defs":{"name":{"$id":"name","type":"string","minLength":2,"$dynamicRef":"#T0","$defs":{"T":{"$dynamicAnchor":"T0"}}},"r0":{"$id":"r0","type":"object","properties":{"name":{"$ref":"name"},"r1":{"$ref":"r1"},"r2":{"$ref":"r2"},"r3":{"$ref":"r3"},"r4":{"$ref":"r4"},"x":{"$dynamicRef":"#T0"}},"$defs":{"T":{"$dynamicAnchor":"T0"}}},"r1":{"$id":"r1","type":"object","properties":{"name":{"$ref":"name"},"r0":{"$ref":"r0"},"r2":{"$ref":"r2"},"r3":{"$ref":"r3"},"r4":{"$ref":"r4"},"x":{"$dynamicRef":"#T1"}},"$defs":{"T":{"$dynamicAnchor":"T1"}}},"r2":{"$id":"r2","type":"object","properties":{"name":{"$ref":"name"},"r0":{"$ref":"r0"},"r1":{"$ref":"r1"},"r3":{"$ref":"r3"},"r4":{"$ref":"r4"},"x":{"$dynamicRef":"#T2"}},"$defs":{"T":{"$dynamicAnchor":"T2"}}},"r3":{"$id":"r3","type":"object","properties":{"name":{"$ref":"name"},"r0":{"$ref":"r0"},"r1":{"$ref":"r1"},"r2":{"$ref":"r2"},"r4":{"$ref":"r4"},"x":{"$dynamicRef":"#T3"}},"$defs":{"T":{"$dynamicAnchor":"T3"}}},"r4":{"$id":"r4","type":"object","properties":{"name":{"$ref":"name"},"r0":{"$ref":"r0"},"r1":{"$ref":"r1"},"r2":{"$ref":"r2"},"r3":{"$ref":"r3"},"x":{"$dynamicRef":"#T4"}},"$defs":{"T":{"$dynamicAnchor":"T4"}}}}}"##
    );
    pub use schema_0::Root;
}

/// For each text: whether `TryFrom` takes it, and whether reading it does.
fn taken<T>(texts: &[&str]) -> Vec<(bool, bool)>
where
    T: serde::de::DeserializeOwned + TryFrom<serde_json::Value>,
{
    texts
        .iter()
        .map(|text: &&str| {
            let value: serde_json::Value = serde_json::from_str(text).expect("valid JSON");
            (
                T::try_from(value).is_ok(),
                serde_json::from_str::<T>(text).is_ok(),
            )
        })
        .collect()
}

#[test]
fn plain_read_keeps_the_checks_no_outer_scope_changes_below_a_redirected_union() {
    let expected: Vec<(bool, bool)> = vec![
        (true, true),
        (true, true),
        (false, false),
        (false, false),
        (false, false),
    ];
    let actual: Vec<(bool, bool)> = taken::<own_checks::Root>(&[
        r#"{"v":{"id":1,"next":3}}"#,
        r#"{"v":"ab"}"#,
        r#"{"v":{"id":0,"next":3}}"#,
        r#"{"v":{"id":0}}"#,
        r#"{"v":"a"}"#,
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn plain_read_keeps_a_newtype_check_beside_a_redirected_reference() {
    let expected: Vec<(bool, bool)> = vec![(true, true), (false, false), (false, false)];
    let actual: Vec<(bool, bool)> =
        taken::<newtype::Root>(&[r#"{"v":"abcd"}"#, r#"{"v":"a"}"#, r#"{"v":"abcde"}"#]);
    assert_eq!(expected, actual);
}

#[test]
fn plain_read_keeps_a_newtype_check_in_too_many_scopes_to_ask() {
    let expected: Vec<(bool, bool)> = vec![(true, true), (false, false)];
    let actual: Vec<(bool, bool)> =
        taken::<many_scopes::Root>(&[r#"{"r0":{"name":"ab"}}"#, r#"{"r0":{"name":"a"}}"#]);
    assert_eq!(expected, actual);
}

#[test]
fn union_reads_a_later_variant_the_document_accepts() {
    let expected: Vec<(bool, bool)> =
        vec![(true, true), (true, true), (true, true), (false, false)];
    let actual: Vec<(bool, bool)> = taken::<later_variant::Root>(&[
        r#"{"v":[[1]]}"#,
        r#"{"v":[2, [3, 4], {"w": 1}]}"#,
        r#"{"v":["s"]}"#,
        r#"{"v":1}"#,
    ]);
    assert_eq!(expected, actual);
}

#[test]
fn union_reads_an_accepted_value_that_the_chosen_variant_cannot_hold() {
    let expected: Vec<(bool, bool)> = vec![(true, true), (false, false)];
    let actual: Vec<(bool, bool)> =
        taken::<narrower_variant::Root>(&[r#"{"v":{"c":"a"}}"#, r#"{"v":{"c":"b"}}"#]);
    assert_eq!(expected, actual);
}
