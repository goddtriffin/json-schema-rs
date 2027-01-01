//! `json_schema_to_rust!` on a schema of draft 1: the members its schema leaves out are optional,
//! and the members it asks for are there.

use json_schema_rs_macro::json_schema_to_rust;
use serde_json::{Value, json};

json_schema_to_rust!(
    r##"{
  "$schema": "http://json-schema.org/draft-01/schema#",
  "type": "object",
  "properties": {
    "street": { "$ref": "#definitions.line" },
    "city": { "$ref": "#definitions.spare", "optional": false },
    "state": { "type": "string", "optional": true, "requires": "city" }
  },
  "definitions": {
    "line": { "type": "string" },
    "spare": { "type": "string", "optional": true }
  }
}"##
);

#[test]
fn a_type_of_draft_1_accepts_what_its_schema_does() {
    let expected: [bool; 5] = [true, true, false, false, true];
    let actual: [bool; 5] = [
        json!({"street": "1 Main St"}),
        json!({"street": "1 Main St", "city": "Boston", "state": "MA"}),
        json!({"street": "1 Main St", "state": "MA"}),
        json!({"city": "Boston"}),
        json!({"street": "1 Main St", "other": 1}),
    ]
    .map(|instance: Value| schema_0::Root::try_from(instance).is_ok());
    assert_eq!(expected, actual);
}

mod requires_loop {
    use json_schema_rs_macro::json_schema_to_rust;

    json_schema_to_rust!(
        r##"{
  "$schema": "http://json-schema.org/draft-02/schema#",
  "type": "object",
  "properties": {
    "lat": { "$ref": "#definitions/lat" },
    "lon": { "$ref": "#definitions/lon" }
  },
  "definitions": {
    "lat": {
      "type": "number",
      "optional": true,
      "requires": { "properties": { "lon": { "$ref": "#definitions/lon" } } }
    },
    "lon": {
      "type": "number",
      "optional": true,
      "requires": { "properties": { "lat": { "$ref": "#definitions/lat" } } }
    }
  }
}"##
    );
}

#[test]
fn members_of_a_type_may_require_each_other() {
    let expected: [bool; 4] = [true, false, true, true];
    let actual: [bool; 4] = [
        json!({"lat": 1, "lon": 2}),
        json!({"lat": 1, "lon": "x"}),
        json!({"lat": 1}),
        json!({}),
    ]
    .map(|instance: Value| requires_loop::schema_0::Root::try_from(instance).is_ok());
    assert_eq!(expected, actual);
}

mod unique_items {
    use json_schema_rs_macro::json_schema_to_rust;

    json_schema_to_rust!(
        r##"{
  "$schema": "http://json-schema.org/draft-01/schema#",
  "type": "object",
  "properties": { "a": { "uniqueItems": true, "divisibleBy": 2 } }
}"##
    );
}

#[test]
fn a_keyword_draft_1_lacks_says_nothing_of_a_type() {
    let expected: [bool; 4] = [true; 4];
    let actual: [bool; 4] = [
        json!({"a": "s"}),
        json!({"a": [1, 1]}),
        json!({"a": 3}),
        json!({"a": null}),
    ]
    .map(|instance: Value| unique_items::schema_0::Root::try_from(instance).is_ok());
    assert_eq!(expected, actual);
}
