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
